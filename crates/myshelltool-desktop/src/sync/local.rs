use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, TryLockError},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use myshelltool_core::{
    ConnectionAssetStore, SecretCodec, SecretStore, load_connection_asset_store,
    sync::{self, SyncCredentialItem, SyncState, SyncVaultData},
    write_atomic,
};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::auth::{DpapiCodec, IdentityStore};

use super::{Account, valid_gist_id, valid_revision};

const PAT: &str = "github-pat";
const AUTO_KEY: &str = "sync-session-key";
const RECOVERY: &str = "sync-recovery-password";
const STATE_FILE: &str = "sync-state.json";
const ACCOUNT_FILE: &str = "sync-account.json";
const ASSET_FILE: &str = "connection-assets.json";
const CREATE_FILE: &str = "sync-create-unconfirmed";
const AUTH_GENERATION_FILE: &str = "sync-auth-generation";
const BACKGROUND_POLICY_FILE: &str = "sync-background.json";
const TOKEN_MAX: usize = 2048;

#[derive(Deserialize, Serialize)]
struct AccountMetadata {
    id: u64,
    login: String,
    fingerprint: String,
}

pub(super) struct Profile {
    root: PathBuf,
    identities: IdentityStore,
}

pub(super) struct Authorization {
    pub token: Zeroizing<String>,
    pub account: Account,
    pub fingerprint: String,
}

pub(super) struct Snapshot {
    pub assets: ConnectionAssetStore,
    pub fingerprint: String,
    pub exists: bool,
    pub missing_credentials: usize,
}

#[derive(Clone)]
pub(super) struct AutoKey {
    pub key: Zeroizing<[u8; 32]>,
    pub salt: Vec<u8>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CachedKey {
    gist: String,
    account: u64,
    key: String,
    salt: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BackgroundPolicy {
    pub(super) gist: String,
    pub(super) account: u64,
    authorization: String,
}

impl BackgroundPolicy {
    pub fn new(gist: &str, authorization: &Authorization) -> Self {
        Self {
            gist: gist.into(),
            account: authorization.account.id,
            authorization: authorization.fingerprint.clone(),
        }
    }

    pub fn matches(&self, gist: &str, authorization: &Authorization) -> bool {
        self.gist == gist
            && self.account == authorization.account.id
            && self.authorization == authorization.fingerprint
    }
}

impl Drop for CachedKey {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct RecoveryRecord {
    pub gist: String,
    pub account: u64,
    pub salt: Vec<u8>,
    pub password: String,
}

impl Drop for RecoveryRecord {
    fn drop(&mut self) {
        self.password.zeroize();
    }
}

impl Profile {
    pub fn open(root: PathBuf) -> Result<Self, String> {
        let identities = IdentityStore::new(root.clone())?;
        Ok(Self { root, identities })
    }

    pub fn sync_lock(&self) -> Result<fs::File, String> {
        self.try_sync_lock()?
            .ok_or_else(|| "另一个同步操作正在执行。请稍后重试。".into())
    }

    pub fn try_sync_lock(&self) -> Result<Option<fs::File>, String> {
        checked_directory(&self.root)?;
        fs::create_dir_all(&self.root).map_err(|_| "无法创建原生配置目录。")?;
        let path = self.root.join("sync.lock");
        check_path(&path, false)?;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|_| "无法打开同步事务锁。")?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(_)) => Err("无法安全取得同步事务锁。".into()),
        }
    }

    pub fn state(&self) -> Result<SyncState, String> {
        let Some(data) = bounded(&self.root.join(STATE_FILE), 256 * 1024)? else {
            return Ok(SyncState::default());
        };
        let state: SyncState =
            serde_json::from_slice(&data).map_err(|_| "同步配置已损坏，原记录已保留。")?;
        if state
            .gist_id
            .as_deref()
            .is_some_and(|id| !valid_gist_id(id))
            || state
                .last_synced_revision
                .as_deref()
                .is_some_and(|revision| !valid_revision(revision))
            || state.local_rev == Some(0)
        {
            return Err("同步配置含无法核对的备份或版本标识。".into());
        }
        Ok(state)
    }

    pub fn write_state(&self, state: &SyncState) -> Result<(), String> {
        let path = self.root.join(STATE_FILE);
        check_path(&path, false)?;
        let bytes = serde_json::to_vec(state).map_err(|_| "无法编码本机同步状态。")?;
        write_atomic(path, bytes).map_err(|_| "无法保存本机同步状态，原有状态已保留。".into())
    }

