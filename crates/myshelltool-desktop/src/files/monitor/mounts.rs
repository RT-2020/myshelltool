//! Capacity for verified Linux local block mounts, using the existing SFTP child.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use russh_sftp::extensions::Statvfs;
use tokio::time::timeout;

use super::{MonitorClient, canonicalize, remote_metadata};

const TOPOLOGY: &str = "/proc/self/mountinfo";
const MAX_MOUNTS: usize = 8;
const TOPOLOGY_TIMEOUT: Duration = Duration::from_secs(2);
const ROW_TIMEOUT: Duration = Duration::from_millis(550);

#[derive(Clone)]
pub(crate) struct MountCapacity {
    pub path: String,
    pub sizes: Option<(u64, u64, u64)>,
}

#[derive(Clone)]
pub(crate) struct MountSnapshot {
    pub rows: Vec<MountCapacity>,
    pub limited: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Candidate {
    path: String,
    device: (u32, u32),
}

pub(super) fn checked_sizes(raw: &Statvfs) -> Option<(u64, u64, u64)> {
    let unit = raw.fragment_size;
    if unit == 0 || raw.blocks == 0 || raw.blocks_avail > raw.blocks_free {
        return None;
    }
    Some((
        raw.blocks.checked_mul(unit)?,
        raw.blocks.checked_sub(raw.blocks_free)?.checked_mul(unit)?,
        raw.blocks_avail.checked_mul(unit)?,
    ))
}

impl MonitorClient {
    pub(crate) async fn mount_capacity(&self) -> Option<MountSnapshot> {
        let read_topology = || {
            timeout(
                TOPOLOGY_TIMEOUT,
                self.proc_text(TOPOLOGY, super::MAX_METRIC_BYTES),
            )
        };
        let before = read_topology().await.ok()?.ok()?;
        let (mounts, limited) = parse_mounts(&before)?;
        if mounts.is_empty() {
            return None;
        }
        let files = &self.0.files;
        let connection = files.connection().await.ok()?;
        let session = &connection.session;
        let mut seen_fs = BTreeSet::new();
        let mut rows = Vec::new();
        for mount in mounts {
            if files.0.disconnect.is_cancelled() {
                return None;
            }
            let path = mount.path;
            let sample = timeout(ROW_TIMEOUT, async {
                let valid = || async {
                    canonicalize(session, &path).await.ok().as_ref() == Some(&path)
                        && remote_metadata(session, &path)
                            .await
                            .ok()
                            .flatten()
                            .is_some_and(|attrs| attrs.file_type().is_dir())
                };
                if !valid().await {
                    return None;
                }
                let raw = session.fs_info(path.as_str()).await.ok().flatten()?;
                if !valid().await {
                    return None;
                }
                Some(raw)
            })
            .await
            .ok()
            .flatten();
            let sizes = sample.as_ref().and_then(checked_sizes);
            if let Some(fs_id) = sample
                .as_ref()
                .filter(|_| sizes.is_some())
                .map(|raw| raw.fs_id)
                && fs_id != 0
                && !seen_fs.insert(fs_id)
            {
                continue;
            }
            rows.push(MountCapacity { path, sizes });
        }
        // A mount can change while requests are in flight, including a bind or
        // network mount covering the same namespace path. Discard the batch.
        if read_topology().await.ok()?.ok()? != before
            || !rows.iter().any(|row| row.sizes.is_some())
        {
            return None;
        }
        Some(MountSnapshot { rows, limited })
    }
}

fn parse_mounts(text: &str) -> Option<(Vec<Candidate>, bool)> {
    if !text.ends_with('\n') {
        return None;
    }
    let mut points = BTreeMap::<String, Option<Candidate>>::new();
    let mut unsafe_roots = Vec::new();
    for line in text.lines() {
        let (left, right) = line.split_once(" - ")?;
        let mut fields = left.split_ascii_whitespace();
        fields.next()?.parse::<u32>().ok()?;
        fields.next()?.parse::<u32>().ok()?;
        let (major, minor) = fields.next()?.split_once(':')?;
        let device = (major.parse::<u32>().ok()?, minor.parse::<u32>().ok()?);
        let root = fields.next()?;
        let path = unescape_mount_path(fields.next()?);
        fields.next()?;
        let mut descriptor = right.split_ascii_whitespace();
        let kind = descriptor.next()?;
        let source = descriptor.next()?;
        descriptor.next()?;
        let Some(path) = path else {
            continue;
        };
        if matches!(
            kind,
            "autofs"
                | "nfs"
                | "nfs4"
                | "cifs"
                | "smb3"
                | "ceph"
                | "9p"
                | "afs"
                | "ncpfs"
                | "glusterfs"
                | "sshfs"
        ) || kind.starts_with("fuse")
        {
            unsafe_roots.push(path.clone());
        }
        let candidate = (root == "/"
            && device.0 != 0
            && source.strip_prefix("/dev/").is_some_and(|name| {
                !name.is_empty() && name.split('/').all(|part| !matches!(part, "" | "." | ".."))
            })
            && matches!(
                kind,
                "ext2"
                    | "ext3"
                    | "ext4"
                    | "xfs"
                    | "f2fs"
                    | "vfat"
                    | "exfat"
                    | "ntfs3"
                    | "jfs"
                    | "reiserfs"
            ))
        .then(|| Candidate {
            path: path.clone(),
            device,
        });
        points
            .entry(path)
            .and_modify(|old| *old = None)
            .or_insert(candidate);
    }
    let disallowed = |path: &str| {
        matches!(path.split('/').nth(1), Some("proc" | "sys" | "dev" | "run"))
            || unsafe_roots.iter().any(|root| {
                root == "/"
                    || path == root
                    || path
                        .strip_prefix(root)
                        .is_some_and(|suffix| suffix.starts_with('/'))
            })
    };
    let mut devices = BTreeSet::new();
    let mut rows = points
        .into_values()
        .flatten()
        .filter(|mount| !disallowed(&mount.path) && devices.insert(mount.device));
    let result = rows.by_ref().take(MAX_MOUNTS).collect::<Vec<_>>();
    Some((result, rows.next().is_some()))
}

fn unescape_mount_path(raw: &str) -> Option<String> {
    let path = raw.replace("\\040", " ");
    if path.len() > 1024
        || !path.starts_with('/')
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || (path != "/"
            && path[1..]
                .split('/')
                .any(|part| matches!(part, "" | "." | "..") || part.starts_with('.')))
    {
        return None;
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_mounts_skip_shadowing_duplicates_network_automount_and_unverified_devices() {
        let text = concat!(
            "1 0 8:1 / / rw - ext4 /dev/sda1 rw\n",
            "2 1 8:2 / /data\\040disk rw - xfs /dev/sda2 rw\n",
            "3 1 8:2 / /duplicate rw - xfs /dev/sda2 rw\n",
            "4 1 8:1 /root /bind rw - ext4 /dev/sda1 rw\n",
            "5 1 0:22 / /net rw - nfs host:/volume rw\n",
            "6 1 0:23 / /auto rw - autofs map rw\n",
            "7 6 8:3 / /auto/nested rw - ext4 /dev/sda3 rw\n",
            "8 1 8:4 / /shadow rw - ext4 /dev/sda4 rw\n",
            "9 8 0:34 / /shadow rw - tmpfs tmpfs rw\n",
            "10 1 0:35 / /guess rw - ext4 /dev/sda5 rw\n"
        );
        let (rows, limited) = parse_mounts(text).unwrap();
        assert!(!limited);
        assert_eq!(
            rows.into_iter().map(|row| row.path).collect::<Vec<_>>(),
            ["/", "/data disk"]
        );
        assert!(parse_mounts("truncated").is_none());
    }
}
