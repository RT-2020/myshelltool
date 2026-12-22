use chrono::Utc;
use myshelltool_core::{
    crypto,
    recovery_code::MIN_MASTER_PASSWORD_LEN,
    sync::{self, RemoteRelation, SyncPayload, SyncState},
};
use zeroize::Zeroizing;

use super::{
    Change, ChangeResult, GeneratedRecoveryPassword, MasterPassword, RemoteStatus, Review,
    SyncService, SyncStatus,
    local::{
        Authorization, AutoKey, BackgroundPolicy, ProtectedVault, RecoveryRecord, Snapshot,
        strip_references,
    },
    valid_gist_id, valid_revision,
};

const CHANGED: &str = "本机资产、账号或云端备份发生变化，请重新检查并确认。";

struct Prepared {
    review: Review,
    state: SyncState,
    authorization: Authorization,
    snapshot: Snapshot,
    current: Option<super::Backup>,
    selected: Option<super::Backup>,
    decrypted: Option<ProtectedVault>,
    key: Option<AutoKey>,
    supplied_password: bool,
}

impl SyncService {
    /// Local metadata only. No login, credential lookup, or network request is needed.
    pub(crate) fn bound_backup_id(profile: std::path::PathBuf) -> Result<Option<String>, String> {
        let local = super::local::Profile::open(profile)?;
        if local.unconfirmed_creation()? {
            return Err("同步备份创建结果未核对。".into());
        }
        Ok(local.state()?.gist_id)
    }

    pub fn status(&self) -> Result<SyncStatus, String> {
        let state = self.data.state()?;
        let snapshot = self.data.snapshot()?;
        let has_local_changes = state.gist_id.is_some()
            && state.last_synced_local_hash.as_deref() != Some(&snapshot.fingerprint);
        let authorization = self.data.authorization()?;
        let policy = self.data.background_policy()?;
        let automatic_push_enabled = match (
            state.gist_id.as_deref(),
            authorization.as_ref(),
            policy.as_ref(),
        ) {
            (Some(gist), Some(auth), Some(policy)) => policy.matches(gist, auth),
            _ => false,
        };
        let auto_cache_problem = if state.auto_sync_enabled {
            match (state.gist_id.as_deref(), authorization.as_ref()) {
                (Some(gist), Some(auth)) => self.data.auto_key(gist, auth.account.id).err(),
                _ => Some("本机自动同步缺少可核对的 GitHub 账号或备份。".into()),
            }
        } else {
            None
        };
        let background_confirmation = match (confirmed_baseline(&state), authorization.as_ref()) {
            (Ok(gist), Some(auth)) if auto_cache_problem.is_none() => {
                Some(background_confirmation(&state, gist, auth)?)
            }
            _ => None,
        };
        Ok(SyncStatus {
            connected_account: authorization.map(|auth| auth.account),
            gist_id: state.gist_id,
            last_synced_at: state.last_synced_at,
            auto_sync_enabled: state.auto_sync_enabled && auto_cache_problem.is_none(),
            automatic_push_enabled,
            background_confirmation,
            auto_cache_problem,
            sync_credentials: state.sync_credentials,
            has_local_changes,
            recovery_stamp: self.data.recovery_stamp()?,
            unconfirmed_creation: self.data.unconfirmed_creation()?,
        })
    }

    pub async fn login_pat(&self, token: Zeroizing<String>) -> Result<super::Account, String> {
        let expected = self.data.authorization_fingerprint()?;
        let account = self.backend.account(&token).await?;
        // Confirm the PAT can see the owning account's Gists before storing it.
        self.backend.discover(&token).await?;
        self.data
            .save_login(&token, account.clone(), Some(&expected))?;
        Ok(account)
    }

    pub fn logout(&self) -> Result<(), String> {
        self.data.erase_login()
    }

    pub async fn discover(&self) -> Result<Vec<super::BackupItem>, String> {
        let _lock = self.data.sync_lock()?;
        let authorization = self.verified_account().await?;
        self.backend.discover(&authorization.token).await
    }

    pub async fn history(&self) -> Result<Vec<super::HistoryItem>, String> {
        let _lock = self.data.sync_lock()?;
        let authorization = self.verified_account().await?;
        let state = self.data.state()?;
        self.backend
            .history(&authorization.token, bound(&state)?)
            .await
    }