    pub fn unconfirmed_creation(&self) -> Result<bool, String> {
        let path = self.root.join(CREATE_FILE);
        Ok(bounded(&path, 1)?.is_some())
    }

    pub fn begin_create(&self) -> Result<(), String> {
        let path = self.root.join(CREATE_FILE);
        if self.unconfirmed_creation()? {
            return Err("上次创建结果尚未确认，请先检查备份列表。".into());
        }
        write_atomic(path, b"1").map_err(|_| "无法记录待确认的备份创建，未请求云端。".into())
    }

    pub fn finish_create(&self) -> Result<(), String> {
        let path = self.root.join(CREATE_FILE);
        if !self.unconfirmed_creation()? {
            return Ok(());
        }
        fs::remove_file(path).map_err(|_| "无法清除待确认的备份创建状态。".into())
    }

    pub fn background_policy(&self) -> Result<Option<BackgroundPolicy>, String> {
        let Some(bytes) = bounded(&self.root.join(BACKGROUND_POLICY_FILE), 4096)? else {
            return Ok(None);
        };
        let policy: BackgroundPolicy =
            serde_json::from_slice(&bytes).map_err(|_| "自动推送许可无法读取，已阻止后台联网。")?;
        if !valid_gist_id(&policy.gist)
            || policy.account == 0
            || policy.authorization.len() != 64
            || !policy
                .authorization
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err("自动推送许可无效，已阻止后台联网。".into());
        }
        Ok(Some(policy))
    }

    pub fn write_background_policy(&self, policy: &BackgroundPolicy) -> Result<(), String> {
        let path = self.root.join(BACKGROUND_POLICY_FILE);
        check_path(&path, false)?;
        let bytes = serde_json::to_vec(policy).map_err(|_| "无法编码自动推送许可。")?;
        write_atomic(path, bytes).map_err(|_| "无法保存自动推送许可。".into())
    }

    pub fn clear_background_policy(&self) -> Result<(), String> {
        let path = self.root.join(BACKGROUND_POLICY_FILE);
        if check_path(&path, false)? {
            fs::remove_file(&path).map_err(|_| "无法撤销自动推送许可。")?;
        }
        Ok(())
    }

    pub fn authorization(&self) -> Result<Option<Authorization>, String> {
        let Some(token) = self.secret(PAT)? else {
            return Ok(None);
        };
        let bytes = bounded(&self.root.join(ACCOUNT_FILE), 64 * 1024)?
            .ok_or("GitHub 授权缺少对应账号记录。请先退出授权或解除本机绑定后重新登录。")?;
        let metadata: AccountMetadata =
            serde_json::from_slice(&bytes).map_err(|_| "GitHub 账号记录损坏。请重新登录。")?;
        let fingerprint = sync::fingerprint(token.as_bytes());
        if metadata.id == 0 || metadata.login.is_empty() || metadata.fingerprint != fingerprint {
            return Err("GitHub 授权与账号记录不一致。请重新登录。".into());
        }
        let fingerprint = self.authorization_stamp(Some(token.as_str()))?;
        Ok(Some(Authorization {
            token,
            account: Account {
                id: metadata.id,
                login: metadata.login,
            },
            fingerprint,
        }))
    }

    pub fn authorization_fingerprint(&self) -> Result<String, String> {
        let token = self.secret(PAT)?;
        self.authorization_stamp(token.as_deref().map(String::as_str))
    }

    fn authorization_stamp(&self, token: Option<&str>) -> Result<String, String> {
        let generation = bounded(&self.root.join(AUTH_GENERATION_FILE), 32)?;
        if generation
            .as_ref()
            .is_some_and(|value| value.len() != 32 || !value.iter().all(u8::is_ascii_hexdigit))
        {
            return Err("本机授权状态损坏，已停止同步。".into());
        }
        let data = serde_json::to_vec(&(
            generation,
            token.map(|value| sync::fingerprint(value.as_bytes())),
        ))
        .map_err(|_| "无法核对本机授权。")?;
        Ok(sync::fingerprint(&data))
    }

    pub fn invalidate_authorization_stamp(&self) -> Result<(), String> {
        // Advance first, even if an attempted management write later fails.
        // Old asynchronous authorizations must not survive logout and reuse of the same PAT.
        let path = self.root.join(AUTH_GENERATION_FILE);
        check_path(&path, false)?;
        let generation = format!("{:032x}", rand::random::<u128>());
        write_atomic(path, generation).map_err(|_| "无法更新本机授权状态。".into())
    }

    pub fn save_login(
        &self,
        token: &str,
        account: Account,
        expected: Option<&str>,
    ) -> Result<(), String> {
        if token.len() > TOKEN_MAX
            || token.is_empty()
            || !token.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err("GitHub 令牌格式无效。".into());
        }
        let _lock = self.sync_lock()?;
        let current = self.authorization_fingerprint()?;
        if expected.is_some_and(|expected| expected != current) {
            return Err("GitHub 授权在等待期间已变化。请重新登录。".into());
        }
        if self.state()?.gist_id.is_some() {
            let recorded = bounded(&self.root.join(ACCOUNT_FILE), 64 * 1024)?
                .ok_or("无法确认已绑定备份的 GitHub 账号（可能来自旧版 Tauri 数据目录）。请先解除本机绑定，再登录并重新绑定备份。")?;
            let recorded: AccountMetadata = serde_json::from_slice(&recorded)
                .map_err(|_| "无法确认已绑定备份的 GitHub 账号。")?;
            if recorded.id != account.id {
                return Err("当前备份绑定到另一 GitHub 账号。请先解除本机绑定。".into());
            }
        }
        let meta = AccountMetadata {
            id: account.id,
            login: account.login,
            fingerprint: sync::fingerprint(token.as_bytes()),
        };
        let bytes = serde_json::to_vec(&meta).map_err(|_| "无法编码 GitHub 账号信息。")?;
        let path = self.root.join(ACCOUNT_FILE);
        check_path(&path, false)?;
        let secrets = self.secret_store()?;
        self.invalidate_authorization_stamp()?;
        secrets.with_rollback(&[PAT], || {
            secrets.save(PAT, token)?;
            write_atomic(path, bytes).map_err(|_| "无法保存 GitHub 账号信息。".into())
        })
    }

    pub fn erase_login(&self) -> Result<(), String> {
        let _lock = self.sync_lock()?;
        let mut state = self.state()?;
        self.clear_background_policy()?;
        state.auto_sync_enabled = false;
        let secrets = self.secret_store()?;
        self.invalidate_authorization_stamp()?;
        secrets.with_rollback(&[PAT, AUTO_KEY, RECOVERY], || {
            self.delete_secret(AUTO_KEY)?;
            self.delete_secret(PAT)?;
            self.clear_recovery()?;
            self.write_state(&state)
        })
    }

    pub fn auto_key(&self, gist: &str, account: u64) -> Result<AutoKey, String> {
        let payload = self
            .secret(AUTO_KEY)?
            .ok_or("本机会话密钥不可用，请使用主密码。")?;
        let cached: CachedKey = serde_json::from_str(&payload)
            .map_err(|_| "本机会话密钥格式无法核对，请输入主密码重新启用。")?;
        if cached.gist != gist || cached.account != account {
            return Err("本机会话密钥属于另一备份或账号，请输入主密码。".into());
        }
        let key = Zeroizing::new(
            STANDARD
                .decode(cached.key.as_str())
                .map_err(|_| "本机会话密钥编码无效。")?,
        );
        let key = key
            .as_slice()
            .try_into()
            .map_err(|_| "本机会话密钥长度无效。")?;
        let salt = STANDARD
            .decode(cached.salt.as_str())
            .map_err(|_| "本机会话密钥的 salt 无效。")?;
        if salt.is_empty() {
            return Err("本机会话密钥缺少 salt。请关闭后重新启用自动同步。".into());
        }
        Ok(AutoKey {
            key: Zeroizing::new(key),
            salt,
        })
    }

    pub fn save_auto_key(
        &self,
        key: &AutoKey,
        updated_state: &SyncState,
        account: u64,
        clear_recovery: bool,
    ) -> Result<(), String> {
        let cached = CachedKey {
            gist: updated_state
                .gist_id
                .clone()
                .ok_or("会话密钥缺少备份绑定。")?,
            account,
            key: STANDARD.encode(key.key.as_slice()),
            salt: STANDARD.encode(&key.salt),
        };
        let encoded =
            Zeroizing::new(serde_json::to_string(&cached).map_err(|_| "无法编码本机会话密钥。")?);
        let secrets = self.secret_store()?;
        let ids: &[_] = if clear_recovery {
            &[AUTO_KEY, RECOVERY]
        } else {
            &[AUTO_KEY]
        };
        secrets.with_rollback(ids, || {
            secrets.save(AUTO_KEY, &encoded)?;
            if clear_recovery {
                self.clear_recovery()?;
            }
            self.write_state(updated_state)
        })
    }

    pub fn clear_auto_key(&self) -> Result<(), String> {
        self.delete_secret(AUTO_KEY)
    }

    pub fn write_state_clearing_key(&self, state: &SyncState) -> Result<(), String> {
        let secrets = self.secret_store()?;
        secrets.with_rollback(&[AUTO_KEY], || {
            self.clear_auto_key()?;
            self.write_state(state)
        })
    }

    pub fn write_state_clearing_binding(&self, state: &SyncState) -> Result<(), String> {
        let secrets = self.secret_store()?;
        secrets.with_rollback(&[AUTO_KEY, RECOVERY], || {
            self.clear_auto_key()?;
            self.clear_recovery()?;
            self.write_state(state)
        })
    }

    pub fn recovery_stamp(&self) -> Result<Option<String>, String> {
        let directory = self.root.join("sync-secrets");
        checked_directory(&directory)?;
        bounded(&directory.join(format!("{RECOVERY}.cred")), 64 * 1024)
            .map(|ciphertext| ciphertext.map(|bytes| sync::fingerprint(&bytes)))
    }

    pub fn recovery(&self) -> Result<Option<RecoveryRecord>, String> {
        self.secret(RECOVERY)?
            .map(|value| {
                serde_json::from_str(&value).map_err(|_| "本机恢复密码记录损坏，未显示。".into())
            })
            .transpose()
    }

    pub fn save_recovery(&self, record: &RecoveryRecord) -> Result<(), String> {
        let value =
            Zeroizing::new(serde_json::to_string(record).map_err(|_| "无法编码本机恢复密码。")?);
        self.secret_store()?
            .save(RECOVERY, &value)
            .map_err(|_| "无法使用 DPAPI 保存本机恢复密码。".into())
    }

    pub fn clear_recovery(&self) -> Result<(), String> {
        self.delete_secret(RECOVERY)
            .map_err(|_| "无法清除本机恢复密码，原记录已保留。".into())
    }

    pub fn snapshot(&self) -> Result<Snapshot, String> {
        let _lock = crate::asset_lock::lock_profile_assets(&self.root)?;
        self.snapshot_locked()
    }

    pub fn check_snapshot(&self, expected: &str) -> Result<(), String> {
        if self.snapshot()?.fingerprint != expected {
            Err("原生资产或凭据已变化，请重新检查同步差异。".into())
        } else {
            Ok(())
        }
    }

    fn snapshot_locked(&self) -> Result<Snapshot, String> {
        let path = self.root.join(ASSET_FILE);
        let exists = check_path(&path, false)?;
        let assets =
            load_connection_asset_store(path).map_err(|_| "无法解析原生资产文件，已停止同步。")?;
        let store = self.identities.secret_store_for_asset_edit()?;
        let mut missing_credentials = 0;
        for asset in &assets.assets {
            for (id, kind) in asset_references(asset) {
                if id != format!("{}:{kind}", asset.id) {
                    return Err("原生资产凭据引用不属于对应资产，已停止同步。".into());
                }
                if !self.identities.credential_exists(id)? {
                    missing_credentials += 1;
                }
            }
        }
        let fingerprint = sync::local_fingerprint(&assets, &store)?;
        Ok(Snapshot {
            assets,
            fingerprint,
            exists,
            missing_credentials,
        })
    }

    pub fn vault(&self, include_credentials: bool) -> Result<(ProtectedVault, Snapshot), String> {
        let _lock = crate::asset_lock::lock_profile_assets(&self.root)?;
        let snapshot = self.snapshot_locked()?;
        let mut assets = snapshot.assets.clone();
        let mut vault = ProtectedVault(SyncVaultData::new(assets.clone(), Vec::new()));
        if include_credentials {
            for id in credential_ids(&assets) {
                let value = self
                    .identities
                    .read_protected(id)?
                    .ok_or("原生资产有未保存的凭据，拒绝推送不完整的备份。")?;
                vault.0.credentials.push(SyncCredentialItem {
                    id: id.to_owned(),
                    secret: value.as_str().to_owned(),
                });
            }
        } else {
            strip_references(&mut assets);
            vault.0.assets_store = assets;
        }
        sync::validate_vault(&vault.0)?;
        Ok((vault, snapshot))
    }

    pub fn restore(
        &self,
        expected: &str,
        vault: &SyncVaultData,
        finish: impl FnOnce(String) -> Result<(), String>,
    ) -> Result<(), String> {
        let _lock = crate::asset_lock::lock_profile_assets(&self.root)?;
        let local = self.snapshot_locked()?;
        if local.fingerprint != expected {
            return Err("原生资产或关联凭据已更新，恢复已停止。".into());
        }
        let (normalized, credential_writes) = self.prepare_restore(&local, vault)?;
        if local.exists && normalized.0.assets_store == local.assets && credential_writes == 0 {
            // An identical vault adopts the baseline without rewriting DPAPI bytes.
            return finish(local.fingerprint);
        }
        sync::restore_vault(
            &self.root.join(ASSET_FILE),
            &self.identities.secret_store_for_asset_edit()?,
            &normalized.0,
            finish,
        )
    }

    pub fn restore_preview(
        &self,
        expected: &str,
        vault: &SyncVaultData,
    ) -> Result<(ConnectionAssetStore, usize), String> {
        let _lock = crate::asset_lock::lock_profile_assets(&self.root)?;
        let local = self.snapshot_locked()?;
        if local.fingerprint != expected {
            return Err("原生资产或关联凭据已更新，请重新审阅。".into());
        }
        let (normalized, credential_writes) = self.prepare_restore(&local, vault)?;
        Ok((normalized.0.assets_store.clone(), credential_writes))
    }

    fn prepare_restore(
        &self,
        local: &Snapshot,
        vault: &SyncVaultData,
    ) -> Result<(ProtectedVault, usize), String> {
        sync::validate_vault(vault)?;
        let mut normalized = native_vault(vault)?;
        #[cfg(feature = "mcp")]
        crate::mcp::directory::guard_restore(
            &self.root,
            &local.assets,
            &normalized.0.assets_store,
        )?;
        // A metadata-only backup can change labels and groups while the source
        // machine's secrets remain local. Reattach only the same SSH identity.
        // An explicit restore may remove an asset, but never deletes its files.
        if vault.credentials.is_empty() {
            let by_id: BTreeMap<_, _> = local
                .assets
                .assets
                .iter()
                .map(|asset| (asset.id.as_str(), asset))
                .collect();
            let incoming_assets = normalized.0.assets_store.assets.clone();
            for incoming in &mut normalized.0.assets_store.assets {
                if let Some(previous) = by_id.get(incoming.id.as_str())
                    && same_login(previous, incoming)
                    && asset_references(previous).next().is_some()
                    && same_route(&local.assets.assets, previous, &incoming_assets, incoming)?
                {
                    incoming.credential_id = previous.credential_id.clone();
                    incoming.passphrase_credential_id = previous.passphrase_credential_id.clone();
                    incoming.private_key_credential_id = previous.private_key_credential_id.clone();
                }
            }
        }
        for id in credential_ids(&normalized.0.assets_store) {
            self.identities.credential_exists(id)?;
        }
        let mut credential_writes = 0;
        for item in &normalized.0.credentials {
            let previous = self.identities.read_protected(&item.id)?;
            if previous
                .as_ref()
                .is_none_or(|value| value.as_str() != item.secret)
            {
                credential_writes += 1;
            }
        }
        Ok((normalized, credential_writes))
    }

    fn secret_store(&self) -> Result<SecretStore, String> {
        let directory = self.root.join("sync-secrets");
        checked_directory(&directory)?;
        for name in [PAT, AUTO_KEY, RECOVERY] {
            check_path(&directory.join(format!("{name}.cred")), false)?;
        }
        Ok(SecretStore::new(directory, Box::new(DpapiCodec)))
    }

    fn secret(&self, id: &str) -> Result<Option<Zeroizing<String>>, String> {
        let directory = self.root.join("sync-secrets");
        checked_directory(&directory)?;
        let Some(bytes) = bounded(&directory.join(format!("{id}.cred")), 64 * 1024)? else {
            return Ok(None);
        };
        let ciphertext = bytes
            .strip_prefix(b"DPAPI1")
            .filter(|bytes| !bytes.is_empty())
            .ok_or("同步凭据不是完整的 DPAPI 文件。已保留原文件。")?;
        let plain = DpapiCodec.decrypt(ciphertext)?;
        let mut plain = Zeroizing::new(plain);
        let value = match String::from_utf8(std::mem::take(&mut *plain)) {
            Ok(value) => Zeroizing::new(value),
            Err(error) => {
                let _discard = Zeroizing::new(error.into_bytes());
                return Err("同步凭据明文格式无效。".into());
            }
        };
        if value.is_empty() {
            return Err("同步凭据为空，未继续。".into());
        }
        Ok(Some(value))
    }

    fn delete_secret(&self, id: &str) -> Result<(), String> {
        self.secret_store()?.delete(id).map(|_| ())
    }
}

