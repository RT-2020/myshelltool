//! Explicit Linux telemetry sampling through a dedicated, read-only SFTP channel.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use myshelltool_core::proc_parse::{
    parse_proc_diskstats, parse_proc_meminfo, parse_proc_net_dev, parse_proc_net_route,
    parse_proc_stat,
};
use tokio::sync::Mutex;

#[cfg(feature = "desktop")]
mod mounts;
#[cfg(feature = "desktop")]
pub(crate) use mounts::{MountCapacity, MountSnapshot};

use super::{FileClient, FileError, other};
#[cfg(feature = "desktop")]
use super::{canonicalize, remote_error, remote_metadata};

const MAX_STAT_BYTES: usize = 1024 * 1024;
const MAX_METRIC_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonitorSample {
    pub cpu_usage: Option<f32>,
    pub cpu_cores: u32,
    pub mem_total: u64,
    pub mem_used: u64,
    pub net_rx_bytes_per_sec: Option<u64>,
    pub net_tx_bytes_per_sec: Option<u64>,
    pub disk_read_bytes_per_sec: Option<u64>,
    pub disk_write_bytes_per_sec: Option<u64>,
    pub net_rx_bytes: Option<u64>,
    pub net_tx_bytes: Option<u64>,
    pub disk_read_bytes: Option<u64>,
    pub disk_write_bytes: Option<u64>,
}

#[derive(Clone)]
pub struct MonitorClient(Arc<MonitorState>);

struct MonitorState {
    files: FileClient,
    previous: Mutex<Option<Counters>>,
}

#[derive(Clone, Copy)]
struct Counters {
    time: Instant,
    cpu: (u64, u64),
    network: Option<(u64, u64)>,
    disk: Option<(u64, u64)>,
}

impl MonitorClient {
    pub(super) fn new(files: FileClient) -> Self {
        Self(Arc::new(MonitorState {
            files,
            previous: Mutex::new(None),
        }))
    }

    pub fn close(&self) {
        self.0.files.0.disconnect.cancel();
    }

    /// A first successful sample provides memory immediately and seeds rate baselines.
    /// A failed mandatory sample closes only this monitor's SFTP child channel.
    pub async fn sample(&self) -> Result<MonitorSample, FileError> {
        let mut previous = self.0.previous.lock().await;
        let result = self.read_counters(*previous).await;
        match result {
            Ok((sample, counters)) => {
                *previous = Some(counters);
                Ok(sample)
            }
            Err(error) => {
                self.close();
                Err(error)
            }
        }
    }

    #[cfg(feature = "desktop")]
    pub(crate) async fn capacity(
        &self,
        directory: Option<&str>,
    ) -> Result<(String, u64, u64, u64), FileError> {
        let files = &self.0.files;
        let connection = files.connection().await?;
        let session = &connection.session;
        files
            .using_sftp(&connection, async {
                let requested = directory.unwrap_or(".");
                let path = canonicalize(session, requested).await?;
                if !path.starts_with('/')
                    || path.starts_with("//")
                    || path.len() > 4096
                    || path.chars().any(char::is_control)
                    || (directory.is_some() && path != requested)
                    || !remote_metadata(session, &path)
                        .await?
                        .is_some_and(|attrs| attrs.file_type().is_dir())
                {
                    return Err(other("远端目录已变化或不是已核对的普通目录。"));
                }
                let raw = session
                    .fs_info(&path)
                    .await
                    .map_err(|error| remote_error("读取当前目录文件系统容量", error))?
                    .ok_or_else(|| other("当前 SFTP 服务未提供文件系统容量扩展。"))?;
                if canonicalize(session, requested).await? != path
                    || !remote_metadata(session, &path)
                        .await?
                        .is_some_and(|attrs| attrs.file_type().is_dir())
                {
                    return Err(other("采集期间远端目录已变化。"));
                }
                let (total, used, available) = mounts::checked_sizes(&raw)
                    .ok_or_else(|| other("文件系统返回的容量计数无效。"))?;
                Ok((path, total, used, available))
            })
            .await
    }

