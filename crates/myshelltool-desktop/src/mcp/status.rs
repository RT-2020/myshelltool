use std::time::{SystemTime, UNIX_EPOCH};

use russh_sftp::extensions::Statvfs;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskCapacity {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
    pub reserved_bytes: u64,
    pub sampled_at_ms: Option<u64>,
}

impl DiskCapacity {
    pub(crate) fn checked(raw: Statvfs) -> Option<Self> {
        let unit = raw.fragment_size;
        if unit == 0 {
            return None;
        }
        let used = raw.blocks.checked_sub(raw.blocks_free)?;
        let reserved = raw.blocks_free.checked_sub(raw.blocks_avail)?;
        Some(Self {
            total_bytes: raw.blocks.checked_mul(unit)?,
            used_bytes: used.checked_mul(unit)?,
            available_bytes: raw.blocks_avail.checked_mul(unit)?,
            reserved_bytes: reserved.checked_mul(unit)?,
            sampled_at_ms: observed_now(),
        })
    }
}

pub(crate) fn observed_now() -> Option<u64> {
    let time = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    time.as_millis().try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Statvfs {
        Statvfs {
            block_size: 4096,
            fragment_size: 512,
            blocks: 100,
            blocks_free: 30,
            blocks_avail: 20,
            inodes: 50,
            inodes_free: 12,
            inodes_avail: 12,
            fs_id: 1,
            flags: 0,
            name_max: 255,
        }
    }

    #[test]
    fn capacity_uses_fragment_size_and_distinguishes_reserved_space() {
        let value = DiskCapacity::checked(fixture()).unwrap();
        assert_eq!(
            (
                value.total_bytes,
                value.used_bytes,
                value.available_bytes,
                value.reserved_bytes
            ),
            (51200, 35840, 10240, 5120)
        );
        assert!(
            DiskCapacity::checked(Statvfs {
                blocks_free: 101,
                ..fixture()
            })
            .is_none()
        );
        assert!(
            DiskCapacity::checked(Statvfs {
                blocks_avail: 31,
                ..fixture()
            })
            .is_none()
        );
        assert!(
            DiskCapacity::checked(Statvfs {
                blocks: u64::MAX,
                ..fixture()
            })
            .is_none()
        );
        assert!(
            DiskCapacity::checked(Statvfs {
                fragment_size: 0,
                ..fixture()
            })
            .is_none()
        );
    }
}