fn same_login(
    left: &myshelltool_core::ConnectionAsset,
    right: &myshelltool_core::ConnectionAsset,
) -> bool {
    crate::auth::endpoint(&left.host, left.port)
        .ok()
        .is_some_and(|endpoint| {
            crate::auth::endpoint(&right.host, right.port).ok().as_ref() == Some(&endpoint)
        })
        && left.username == right.username
        && left.auth_method == right.auth_method
        && left.jump_host == right.jump_host
        && left.private_key_path == right.private_key_path
        && left
            .tags
            .iter()
            .filter(|tag| crate::gateway_asset::is_gateway_tag(tag))
            .eq(right
                .tags
                .iter()
                .filter(|tag| crate::gateway_asset::is_gateway_tag(tag)))
}

fn same_route(
    before: &[myshelltool_core::ConnectionAsset],
    previous: &myshelltool_core::ConnectionAsset,
    after: &[myshelltool_core::ConnectionAsset],
    incoming: &myshelltool_core::ConnectionAsset,
) -> Result<bool, String> {
    use myshelltool_core::jump_chain::{jump_host_of, resolve_jump_chain};
    let (Some(old), Some(new)) = (jump_host_of(previous), jump_host_of(incoming)) else {
        return Ok(jump_host_of(previous).is_none() && jump_host_of(incoming).is_none());
    };
    let (Ok(old_hops), Ok(new_hops)) = (
        resolve_jump_chain(before, old, &previous.host, previous.port),
        resolve_jump_chain(after, new, &incoming.host, incoming.port),
    ) else {
        return Err("无法核对关联凭据的完整跳板链，已保留原生资产。".into());
    };
    let distinct = |assets: &[myshelltool_core::ConnectionAsset], host: &str, port| {
        let Ok(endpoint) = crate::auth::endpoint(host, port) else {
            return false;
        };
        assets
            .iter()
            .filter(|asset| {
                crate::auth::endpoint(&asset.host, asset.port).ok().as_ref() == Some(&endpoint)
            })
            .take(2)
            .count()
            == 1
    };
    if old_hops
        .iter()
        .any(|asset| !distinct(before, &asset.host, asset.port))
        || new_hops
            .iter()
            .any(|asset| !distinct(after, &asset.host, asset.port))
    {
        return Err("跳板地址含歧义，无法安全恢复关联凭据。".into());
    }
    Ok(old_hops.len() == new_hops.len()
        && old_hops
            .into_iter()
            .zip(new_hops)
            .all(|(previous, incoming)| {
                previous.id == incoming.id && same_login(previous, incoming)
            }))
}