    pub async fn check(&self) -> Result<RemoteStatus, String> {
        let _lock = self.data.sync_lock()?;
        let state = self.data.state()?;
        let id = bound(&state)?.to_owned();
        let before = self.data.snapshot()?;
        let authorization = self.verified_account().await?;
        let backup = self.backend.read(&authorization.token, &id, None).await?;
        self.data.check_snapshot(&before.fingerprint)?;
        Ok(RemoteStatus {
            id,
            revision: backup.revision.clone(),
            version: backup.payload.remote_rev,
            relation: relation(&state, &backup),
            local_changed: state.last_synced_local_hash.as_deref() != Some(&before.fingerprint),
        })
    }

    pub fn set_sync_credentials(&self, enabled: bool) -> Result<(), String> {
        let _lock = self.data.sync_lock()?;
        let mut state = self.data.state()?;
        if state.sync_credentials == enabled {
            return Ok(());
        }
        state.sync_credentials = enabled;
        // Changing the data scope must never start a background upload of secrets.
        state.auto_sync_enabled = false;
        self.data.clear_background_policy()?;
        self.data.write_state_clearing_key(&state)
    }

    pub fn unbind(&self) -> Result<(), String> {
        let _lock = self.data.sync_lock()?;
        let previous = self.data.state()?;
        let state = SyncState {
            sync_credentials: previous.sync_credentials,
            ..SyncState::default()
        };
        self.data.invalidate_authorization_stamp()?;
        self.data.clear_background_policy()?;
        self.data.write_state_clearing_binding(&state)?;
        self.data.finish_create()
    }

    pub async fn set_auto_sync(&self, password: Option<MasterPassword>) -> Result<(), String> {
        let _lock = self.data.sync_lock()?;
        let mut state = self.data.state()?;
        match password {
            Some(password) => {
                let authorization = self.verified_account().await?;
                let backup = self
                    .backend
                    .read(&authorization.token, bound(&state)?, None)
                    .await?;
                state.check_write_base(&backup.payload, &backup.revision)?;
                let key = derive_key(&backup.payload, &password).await?;
                let vault = decrypt(backup.payload, key.clone()).await?;
                if !state.sync_credentials && !vault.0.credentials.is_empty() {
                    return Err("远端仍包含凭据。请先审阅并确认数据范围，自动同步保持关闭。".into());
                }
                self.cache_or_manual(&mut state, &key, authorization.account.id, false)?;
                if !state.auto_sync_enabled {
                    return Err("已核对主密码，但本机会话缓存无法安全保存，仍需手动输入。".into());
                }
                Ok(())
            }
            None => {
                state.auto_sync_enabled = false;
                self.data.clear_background_policy()?;
                self.data.write_state_clearing_key(&state)
            }
        }
    }

