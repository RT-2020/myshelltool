//! Encrypted Gist synchronization for the native profile.

mod git;
mod github;
mod local;
mod oauth;
mod operations;
mod review;

#[cfg(all(test, windows))]
mod tests;

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use myshelltool_core::sync::{RemoteRelation, SyncPayload};
use zeroize::Zeroizing;

pub use github::GitHub;
pub use oauth::{DeviceCode, DevicePoll};
pub use review::{ReviewCounts, ReviewDetails, ReviewEntry, ReviewKind, ReviewRow, SideChange};

const GIST_FILENAME: &str = "myshelltool-sync.json";
const MAX_PAYLOAD_BYTES: usize = 12 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Account {
    pub id: u64,
    pub login: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackupItem {
    pub id: String,
    pub updated_at: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoryItem {
    pub revision: String,
    pub committed_at: Option<String>,
}

pub struct Backup {
    pub revision: String,
    pub content: String,
    pub payload: SyncPayload,
}

impl Backup {
    pub fn from_ciphertext(revision: String, content: String) -> Result<Self, String> {
        if !valid_revision(&revision) || content.len() > MAX_PAYLOAD_BYTES {
            return Err("云端备份修订或大小超出支持范围。".into());
        }
        let payload: SyncPayload =
            serde_json::from_str(&content).map_err(|_| "云端文件不是有效的加密备份。")?;
        payload.validate_envelope()?;
        Ok(Self {
            revision,
            content,
            payload,
        })
    }
}

#[async_trait]
pub trait Backend: Send + Sync {
    async fn account(&self, token: &str) -> Result<Account, String>;
    async fn discover(&self, token: &str) -> Result<Vec<BackupItem>, String>;
    async fn read(&self, token: &str, id: &str, revision: Option<&str>) -> Result<Backup, String>;
    async fn history(&self, token: &str, id: &str) -> Result<Vec<HistoryItem>, String>;
    async fn create(&self, token: &str, encrypted: &str) -> Result<String, String>;
    async fn update(
        &self,
        token: &str,
        id: &str,
        base: &Backup,
        encrypted: &str,
    ) -> Result<String, String>;

    fn device_flow_available(&self) -> bool {
        false
    }
}

#[derive(Clone)]
pub struct SyncService {
    data: Arc<local::Profile>,
    backend: Arc<dyn Backend>,
    stable_local: Arc<Mutex<Option<String>>>,
}

impl SyncService {
    pub fn new(profile: PathBuf, backend: Arc<dyn Backend>) -> Result<Self, String> {
        Ok(Self {
            data: Arc::new(local::Profile::open(profile)?),
            backend,
            stable_local: Arc::new(Mutex::new(None)),
        })
    }
}

#[derive(Clone, Debug)]
pub struct SyncStatus {
    pub connected_account: Option<Account>,
    pub gist_id: Option<String>,
    pub last_synced_at: Option<String>,
    pub auto_sync_enabled: bool,
    pub automatic_push_enabled: bool,
    pub background_confirmation: Option<String>,
    pub auto_cache_problem: Option<String>,
    pub sync_credentials: bool,
    pub has_local_changes: bool,
    pub recovery_stamp: Option<String>,
    pub unconfirmed_creation: bool,
}

#[derive(Clone, Debug)]
pub struct RemoteStatus {
    pub id: String,
    pub revision: String,
    pub version: u64,
    pub relation: RemoteRelation,
    pub local_changed: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Change {
    Create,
    Pull,
    Push,
    ChooseRemote,
    ChooseLocal,
    ChangePassword,
}

#[derive(Clone)]
pub struct Review {
    pub action: Change,
    id: Option<String>,
    history_revision: Option<String>,
    pub backup_version: Option<u64>,
    pub local_changed: bool,
    pub remote_relation: RemoteRelation,
    pub missing_local_credentials: usize,
    pub remote_includes_credentials: bool,
    pub drops_remote_credentials: bool,
    pub credential_writes: usize,
    pub retains_auto_sync_on_restore: bool,
    pub details: Arc<ReviewDetails>,
    proof: String,
    local_proof: String,
    reviewed_at: std::time::Instant,
}

impl std::fmt::Debug for Review {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Review")
            .field("action", &self.action)
            .finish_non_exhaustive()
    }
}

impl Review {
    #[cfg(feature = "test-support")]
    pub(crate) fn synthetic_history(
        local: &myshelltool_core::ConnectionAssetStore,
        backup: &myshelltool_core::ConnectionAssetStore,
    ) -> Result<Self, String> {
        Ok(Self {
            action: Change::Pull,
            id: None,
            history_revision: Some(String::new()),
            backup_version: Some(7),
            local_changed: true,
            remote_relation: RemoteRelation::Unknown,
            missing_local_credentials: 0,
            remote_includes_credentials: false,
            drops_remote_credentials: false,
            credential_writes: 0,
            retains_auto_sync_on_restore: false,
            details: Arc::new(review::compare(local, Some(backup), None, &[], true)?),
            proof: String::new(),
            local_proof: String::new(),
            reviewed_at: std::time::Instant::now(),
        })
    }

    pub fn is_historical(&self) -> bool {
        self.history_revision.is_some()
    }

    fn expired(&self) -> bool {
        self.reviewed_at.elapsed() >= std::time::Duration::from_secs(600)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn same_confirmation(&self, other: &Self) -> bool {
        self.proof == other.proof && self.reviewed_at == other.reviewed_at
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChangeResult {
    UpdatedRemote,
    RestoredLocal,
}

pub type MasterPassword = Zeroizing<String>;

pub struct GeneratedRecoveryPassword(MasterPassword);

impl GeneratedRecoveryPassword {
    pub fn generate() -> Self {
        use myshelltool_core::recovery_code::{DEFAULT_LEN, generate_recovery_password};
        Self(Zeroizing::new(generate_recovery_password(DEFAULT_LEN)))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    pub fn master_password(&self) -> MasterPassword {
        self.0.clone()
    }
}

pub(crate) fn valid_gist_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_revision(revision: &str) -> bool {
    revision.len() == 40 && revision.bytes().all(|byte| byte.is_ascii_hexdigit())
}