    async fn read_counters(
        &self,
        previous: Option<Counters>,
    ) -> Result<(MonitorSample, Counters), FileError> {
        let (stat, memory) = tokio::try_join!(
            self.proc_text("/proc/stat", MAX_STAT_BYTES),
            self.proc_text("/proc/meminfo", MAX_METRIC_BYTES),
        )
        .map_err(monitor_error)?;
        validate_cpu_counters(&stat)?;
        let (idle, total, cpu_cores) =
            parse_proc_stat(&stat).map_err(|_| other("远端没有可用的 Linux CPU 采样数据。"))?;
        let (mem_total, mem_used) = parse_proc_meminfo(&memory)
            .map_err(|_| other("远端没有可用的 Linux 内存采样数据。"))?;
        if total == 0 || mem_total == 0 || cpu_cores == 0 {
            return Err(other("远端返回的 CPU 或内存计数无效。"));
        }
        let (network, routes, disks) = tokio::join!(
            self.proc_text("/proc/net/dev", MAX_METRIC_BYTES),
            self.proc_text("/proc/net/route", MAX_METRIC_BYTES),
            self.proc_text("/proc/diskstats", MAX_METRIC_BYTES),
        );
        if self.0.files.0.disconnect.is_cancelled() {
            return Err(FileError::Disconnected);
        }
        let network = match (network, routes) {
            (Ok(network), Ok(routes)) => network_counters(&network, &routes),
            _ => None,
        };
        let disk = disks.ok().and_then(|text| disk_counters(&text));
        let counters = Counters {
            time: Instant::now(),
            cpu: (idle, total),
            network,
            disk,
        };
        let cpu_usage = previous.and_then(|last| cpu_percentage(last.cpu, counters.cpu));
        let network_rate = rates(previous, counters, |snapshot| snapshot.network);
        let disk_rate = rates(previous, counters, |snapshot| snapshot.disk);
        Ok((
            MonitorSample {
                cpu_usage,
                cpu_cores,
                mem_total,
                mem_used,
                net_rx_bytes_per_sec: network_rate.map(|(rx, _)| rx),
                net_tx_bytes_per_sec: network_rate.map(|(_, tx)| tx),
                disk_read_bytes_per_sec: disk_rate.map(|(read, _)| read),
                disk_write_bytes_per_sec: disk_rate.map(|(_, write)| write),
                net_rx_bytes: network.map(|(rx, _)| rx),
                net_tx_bytes: network.map(|(_, tx)| tx),
                disk_read_bytes: disk.map(|(read, _)| read),
                disk_write_bytes: disk.map(|(_, write)| write),
            },
            counters,
        ))
    }

    async fn proc_text(&self, path: &str, limit: usize) -> Result<String, FileError> {
        let bytes = self.0.files.read_file(path, limit).await?;
        String::from_utf8(bytes).map_err(|_| other("远端资源计数的编码无效。"))
    }
}

fn validate_cpu_counters(stat: &str) -> Result<(), FileError> {
    let mut aggregate = stat
        .lines()
        .map(str::split_whitespace)
        .find_map(|mut columns| (columns.next() == Some("cpu")).then_some(columns))
        .ok_or_else(|| other("远端没有可用的 Linux CPU 采样数据。"))?;
    aggregate
        .try_fold(0u64, |sum, counter| sum.checked_add(counter.parse().ok()?))
        .ok_or_else(|| other("远端返回的 CPU 计数无效。"))?;
    Ok(())
}

fn network_counters(network: &str, routes: &str) -> Option<(u64, u64)> {
    let interfaces = parse_proc_net_route(routes);
    let [preferred] = interfaces.as_slice() else {
        return None;
    };
    let mut rows = network.lines().filter(|line| {
        line.split_once(':')
            .is_some_and(|(interface, _)| interface.trim() == preferred)
    });
    let row = rows.next()?;
    if rows.next().is_some() || preferred == "lo" {
        return None;
    }
    // The core parser expects the two procfs column headers.
    let headers = network.lines().take(2).collect::<Vec<_>>().join("\n");
    parse_proc_net_dev(&format!("{headers}\n{row}\n")).ok()
}