fn asset_references(
    asset: &myshelltool_core::ConnectionAsset,
) -> impl Iterator<Item = (&str, &'static str)> {
    [
        (asset.credential_id.as_deref(), "password"),
        (asset.passphrase_credential_id.as_deref(), "passphrase"),
        (asset.private_key_credential_id.as_deref(), "private_key"),
    ]
    .into_iter()
    .filter_map(|(id, kind)| Some((id?, kind)))
}

fn native_vault(vault: &SyncVaultData) -> Result<ProtectedVault, String> {
    let mut result = ProtectedVault(SyncVaultData::new(vault.assets_store.clone(), Vec::new()));
    let secrets: BTreeMap<_, _> = vault
        .credentials
        .iter()
        .map(|item| (item.id.as_str(), item.secret.as_str()))
        .collect();
    for asset in &mut result.0.assets_store.assets {
        for (reference, kind) in [
            (&mut asset.credential_id, "password"),
            (&mut asset.passphrase_credential_id, "passphrase"),
            (&mut asset.private_key_credential_id, "private_key"),
        ] {
            let Some(source) = reference.as_deref() else {
                continue;
            };
            if asset.id.len() > 128
                || !asset
                    .id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            {
                return Err("备份连接标识无法安全映射到原生凭据文件。原生资产未改动。".into());
            }
            let secret = secrets.get(source).ok_or("备份凭据不全，已停止恢复。")?;
            let id = format!("{}:{kind}", asset.id);
            *reference = Some(id.clone());
            result.0.credentials.push(SyncCredentialItem {
                id,
                secret: (*secret).to_owned(),
            });
        }
    }
    sync::validate_vault(&result.0)?;
    Ok(result)
}

