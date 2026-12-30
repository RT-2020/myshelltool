//! Native profile policy. Explicit background grants are independent of GUI file permissions.

use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
};

use myshelltool_core::{
    ConnectionAsset,
    mcp_scope::{self, DeniedGroup, McpScope},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use crate::{
    asset_lock::{lock_profile_assets, lock_profile_file},
    auth::{read_bounded, verify_directory},
};

pub(super) const FILE: &str = "native-mcp-scope.json";
pub(super) const MARKER: &str = "native-mcp-scope.initialized";
pub(super) const LOCK: &str = "native-mcp-scope.lock";
const MAX_BYTES: u64 = 64 * 1024;
pub(super) const DENIED: &str = "请求不在当前原生 MCP 授权范围内，或范围已变化。";

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq)]
pub enum McpScopeState {
    Missing,
    Configured(McpScope),
    Invalid,
}

impl McpScopeState {
    /// Presentation only. Authorization always refreshes the policy and asset proof.
    pub fn permits_preview(&self, asset: Option<&McpScopeAsset>, local_files: bool) -> bool {
        match self {
            Self::Missing => true,
            Self::Invalid => false,
            Self::Configured(scope) if !scope.is_restricted() => true,
            Self::Configured(scope) => {
                !scope.deny_all
                    && (!local_files || mcp_scope::evaluate_local_fs(scope).is_allowed())
                    && asset.is_some_and(|asset| asset.matches(scope))
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SudoPolicy {
    Disabled,
    Passwordless,
    Server,
    Once,
    Saved,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentGrant {
    pub identity: String,
    pub sudo: SudoPolicy,
}

#[derive(Clone, Debug, PartialEq)]
pub struct McpScopeSnapshot {
    pub state: McpScopeState,
    pub(crate) grants: Vec<AgentGrant>,
    pub(crate) all_assets: Option<bool>,
    schema: u32,
    revision: u64,
    recoverable: bool,
    origin: Arc<PathBuf>,
}

impl McpScopeSnapshot {
    pub fn schema(&self) -> u32 {
        self.schema
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn can_recover(&self) -> bool {
        self.recoverable
    }
}

#[derive(Clone)]
pub struct McpScopeAsset {
    id: String,
    group: String,
    tags: Vec<String>,
    identity: Option<String>,
    validation: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl McpScopeAsset {
    pub fn from_asset(asset: &ConnectionAsset) -> Self {
        Self {
            id: asset.id.clone(),
            group: if asset.group.trim().is_empty() {
                "未分组".into()
            } else {
                asset.group.clone()
            },
            tags: asset.tags.clone(),
            identity: None,
            validation: None,
        }
    }

    pub fn with_validation(mut self, validate: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.validation = Some(validate);
        self
    }

    /// Digest of a saved identity and the verified fingerprints for its entire route.
    pub fn with_identity(mut self, identity: String) -> Self {
        self.identity = valid_identity(&identity).then_some(identity);
        self
    }

    pub(crate) fn identity(&self) -> Option<&str> {
        self.identity.as_deref()
    }

    pub(crate) fn same_asset(&self, other: &Self) -> bool {
        self.id == other.id && self.identity().is_some() && self.identity() == other.identity()
    }

    fn matches(&self, scope: &McpScope) -> bool {
        mcp_scope::evaluate_fields(scope, &self.id, &self.group, &self.tags, self.identity())
            .is_allowed()
    }

    fn validated(&self) -> bool {
        self.validation.as_ref().is_some_and(|check| check())
    }
}

#[derive(Clone)]
pub struct McpScopeStore(Arc<Store>);

type Invalidate = dyn Fn() + Send + Sync;
pub(crate) type CatalogGuard = Arc<dyn Fn() -> bool + Send + Sync>;

struct Store {
    profile: Arc<PathBuf>,
    state: Mutex<State>,
    changed: watch::Sender<u64>,
}

struct State {
    known: Option<Disk>,
    seen: bool,
    rev: u64,
    invalidations: Vec<Weak<Invalidate>>,
}

#[derive(Debug, PartialEq)]
enum Disk {
    Missing,
    Valid([u8; 32], Policy),
    Damaged([u8; 32]),
    Unsupported([u8; 32], u32),
    Unconfirmed,
    Gone,
    Unreadable,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WriteMode {
    Save,
    Recover,
    V1,
}

#[derive(Debug, PartialEq)]
struct Policy {
    schema: u32,
    scope: McpScope,
    grants: Vec<AgentGrant>,
    all_assets: Option<bool>,
}

fn valid_identity(identity: &str) -> bool {
    identity.len() == 64
        && identity
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// Missing is only valid for v1. Reject an explicit null for either version.
fn read_groups<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<DeniedGroup>>, D::Error> {
    // serde also accepts positional arrays for structs. Require named fields on disk.
    struct Rule(DeniedGroup);
    impl<'de> Deserialize<'de> for Rule {
        fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
            struct Object;
            impl<'de> serde::de::Visitor<'de> for Object {
                type Value = Rule;

                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a group exclusion object")
                }

                fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<Rule, A::Error> {
                    DeniedGroup::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                        .map(Rule)
                }
            }
            de.deserialize_map(Object)
        }
    }
    let rules = Vec::<Rule>::deserialize(deserializer)?;
    Ok(Some(rules.into_iter().map(|rule| rule.0).collect()))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Document {
    schema: u32,
    revision: String,
    allowed_groups: Vec<String>,
    allowed_tags: Vec<String>,
    denied_asset_ids: Vec<String>,
    #[serde(
        default,
        deserialize_with = "read_groups",
        skip_serializing_if = "Option::is_none"
    )]
    denied_groups: Option<Vec<DeniedGroup>>,
    allow_local_fs: bool,
    deny_all: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    agent_access: Vec<AgentGrant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    all_assets: Option<bool>,
}

impl Document {
    fn encode(
        schema: u32,
        scope: McpScope,
        grants: Vec<AgentGrant>,
        all_assets: Option<bool>,
    ) -> Result<Vec<u8>, String> {
        if schema == 1 && !scope.denied_groups.is_empty() {
            return Err("旧版不能保存分组排除，请先核对并移除全部分组规则。".into());
        }
        let mut document = Self {
            schema,
            revision: format!("{:032x}", rand::random::<u128>()),
            allowed_groups: scope.allowed_groups,
            allowed_tags: scope.allowed_tags,
            denied_asset_ids: scope.denied_asset_ids,
            denied_groups: (schema == 2).then_some(scope.denied_groups),
            allow_local_fs: scope.allow_local_fs,
            deny_all: scope.deny_all,
            agent_access: grants,
            all_assets,
        };
        document.validate().ok_or("授权范围格式无效或超出限制。")?;
        let encoded = serde_json::to_vec_pretty(&document).map_err(|_| "无法编码授权范围。")?;
        if encoded.len() as u64 > MAX_BYTES {
            return Err("授权范围超出大小上限。".into());
        }
        Ok(encoded)
    }

    fn decode(bytes: &[u8]) -> Option<Policy> {
        if bytes.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{') {
            return None;
        }
        let mut document: Self = serde_json::from_slice(bytes).ok()?;
        document.validate()?;
        Some(Policy {
            schema: document.schema,
            scope: McpScope {
                allowed_groups: document.allowed_groups,
                allowed_tags: document.allowed_tags,
                denied_asset_ids: document.denied_asset_ids,
                denied_groups: document.denied_groups.unwrap_or_default(),
                allow_local_fs: document.allow_local_fs,
                deny_all: document.deny_all,
            },
            grants: document.agent_access,
            all_assets: document.all_assets,
        })
    }

    fn validate(&mut self) -> Option<()> {
        let unique = |entries: &[String]| {
            let mut seen = HashSet::with_capacity(entries.len());
            entries.iter().all(|entry| seen.insert(entry))
        };
        let identifier = |value: &String| {
            !value.is_empty()
                && value.len() <= 512
                && value.trim() == value
                && !value.chars().any(char::is_control)
        };
        match (self.schema, &mut self.denied_groups) {
            (1, None) => {}
            (2, Some(groups)) if groups.len() <= 256 => {
                let mut paths = HashSet::new();
                let mut exceptions = 0;
                for rule in groups {
                    exceptions += rule.except_identities.len();
                    if rule.path.len() > 512
                        || exceptions > 256
                        || !unique(&rule.except_identities)
                        || !rule.except_identities.iter().all(|id| valid_identity(id))
                    {
                        return None;
                    }
                    rule.path = mcp_scope::canonical_group_path(&rule.path)?;
                    if !paths.insert(rule.path.as_str()) {
                        return None;
                    }
                }
            }
            _ => return None,
        }
        let mut identities = HashSet::new();
        (self.agent_access.len() <= 256
            && self
                .agent_access
                .iter()
                .all(|grant| valid_identity(&grant.identity) && identities.insert(&grant.identity))
            && super::approval::valid_asset_id(&self.revision)
            && [
                &self.allowed_groups,
                &self.allowed_tags,
                &self.denied_asset_ids,
            ]
            .iter()
            .all(|entries| {
                entries.len() <= 256 && unique(entries) && entries.iter().all(identifier)
            })
            && self
                .allowed_groups
                .iter()
                .all(|group| group.split('/').all(|part| !part.trim().is_empty())))
        .then_some(())
    }
}

impl McpScopeStore {
    pub fn for_profile(profile: &Path) -> Self {
        static STORES: OnceLock<Mutex<HashMap<PathBuf, Weak<Store>>>> = OnceLock::new();
        let profile = normalize_profile(profile);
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
            profile: Arc::new(profile.clone()),
            state: Mutex::new(State {
                known: None,
                seen: false,
                rev: 0,
                invalidations: Vec::new(),
            }),
            changed: watch::channel(0).0,
        });
        stores.insert(key, Arc::downgrade(&store));
        Self(store)
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.0.changed.subscribe()
    }

    pub fn current(&self) -> McpScopeSnapshot {
        self.0
            .state
            .lock()
            .map(|state| self.snapshot(&state))
            .unwrap_or_else(|_| self.invalid())
    }

    pub async fn read(&self) -> McpScopeSnapshot {
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            let Ok(mut state) = store.0.state.lock() else {
                return store.invalid();
            };
            // An explicit re-read can clear a failed commit check. Automatic
            // authorization refreshes must not adopt a different policy first.
            let (now, _) = store.read_disk(state.seen);
            store.observe(&mut state, now);
            store.snapshot(&state)
        })
        .await
        .unwrap_or_else(|_| self.invalid())
    }

    pub async fn save(
        &self,
        reviewed: &McpScopeSnapshot,
        scope: McpScope,
    ) -> Result<McpScopeSnapshot, String> {
        self.save_access(reviewed, scope, reviewed.grants.clone())
            .await
    }

    pub async fn recover(
        &self,
        reviewed: &McpScopeSnapshot,
        scope: McpScope,
    ) -> Result<McpScopeSnapshot, String> {
        self.update(
            reviewed,
            scope,
            vec![],
            Some(false),
            WriteMode::Recover,
            None,
        )
        .await
    }

    #[cfg(any(feature = "desktop", test))]
    pub(crate) async fn recover_reviewed(
        &self,
        reviewed: &McpScopeSnapshot,
        scope: McpScope,
        guard: CatalogGuard,
    ) -> Result<McpScopeSnapshot, String> {
        self.update(
            reviewed,
            scope,
            vec![],
            Some(false),
            WriteMode::Recover,
            Some(guard),
        )
        .await
    }

    pub(crate) async fn save_access(
        &self,
        reviewed: &McpScopeSnapshot,
        scope: McpScope,
        grants: Vec<AgentGrant>,
    ) -> Result<McpScopeSnapshot, String> {
        if matches!(&reviewed.state, McpScopeState::Configured(old)
            if !old.denied_groups.is_empty() && old.denied_groups != scope.denied_groups)
        {
            return Err("变更已有分组排除需要在授权范围中核对后保存。".into());
        }
        self.save_mode(reviewed, scope, grants, reviewed.all_assets)
            .await
    }

    pub(crate) async fn save_mode(
        &self,
        reviewed: &McpScopeSnapshot,
        scope: McpScope,
        grants: Vec<AgentGrant>,
        all_assets: Option<bool>,
    ) -> Result<McpScopeSnapshot, String> {
        self.update(reviewed, scope, grants, all_assets, WriteMode::Save, None)
            .await
    }

    #[cfg(test)]
    pub(crate) async fn save_v1(
        &self,
        reviewed: &McpScopeSnapshot,
        scope: McpScope,
        grants: Vec<AgentGrant>,
        all_assets: Option<bool>,
    ) -> Result<McpScopeSnapshot, String> {
        self.update(reviewed, scope, grants, all_assets, WriteMode::V1, None)
            .await
    }

    #[cfg(any(feature = "desktop", test))]
    pub(crate) async fn save_reviewed(
        &self,
        reviewed: &McpScopeSnapshot,
        scope: McpScope,
        grants: Vec<AgentGrant>,
        all_assets: Option<bool>,
        v1: bool,
        guard: CatalogGuard,
    ) -> Result<McpScopeSnapshot, String> {
        let mode = if v1 { WriteMode::V1 } else { WriteMode::Save };
        self.update(reviewed, scope, grants, all_assets, mode, Some(guard))
            .await
    }

    async fn update(
        &self,
        reviewed: &McpScopeSnapshot,
        scope: McpScope,
        grants: Vec<AgentGrant>,
        all_assets: Option<bool>,
        mode: WriteMode,
        guard: Option<CatalogGuard>,
    ) -> Result<McpScopeSnapshot, String> {
        if mode == WriteMode::Recover && !scope.is_restricted() {
            return Err("恢复配置时必须先保存明确的限制范围。".into());
        }
        let schema =
            if mode != WriteMode::V1 && (reviewed.schema == 2 || !scope.denied_groups.is_empty()) {
                2
            } else {
                1
            };
        let encoded = Document::encode(schema, scope, grants, all_assets)?;
        let store = self.clone();
        let reviewed = reviewed.clone();
        tokio::task::spawn_blocking(move || {
            let _assets = guard
                .as_ref()
                .map(|_| lock_profile_assets(&store.0.profile))
                .transpose()?;
            store.update_disk(&reviewed, &encoded, schema, mode, guard)
        })
        .await
        .map_err(|_| "授权范围保存中断，请重新读取范围。")?
    }

    pub(super) fn register(&self, listener: Weak<Invalidate>) {
        if let Ok(mut state) = self.0.state.lock() {
            state
                .invalidations
                .retain(|callback| callback.strong_count() > 0);
            state.invalidations.push(listener);
        }
    }

    pub(super) fn same_profile(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub fn refresh(&self) -> McpScopeSnapshot {
        let Ok(mut state) = self.0.state.lock() else {
            return self.invalid();
        };
        self.refresh_locked(&mut state);
        self.snapshot(&state)
    }

    pub(super) fn checked<T>(
        &self,
        apply: impl FnOnce(u64, &McpScopeState, Option<bool>) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let mut state = self.0.state.lock().map_err(|_| DENIED)?;
        self.refresh_locked(&mut state);
        let snapshot = self.snapshot(&state);
        apply(state.rev, &snapshot.state, snapshot.all_assets)
    }

    pub(super) fn with_reviewed<T>(
        &self,
        reviewed: &McpScopeSnapshot,
        apply: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let mut state = self.0.state.lock().map_err(|_| DENIED)?;
        let _lock = lock_profile_file(&self.0.profile, LOCK, "MCP 授权范围")?;
        self.refresh_locked(&mut state);
        if &self.snapshot(&state) != reviewed || matches!(reviewed.state, McpScopeState::Invalid) {
            return Err("授权范围已变化或无法核实，请重新查看受影响的资产。".into());
        }
        apply()
    }

    fn snapshot(&self, state: &State) -> McpScopeSnapshot {
        let current = match &state.known {
            Some(Disk::Missing) => McpScopeState::Missing,
            Some(Disk::Valid(_, policy)) => McpScopeState::Configured(policy.scope.clone()),
            _ => McpScopeState::Invalid,
        };
        McpScopeSnapshot {
            state: current,
            schema: match &state.known {
                Some(Disk::Valid(_, policy)) => policy.schema,
                Some(Disk::Missing) => 1,
                Some(Disk::Unsupported(_, schema)) => *schema,
                _ => 0,
            },
            all_assets: match &state.known {
                Some(Disk::Valid(_, policy)) => policy.all_assets,
                Some(Disk::Missing) => Some(true),
                _ => Some(false),
            },
            grants: match &state.known {
                Some(Disk::Valid(_, policy)) => policy.grants.clone(),
                _ => vec![],
            },
            revision: state.rev,
            recoverable: matches!(state.known, Some(Disk::Damaged(_) | Disk::Gone)),
            origin: self.0.profile.clone(),
        }
    }

    fn invalid(&self) -> McpScopeSnapshot {
        McpScopeSnapshot {
            state: McpScopeState::Invalid,
            schema: 0,
            grants: vec![],
            all_assets: Some(false),
            revision: u64::MAX,
            recoverable: false,
            origin: self.0.profile.clone(),
        }
    }

    fn observe(&self, state: &mut State, now: Disk) {
        if !matches!(now, Disk::Missing) {
            state.seen = true;
        }
        if state.known.as_ref() != Some(&now) {
            let initialized = state.known.is_some();
            state.known = Some(now);
            state.rev = state
                .rev
                .checked_add(1)
                .expect("MCP scope revision overflow");
            if initialized {
                state.invalidations.retain(|handle| {
                    handle.upgrade().is_some_and(|callback| {
                        callback();
                        true
                    })
                });
            }
            self.0.changed.send_replace(state.rev);
        }
    }

    fn refresh_locked(&self, state: &mut State) {
        if matches!(state.known, Some(Disk::Unconfirmed)) {
            return;
        }
        let (now, _) = self.read_disk(state.seen);
        self.observe(state, now);
    }

    fn read_disk(&self, seen: bool) -> (Disk, Option<Vec<u8>>) {
        let profile = self.0.profile.as_path();
        if !profile.is_absolute() || verify_directory(profile).is_err() {
            return (Disk::Unreadable, None);
        }
        let marker = read_bounded(&profile.join(MARKER), 1);
        if !matches!(&marker, Ok(None)) && !matches!(&marker, Ok(Some(marker)) if marker == b"1") {
            return (Disk::Unreadable, None);
        }
        match read_bounded(&profile.join(FILE), MAX_BYTES) {
            Ok(Some(raw)) => {
                let digest = Sha256::digest(&raw).into();
                let state = if let Some(policy) = Document::decode(&raw) {
                    Disk::Valid(digest, policy)
                } else {
                    // Inspect only the version on failure. Never authorize from a
                    // secondary parser, which could collapse duplicate fields.
                    let version = serde_json::from_slice::<serde_json::Value>(&raw)
                        .ok()
                        .and_then(|doc| doc.get("schema").map(|v| v.as_u64().unwrap_or(0)));
                    match version {
                        None | Some(1 | 2) => Disk::Damaged(digest),
                        Some(other) => Disk::Unsupported(digest, u32::try_from(other).unwrap_or(0)),
                    }
                };
                (state, Some(raw))
            }
            Ok(None) if seen || matches!(marker, Ok(Some(_))) => (Disk::Gone, None),
            Ok(None) => (Disk::Missing, None),
            Err(_) => (Disk::Unreadable, None),
        }
    }

    fn update_disk(
        &self,
        reviewed: &McpScopeSnapshot,
        encoded: &[u8],
        schema: u32,
        mode: WriteMode,
        guard: Option<CatalogGuard>,
    ) -> Result<McpScopeSnapshot, String> {
        let mut state = self.0.state.lock().map_err(|_| DENIED)?;
        if matches!(state.known, Some(Disk::Unconfirmed)) {
            return Err("上一次提交尚未核实，请重新读取授权范围。".into());
        }
        let profile = self.0.profile.as_path();
        if !profile.is_absolute() {
            return Err("授权范围需要有效的原生配置目录。".into());
        }
        verify_directory(profile)?;
        let _lock = lock_profile_file(profile, LOCK, "MCP 授权范围")
            .map_err(|_| "授权范围保存正由另一窗口处理，或配置目录不可用。")?;
        let (disk, raw) = self.read_disk(state.seen);
        self.observe(&mut state, disk);
        if !Arc::ptr_eq(&reviewed.origin, &self.0.profile) || reviewed.revision != state.rev {
            return Err("授权范围已变化，请重新读取后再保存。".into());
        }
        let check_catalog = || {
            if guard.as_ref().is_some_and(|current| !current()) {
                return Err("资产目录或主机信任已变化，请重新读取授权范围。".to_string());
            }
            Ok(())
        };
        check_catalog()?;
        let path = profile.join(FILE);
        let backup = |label: &str| -> Result<(), String> {
            let backup = profile.join(format!(
                "native-mcp-scope.{label}-{:032x}.json",
                rand::random::<u128>()
            ));
            let original = raw.as_deref().ok_or("无法确认原始授权范围。")?;
            write_exclusive(&backup, original)?;
            if read_bounded(&backup, MAX_BYTES)?.as_deref() != Some(original) {
                return Err("授权范围未通过备份核对，原件已保留。".into());
            }
            Ok(())
        };
        let replacing = match (&state.known, mode == WriteMode::Recover) {
            (Some(Disk::Valid(_, old)), false) => {
                if old.schema != schema {
                    backup(if old.schema == 1 { "v1" } else { "v2" })?;
                } else if Document::decode(encoded).as_ref() == Some(old) {
                    return Ok(self.snapshot(&state));
                }
                true
            }
            (Some(Disk::Missing), false) => {
                if Document::decode(encoded).is_some_and(|proposed| {
                    proposed.schema == 1
                        && proposed.all_assets == Some(true)
                        && proposed.grants.is_empty()
                        && proposed.scope == McpScope::default()
                }) {
                    return Ok(self.snapshot(&state));
                }
                false
            }
            (Some(Disk::Gone), true) => false,
            (Some(Disk::Damaged(_)), true) => {
                backup("corrupt")?;
                true
            }
            _ => return Err("授权范围不可确认，原始文件已保留。".into()),
        };
        let stage = profile.join(format!(
            ".native-mcp-scope-{:032x}.tmp",
            rand::random::<u128>()
        ));
        write_exclusive(&stage, encoded)?;
        let stage = Stage(stage);
        let result = (|| {
            verify_directory(profile)?;
            check_catalog()?;
            if self.read_disk(state.seen).0 != *state.known.as_ref().ok_or(DENIED)? {
                return Err("授权范围已变化，请重新读取。".into());
            }
            let marker = profile.join(MARKER);
            match read_bounded(&marker, 1)? {
                Some(marker) if marker == b"1" => {}
                None => write_exclusive(&marker, b"1")?,
                _ => return Err("授权范围标记无效，未覆写原文件。".into()),
            }
            if replacing {
                fs::rename(&stage.0, &path).map_err(|_| "无法原子替换授权范围，原件已保留。")?;
            } else {
                fs::hard_link(&stage.0, &path).map_err(|_| "无法独占创建授权范围，请重新读取。")?;
            }
            Ok::<(), String>(())
        })();
        if let Err(error) = result {
            self.refresh_locked(&mut state);
            return Err(error);
        }
        self.confirm_commit(&mut state, encoded)
    }

    fn confirm_commit(
        &self,
        state: &mut State,
        encoded: &[u8],
    ) -> Result<McpScopeSnapshot, String> {
        let (written, _) = self.read_disk(state.seen);
        let digest: [u8; 32] = Sha256::digest(encoded).into();
        if !matches!(written, Disk::Valid(actual, _) if actual == digest) {
            self.observe(state, Disk::Unconfirmed);
            return Err("授权范围提交后无法核对，已拒绝未确认的策略。".into());
        }
        self.observe(state, written);
        Ok(self.snapshot(state))
    }
}

pub(super) fn normalize_profile(profile: &Path) -> PathBuf {
    let absolute = if profile.is_absolute() {
        profile.to_owned()
    } else {
        std::env::current_dir()
            .map(|current| current.join(profile))
            .unwrap_or_else(|_| profile.to_owned())
    };
    if let Ok(canonical) = fs::canonicalize(&absolute) {
        return canonical;
    }
    absolute
        .parent()
        .and_then(|parent| fs::canonicalize(parent).ok())
        .and_then(|parent| absolute.file_name().map(|name| parent.join(name)))
        .unwrap_or(absolute)
}

fn write_exclusive(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|_| "无法独占创建授权范围文件。")?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| "无法完整写入授权范围文件。".into())
}

struct Stage(PathBuf);

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(super) fn allows(
    scope: &McpScopeState,
    source: Option<&(String, Option<McpScopeAsset>)>,
    requested: Option<&str>,
    local_files: bool,
) -> bool {
    let asset = source.and_then(|(_, asset)| asset.as_ref());
    if asset.is_some_and(|asset| !asset.validated()) {
        return false;
    }
    scope.permits_preview(asset, local_files) && matches_session(scope, source, requested)
}

/// A batch may share one proof for the entire immutable catalog and trust set.
/// Only the expensive proof check may be shared. Group and identity checks are per asset.
pub(super) fn allows_list(
    scope: &McpScopeState,
    sources: &[(String, Option<McpScopeAsset>)],
) -> bool {
    let mut last_proof = None;
    for (_, asset) in sources {
        if let Some(asset) = asset {
            let Some(proof) = &asset.validation else {
                return false;
            };
            if !last_proof.is_some_and(|last| Arc::ptr_eq(last, proof)) && !proof() {
                return false;
            }
            last_proof = Some(proof);
        } else {
            last_proof = None;
        }
        if !scope.permits_preview(asset.as_ref(), false) {
            return false;
        }
    }
    true
}

pub(super) fn local_files_allowed(scope: &McpScopeState) -> bool {
    match scope {
        McpScopeState::Missing => true,
        McpScopeState::Invalid => false,
        McpScopeState::Configured(scope) => mcp_scope::evaluate_local_fs(scope).is_allowed(),
    }
}

pub(super) fn matches_session(
    scope: &McpScopeState,
    source: Option<&(String, Option<McpScopeAsset>)>,
    requested: Option<&str>,
) -> bool {
    if matches!(scope, McpScopeState::Configured(scope) if scope.is_restricted()) {
        requested.is_none_or(|requested| source.is_some_and(|(id, _)| requested == id))
    } else {
        true
    }
}