    pub fn set_background_sync(
        &self,
        enabled: bool,
        confirmation: Option<&str>,
    ) -> Result<(), String> {
        let _lock = self.data.sync_lock()?;
        *self
            .stable_local
            .lock()
            .map_err(|_| "无法重置本机自动同步检查。")? = None;
        if !enabled {
            return self.data.clear_background_policy();
        }
        let state = self.data.state()?;
        let gist = confirmed_baseline(&state)?;
        let authorization = self
            .data
            .authorization()?
            .ok_or("启用自动推送前请先验证 GitHub 账号。")?;
        if self.data.unconfirmed_creation()?
            || confirmation != Some(background_confirmation(&state, gist, &authorization)?.as_str())
        {
            return Err("备份绑定或同步范围已变化，请重新核对并授权自动推送。".into());
        }
        self.data.auto_key(gist, authorization.account.id)?;
        self.data
            .write_background_policy(&BackgroundPolicy::new(gist, &authorization))
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn reset_background_observation(&self) {
        if let Ok(mut observed) = self.stable_local.lock() {
            *observed = None;
        }
    }

    pub async fn auto_tick(&self) -> Result<bool, String> {
        let Some(_lock) = self.data.try_sync_lock()? else {
            return Ok(false);
        };
        let mut state = self.data.state()?;
        let Some(policy) = self.data.background_policy()? else {
            return Ok(false);
        };
        let Ok(gist) = confirmed_baseline(&state) else {
            return Ok(false);
        };
        let Some(authorization) = self.data.authorization()? else {
            return Ok(false);
        };
        if !policy.matches(gist, &authorization) || self.data.unconfirmed_creation()? {
            return Ok(false);
        }
        // Validate the local cache and snapshot before making even a read-only network request.
        self.data.auto_key(gist, authorization.account.id)?;
        let snapshot = self.data.snapshot()?;
        if !snapshot.exists
            || (state.sync_credentials && snapshot.missing_credentials > 0)
            || state.last_synced_local_hash.as_deref() == Some(&snapshot.fingerprint)
        {
            *self
                .stable_local
                .lock()
                .map_err(|_| "无法核对本机自动同步状态。")? = None;
            return Ok(false);
        }
        let candidate = local_proof(&state, &snapshot, &authorization)?;
        {
            let mut observed = self
                .stable_local
                .lock()
                .map_err(|_| "无法核对本机自动同步状态。")?;
            if observed.as_ref() != Some(&candidate) {
                *observed = Some(candidate);
                return Ok(false);
            }
            *observed = None;
        }
        // An interrupted/uncertain attempt must require fresh user approval after restart.
        self.data.clear_background_policy()?;
        // Automatic operation is only a conditional push of a changed local
        // snapshot against a previously confirmed cloud baseline. It never restores.
        let prepared = self
            .prepare(Change::Push, None, None, None, Some(&snapshot.fingerprint))
            .await;
        // Persist the conservative state while holding the cross-window lock. A crash, uncertain
        // response, or local commit failure must not let another window retry automatically.
        state.auto_sync_enabled = false;
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                self.data.write_state(&state)?;
                return Err(error);
            }
        };
        self.data.write_state_clearing_key(&state)?;
        // Prepared retains the enabled state. A confirmed remote commit and durable local
        // baseline are saved together in apply_prepared, which re-enables automatic writes.
        self.apply_prepared(prepared, None, None, None).await?;
        if self.data.state()?.auto_sync_enabled {
            self.data.write_background_policy(&policy)?;
        }
        Ok(true)
    }

    pub async fn review(
        &self,
        action: Change,
        id: Option<String>,
        history_revision: Option<String>,
        password: Option<MasterPassword>,
    ) -> Result<Review, String> {
        let _lock = self.data.sync_lock()?;
        Ok(self
            .prepare(action, id, history_revision, password, None)
            .await?
            .review)
    }

    /// Local checks let other windows revoke a displayed confirmation without
    /// consuming any remote response. Apply still verifies both sides again.
    pub fn review_is_current(&self, review: &Review) -> Result<bool, String> {
        if review.expired()
            || (review.action == Change::Create && self.data.unconfirmed_creation()?)
        {
            return Ok(false);
        }
        let state = self.data.state()?;
        let authorization = self.data.authorization()?;
        let snapshot = self.data.snapshot()?;
        let current = authorization
            .as_ref()
            .map(|authorization| local_proof(&state, &snapshot, authorization))
            .transpose()?;
        Ok(current.as_ref() == Some(&review.local_proof))
    }

    pub async fn apply(
        &self,
        review: Review,
        password: Option<MasterPassword>,
        new_password: Option<MasterPassword>,
    ) -> Result<ChangeResult, String> {
        self.apply_with_recovery(review, password, new_password, None)
            .await
    }

    pub async fn apply_with_recovery(
        &self,
        review: Review,
        password: Option<MasterPassword>,
        new_password: Option<MasterPassword>,
        generated: Option<GeneratedRecoveryPassword>,
    ) -> Result<ChangeResult, String> {
        let _lock = self.data.sync_lock()?;
        if review.expired() {
            return Err("同步审阅已过期，请重新检查。".into());
        }
        if let Some(generated) = &generated {
            let selected = match review.action {
                Change::Create => password.as_ref(),
                Change::ChangePassword => new_password.as_ref(),
                _ => None,
            };
            if selected.is_none_or(|selected| selected.as_str() != generated.as_str()) {
                return Err("生成的恢复密码已变化，未继续同步。".into());
            }
        }
        let prepared = self
            .prepare(
                review.action,
                review.id.clone(),
                review.history_revision.clone(),
                password.clone(),
                None,
            )
            .await?;
        if review.expired() {
            return Err("同步审阅已过期，请重新检查。".into());
        }
        if review.proof != prepared.review.proof {
            return Err(CHANGED.into());
        }
        self.apply_prepared(prepared, password, new_password, generated)
            .await
    }

    pub async fn reveal_recovery_password(&self) -> Result<Option<MasterPassword>, String> {
        let _lock = self.data.sync_lock()?;
        let Some(mut record) = self.data.recovery()? else {
            return Ok(None);
        };
        let state = self.data.state()?;
        let Some(gist) = state.gist_id.as_deref() else {
            return Ok(None);
        };
        let auth = self.verified_account().await?;
        if record.gist != gist || record.account != auth.account.id {
            self.data.clear_recovery()?;
            return Ok(None);
        }
        let latest = self.backend.read(&auth.token, gist, None).await?;
        if crypto::salt_bytes(&latest.payload.blob)? != record.salt {
            self.data.clear_recovery()?;
            return Ok(None);
        }
        let password = Zeroizing::new(std::mem::take(&mut record.password));
        let key = derive_key(&latest.payload, &password).await?;
        let revision = latest.revision;
        let expected_content = latest.payload.content_hash();
        decrypt(latest.payload, key)
            .await
            .map_err(|_| "本机恢复密码不能打开当前云端备份，未显示。")?;
        let current = self.backend.read(&auth.token, gist, None).await?;
        if current.revision != revision || current.payload.content_hash() != expected_content {
            return Err("云端备份在验证期间发生变化，请重新核对恢复密码。".into());
        }
        Ok(Some(password))
    }

    pub fn clear_recovery_password(&self, expected_stamp: &str) -> Result<(), String> {
        let _lock = self.data.sync_lock()?;
        if self.data.recovery_stamp()?.as_deref() != Some(expected_stamp) {
            return Err("本机恢复密码已变化，请重新检查后再清除。".into());
        }
        self.data.clear_recovery()
    }

    async fn verified_account(&self) -> Result<Authorization, String> {
        let auth = self
            .data
            .authorization()?
            .ok_or("请先验证 GitHub PAT 或通过设备码登录。")?;
        let account = self.backend.account(&auth.token).await?;
        if account.id != auth.account.id {
            return Err("GitHub 令牌归属发生变化，已停止同步。".into());
        }
        Ok(auth)
    }

    async fn prepare(
        &self,
        action: Change,
        requested: Option<String>,
        history_revision: Option<String>,
        password: Option<MasterPassword>,
        automatic_snapshot: Option<&str>,
    ) -> Result<Prepared, String> {
        if history_revision
            .as_deref()
            .is_some_and(|revision| !valid_revision(revision))
            || (history_revision.is_some()
                && !matches!(action, Change::Pull | Change::ChooseRemote))
        {
            return Err("此操作不能使用指定的历史修订。".into());
        }
        let state = self.data.state()?;
        let snapshot = self.data.snapshot()?;
        if automatic_snapshot.is_some_and(|expected| expected != snapshot.fingerprint) {
            return Err(CHANGED.into());
        }
        if matches!(action, Change::Push | Change::ChooseLocal) && !snapshot.exists {
            return Err("原生资产文件缺失，拒绝用空数据覆盖云端备份。".into());
        }
        let authorization = self.verified_account().await?;
        let id = match action {
            Change::Create => {
                if self.data.unconfirmed_creation()? {
                    return Err("上次创建结果尚未确认。请选择找到的备份恢复，或检查备份列表后重置本机创建状态。".into());
                }
                if state.gist_id.is_some() || requested.is_some() {
                    return Err("请先解除当前备份绑定，再创建新备份。".into());
                }
                if password.as_ref().is_none_or(|password| {
                    password.trim().chars().count() < MIN_MASTER_PASSWORD_LEN
                }) {
                    return Err(format!(
                        "创建备份的主密码至少需要 {MIN_MASTER_PASSWORD_LEN} 个字符。"
                    ));
                }
                None
            }
            Change::Pull | Change::ChooseRemote => {
                let id = requested
                    .or_else(|| state.gist_id.clone())
                    .ok_or("请选择要恢复的备份。")?;
                if !valid_gist_id(&id) {
                    return Err("备份标识格式无效。".into());
                }
                Some(id)
            }
            _ => {
                let id = bound(&state)?.to_owned();
                if requested.is_some_and(|requested| requested != id) {
                    return Err("此操作只能使用已绑定的备份。".into());
                }
                Some(id)
            }
        };
        let current = match &id {
            Some(id) => Some(self.backend.read(&authorization.token, id, None).await?),
            None => None,
        };
        let selected = match (&id, &history_revision) {
            (Some(id), Some(revision)) => Some(
                self.backend
                    .read(&authorization.token, id, Some(revision))
                    .await?,
            ),
            _ => None,
        };
        if selected
            .as_ref()
            .zip(history_revision.as_ref())
            .is_some_and(|(backup, revision)| &backup.revision != revision)
        {
            return Err("返回的历史修订与所选版本不一致，未继续同步。".into());
        }
        let remote = selected.as_ref().or(current.as_ref());
        if let (Change::Push | Change::ChangePassword, Some(current)) = (action, &current) {
            state.check_write_base(&current.payload, &current.revision)?;
        }
        if action == Change::ChangePassword
            && password
                .as_ref()
                .is_none_or(|value| value.trim().is_empty())
        {
            return Err("更换主密码前，请输入原备份的主密码。".into());
        }
        let backup_password = password.clone();
        let explicit = password
            .as_ref()
            .is_some_and(|value| !value.trim().is_empty());
        let (decrypted, key) = if let Some(backup) = remote {
            let key = self
                .key(
                    &state,
                    id.as_deref().ok_or("缺少备份绑定。")?,
                    authorization.account.id,
                    &backup.payload,
                    password,
                )
                .await?;
            let mut vault = decrypt(backup.payload.clone(), key.clone()).await?;
            if vault.0.credentials.is_empty() {
                strip_references(&mut vault.0.assets_store);
            }
            (Some(vault), Some(key))
        } else {
            (None, None)
        };
        let remote_includes_credentials = decrypted
            .as_ref()
            .is_some_and(|vault| !vault.0.credentials.is_empty());
        let retains_auto_sync_on_restore = matches!(action, Change::Pull | Change::ChooseRemote)
            && remote_includes_credentials
            && history_revision.is_none()
            && state.gist_id == id
            && state.auto_sync_enabled
            && id
                .as_deref()
                .is_some_and(|gist| self.data.auto_key(gist, authorization.account.id).is_ok());
        self.data.check_snapshot(&snapshot.fingerprint)?;
        let local_proof = local_proof(&state, &snapshot, &authorization)?;
        let cloud = current.as_ref().map(|backup| {
            (
                &backup.revision,
                sync::fingerprint(backup.content.as_bytes()),
            )
        });
        let history = selected.as_ref().map(|backup| {
            (
                &backup.revision,
                sync::fingerprint(backup.content.as_bytes()),
            )
        });
        let proof = serde_json::to_vec(&(
            format!("{action:?}"),
            &id,
            &history_revision,
            &local_proof,
            retains_auto_sync_on_restore,
            cloud,
            history,
        ))
        .map_err(|_| "无法核对已查看的同步差异。")?;
        let restoring = if let Some(vault) = &decrypted
            && matches!(action, Change::Pull | Change::ChooseRemote)
        {
            Some(self.data.restore_preview(&snapshot.fingerprint, &vault.0)?)
        } else {
            None
        };
        let compared_backup = restoring
            .as_ref()
            .map(|(assets, _)| assets)
            .or_else(|| decrypted.as_ref().map(|vault| &vault.0.assets_store));
        let account_id = authorization.account.id.to_string();
        let mut sensitive: Vec<_> = [
            Some(authorization.token.as_str()),
            Some(account_id.as_str()),
            id.as_deref(),
            history_revision.as_deref(),
            current.as_ref().map(|backup| backup.revision.as_str()),
            backup_password.as_ref().map(|password| password.as_str()),
        ]
        .into_iter()
        .flatten()
        .collect();
        let outgoing = (matches!(action, Change::Push | Change::ChooseLocal)
            && !state.sync_credentials
            && automatic_snapshot.is_none())
        .then(|| {
            let mut outgoing = snapshot.assets.clone();
            for asset in &snapshot.assets.assets {
                sensitive.extend(
                    [
                        asset.credential_id.as_deref(),
                        asset.passphrase_credential_id.as_deref(),
                        asset.private_key_credential_id.as_deref(),
                    ]
                    .into_iter()
                    .flatten(),
                );
            }
            strip_references(&mut outgoing);
            outgoing
        });
        let details = super::review::compare(
            outgoing.as_ref().unwrap_or(&snapshot.assets),
            compared_backup,
            decrypted.as_ref().map(|vault| &vault.0),
            &sensitive,
            action != Change::ChangePassword && automatic_snapshot.is_none(),
        )?;
        let credential_writes = restoring.map_or(0, |(_, writes)| writes);
        if matches!(action, Change::Push | Change::ChooseLocal | Change::Create)
            && state.sync_credentials
            && snapshot.missing_credentials > 0
        {
            return Err("本机关联凭据有缺失，已停止推送。可核对包含凭据的备份并确认恢复。".into());
        }
        let drops_remote_credentials = !state.sync_credentials
            && remote_includes_credentials
            && matches!(action, Change::Push | Change::ChooseLocal);
        if drops_remote_credentials && action == Change::Push {
            return Err("当前仅备份资产，云端仍含凭据。若确认从新修订中移除这些凭据，请选择「冲突选用本机」并审阅。".into());
        }
        let review = Review {
            action,
            id,
            history_revision,
            backup_version: remote.map(|backup| backup.payload.remote_rev),
            local_changed: state.last_synced_local_hash.as_deref() != Some(&snapshot.fingerprint),
            remote_relation: remote
                .map(|backup| relation(&state, backup))
                .unwrap_or(RemoteRelation::Unknown),
            missing_local_credentials: snapshot.missing_credentials,
            remote_includes_credentials,
            drops_remote_credentials,
            credential_writes,
            retains_auto_sync_on_restore,
            details: std::sync::Arc::new(details),
            reviewed_at: std::time::Instant::now(),
            proof: sync::fingerprint(&proof),
            local_proof,
        };
        Ok(Prepared {
            review,
            state,
            authorization,
            snapshot,
            current,
            selected,
            decrypted,
            key,
            supplied_password: explicit,
        })
    }

    async fn key(
        &self,
        state: &SyncState,
        gist: &str,
        account: u64,
        payload: &SyncPayload,
        password: Option<MasterPassword>,
    ) -> Result<AutoKey, String> {
        if let Some(password) = password.filter(|password| !password.trim().is_empty()) {
            return derive_key(payload, &password).await;
        }
        if !state.auto_sync_enabled || state.gist_id.as_deref() != Some(gist) {
            return Err("请输入备份的主密码。".into());
        }
        let key = self.data.auto_key(gist, account)?;
        if crypto::salt_bytes(&payload.blob)? != key.salt {
            return Err("云端加密配置已变化，请用主密码核对。".into());
        }
        Ok(key)
    }

    async fn apply_prepared(
        &self,
        prepared: Prepared,
        password: Option<MasterPassword>,
        new_password: Option<MasterPassword>,
        generated: Option<GeneratedRecoveryPassword>,
    ) -> Result<ChangeResult, String> {
        let Prepared {
            review,
            mut state,
            authorization,
            snapshot,
            current,
            selected,
            decrypted,
            key,
            supplied_password,
        } = prepared;
        self.data.check_snapshot(&snapshot.fingerprint)?;
        match review.action {
            Change::Pull | Change::ChooseRemote => {
                let reviewed_head = current.as_ref().ok_or("缺少经核对的当前云端修订。")?;
                let id = review.id.as_deref().ok_or("缺少经核对的备份。")?;
                let confirmed_head = self.backend.read(&authorization.token, id, None).await?;
                if confirmed_head.revision != reviewed_head.revision
                    || confirmed_head.content != reviewed_head.content
                {
                    return Err(CHANGED.into());
                }
                let backup = selected.or(current).ok_or("缺少经核对的备份。")?;
                let vault = decrypted.ok_or("缺少已解密并校验的备份。")?;
                let changed_binding = state.gist_id != review.id;
                state.gist_id = review.id;
                let metadata_only = vault.0.credentials.is_empty();
                if !review.retains_auto_sync_on_restore {
                    self.data.clear_background_policy()?;
                }
                self.data.restore(&snapshot.fingerprint, &vault.0, |hash| {
                    // A historical restore is based on that historical proof. The
                    // next push refuses until the user resolves it against current HEAD.
                    state.record(&backup.payload, backup.revision, hash, now());
                    if metadata_only {
                        state.sync_credentials = false;
                    }
                    state.auto_sync_enabled = review.retains_auto_sync_on_restore;
                    if changed_binding {
                        self.data.write_state_clearing_binding(&state)
                    } else if metadata_only || review.history_revision.is_some() {
                        self.data.write_state_clearing_key(&state)
                    } else if review.retains_auto_sync_on_restore && supplied_password {
                        self.cache_or_manual(
                            &mut state,
                            key.as_ref().ok_or("缺少已验证的会话密钥。")?,
                            authorization.account.id,
                            false,
                        )
                    } else {
                        self.data.write_state(&state)
                    }
                })?;
                if changed_binding {
                    // The binding and assets are already durable. A marker that
                    // cannot be removed stays conservative and can be cleared with the binding.
                    let _ = self.data.finish_create();
                }
                Ok(ChangeResult::RestoredLocal)
            }
            Change::Create => {
                let password = password.ok_or("创建备份必须输入主密码。")?;
                let (vault, latest) = self.data.vault(state.sync_credentials)?;
                if latest.fingerprint != snapshot.fingerprint {
                    return Err(CHANGED.into());
                }
                let payload = pack_password(vault, password.clone(), 1).await?;
                let key = derive_key(&payload, &password).await?;
                let encoded = encode(&payload)?;
                self.data.check_snapshot(&snapshot.fingerprint)?;
                self.data.begin_create()?;
                let id = self.backend.create(&authorization.token, &encoded).await?;
                let actual = self
                    .backend
                    .read(&authorization.token, &id, None)
                    .await
                    .map_err(|_| "可能已创建备份。请先检查备份列表，避免重复创建。")?;
                if actual.content != encoded {
                    return Err("新备份读回内容不一致，请先检查备份列表。".into());
                }
                state.gist_id = Some(id.clone());
                state.record(&payload, actual.revision, latest.fingerprint, now());
                self.cache_or_manual(&mut state, &key, authorization.account.id, true)
                    .map_err(|_| "云端备份已创建，但本机绑定写入失败。请通过备份列表恢复。")?;
                self.record_recovery(&id, authorization.account.id, &payload, generated)?;
                self.data
                    .finish_create()
                    .map_err(|error| format!("云端备份与本机绑定已保存。{error}"))?;
                Ok(ChangeResult::UpdatedRemote)
            }
            action => {
                let backup = current.ok_or("缺少经核对的当前云端修订。")?;
                let version = backup
                    .payload
                    .remote_rev
                    .checked_add(1)
                    .ok_or("备份版本已达到上限。")?;
                let (payload, hash, rotated_key) = if action == Change::ChangePassword {
                    let new_password = new_password
                        .filter(|password| {
                            password.trim().chars().count() >= MIN_MASTER_PASSWORD_LEN
                        })
                        .ok_or_else(|| {
                            format!("新的主密码至少需要 {MIN_MASTER_PASSWORD_LEN} 个字符。")
                        })?;
                    let payload = pack_password(
                        decrypted.ok_or("无法验证现有备份内容。")?,
                        new_password.clone(),
                        version,
                    )
                    .await?;
                    let rotated_key = if state.auto_sync_enabled {
                        Some(derive_key(&payload, &new_password).await?)
                    } else {
                        None
                    };
                    (
                        payload,
                        state.last_synced_local_hash.clone().unwrap_or_default(),
                        rotated_key,
                    )
                } else {
                    if !snapshot.exists {
                        return Err("原生资产文件缺失，拒绝用空数据覆盖云端备份。".into());
                    }
                    let (vault, latest) = self.data.vault(state.sync_credentials)?;
                    if latest.fingerprint != snapshot.fingerprint {
                        return Err(CHANGED.into());
                    }
                    (
                        pack_with_key(
                            vault,
                            key.as_ref().ok_or("缺少已验证的会话密钥。")?.clone(),
                            version,
                        )
                        .await?,
                        latest.fingerprint,
                        None,
                    )
                };
                let id = bound(&state)?.to_owned();
                self.data.check_snapshot(&snapshot.fingerprint)?;
                let revision = self
                    .backend
                    .update(&authorization.token, &id, &backup, &encode(&payload)?)
                    .await?;
                // Old encrypted session material must never be used after changing the salt.
                if action == Change::ChangePassword && rotated_key.is_none() {
                    state.auto_sync_enabled = false;
                }
                state.record(&payload, revision, hash, now());
                let persisted = if let Some(key) = rotated_key {
                    self.cache_or_manual(&mut state, &key, authorization.account.id, true)
                } else if action == Change::ChangePassword {
                    self.data.write_state_clearing_key(&state)
                } else if supplied_password || state.auto_sync_enabled {
                    self.cache_or_manual(
                        &mut state,
                        key.as_ref().ok_or("缺少已验证的会话密钥。")?,
                        authorization.account.id,
                        false,
                    )
                } else {
                    self.data.write_state(&state)
                };
                persisted.map_err(|_| "云端已更新，但本机状态保存失败。请重新读取并核对。")?;
                if action == Change::ChangePassword {
                    self.record_recovery(&id, authorization.account.id, &payload, generated)?;
                }
                Ok(ChangeResult::UpdatedRemote)
            }
        }
    }

    fn cache_or_manual(
        &self,
        state: &mut SyncState,
        key: &AutoKey,
        account: u64,
        clear_recovery: bool,
    ) -> Result<(), String> {
        state.auto_sync_enabled = true;
        self.data
            .save_auto_key(key, state, account, clear_recovery)
            .or_else(|_| {
                state.auto_sync_enabled = false;
                if clear_recovery {
                    self.data.write_state_clearing_binding(state)
                } else {
                    self.data.write_state_clearing_key(state)
                }
            })
    }

    fn record_recovery(
        &self,
        gist: &str,
        account: u64,
        payload: &SyncPayload,
        generated: Option<GeneratedRecoveryPassword>,
    ) -> Result<(), String> {
        let result = if let Some(generated) = generated {
            self.data.save_recovery(&RecoveryRecord {
                gist: gist.to_owned(),
                account,
                salt: crypto::salt_bytes(&payload.blob)?,
                password: generated.as_str().to_owned(),
            })
        } else {
            self.data.clear_recovery()
        };
        result.map_err(|error| format!("云端备份已更新。{error}"))
    }
}

