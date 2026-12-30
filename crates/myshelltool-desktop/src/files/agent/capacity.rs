use std::{path::Path, time::SystemTime};

use russh_sftp::{client::error::Error as SftpError, extensions::Statvfs, protocol::StatusCode};
use serde::Serialize;

use crate::files::{
    FileClient, SftpConnection, TransferControl,
    remote_overwrite::{DirectoryIdentity, confirm_directory, directory_identity},
};
use crate::transport::DiagnosticClient;

const MOUNTINFO: &str = "/proc/self/mountinfo";
const MOUNT_NS: &str = "/proc/self/ns/mnt";
const MAX_TOPOLOGY: usize = 60 * 1024;

#[derive(Debug, Serialize)]
pub(crate) struct CapacityIssue {
    pub code: &'static str,
    pub phase: &'static str,
    pub side: &'static str,
    pub required_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
    pub deficit_bytes: Option<u64>,
    pub checks: Vec<Check>,
    pub write_started: bool,
    pub retryable: bool,
    pub message: &'static str,
    pub next_action: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Check {
    source: &'static str,
    reason: &'static str,
    attempted: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Capacity {
    pub source: &'static str,
    pub sampled_unix_seconds: u64,
    pub total_bytes: Option<u64>,
    pub available_bytes: u64,
    pub allocation_unit: u64,
    pub checks: Vec<Check>,
    #[serde(skip)]
    free_inodes: Option<u64>,
}

impl Check {
    fn new(source: &'static str, reason: &'static str, attempted: bool) -> Self {
        Self {
            source,
            reason,
            attempted,
        }
    }
}

impl CapacityIssue {
    fn new(
        code: &'static str,
        side: &'static str,
        sizes: (Option<u64>, Option<u64>),
        checks: Vec<Check>,
    ) -> Self {
        let (message, next_action) = match code {
            "capacity_insufficient" => (
                "目标文件系统可用空间或文件条目不足，未写入文件。",
                "释放目标文件系统空间或改用其他已核实目录后重试。",
            ),
            "target_read_only" => (
                "目标文件系统为只读，未写入文件。",
                "使用已授权的可写目标目录。",
            ),
            "target_unverified" => (
                "目标目录已变化或无法核实，未写入文件。",
                "重新核对目标目录及权限后发起。",
            ),
            _ => (
                "无法确认目标目录可用空间，未写入文件。",
                "改用可核实容量的目录，或请管理员启用容量查询后重试。",
            ),
        };
        Self {
            code,
            phase: "preflight",
            side,
            required_bytes: sizes.0,
            available_bytes: sizes.1,
            deficit_bytes: sizes
                .0
                .zip(sizes.1)
                .map(|(required, available)| required.saturating_sub(available)),
            checks,
            write_started: false,
            retryable: false,
            message,
            next_action,
        }
    }
}

impl Capacity {
    fn sample(
        source: &'static str,
        total_bytes: Option<u64>,
        available_bytes: u64,
        allocation_unit: u64,
        free_inodes: Option<u64>,
    ) -> Self {
        Self {
            source,
            total_bytes,
            available_bytes,
            allocation_unit,
            free_inodes,
            sampled_unix_seconds: SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            checks: Vec::new(),
        }
    }

    pub(super) fn verify(
        &self,
        side: &'static str,
        incoming: u64,
        backup: Option<u64>,
    ) -> Result<(), CapacityIssue> {
        let unit = self.allocation_unit;
        let aligned = |bytes: u64| bytes.div_ceil(unit).checked_mul(unit);
        let required = aligned(incoming)
            .zip(aligned(backup.unwrap_or(0)))
            .and_then(|(incoming, backup)| incoming.checked_add(backup));
        let sizes = (required, Some(self.available_bytes));
        let Some(required) = required else {
            return Err(CapacityIssue::new(
                "capacity_unknown",
                side,
                sizes,
                vec![Check::new(self.source, "size_overflow", true)],
            ));
        };
        let needs_inodes = if backup.is_some() { 2 } else { 1 };
        if required > self.available_bytes
            || self.free_inodes.is_some_and(|count| count < needs_inodes)
        {
            return Err(CapacityIssue::new(
                "capacity_insufficient",
                side,
                sizes,
                self.checks.clone(),
            ));
        }
        Ok(())
    }

    pub(crate) async fn remote(
        client: &FileClient,
        path: &str,
        control: &TransferControl,
        diagnostic: impl AsyncFnOnce() -> Option<DiagnosticClient>,
    ) -> Result<Self, CapacityIssue> {
        let unknown_target =
            || CapacityIssue::new("target_unverified", "remote", (None, None), Vec::new());
        let connection = client.connection().await.map_err(|_| unknown_target())?;
        let directory = client
            .transfer_step(control, directory_identity(&connection.session, path))
            .await
            .map_err(|_| unknown_target())?;
        Self::remote_for(client, &connection, path, &directory, control, diagnostic).await
    }

    pub(super) async fn remote_for(
        client: &FileClient,
        connection: &SftpConnection,
        path: &str,
        directory: &DirectoryIdentity,
        control: &TransferControl,
        diagnostic: impl AsyncFnOnce() -> Option<DiagnosticClient>,
    ) -> Result<Self, CapacityIssue> {
        let first = "sftp_statvfs";
        let fallback = "posix_df";
        let session = &connection.session;
        let mut checks = Vec::new();
        let error = |code, checks| CapacityIssue::new(code, "remote", (None, None), checks);
        if client
            .transfer_step(control, confirm_directory(session, directory))
            .await
            .is_err()
        {
            return Err(error("target_unverified", checks));
        }
        let sample = client
            .transfer_step(control, async { Ok(session.fs_info(path).await) })
            .await;
        let failure = match sample {
            Ok(Ok(Some(raw))) => match statvfs(&raw) {
                Ok(mut sample) => {
                    if client
                        .transfer_step(control, confirm_directory(session, directory))
                        .await
                        .is_err()
                    {
                        return Err(error("target_unverified", checks));
                    }
                    sample.checks.push(Check::new(first, "verified", true));
                    return Ok(sample);
                }
                Err("read_only") => {
                    return Err(error(
                        "target_read_only",
                        vec![Check::new(first, "read_only", true)],
                    ));
                }
                Err(reason) => reason,
            },
            Ok(Ok(None)) => "unsupported",
            Ok(Err(SftpError::Status(status))) => match status.status_code {
                StatusCode::PermissionDenied => {
                    return Err(error(
                        "capacity_unknown",
                        vec![
                            Check::new(first, "permission_denied", true),
                            Check::new(fallback, "permission_denied", false),
                        ],
                    ));
                }
                StatusCode::NoSuchFile => {
                    return Err(error(
                        "target_unverified",
                        vec![Check::new(first, "target_missing", true)],
                    ));
                }
                StatusCode::OpUnsupported => "unsupported",
                _ => "query_failed",
            },
            _ => "query_failed",
        };
        checks.push(Check::new(first, failure, true));
        let Some(view) = remote_view(client, connection, path, control).await else {
            checks.push(Check::new(fallback, "path_mapping_unverified", false));
            return Err(error("capacity_unknown", checks));
        };
        if view.read_only {
            checks.push(Check::new(fallback, "read_only", false));
            return Err(error("target_read_only", checks));
        }
        let Some(exec) = diagnostic()
            .await
            .filter(|_| !control.cancel.is_cancelled())
        else {
            checks.push(Check::new(fallback, "query_unavailable", false));
            return Err(error("capacity_unknown", checks));
        };
        let safe_path = quote(path);
        let proof =
            "env LC_ALL=C readlink /proc/self/ns/mnt && env LC_ALL=C cat /proc/self/mountinfo";
        let separator = "__myshelltool_capacity__";
        let mut df_attempted = false;
        let result = async {
            let before = exec.approved_shell(proof.into(), control.cancel.clone()).await.ok()?;
            if !same_shell_view(before.exit_code, &before.stdout, &before.stderr, &view) {
                return Some(Err("path_mapping_unverified"));
            }
            let command = format!(
                "{proof} && printf '%s\\n' '{separator}' && env LC_ALL=C df -Pk {safe_path} && env LC_ALL=C stat -f -c %S {safe_path} && printf '%s\\n' '{separator}' && {proof}"
            );
            df_attempted = true;
            let output = exec
                .approved_shell(command, control.cancel.clone())
                .await
                .ok()?;
            if output.exit_code != 0 || !output.stderr.is_empty() {
                return Some(Err("query_failed"));
            }
            let delimiter = format!("\n{separator}\n");
            let mut sections = output.stdout.split(&delimiter);
            let before = sections.next()?;
            let sample = sections.next()?;
            let after = sections.next()?;
            if sections.next().is_some()
                || !same_shell_view(0, before, "", &view)
                || !same_shell_view(0, after, "", &view)
                || remote_view(client, connection, path, control)
                    .await
                    .as_ref()
                    != Some(&view)
            {
                return Some(Err("path_mapping_changed"));
            }
            Some(parse_df(sample, &view.source, &view.mount))
        }
        .await
        .unwrap_or(Err("query_failed"));
        if client
            .transfer_step(control, confirm_directory(session, directory))
            .await
            .is_err()
        {
            return Err(error("target_unverified", checks));
        }
        match result {
            Ok(mut sample) => {
                checks.push(Check::new(fallback, "verified", true));
                sample.checks = checks;
                Ok(sample)
            }
            Err(reason) => {
                checks.push(Check::new(fallback, reason, df_attempted));
                Err(error("capacity_unknown", checks))
            }
        }
    }

    #[cfg(windows)]
    pub(super) async fn local(parent: &Path) -> Result<Self, CapacityIssue> {
        let path = parent.to_owned();
        let sample = tokio::task::spawn_blocking(move || windows_capacity(&path)).await;
        match sample {
            Ok(Ok(sample)) => Ok(sample),
            Ok(Err(reason)) => Err(CapacityIssue::new(
                if reason == "read_only" {
                    "target_read_only"
                } else {
                    "capacity_unknown"
                },
                "local",
                (None, None),
                vec![Check::new("windows_user_space", reason, true)],
            )),
            Err(_) => Err(CapacityIssue::new(
                "capacity_unknown",
                "local",
                (None, None),
                vec![Check::new("windows_user_space", "query_failed", true)],
            )),
        }
    }

    #[cfg(not(windows))]
    pub(super) async fn local(_: &Path) -> Result<Self, CapacityIssue> {
        Err(CapacityIssue::new(
            "capacity_unknown",
            "local",
            (None, None),
            vec![Check::new(
                "windows_user_space",
                "platform_unavailable",
                false,
            )],
        ))
    }
}

fn statvfs(raw: &Statvfs) -> Result<Capacity, &'static str> {
    if raw.flags & 1 != 0 {
        return Err("read_only");
    }
    let unit = raw.fragment_size;
    if unit == 0
        || raw.blocks == 0
        || raw.blocks_avail > raw.blocks_free
        || raw.blocks_free > raw.blocks
        || raw.inodes_avail > raw.inodes_free
        || raw.inodes_free > raw.inodes
    {
        return Err("invalid_sample");
    }
    let total = raw.blocks.checked_mul(unit).ok_or("invalid_sample")?;
    let avail = raw.blocks_avail.checked_mul(unit).ok_or("invalid_sample")?;
    Ok(Capacity::sample(
        "sftp_statvfs",
        Some(total),
        avail,
        unit,
        (raw.inodes != 0).then_some(raw.inodes_avail),
    ))
}

#[derive(Debug, Eq, PartialEq)]
struct View {
    namespace: String,
    topology: String,
    source: String,
    mount: String,
    read_only: bool,
}

async fn remote_view(
    client: &FileClient,
    connection: &SftpConnection,
    path: &str,
    control: &TransferControl,
) -> Option<View> {
    // The Linux proc view establishes namespace and visible root in both SSH
    // subsystems. Avoid trying to quote fork-coded non-UTF-8 paths for a shell.
    if !path.is_ascii() || path.chars().any(char::is_control) {
        return None;
    }
    let namespace = client
        .transfer_step(control, async {
            connection
                .session
                .read_link(MOUNT_NS)
                .await
                .map_err(|_| crate::files::other("无法核对挂载命名空间。"))
        })
        .await
        .ok()?;
    let id = namespace.strip_prefix("mnt:[")?.strip_suffix(']')?;
    id.parse::<u64>().ok()?;
    let bytes = client
        .transfer_step(control, client.read_file(MOUNTINFO, MAX_TOPOLOGY))
        .await
        .ok()?;
    let topology = String::from_utf8(bytes).ok()?;
    let (mount, source, read_only) = checked_mount(&topology, path)?;
    Some(View {
        namespace,
        topology,
        source,
        mount,
        read_only,
    })
}

fn same_shell_view(exit_code: u32, stdout: &str, stderr: &str, view: &View) -> bool {
    exit_code == 0
        && stderr.is_empty()
        && stdout.split_once('\n').is_some_and(|(ns, topology)| {
            ns == view.namespace
                && topology.trim_end_matches('\n') == view.topology.trim_end_matches('\n')
        })
}

fn checked_mount(topology: &str, path: &str) -> Option<(String, String, bool)> {
    if !topology.ends_with('\n') {
        return None;
    }
    let mut seen_root = false;
    let mut picked: Option<(&str, &str, &str, &str)> = None;
    for line in topology.lines() {
        let (fixed, fs) = line.split_once(" - ")?;
        let mut columns = fixed.split_ascii_whitespace();
        let root = columns.nth(3)?;
        let mount = columns.next()?;
        let options = columns.next()?;
        let mut fs_columns = fs.split_ascii_whitespace();
        let fs_type = fs_columns.next()?;
        let source = fs_columns.next()?;
        let super_options = fs_columns.next()?;
        if mount == "/" {
            if root != "/" || seen_root {
                return None;
            }
            seen_root = true;
        }
        let decoded = mount.replace("\\040", " ");
        if decoded.contains('\\') || !component_prefix(&decoded, path) {
            continue;
        }
        if picked.is_some_and(|(old, ..)| old.len() == mount.len()) {
            return None;
        }
        if picked.is_none_or(|(old, ..)| old.len() < mount.len()) {
            picked = Some((mount, source, options, super_options));
            if matches!(fs_type, "autofs" | "nfs" | "nfs4" | "cifs" | "9p")
                || fs_type.starts_with("fuse")
            {
                return None;
            }
        }
    }
    let (mount, source, options, super_options) = picked.filter(|_| seen_root)?;
    let options: Vec<_> = options.split(',').chain(super_options.split(',')).collect();
    if options.iter().any(|option| {
        matches!(
            *option,
            "quota" | "usrquota" | "grpquota" | "prjquota" | "uquota" | "gquota" | "pquota"
        )
    }) {
        return None;
    }
    Some((
        mount.replace("\\040", " "),
        source.to_owned(),
        options.contains(&"ro"),
    ))
}

fn component_prefix(parent: &str, child: &str) -> bool {
    parent == "/"
        || child == parent
        || child
            .strip_prefix(parent)
            .is_some_and(|tail| tail.starts_with('/'))
}

fn quote(path: &str) -> String {
    format!("'{}'", path.replace('\'', "'\\''"))
}

fn parse_df(
    text: &str,
    expected_source: &str,
    expected_mount: &str,
) -> Result<Capacity, &'static str> {
    let mut lines = text.lines();
    let header = lines.next().ok_or("ambiguous_output")?;
    let row = lines.next().ok_or("ambiguous_output")?;
    if !header.starts_with("Filesystem")
        || !header
            .split_ascii_whitespace()
            .any(|column| column == "1024-blocks")
    {
        return Err("ambiguous_output");
    }
    let mut columns = row.splitn(2, char::is_whitespace);
    let source = columns.next().ok_or("ambiguous_output")?;
    let fields = columns.next().ok_or("ambiguous_output")?;
    let mut fields = fields.trim_start();
    let mut next = || -> Result<&str, &'static str> {
        let (field, rest) = fields
            .split_once(char::is_whitespace)
            .ok_or("ambiguous_output")?;
        fields = rest.trim_start();
        Ok(field)
    };
    let blocks = |field: &str| field.parse::<u64>().map_err(|_| "ambiguous_output");
    let total = blocks(next()?)?;
    let used = blocks(next()?)?;
    let avail = blocks(next()?)?;
    let percent = next()?.strip_suffix('%').ok_or("ambiguous_output")?;
    let _ = blocks(percent)?;
    let allocation = blocks(lines.next().ok_or("ambiguous_output")?)?;
    if lines.next().is_some()
        || source != expected_source
        || fields != expected_mount
        || total == 0
        || allocation == 0
        || used.checked_add(avail).is_none_or(|sum| sum > total)
    {
        return Err("ambiguous_output");
    }
    let available = avail.checked_mul(1024).ok_or("size_overflow")?;
    // POSIX df rounds fractional output units up. Remove the excess when the
    // real allocation unit is not an exact multiple of 1024 bytes.
    let available = if allocation % 1024 == 0 {
        available
    } else {
        available.saturating_sub(1023) / allocation * allocation
    };
    Ok(Capacity::sample(
        "posix_df",
        Some(total.checked_mul(1024).ok_or("size_overflow")?),
        available,
        allocation,
        None,
    ))
}

