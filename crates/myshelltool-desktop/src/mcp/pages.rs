//! Metadata-only continuation of a GUI-approved immutable text snapshot.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const LEASE_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_SESSIONS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SessionKey(pub(super) [u8; 32]);

impl SessionKey {
    pub fn new(host: &str, session: &str, version: &str) -> Option<Self> {
        if host.is_empty() || session.is_empty() || session.len() > 128 || version.is_empty() {
            return None;
        }
        let mut digest = Sha256::new();
        for value in [host, session, version] {
            digest.update((value.len() as u64).to_le_bytes());
            digest.update(value.as_bytes());
        }
        Some(Self(digest.finalize().into()))
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct ApprovedPage {
    pub revision: String,
    pub offset: usize,
    pub end: usize,
    pub total: usize,
    pub text: String,
}

struct Continuation {
    session: SessionKey,
    revision: String,
    next: usize,
    total: usize,
    expires: Instant,
}

#[derive(Default)]
pub(super) struct Leases(VecDeque<Continuation>);

impl Leases {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn permits(&mut self, session: SessionKey, offset: usize, now: Instant) -> bool {
        self.0.retain(|entry| entry.expires > now);
        offset == 0
            || self
                .0
                .iter()
                .any(|entry| entry.session == session && entry.next == offset)
    }

    pub fn expected_revision(&self, session: SessionKey) -> Option<u128> {
        let entry = self.0.iter().find(|entry| entry.session == session)?;
        u128::from_str_radix(&entry.revision, 16).ok()
    }

    pub fn finish(
        &mut self,
        session: SessionKey,
        request_offset: usize,
        limit: usize,
        page: ApprovedPage,
        now: Instant,
    ) -> Result<String, &'static str> {
        if page.offset != request_offset
            || page.total > super::preview::MAX_TEXT_BYTES
            || page.end < page.offset
            || page.end > page.total
            || page.end - page.offset > limit
            || (page.end == page.offset && page.end != page.total)
            || !super::approval::valid_asset_id(&page.revision)
        {
            return Err("无法核实本次文本页面。未共享数据。");
        }
        if !self.permits(session, page.offset, now) {
            return Err("已批准的分页失效，请从偏移 0 重新核对。");
        }
        let existing = self
            .0
            .iter()
            .position(|entry| entry.session == session)
            .and_then(|index| self.0.remove(index));
        let expires = if page.offset == 0 {
            now + LEASE_TIMEOUT
        } else {
            existing
                .filter(|entry| entry.revision == page.revision && entry.total == page.total)
                .ok_or("已选文本快照变化，请从偏移 0 重新核对。")?
                .expires
        };
        if page.end < page.total {
            self.0.push_back(Continuation {
                session,
                revision: page.revision,
                next: page.end,
                total: page.total,
                expires,
            });
            while self.0.len() > MAX_SESSIONS {
                self.0.pop_front();
            }
        }
        Ok(page.text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_continuations_bind_host_session_version_revision_and_expiry() {
        let now = Instant::now();
        let key = SessionKey::new("localhost:41", "session-a", "version-a").unwrap();
        let mut leases = Leases::default();
        let page = |revision: char, offset, end| ApprovedPage {
            revision: revision.to_string().repeat(32),
            offset,
            end,
            total: 6,
            text: "fixture".into(),
        };
        assert!(leases.finish(key, 0, 4, page('a', 0, 3), now).is_ok());
        assert!(leases.permits(key, 3, now));
        for (host, session, version) in [
            ("127.0.0.1:41", "session-a", "version-a"),
            ("localhost:41", "session-b", "version-a"),
            ("localhost:41", "session-a", "version-b"),
        ] {
            assert!(!leases.permits(SessionKey::new(host, session, version).unwrap(), 3, now));
        }
        assert!(!leases.permits(key, 4, now));
        assert!(leases.finish(key, 3, 3, page('b', 3, 6), now).is_err());
        assert!(!leases.permits(key, 3, now));
        assert!(leases.finish(key, 0, 3, page('a', 0, 3), now).is_ok());
        assert!(!leases.permits(key, 3, now + LEASE_TIMEOUT));
        assert!(leases.finish(key, 0, 3, page('a', 0, 3), now).is_ok());
        assert!(leases.finish(key, 3, 3, page('a', 3, 6), now).is_ok());
        assert!(!leases.permits(key, 3, now));
    }
}