fn local_proof(
    state: &SyncState,
    snapshot: &Snapshot,
    authorization: &Authorization,
) -> Result<String, String> {
    let bytes = serde_json::to_vec(&(
        state,
        &snapshot.fingerprint,
        snapshot.exists,
        authorization.account.id,
        &authorization.fingerprint,
    ))
    .map_err(|_| "无法核对本机同步环境。")?;
    Ok(sync::fingerprint(&bytes))
}

fn bound(state: &SyncState) -> Result<&str, String> {
    state
        .gist_id
        .as_deref()
        .ok_or_else(|| "尚未绑定加密备份。".into())
}

fn confirmed_baseline(state: &SyncState) -> Result<&str, String> {
    let digest = |value: Option<&str>| {
        value.is_some_and(|value| {
            value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    };
    if !state.auto_sync_enabled
        || state.local_rev.is_none()
        || state.last_synced_revision.is_none()
        || !digest(state.last_synced_local_hash.as_deref())
        || !digest(state.last_synced_payload_hash.as_deref())
    {
        return Err("启用自动推送前请先确认云端修订，并启用本机免密。".into());
    }
    bound(state)
}

fn background_confirmation(
    state: &SyncState,
    gist: &str,
    authorization: &Authorization,
) -> Result<String, String> {
    let bytes = serde_json::to_vec(&(
        gist,
        authorization.account.id,
        &authorization.fingerprint,
        &state.last_synced_revision,
        &state.last_synced_payload_hash,
        state.sync_credentials,
    ))
    .map_err(|_| "无法核对自动推送授权。")?;
    Ok(sync::fingerprint(&bytes))
}

fn relation(state: &SyncState, backup: &super::Backup) -> RemoteRelation {
    match state.relation(&backup.payload) {
        RemoteRelation::Equal
            if state.last_synced_revision.as_deref() != Some(&backup.revision) =>
        {
            RemoteRelation::Diverged
        }
        relation => relation,
    }
}

fn now() -> String {
    Utc::now().to_rfc3339()
}

fn encode(payload: &SyncPayload) -> Result<String, String> {
    let encoded = serde_json::to_string(payload).map_err(|_| "无法编码加密备份。")?;
    if encoded.len() > super::MAX_PAYLOAD_BYTES {
        return Err("加密备份大于支持上限。".into());
    }
    Ok(encoded)
}

async fn derive_key(payload: &SyncPayload, password: &str) -> Result<AutoKey, String> {
    let payload = payload.clone();
    let password = Zeroizing::new(password.to_owned());
    tokio::task::spawn_blocking(move || {
        let (key, salt) = sync::session_key_for_payload(&payload, &password)?;
        Ok(AutoKey {
            key: Zeroizing::new(key),
            salt,
        })
    })
    .await
    .map_err(|_| "主密码派生任务已中断。")?
}

async fn decrypt(payload: SyncPayload, key: AutoKey) -> Result<ProtectedVault, String> {
    tokio::task::spawn_blocking(move || {
        let vault = ProtectedVault(sync::unpack_vault_with_key(&payload, &key.key)?);
        sync::validate_vault(&vault.0)?;
        Ok(vault)
    })
    .await
    .map_err(|_| "解密任务已中断。")?
}

async fn pack_password(
    vault: ProtectedVault,
    password: MasterPassword,
    version: u64,
) -> Result<SyncPayload, String> {
    tokio::task::spawn_blocking(move || sync::pack_vault(&vault.0, &password, version))
        .await
        .map_err(|_| "备份加密任务已中断。")?
}

async fn pack_with_key(
    vault: ProtectedVault,
    key: AutoKey,
    version: u64,
) -> Result<SyncPayload, String> {
    tokio::task::spawn_blocking(move || {
        sync::pack_vault_with_key(&vault.0, &key.key, &key.salt, version)
    })
    .await
    .map_err(|_| "备份加密任务已中断。")?
}