#[cfg(windows)]
fn windows_capacity(path: &Path) -> Result<Capacity, &'static str> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDiskFreeSpaceW, GetVolumeInformationW, GetVolumePathNameW,
    };
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut root = vec![0u16; 32_768];
    let (mut avail, mut total): (u64, u64) = (0, 0);
    let (mut sectors, mut sector_bytes, mut flags) = (0, 0, 0);
    // The canonical parent stays the operand of the caller-quota query. The
    // actual mount root is used only for cluster size and read-only flags.
    let success = unsafe {
        GetDiskFreeSpaceExW(path.as_ptr(), &mut avail, &mut total, std::ptr::null_mut()) != 0
            && GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) != 0
            && GetDiskFreeSpaceW(
                root.as_ptr(),
                &mut sectors,
                &mut sector_bytes,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ) != 0
            && GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut flags,
                std::ptr::null_mut(),
                0,
            ) != 0
    };
    if !success {
        return Err(
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::PermissionDenied {
                "permission_denied"
            } else {
                "query_failed"
            },
        );
    }
    if flags & 0x0008_0000 != 0 {
        return Err("read_only");
    }
    let allocation = u64::from(sectors) * u64::from(sector_bytes);
    if allocation == 0 || avail > total {
        return Err("invalid_sample");
    }
    let mut sample = Capacity::sample("windows_user_space", Some(total), avail, allocation, None);
    sample
        .checks
        .push(Check::new("windows_user_space", "verified", true));
    Ok(sample)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_rounds_each_copy_and_counts_past_four_gibibytes() {
        let capacity = Capacity::sample("test", None, 1 << 34, 4096, Some(2));
        assert!(capacity.verify("remote", (1 << 32) + 1, Some(10)).is_ok());
        let too_small = Capacity::sample("test", None, 8191, 4096, None);
        let issue = too_small.verify("remote", 1, Some(1)).unwrap_err();
        assert_eq!(issue.required_bytes, Some(8192));
        assert_eq!(issue.deficit_bytes, Some(1));
        assert!(too_small.verify("remote", u64::MAX, None).is_err());
    }

    #[test]
    fn df_checks_units_mount_boundaries_and_unique_record() {
        let topology =
            "1 0 8:1 / / rw - ext4 /dev/sda1 rw\n2 1 8:2 / /data rw - xfs /dev/sda2 rw\n";
        assert_eq!(
            checked_mount(topology, "/data/share"),
            Some(("/data".into(), "/dev/sda2".into(), false))
        );
        assert_eq!(
            checked_mount(topology, "/database"),
            Some(("/".into(), "/dev/sda1".into(), false))
        );
        let df = "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/sda2 128 32 64 33% /data\n4096\n";
        assert_eq!(
            parse_df(df, "/dev/sda2", "/data").unwrap().available_bytes,
            65_536
        );
        assert!(parse_df(df, "/dev/sda1", "/data").is_err());
        assert!(
            parse_df(
                &df.replace("1024-blocks", "512-blocks"),
                "/dev/sda2",
                "/data"
            )
            .is_err()
        );
        assert!(
            parse_df(
                &df.replace("4096", "/dev/sda3 128 32 64 33% /data\n4096"),
                "/dev/sda2",
                "/data"
            )
            .is_err()
        );
    }
}