pub(super) struct ProtectedVault(pub SyncVaultData);

impl Drop for ProtectedVault {
    fn drop(&mut self) {
        for item in &mut self.0.credentials {
            item.secret.zeroize();
        }
    }
}

pub(super) fn strip_references(assets: &mut ConnectionAssetStore) {
    for asset in &mut assets.assets {
        asset.credential_id = None;
        asset.passphrase_credential_id = None;
        asset.private_key_credential_id = None;
    }
}

fn credential_ids(assets: &ConnectionAssetStore) -> BTreeSet<&str> {
    assets
        .assets
        .iter()
        .flat_map(|asset| {
            [
                asset.credential_id.as_deref(),
                asset.passphrase_credential_id.as_deref(),
                asset.private_key_credential_id.as_deref(),
            ]
            .into_iter()
            .flatten()
        })
        .collect()
}

fn bounded(path: &Path, limit: u64) -> Result<Option<Vec<u8>>, String> {
    if let Some(parent) = path.parent() {
        checked_directory(parent)?;
    }
    if !check_path(path, false)? {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(|_| "无法读取原生同步配置。")?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "读取原生同步配置中断。")?;
    if bytes.is_empty() || bytes.len() as u64 > limit {
        return Err("原生同步文件为空或超过大小上限。原文件已保留。".into());
    }
    Ok(Some(bytes))
}