fn disk_counters(disks: &str) -> Option<(u64, u64)> {
    if disks.lines().any(|line| {
        line.split_whitespace().nth(2).is_some_and(|device| {
            ["dm-", "md", "nbd", "zd", "drbd"]
                .iter()
                .any(|prefix| device.starts_with(prefix))
        })
    }) {
        // diskstats contains counters but has no dependency topology. Without
        // that evidence, avoid publishing aggregate rates for stacked storage.
        return None;
    }
    // Validate the aggregate before the shared parser performs disk arithmetic.
    // Conservatively count every kernel row here, including ones it filters.
    disks
        .lines()
        .filter(|row| !row.trim().is_empty())
        .try_fold((0_u64, 0_u64), |(read, written), row| {
            let mut fields = row.split_whitespace();
            let read_sectors = fields.nth(5)?.parse::<u64>().ok()?;
            let written_sectors = fields.nth(3)?.parse::<u64>().ok()?;
            Some((
                read.checked_add(read_sectors.checked_mul(512)?)?,
                written.checked_add(written_sectors.checked_mul(512)?)?,
            ))
        })?;
    parse_proc_diskstats(disks).ok()
}

impl Drop for MonitorState {
    fn drop(&mut self) {
        self.files.0.disconnect.cancel();
    }
}

fn monitor_error(error: FileError) -> FileError {
    if error == FileError::Disconnected {
        error
    } else {
        other("无法读取 Linux /proc 资源计数。请检查远端 SFTP 权限和 /proc 支持后重试。")
    }
}

fn cpu_percentage(previous: (u64, u64), current: (u64, u64)) -> Option<f32> {
    let idle = current.0.checked_sub(previous.0)?;
    let total = current.1.checked_sub(previous.1)?;
    if total == 0 || idle > total {
        return None;
    }
    Some((100.0 * (total - idle) as f64 / total as f64) as f32)
}

fn rates(
    previous: Option<Counters>,
    current: Counters,
    select: impl Fn(Counters) -> Option<(u64, u64)>,
) -> Option<(u64, u64)> {
    let previous = previous?;
    let elapsed = current.time.checked_duration_since(previous.time)?;
    let (before_in, before_out) = select(previous)?;
    let (after_in, after_out) = select(current)?;
    Some((
        per_second(after_in.checked_sub(before_in)?, elapsed)?,
        per_second(after_out.checked_sub(before_out)?, elapsed)?,
    ))
}

fn per_second(delta: u64, elapsed: Duration) -> Option<u64> {
    u64::try_from((u128::from(delta) * 1_000_000_000).checked_div(elapsed.as_nanos())?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambiguous_routes_and_stacked_disks_do_not_produce_rates() {
        let headers = "Inter-| Receive | Transmit\nface |bytes packets errs drop fifo frame compressed multicast|bytes packets errs drop fifo colls carrier compressed\n";
        let rows = "eth0: 1000 0 0 0 0 0 0 0 1600 0 0 0 0 0 0 0\nbridge: 1000 0 0 0 0 0 0 0 1600 0 0 0 0 0 0 0\n";
        let network = format!("{headers}{rows}");
        let route_header =
            "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n";
        let eth_route = "eth0\t00000000\t0100007F\t0003\t0\t0\t0\t00000000\t0\t0\t0\n";
        let bridge_route = eth_route.replace("eth0", "bridge");
        assert_eq!(network_counters(&network, route_header), None);
        assert_eq!(
            network_counters(&network, &format!("{route_header}{eth_route}")),
            Some((1000, 1600))
        );
        assert_eq!(
            network_counters(
                &network,
                &format!("{route_header}{eth_route}{bridge_route}")
            ),
            None
        );
        let single_disk = "8 0 sda 25 0 2000 0 30 0 3000 0 0 0 0\n";
        let layered_disk = single_disk.replace("sda", "dm-0");
        assert_eq!(disk_counters(single_disk), Some((1_024_000, 1_536_000)));
        assert_eq!(disk_counters(&format!("{single_disk}{layered_disk}")), None);
    }

    #[test]
    fn malformed_or_overflowed_counters_are_rejected() {
        assert!(validate_cpu_counters("cpu 18446744073709551615 2 0 0").is_err());
        assert!(validate_cpu_counters("cpu 1 0 wrong 0").is_err());
        assert_eq!(
            disk_counters("8 0 sda 25 0 18446744073709551615 0 30 0 3000 0 0 0 0"),
            None
        );
        assert_eq!(cpu_percentage((30, 100), (29, 120)), None);
    }
}
