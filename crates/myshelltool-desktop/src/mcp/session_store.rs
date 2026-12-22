//! Keep only rmcp's assigned transport IDs and negotiated protocol versions.

use std::{collections::VecDeque, path::PathBuf, sync::Mutex};

use myshelltool_core::write_atomic;
use rmcp::{
    model::{ClientCapabilities, Implementation, InitializeRequestParams, ProtocolVersion},
    transport::streamable_http_server::session::{SessionState, SessionStore, SessionStoreError},
};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::auth::read_bounded;

const MAX_SESSIONS: usize = 16;
const MAX_BYTES: u64 = 16 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: String,
    version: ProtocolVersion,
}

pub(super) struct StoredSessions {
    path: PathBuf,
    state: Mutex<Option<VecDeque<Entry>>>,
    stop: CancellationToken,
}

impl StoredSessions {
    pub(super) fn new(path: PathBuf, stop: CancellationToken) -> Self {
        let state = match read_bounded(&path, MAX_BYTES) {
            Ok(Some(raw)) => decode(&raw),
            Ok(None) => Some(VecDeque::new()),
            Err(_) => None,
        };
        Self {
            path,
            state: Mutex::new(state),
            stop,
        }
    }

    pub(super) fn reset(path: &std::path::Path) -> Result<(), String> {
        match read_bounded(path, MAX_BYTES) {
            Ok(Some(raw)) => {
                // Corruption disables all restore paths and is preserved.
                if decode(&raw).is_some() {
                    write_atomic(path, b"[]").map_err(|_| "无法安全清除已保存的 MCP 会话。")?;
                }
            }
            Ok(None) => {}
            Err(_) => return Err("MCP 会话文件不可安全访问，令牌未轮换。".into()),
        }
        Ok(())
    }

    fn update(&self, change: impl FnOnce(&mut VecDeque<Entry>)) -> Result<(), SessionStoreError> {
        let mut guard = self.state.lock().map_err(|_| failure())?;
        if self.stop.is_cancelled() {
            return Ok(());
        }
        let Some(items) = guard.as_mut() else {
            return Ok(());
        };
        let serialized = serde_json::to_vec(items).map_err(|_| failure())?;
        change(items);
        let next = serde_json::to_vec(items).map_err(|_| failure())?;
        if serialized != next && write_atomic(&self.path, next).is_err() {
            *guard = None;
            return Err(failure());
        }
        Ok(())
    }

    pub(super) fn finish(&self) {
        // Wait for any atomic write that began before shutdown.
        drop(self.state.lock());
    }
}

fn failure() -> SessionStoreError {
    std::io::Error::other("本机 MCP 协议会话文件不可用").into()
}

fn decode(raw: &[u8]) -> Option<VecDeque<Entry>> {
    let items: VecDeque<Entry> = serde_json::from_slice(raw).ok()?;
    let mut seen = std::collections::HashSet::new();
    if items.len() <= MAX_SESSIONS
        && items.iter().all(|entry| {
            valid_id(&entry.id) && known_version(&entry.version) && seen.insert(&entry.id)
        })
    {
        Some(items)
    } else {
        None
    }
}

fn valid_id(id: &str) -> bool {
    (16..=64).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn known_version(version: &ProtocolVersion) -> bool {
    version.has_initialize() && ProtocolVersion::KNOWN_VERSIONS.contains(version)
}

#[async_trait::async_trait]
impl SessionStore for StoredSessions {
    async fn load(&self, id: &str) -> Result<Option<SessionState>, SessionStoreError> {
        if self.stop.is_cancelled() || !valid_id(id) {
            return Ok(None);
        }
        let entries = self.state.lock().map_err(|_| failure())?;
        Ok(entries
            .as_ref()
            .and_then(|items| items.iter().find(|item| item.id == id))
            .map(|item| {
                // No client name, metadata, credentials, capabilities or decisions
                // are carried across launches. Approval belongs to the new panel.
                let params = InitializeRequestParams::new(
                    ClientCapabilities::default(),
                    Implementation::new("restored-local-client", "1"),
                )
                .with_protocol_version(item.version.clone());
                SessionState::new(params)
            }))
    }

    async fn store(&self, id: &str, state: &SessionState) -> Result<(), SessionStoreError> {
        let version = &state.initialize_params.protocol_version;
        if state.initialize_params.client_info.name == super::probe::CLIENT_NAME
            || !valid_id(id)
            || !known_version(version)
        {
            return Ok(());
        }
        self.update(|items| {
            items.retain(|entry| entry.id != id);
            items.push_back(Entry {
                id: id.to_owned(),
                version: version.clone(),
            });
            while items.len() > MAX_SESSIONS {
                items.pop_front();
            }
        })
    }

    async fn delete(&self, id: &str) -> Result<(), SessionStoreError> {
        self.update(|items| items.retain(|item| item.id != id))
    }
}