fn checked_directory(path: &Path) -> Result<(), String> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return Err("原生同步配置路径无效。".into());
    }
    for ancestor in path.ancestors() {
        check_path(ancestor, true)?;
    }
    Ok(())
}

fn check_path(path: &Path, directory: bool) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            #[cfg(windows)]
            let reparse = {
                use std::os::windows::fs::MetadataExt;
                metadata.file_attributes() & 0x400 != 0
            };
            #[cfg(not(windows))]
            let reparse = false;
            if reparse
                || metadata.file_type().is_symlink()
                || if directory {
                    !metadata.is_dir()
                } else {
                    !metadata.is_file()
                }
            {
                return Err("原生同步路径包含链接、重解析点或异常文件类型。".into());
            }
            Ok(true)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(_) => Err("无法确认原生同步文件状态，已停止操作。".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn historical_shared_credential_refs_are_restored_to_native_asset_owned_ids() {
        let assets: ConnectionAssetStore = serde_json::from_value(serde_json::json!({"assets":[
            {"id":"first","name":"one","host":"fixture.invalid","port":22,"username":"demo","auth_method":"password","group":"","tags":[],"status":"idle","last_connected":"","credential_id":"shared:password"},
            {"id":"second","name":"two","host":"fixture.invalid","port":22,"username":"demo","auth_method":"password","group":"","tags":[],"status":"idle","last_connected":"","credential_id":"shared:password"}
        ],"groups":[]})).unwrap();
        let archive = ProtectedVault(SyncVaultData::new(
            assets,
            vec![SyncCredentialItem {
                id: "shared:password".into(),
                secret: "fixture secret".into(),
            }],
        ));
        let converted = native_vault(&archive.0).unwrap();
        assert_eq!(
            converted.0.assets_store.assets[0].credential_id.as_deref(),
            Some("first:password")
        );
        assert_eq!(
            converted.0.assets_store.assets[1].credential_id.as_deref(),
            Some("second:password")
        );
        assert_eq!(converted.0.credentials.len(), 2);
    }
}
