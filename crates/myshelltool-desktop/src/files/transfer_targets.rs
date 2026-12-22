//! Overlapping destination paths serialize, unrelated destinations can progress concurrently.

use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

use tokio::sync::Notify;

use super::FileError;

pub(super) static LOCAL_TARGETS: TargetLocks = TargetLocks::new();
pub(super) static REMOTE_TARGETS: TargetLocks = TargetLocks::new();

#[derive(Clone, PartialEq, Eq)]
pub(super) struct RemoteIdentity {
    pub endpoint: String,
    pub fingerprint: String,
}

#[derive(Clone)]
pub(super) enum Target {
    Local(PathBuf),
    Remote(Option<RemoteIdentity>, String),
}

pub(super) struct TargetLocks {
    reservations: Mutex<Vec<(u64, Target)>>,
    next_id: std::sync::atomic::AtomicU64,
    release: Notify,
}

pub(super) struct Reservation<'a> {
    locks: &'a TargetLocks,
    id: u64,
}

impl TargetLocks {
    pub const fn new() -> Self {
        Self {
            reservations: Mutex::new(Vec::new()),
            next_id: std::sync::atomic::AtomicU64::new(0),
            release: Notify::const_new(),
        }
    }

    pub async fn acquire(&self, target: Target) -> Result<Reservation<'_>, FileError> {
        loop {
            let waiting = self.release.notified();
            tokio::pin!(waiting);
            waiting.as_mut().enable();
            {
                let mut reservations = self
                    .reservations
                    .lock()
                    .map_err(|_| super::other("目标路径锁暂不可用。"))?;
                if reservations
                    .iter()
                    .all(|(_, existing)| !existing.overlaps(&target))
                {
                    let id = self
                        .next_id
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    reservations.push((id, target));
                    return Ok(Reservation { locks: self, id });
                }
            }
            waiting.await;
        }
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if let Ok(mut reservations) = self.locks.reservations.lock() {
            reservations.retain(|(id, _)| *id != self.id);
        }
        self.locks.release.notify_waiters();
    }
}

impl Target {
    fn overlaps(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Local(a), Self::Local(b)) => local_targets_overlap(a, b),
            (Self::Remote(identity_a, a), Self::Remote(identity_b, b)) => {
                // A changed host key at the same endpoint, a host reached through
                // a different name, and an unbound caller must all serialize.
                identity_a
                    .as_ref()
                    .zip(identity_b.as_ref())
                    .is_none_or(|(a, b)| a.endpoint == b.endpoint || a.fingerprint == b.fingerprint)
                    && remote_targets_overlap(a, b)
            }
            _ => false,
        }
    }
}

pub(crate) fn remote_targets_overlap(a: &str, b: &str) -> bool {
    a.split('/')
        .filter(|part| !part.is_empty())
        .zip(b.split('/').filter(|part| !part.is_empty()))
        .all(|(a, b)| a == b || a.eq_ignore_ascii_case(b))
}

pub(crate) fn local_targets_overlap(a: &Path, b: &Path) -> bool {
    a.components()
        .zip(b.components())
        .all(|(a, b)| same_component(a.as_os_str(), b.as_os_str()))
}

#[cfg(windows)]
fn same_component(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
    let a: Vec<_> = a.encode_wide().collect();
    let b: Vec<_> = b.encode_wide().collect();
    // Canonical Windows paths and their individual components fit in i32.
    unsafe {
        CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1)
            == CSTR_EQUAL
    }
}

#[cfg(not(windows))]
fn same_component(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    a == b
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn remote_lock_considers_both_endpoint_and_verified_key_conservatively() {
        let target = |host: &str, fingerprint: &str, path: &str| {
            Target::Remote(
                Some(RemoteIdentity {
                    endpoint: host.into(),
                    fingerprint: fingerprint.into(),
                }),
                path.into(),
            )
        };
        let first = target("example:22", "key-a", "/demo/Tree");
        assert!(first.overlaps(&target("example:22", "key-b", "/demo/tree/child")));
        assert!(first.overlaps(&target("alias:22", "key-a", "/demo/Tree/child")));
        assert!(first.overlaps(&Target::Remote(None, "/demo/Tree/child".into())));
        assert!(!first.overlaps(&target("other:22", "key-b", "/demo/Tree/child")));
        assert!(!first.overlaps(&target("example:22", "key-a", "/demo/tree-copy")));
    }

    #[tokio::test]
    async fn unrelated_targets_do_not_wait_and_children_wait_for_their_destination_tree() {
        let locks = TargetLocks::new();
        let tree = locks
            .acquire(Target::Remote(None, "/demo/tree".into()))
            .await
            .unwrap();
        let _other = locks
            .acquire(Target::Remote(None, "/demo/tree-copy".into()))
            .await
            .unwrap();
        let child = || locks.acquire(Target::Remote(None, "/demo/tree/child".into()));
        assert!(
            tokio::time::timeout(Duration::from_millis(15), child())
                .await
                .is_err()
        );
        drop(tree);
        assert!(
            tokio::time::timeout(Duration::from_secs(1), child())
                .await
                .is_ok()
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_targets_compare_case_insensitively_by_component() {
        assert!(local_targets_overlap(
            Path::new(r"C:\_Root\Client"),
            Path::new(r"c:\_root\CLIENT\child")
        ));
        assert!(!local_targets_overlap(
            Path::new(r"C:\_Root\Client"),
            Path::new(r"c:\_Root\ClientCopy")
        ));
    }
}
