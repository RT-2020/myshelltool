//! Local MCP mode selection and one-time migration. Asset grants are stored separately.

use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::{
    asset_lock::{lock_profile_assets, lock_profile_file},
    auth::{read_bounded, verify_directory, verify_entry},
};

use super::{
    McpScopeSnapshot, McpScopeStore, Operation, PORT_FILE, SESSION_FILE, TOKEN_ID,
    approval::ShellCommand,
    scope::{self, CatalogGuard},
};

const FILE: &str = "native-mcp-policy.json";
const MARKER: &str = "native-mcp-policy.initialized";
const LOCK: &str = "native-mcp-policy.lock";
const SCHEMA: u32 = 1;
const MAX_BYTES: u64 = 1024;
const UNAVAILABLE: &str = "MCP 模式配置无法核实，原始记录已保留。";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyMode {
    Compatibility,
    Minimal,
    Strict,
    Unavailable,
}

impl PolicyMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Compatibility => "compatibility",
            Self::Minimal => "minimal",
            Self::Strict => "strict",
            Self::Unavailable => "unavailable",
        }
    }

    pub const fn is_enabled(self) -> bool {
        matches!(self, Self::Minimal | Self::Strict)
    }
}

/// Used after checking caller and target authority and parsing the exact command.
/// Managed sudo and changes to a service keep their separate confirmed policy.
pub fn approval_required(
    mode: PolicyMode,
    operation: Operation,
    shell: Option<&ShellCommand>,
) -> bool {
    if mode == PolicyMode::Unavailable {
        return true;
    }
    match operation {
        Operation::ServiceStatus => false,
        Operation::ProcessList | Operation::JournalQuery | Operation::PortListen => {
            mode != PolicyMode::Minimal
        }
        Operation::SshExec => shell.is_none_or(|shell| {
            shell.sudo
                || (mode != PolicyMode::Minimal
                    && !matches!(
                        shell.command.as_str(),
                        "uptime" | "uname -a" | "df -h" | "whoami"
                    ))
        }),
        _ => true,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolicySnapshot {
    pub mode: PolicyMode,
    revision: u64,
    uninitialized: bool,
    recoverable: bool,
    origin: Arc<PathBuf>,
}

impl PolicySnapshot {
    /// Process-local version used to invalidate requests on any observed changes.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn is_uninitialized(&self) -> bool {
        self.uninitialized
    }

    pub fn can_recover(&self) -> bool {
        self.recoverable
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema: u32,
    revision: u64,
    mode: PolicyMode,
}

impl Document {
    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{') {
            return None;
        }
        let doc: Self = serde_json::from_slice(bytes).ok()?;
        (doc.schema == SCHEMA && doc.revision != 0 && doc.mode != PolicyMode::Unavailable)
            .then_some(doc)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Disk {
    Uninitialized,
    Lost,
    Untrusted,
    Observed {
        bytes: Vec<u8>,
        document: Option<Document>,
    },
    Unconfirmed,
}

impl Disk {
    fn document(&self) -> Option<Document> {
        match self {
            Self::Observed { document, .. } => *document,
            _ => None,
        }
    }

    fn can_recover(&self) -> bool {
        matches!(self, Self::Lost | Self::Observed { document: None, .. })
    }
}

#[derive(Clone)]
pub struct PolicyStore(Arc<Store>);

struct Store {
    profile: Arc<PathBuf>,
    disk: Mutex<State>,
    changed: watch::Sender<u64>,
}

struct State {
    known: Option<Disk>,
    revision: u64,
    initialized: bool,
}

impl PolicyStore {
    pub fn for_profile(profile: &Path) -> Self {
        static STORES: OnceLock<Mutex<HashMap<PathBuf, Weak<Store>>>> = OnceLock::new();
        let profile = scope::normalize_profile(profile);
        #[cfg(windows)]
        let key = PathBuf::from(profile.to_string_lossy().to_lowercase());
        #[cfg(not(windows))]
        let key = profile.clone();
        let mut stores = STORES
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(store) = stores.get(&key).and_then(Weak::upgrade) {
            return Self(store);
        }
        stores.retain(|_, store| store.strong_count() > 0);
        let store = Arc::new(Store {
            profile: Arc::new(profile),
            disk: Mutex::new(State {
                known: None,
                revision: 0,
                initialized: false,
            }),
            changed: watch::channel(0).0,
        });
        stores.insert(key, Arc::downgrade(&store));
        Self(store)
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.0.changed.subscribe()
    }

    pub fn current(&self) -> PolicySnapshot {
        self.0.disk.lock().map_or_else(
            |_| self.snapshot(Some(&Disk::Unconfirmed), u64::MAX),
            |state| self.snapshot(state.known.as_ref(), state.revision),
        )
    }

    pub fn refresh(&self) -> PolicySnapshot {
        let Ok(mut state) = self.0.disk.lock() else {
            return self.snapshot(Some(&Disk::Unconfirmed), u64::MAX);
        };
        self.refresh_locked(&mut state);
        self.snapshot(state.known.as_ref(), state.revision)
    }

    /// Called with the service lock held, before creating credentials or publishing a port.
    pub(super) fn initialize(&self, service_lock_existed: bool) -> Result<PolicySnapshot, String> {
        let profile = self.0.profile.as_path();
        self.verify_profile()?;
        let _scope = lock_profile_file(profile, scope::LOCK, "MCP 授权范围")?;
        let mut state = self.0.disk.lock().map_err(|_| UNAVAILABLE)?;
        let _mode = lock_profile_file(profile, LOCK, "MCP 模式")?;
        self.refresh_locked(&mut state);
        if state.known.as_ref().and_then(Disk::document).is_some() {
            return Ok(self.snapshot(state.known.as_ref(), state.revision));
        }
        if state.known != Some(Disk::Uninitialized) {
            return Err(UNAVAILABLE.into());
        }
        let mode = if self.has_legacy_evidence(service_lock_existed)? {
            PolicyMode::Compatibility
        } else {
            PolicyMode::Minimal
        };
        self.commit(&mut state, mode, 1, || true)
    }

    #[cfg(any(feature = "desktop", test))]
    pub(crate) async fn save(
        &self,
        reviewed: PolicySnapshot,
        scope_review: McpScopeSnapshot,
        catalog: CatalogGuard,
        mode: PolicyMode,
    ) -> Result<PolicySnapshot, String> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            store.verify_profile()?;
            let _assets = lock_profile_assets(&store.0.profile)?;
            let scope = McpScopeStore::for_profile(&store.0.profile);
            scope.with_reviewed(&scope_review, || {
                let mut state = store.0.disk.lock().map_err(|_| UNAVAILABLE)?;
                let _mode = lock_profile_file(&store.0.profile, LOCK, "MCP 模式")?;
                store.refresh_locked(&mut state);
                let current = store.snapshot(state.known.as_ref(), state.revision);
                if !Arc::ptr_eq(&reviewed.origin, &current.origin)
                    || reviewed != current
                    || !catalog()
                {
                    return Err("MCP 模式、资产目录或主机信任已变化，请重新查看影响范围。".into());
                }
                let revision = match state.known.as_ref().and_then(Disk::document) {
                    Some(document) if mode.is_enabled() => {
                        if document.mode == mode {
                            return Ok(current);
                        }
                        document.revision.checked_add(1).ok_or(UNAVAILABLE)?
                    }
                    None if current.can_recover() && mode == PolicyMode::Compatibility => 1,
                    _ => return Err(UNAVAILABLE.into()),
                };
                store.commit(&mut state, mode, revision, || catalog())
            })
        })
        .await
        .map_err(|_| "MCP 模式保存中断，请重新读取配置。")?
    }

    fn verify_profile(&self) -> Result<(), String> {
        let profile = self.0.profile.as_path();
        if !profile.is_absolute() {
            return Err(UNAVAILABLE.into());
        }
        verify_directory(profile)
    }

    fn has_legacy_evidence(&self, service_lock_existed: bool) -> Result<bool, String> {
        let profile = &self.0.profile;
        let secrets = profile.join("mcp-secrets");
        verify_directory(&secrets)?;
        let mut exists = service_lock_existed;
        // Check metadata only, including the DPAPI credential. A missing scope file on
        // its own does not show that the original service and clients were unused.
        for path in [
            profile.join(scope::FILE),
            profile.join(scope::MARKER),
            secrets.join(PORT_FILE),
            secrets.join(format!("{TOKEN_ID}.cred")),
            secrets.join(SESSION_FILE),
            secrets.join("audit.json"),
        ] {
            exists |= verify_entry(&path, false)?;
        }
        Ok(exists)
    }

    fn snapshot(&self, disk: Option<&Disk>, revision: u64) -> PolicySnapshot {
        PolicySnapshot {
            mode: disk
                .and_then(Disk::document)
                .map_or(PolicyMode::Unavailable, |doc| doc.mode),
            revision,
            uninitialized: matches!(disk, None | Some(Disk::Uninitialized)),
            recoverable: disk.is_some_and(Disk::can_recover),
            origin: self.0.profile.clone(),
        }
    }

    fn read_disk(&self, previously_initialized: bool) -> Disk {
        if self.verify_profile().is_err() {
            return Disk::Untrusted;
        }
        let profile = &self.0.profile;
        match (
            read_bounded(&profile.join(MARKER), 1),
            read_bounded(&profile.join(FILE), MAX_BYTES),
        ) {
            (Ok(None), Ok(None)) if previously_initialized => Disk::Lost,
            (Ok(None), Ok(None)) => Disk::Uninitialized,
            (Ok(Some(marker)), Ok(None)) if marker == b"1" => Disk::Lost,
            (Ok(Some(marker)), Ok(Some(bytes))) if marker == b"1" => {
                let document = Document::decode(&bytes);
                Disk::Observed { bytes, document }
            }
            _ => Disk::Untrusted,
        }
    }

    fn refresh_locked(&self, state: &mut State) {
        if state.known == Some(Disk::Unconfirmed) {
            return;
        }
        let disk = self.read_disk(state.initialized);
        self.observe(state, disk);
    }

    fn observe(&self, state: &mut State, disk: Disk) {
        if matches!(disk, Disk::Lost | Disk::Observed { .. } | Disk::Unconfirmed) {
            state.initialized = true;
        }
        if state.known.as_ref() != Some(&disk) {
            state.known = Some(disk);
            state.revision = state
                .revision
                .checked_add(1)
                .expect("MCP policy revision overflow");
            self.0.changed.send_replace(state.revision);
        }
    }

    fn commit(
        &self,
        state: &mut State,
        mode: PolicyMode,
        revision: u64,
        current_catalog: impl Fn() -> bool,
    ) -> Result<PolicySnapshot, String> {
        let doc = Document {
            schema: SCHEMA,
            revision,
            mode,
        };
        let encoded = serde_json::to_vec(&doc).map_err(|_| UNAVAILABLE)?;
        let profile = &self.0.profile;
        let path = profile.join(FILE);
        let stage = Stage::create(profile, &encoded)?;
        if read_bounded(&stage.0, MAX_BYTES)?.as_deref() != Some(&encoded) {
            return Err("MCP 模式暂存记录无法核对，原始记录已保留。".into());
        }
        let original = state.known.as_ref().ok_or(UNAVAILABLE)?;
        if self.read_disk(!matches!(original, Disk::Uninitialized)) != *original {
            self.refresh_locked(state);
            return Err("MCP 模式配置已变化，请重新查看。".into());
        }
        let previous = match original {
            Disk::Observed { bytes, document } => {
                let previous = Stage::create(profile, bytes)?;
                if document.is_none() {
                    let backup = profile.join(format!(
                        "native-mcp-policy.corrupt-{:032x}.json",
                        rand::random::<u128>()
                    ));
                    fs::hard_link(&previous.0, &backup)
                        .map_err(|_| "无法备份损坏的 MCP 模式，原始记录已保留。")?;
                    if read_bounded(&backup, MAX_BYTES)?.as_deref() != Some(bytes) {
                        return Err("损坏的 MCP 模式备份无法核对，原始记录已保留。".into());
                    }
                }
                Some(previous)
            }
            _ => None,
        };
        if !current_catalog() {
            return Err("资产目录或主机信任已变化，请重新查看影响范围。".into());
        }
        if self.read_disk(!matches!(original, Disk::Uninitialized)) != *original {
            self.refresh_locked(state);
            return Err("MCP 模式配置已变化，请重新查看。".into());
        }
        let marker = profile.join(MARKER);
        if !verify_entry(&marker, false)? {
            fs::hard_link(Stage::create(profile, b"1")?.0.as_path(), &marker)
                .map_err(|_| "无法独占创建 MCP 模式标记。")?;
        }
        if previous.is_some() {
            fs::rename(&stage.0, &path).map_err(|_| "无法原子保存 MCP 模式，原始记录已保留。")?;
        } else {
            fs::hard_link(&stage.0, &path)
                .map_err(|_| "无法独占创建 MCP 模式配置，请重新读取。")?;
        }
        let written = self.read_disk(true);
        if !matches!(&written, Disk::Observed { bytes, document: Some(actual) } if bytes == &encoded && *actual == doc)
        {
            self.observe(state, Disk::Unconfirmed);
            if let Some(previous) = previous {
                let still_ours = read_bounded(&path, MAX_BYTES)
                    .is_ok_and(|bytes| bytes.as_deref() == Some(&encoded));
                if !still_ours || fs::rename(&previous.0, &path).is_err() {
                    let backup = profile.join(format!(
                        "native-mcp-policy.unconfirmed-{:032x}.json",
                        rand::random::<u128>()
                    ));
                    previous.preserve(&backup)?;
                }
            }
            return Err("MCP 模式保存后无法核对，已拒绝应用。".into());
        }
        self.observe(state, written);
        Ok(self.snapshot(state.known.as_ref(), state.revision))
    }
}

struct Stage(PathBuf);

impl Stage {
    fn create(profile: &Path, bytes: &[u8]) -> Result<Self, String> {
        let path = profile.join(format!(
            ".native-mcp-policy-{:032x}.tmp",
            rand::random::<u128>()
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|_| "无法独占创建 MCP 模式暂存文件。")?;
        let stage = Self(path);
        file.write_all(bytes)
            .and_then(|_| file.sync_all())
            .map_err(|_| "无法完整写入 MCP 模式。")?;
        Ok(stage)
    }

    fn preserve(self, backup: &Path) -> Result<(), String> {
        fs::hard_link(&self.0, backup).map_err(|_| {
            // Keep the only remaining copy if the original cannot be confirmed.
            std::mem::forget(self);
            "无法登记 MCP 模式备份，已保留原始暂存记录。".into()
        })
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests;
