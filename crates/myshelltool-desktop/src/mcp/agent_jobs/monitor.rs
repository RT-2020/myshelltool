use crate::{
    files::{FileClient, FileError, MonitorSample},
    transport::{ProcessListQuery, ProcessSort},
};

use super::*;

const READ_LIMIT: usize = 4096;
const MONITOR_TIMEOUT: Duration = Duration::from_secs(25);
const SOURCE: &str = "ssh-sftp-linux-procfs";

pub(super) async fn sample(
    ctx: Context,
    name: &str,
    mut args: Arguments,
    slots: Arc<Semaphore>,
) -> Reply {
    let asset_id = string(&mut args, "asset_id")?;
    no_remaining(args)?;
    let asset = ctx.asset(&asset_id, false)?;
    if ctx.strict() {
        asset
            .confirm(
                "读取远端监控指标",
                "通过 SFTP 采样 Linux 资源计数和可核实的文件系统容量，并读取固定的进程列表。",
            )
            .await?;
    }
    asset.audit(
        name,
        if ctx.strict() {
            "approved"
        } else {
            "auto_approved"
        },
    )?;
    let permit = asset.cancel();
    let read = async {
        let _slots = slots.acquire_many_owned(2).await.map_err(|_| {
            error(
                "monitor_queue_closed",
                "queue",
                "监控队列已关闭。",
                false,
                "inspect_native",
            )
        })?;
        if !asset.current() {
            return Err(missing_reference());
        }
        let (sftp, processes) = tokio::join!(collect_resources(&asset), collect_processes(&asset));
        Ok::<_, Value>((sftp, processes))
    };
    let (mut result, processes) = tokio::select! {
        biased;
        _ = permit.cancelled() => return Err(missing_reference()),
        sampled = tokio::time::timeout(MONITOR_TIMEOUT, read) => sampled
            .map_err(|_| error("monitor_timeout", "sample", "等待远端监控数据超时。", true, "retry_query"))??,
    };
    if !asset.current() {
        return Err(missing_reference());
    }
    asset.audit(name, "delivered")?;
    result["asset_id"] = json!(asset_id);
    result["sampledAtMs"] = json!(super::super::observed_now());
    result["topProcesses"] = processes;
    Ok(result)
}

async fn collect_resources(asset: &Asset) -> Value {
    let Ok(files) = asset.files().await else {
        return base("sftp_unavailable");
    };
    let rates = async {
        let monitor = files.monitor();
        let first = monitor.sample().await?;
        tokio::time::sleep(Duration::from_millis(250)).await;
        let second = monitor.sample().await;
        Ok::<_, FileError>(second.unwrap_or(first))
    };
    let storage = async {
        let monitor = files.monitor();
        let Some(mounts) = monitor.mount_capacity().await else {
            return missing("ssh-sftp-statvfs", "mount_capacity_unverified");
        };
        let entries = mounts.rows.into_iter().filter_map(|row| {
            if row.path.chars().any(super::super::unsafe_display_char)
                || myshelltool_core::redact_output(&row.path) != row.path
            {
                return None;
            }
            let (total, used, available) = row.sizes
                .map(|(total, used, available)| (Some(total), Some(used), Some(available)))
                .unwrap_or_default();
            Some(json!({"path": row.path, "status": if total.is_some() { "available" } else { "unavailable" },
                "total_bytes": total, "used_bytes": used, "available_bytes": available}))
        }).collect::<Vec<_>>();
        if !entries.iter().any(|entry| entry["status"] == "available") {
            return missing("ssh-sftp-statvfs", "mount_capacity_unverified");
        }
        json!({"status":"available", "source":"ssh-sftp-statvfs", "sampled_at_ms":super::super::observed_now(),
            "unit":"bytes", "scope":"verified_local_block_mounts", "limited":mounts.limited, "mounts": entries})
    };
    let uptime = metric(&files, "/proc/uptime", "seconds", |text| {
        text.split_ascii_whitespace()
            .next()
            .and_then(nonnegative_number)
            .map(|value| json!(value))
    });
    let load = metric(&files, "/proc/loadavg", "load_average", |text| {
        let mut fields = text.split_ascii_whitespace();
        let load = [
            nonnegative_number(fields.next()?)?,
            nonnegative_number(fields.next()?)?,
            nonnegative_number(fields.next()?)?,
        ];
        Some(json!({"one_minute":load[0],"five_minutes":load[1],"fifteen_minutes":load[2]}))
    });
    let (rates, storage, uptime, load) = tokio::join!(rates, storage, uptime, load);
    let mut result = match rates {
        Ok(sample) => counters(sample),
        Err(_) => {
            let mut partial = base("rate_unverified");
            let (cpu, memory) = tokio::join!(
                metric_with_limit(
                    &files,
                    "/proc/stat",
                    "logical_cores",
                    1024 * 1024,
                    cpu_core_count
                ),
                metric(&files, "/proc/meminfo", "bytes", memory_counters),
            );
            partial["cpuCores"] = cpu["value"].clone();
            partial["memTotal"] = memory["value"]["total"].clone();
            partial["memUsed"] = memory["value"]["used"].clone();
            partial["cpu"] = cpu;
            partial["memory"] = memory;
            partial
        }
    };
    result["storage"] = storage;
    result["uptime"] = uptime;
    result["loadAverage"] = load;
    result
}

fn base(reason: &str) -> Value {
    let missing = |source| missing(source, reason);
    json!({
        "source": SOURCE,
        "cpuUsage": null,
        "cpuCores": null,
        "memTotal": null,
        "memUsed": null,
        "netRxBytesPerSec": null,
        "netTxBytesPerSec": null,
        "diskReadBytesPerSec": null,
        "diskWriteBytesPerSec": null,
        "cpu": missing("/proc/stat"),
        "memory": missing("/proc/meminfo"),
        "network": missing("/proc/net/dev"),
        "diskIo": missing("/proc/diskstats"),
        "storage": missing("ssh-sftp-statvfs"),
        "uptime": missing("/proc/uptime"),
        "loadAverage": missing("/proc/loadavg"),
    })
}

fn counters(sample: MonitorSample) -> Value {
    let observed = super::super::observed_now();
    let cpu_usage = sample.cpu_usage;
    let rates = |source, rx: Option<u64>, tx: Option<u64>| {
        if let (Some(rx), Some(tx)) = (rx, tx) {
            json!({"status":"available", "source":source, "sampled_at_ms":observed,
                "unit":"bytes_per_second", "read_or_receive":rx, "write_or_send":tx})
        } else {
            missing(source, "rate_unverified")
        }
    };
    json!({
        "source": SOURCE,
        "cpuUsage": cpu_usage,
        "cpuCores": sample.cpu_cores,
        "memTotal": sample.mem_total,
        "memUsed": sample.mem_used,
        "netRxBytesPerSec": sample.net_rx_bytes_per_sec,
        "netTxBytesPerSec": sample.net_tx_bytes_per_sec,
        "diskReadBytesPerSec": sample.disk_read_bytes_per_sec,
        "diskWriteBytesPerSec": sample.disk_write_bytes_per_sec,
        "cpu": {
            "status": if cpu_usage.is_some() { "available" } else { "partial" },
            "source":"/proc/stat", "sampled_at_ms":observed, "usage_percent":cpu_usage,
            "logical_cores": sample.cpu_cores,
        },
        "memory": {
            "status":"available", "source":"/proc/meminfo", "sampled_at_ms":observed, "unit":"bytes",
            "total": sample.mem_total, "used":sample.mem_used,
        },
        "network": rates("/proc/net/dev + /proc/net/route", sample.net_rx_bytes_per_sec, sample.net_tx_bytes_per_sec),
        "diskIo": rates("/proc/diskstats", sample.disk_read_bytes_per_sec, sample.disk_write_bytes_per_sec),
    })
}

async fn metric(
    files: &FileClient,
    path: &str,
    unit: &str,
    parse: impl FnOnce(&str) -> Option<Value>,
) -> Value {
    metric_with_limit(files, path, unit, READ_LIMIT, parse).await
}

async fn metric_with_limit(
    files: &FileClient,
    path: &str,
    unit: &str,
    limit: usize,
    parse: impl FnOnce(&str) -> Option<Value>,
) -> Value {
    let data = match files.read_file(path, limit).await {
        Ok(content) => content,
        Err(error) => {
            let reason = match error {
                FileError::Disconnected => "disconnected",
                FileError::Cancelled => "cancelled",
                FileError::Other(message)
                    if message.contains("Permission denied")
                        || message.contains("PermissionDenied") =>
                {
                    "permission_denied"
                }
                FileError::Other(message)
                    if message.contains("No such file") || message.contains("NoSuchFile") =>
                {
                    "unsupported"
                }
                _ => "read_unverified",
            };
            return missing(path, reason);
        }
    };
    let Some(value) = std::str::from_utf8(&data).ok().and_then(parse) else {
        return missing(path, "invalid_sample");
    };
    json!({"status":"available", "source":path, "sampled_at_ms":super::super::observed_now(), "unit":unit, "value":value})
}

fn cpu_core_count(text: &str) -> Option<Value> {
    let aggregate = text.lines().find_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        (fields.next() == Some("cpu")).then_some(fields)
    })?;
    let mut count = 0;
    let total = aggregate.into_iter().try_fold(0u64, |total, field| {
        count += 1;
        total.checked_add(field.parse().ok()?)
    })?;
    if count < 4 || total == 0 {
        return None;
    }
    let (_, _, cores) = myshelltool_core::proc_parse::parse_proc_stat(text).ok()?;
    (cores > 0).then_some(json!(cores))
}

fn memory_counters(text: &str) -> Option<Value> {
    let fields = ["MemTotal:", "MemAvailable:", "MemFree:"].map(|name| {
        let mut matching = text.lines().filter_map(|line| line.strip_prefix(name));
        let first = matching.next();
        if matching.next().is_some() {
            return None;
        }
        match first {
            None => Some(None),
            Some(value) => {
                let mut columns = value.split_ascii_whitespace();
                let number: u64 = columns.next()?.parse().ok()?;
                if columns.next() != Some("kB") || columns.next().is_some() {
                    return None;
                }
                Some(Some(number.checked_mul(1024)?))
            }
        }
    });
    let [total, available, free] = fields;
    let total = total??;
    let available = available?.or(free?)?;
    if total == 0 || available > total {
        return None;
    }
    Some(json!({"total": total, "used": total - available}))
}

async fn collect_processes(asset: &Asset) -> Value {
    let Ok(ssh) = asset.diagnostic().await else {
        return missing("ssh-fixed-process-list", "ssh_unavailable");
    };
    let query = ProcessListQuery {
        sort_by: ProcessSort::Cpu,
        limit: 12,
    };
    let Ok(mut sample) = ssh.process_list(query).await else {
        return missing("ssh-fixed-process-list", "process_list_unavailable");
    };
    for row in &mut sample.rows {
        if myshelltool_core::redact_command(&row.command) != row.command
            || myshelltool_core::redact_output(&row.command) != row.command
        {
            row.command = "[credential-bearing output omitted]".into();
        }
    }
    json!({
        "status":"available", "source":"ssh-fixed-process-list", "sampled_at_ms":super::super::observed_now(),
        "units":{"cpu_percent":"percent","mem_percent":"percent","rss_kb":"KiB"},
        "snapshot":sample
    })
}

fn missing(source: &str, reason: &str) -> Value {
    json!({"status":"unavailable", "source":source, "reason":reason, "sampled_at_ms":super::super::observed_now()})
}

fn nonnegative_number(raw: &str) -> Option<f64> {
    let value = raw.parse::<f64>().ok()?;
    (value.is_finite() && value >= 0.0).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_metrics_stay_null_and_real_zero_is_valid() {
        assert_eq!(nonnegative_number("0.00"), Some(0.0));
        assert_eq!(nonnegative_number("NaN"), None);
        assert_eq!(nonnegative_number("-1"), None);
        assert!(base("sftp_unavailable")["cpuUsage"].is_null());
        assert!(base("sftp_unavailable")["memTotal"].is_null());
        assert_eq!(
            cpu_core_count("cpu 1 2 3 4\ncpu0 1 2 3 4\n"),
            Some(json!(1))
        );
        assert!(cpu_core_count("cpu 1 2 3 invalid\ncpu0 1 2 3 4\n").is_none());
        assert_eq!(
            memory_counters("MemTotal: 4 kB\nMemFree: 4 kB\n"),
            Some(json!({"total":4096,"used":0}))
        );
        assert!(memory_counters("MemTotal: 4 kB\nMemFree: 5 kB\n").is_none());
    }
}
