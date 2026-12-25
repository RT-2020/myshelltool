//! 同步的写入与恢复。云端以 Git 提交为前提，本地以资产和加密凭据的快照为前提。
use super::*;
use myshelltool_core::{sync::SyncVaultData, ConnectionAssetStore};

const CHANGED: &str = "本机、账号或备份已变化，请重新拉取并核对差异";

fn binding(saved: &SyncState) -> Result<&str, String> {
    saved.gist_id.as_deref().ok_or_else(|| "未配置同步".into())
}

fn next_rev(payload: &SyncPayload) -> Result<u64, String> {
    payload
        .remote_rev
        .checked_add(1)
        .ok_or_else(|| "备份版本已达上限".into())
}

fn vault_for_push(state: &AppState, saved: &SyncState) -> Result<(SyncVaultData, String), String> {
    let _guard = local_guard(state)?;
    if saved.gist_id.is_some()
        && !state
            .asset_store_path
            .try_exists()
            .map_err(|_| "无法读取本机资产")?
    {
        return Err("本机资产文件缺失，请先核对云端备份，已停止推送".into());
    }
    let (mut assets, hash) = local_snapshot(state)?;
    let credentials = if saved.sync_credentials {
        let outcome = crate::sync_credentials::collect_sync_credentials(state, &assets.assets)?;
        let failures = outcome.failed.len() + outcome.missing.len();
        if failures > 0 {
            return Err(format!(
                "{failures} 项关联凭据缺失或不可读，已停止推送，请检查连接配置"
            ));
        }
        outcome.items
    } else {
        // 仅备份元数据时不要把本机凭据引用带到另一台电脑。
        strip_credential_refs(&mut assets);
        Vec::new()
    };
    let vault = SyncVaultData::new(assets, credentials);
    sync::validate_vault(&vault)?;
    Ok((vault, hash))
}

fn strip_credential_refs(store: &mut ConnectionAssetStore) {
    for asset in &mut store.assets {
        asset.credential_id = None;
        asset.passphrase_credential_id = None;
        asset.private_key_credential_id = None;
    }
}

fn local_version(state: &AppState) -> Result<(ConnectionAssetStore, String), String> {
    let _guard = local_guard(state)?;
    local_snapshot(state)
}

fn decrypt_vault(
    state: &AppState,
    saved: &SyncState,
    password: &str,
    payload: &SyncPayload,
) -> Result<SyncVaultData, String> {
    payload.validate_envelope()?;
    let mut vault = if !password.trim().is_empty() {
        sync::unpack_vault(payload, password)?
    } else if saved.auto_sync_enabled {
        let key = read_session_key(state)?.ok_or("本机免密密钥不可用，请重新输入主密码")?;
        sync::unpack_vault_with_key(payload, &key)?
    } else {
        return Err("请输入主密码".into());
    };
    sync::validate_vault(&vault)?;
    if vault.credentials.is_empty() {
        strip_credential_refs(&mut vault.assets_store);
    }
    Ok(vault)
}

/// 普通推送验证原备份，复用其 salt，避免一台机器手动推送后另一台的免密密钥失效。
fn pack_existing(
    state: &AppState,
    saved: &SyncState,
    password: &str,
    remote: &SyncPayload,
    vault: &SyncVaultData,
) -> Result<SyncPayload, String> {
    let (key, salt) = if !password.trim().is_empty() {
        sync::session_key_for_payload(remote, password)?
    } else if saved.auto_sync_enabled {
        read_session_key_material(state)?.ok_or("请重新启用免密同步")?
    } else {
        return Err("请输入主密码".into());
    };
    if myshelltool_core::crypto::salt_bytes(&remote.blob)? != salt {
        return Err("云端加密配置已变化，请用主密码重新拉取".into());
    }
    sync::unpack_vault_with_key(remote, &key)?;
    sync::pack_vault_with_key(vault, &key, &salt, next_rev(remote)?)
}

fn finish(
    state: &AppState,
    mut saved: SyncState,
    payload: &SyncPayload,
    revision: String,
    hash: String,
    password: &str,
) -> Result<(), String> {
    saved.record(payload, revision, hash, chrono::Utc::now().to_rfc3339());
    if password.trim().is_empty() {
        return save_sync_state(state, &saved);
    }
    let (key, salt) = sync::session_key_for_payload(payload, password)?;
    secret_store(state).with_rollback(&[SESSION_KEY_ID, RECOVERY_PASSWORD_ID], || {
        saved.auto_sync_enabled = store_session_key(state, &key, &salt).is_ok();
        if !saved.auto_sync_enabled {
            log::warn!("会话密钥写入失败，已切换为手动同步");
            delete_session_key(state)?;
        }
        drop_stale_recovery_password(state, password)?;
        save_sync_state(state, &saved)
    })
}

fn commit_restore(
    state: &AppState,
    saved: SyncState,
    before: &str,
    backup: RemoteBackup,
    vault: &SyncVaultData,
    password: &str,
) -> Result<String, String> {
    let json =
        serde_json::to_string_pretty(&vault.assets_store).map_err(|_| "无法序列化远端资产")?;
    let _guard = local_guard(state)?;
    if local_snapshot(state)?.1 != before {
        return Err(CHANGED.into());
    }
    sync::restore_vault(
        &state.asset_store_path,
        &secret_store(state),
        vault,
        |hash| {
            finish(
                state,
                saved,
                &backup.payload,
                backup.revision,
                hash,
                password,
            )
        },
    )?;
    Ok(json)
}

async fn publish(
    state: &AppState,
    saved: SyncState,
    pat: &str,
    remote: RemoteBackup,
    payload: SyncPayload,
    local_hash: String,
    password: &str,
) -> Result<(), String> {
    if local_version(state)?.1 != local_hash {
        return Err(CHANGED.into());
    }
    let revision = write_backup(pat, binding(&saved)?, remote, &payload).await?;
    let _guard = local_guard(state)?;
    // 保存提交所用的快照指纹。在途新增的本地修改仍会被识别为待推送。
    finish(state, saved, &payload, revision, local_hash, password).map_err(|_| {
        "云端已更新，但本机状态保存失败，请重新拉取核对。若刚改密，请使用新主密码".to_string()
    })
}

#[tauri::command]
pub async fn sync_setup(
    state: State<'_, AppState>,
    master_password: String,
    gist_id: Option<String>,
    confirm_restore: Option<String>,
) -> Result<SyncSetupResult, String> {
    let _write = state.sync_write_lock.lock().await;
    if master_password.trim().is_empty() {
        return Err("主密码不能为空".into());
    }
    let pat = read_github_pat(&state)?;
    let mut saved = load_sync_state(&state)?;
    if let Some(id) = &saved.gist_id {
        return Ok(SyncSetupResult::AlreadyConfigured {
            gist_id_masked: mask_gist_id(id),
        });
    }
    if let Some(id) = gist_id.filter(|s| !s.trim().is_empty()) {
        let (local, before) = local_version(&state)?;
        let remote = read_backup(&pat, &id).await?;
        let vault = decrypt_vault(&state, &saved, &master_password, &remote.payload)?;
        saved.gist_id = Some(id);
        let token = saved.review_id(&before, &remote.revision, &remote.payload, &pat)?;
        if let Some(proof) = confirm_restore {
            if proof != token {
                return Err(CHANGED.into());
            }
        } else if !local.assets.is_empty() || !local.groups.is_empty() {
            return Ok(SyncSetupResult::ConfirmRestore {
                token,
                assets: local.assets.len(),
                groups: local.groups.len(),
            });
        }
        let assets_json = commit_restore(&state, saved, &before, remote, &vault, &master_password)?;
        Ok(SyncSetupResult::PulledRemote { assets_json })
    } else {
        if confirm_restore.is_some() {
            return Err(CHANGED.into());
        }
        let (vault, hash) = vault_for_push(&state, &saved)?;
        let payload = sync::pack_vault(&vault, &master_password, 1)?;
        let content = serde_json::to_string(&payload).map_err(|_| "无法序列化备份")?;
        let (id, _) = gist_create(&pat, &content).await?;
        let remote = read_backup(&pat, &id)
            .await
            .map_err(|_| "备份已创建但无法确认，请从已有备份列表核对")?;
        if remote.content != content {
            return Err("新建备份内容不一致，请核对备份列表".into());
        }
        saved.gist_id = Some(id.clone());
        let _guard = local_guard(&state)?;
        finish(
            &state,
            saved,
            &payload,
            remote.revision,
            hash,
            &master_password,
        )?;
        Ok(SyncSetupResult::Created {
            gist_id_masked: mask_gist_id(&id),
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncPushResult {
    pub success: bool,
    pub message: String,
    pub new_rev: Option<u64>,
}

#[tauri::command]
pub async fn sync_push(
    state: State<'_, AppState>,
    master_password: String,
) -> Result<SyncPushResult, String> {
    let _write = state.sync_write_lock.lock().await;
    let saved = load_sync_state(&state)?;
    let pat = read_github_pat(&state)?;
    let remote = read_backup(&pat, binding(&saved)?).await?;
    saved.check_write_base(&remote.payload, &remote.revision)?;
    let (vault, hash) = vault_for_push(&state, &saved)?;
    let payload = pack_existing(&state, &saved, &master_password, &remote.payload, &vault)?;
    let rev = payload.remote_rev;
    publish(&state, saved, &pat, remote, payload, hash, &master_password).await?;
    Ok(SyncPushResult {
        success: true,
        message: format!("已推送（版本 {rev}）"),
        new_rev: Some(rev),
    })
}

/// sync_pull 返回结果（含冲突决策）。
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "decision")]
pub enum SyncPullResult {
    /// 无需操作（双方都没变）。
    NoChange,
    /// 落盘完成后才返回。保留旧客户端读取的 credentials_failed，失败走 Err 和回滚。
    Pulled {
        assets_json: String,
        new_rev: u64,
        #[serde(default)]
        credentials_failed: usize,
    },
    /// 本地比远端新，建议 push 而非 pull。
    LocalNewer,
    /// 冲突：双方都变了。返回本地+远端资产 JSON，前端弹窗让用户选。
    Conflict {
        local_json: String,
        remote_json: String,
        remote_rev: u64,
        revision: String,
        conflict_id: String,
    },
}

/// 调用方持有本机写锁。旧版无指纹时逐项核对。明确缺失的凭据可由用户确认恢复，
/// 推送和「保留本机」仍必须通过 vault_for_push 的完整性检查。
fn review_local_for_pull(
    state: &AppState,
    saved: &SyncState,
    local: &ConnectionAssetStore,
    remote: &SyncVaultData,
    legacy: bool,
) -> Result<SyncDecision, String> {
    if !state
        .asset_store_path
        .try_exists()
        .map_err(|_| "无法检查本机资产")?
    {
        return Ok(SyncDecision::Conflict);
    }
    let mut items = if saved.sync_credentials {
        let found = crate::sync_credentials::collect_sync_credentials(state, &local.assets)?;
        if !found.failed.is_empty() {
            return Err("本机关联凭据不可读，请检查凭据存储后重新拉取".into());
        }
        if !found.missing.is_empty() {
            return Ok(SyncDecision::Conflict);
        }
        found.items
    } else {
        Vec::new()
    };
    if !legacy {
        return Ok(SyncDecision::PushLocal);
    }
    items.sort_by(|a, b| a.id.cmp(&b.id));
    let mut expected: Vec<_> = remote.credentials.iter().collect();
    expected.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(if items.iter().eq(expected) {
        SyncDecision::NoChange
    } else {
        SyncDecision::Conflict
    })
}

#[tauri::command]
pub async fn sync_pull(
    state: State<'_, AppState>,
    master_password: String,
) -> Result<SyncPullResult, String> {
    let _write = state.sync_write_lock.lock().await;
    let saved = load_sync_state(&state)?;
    let pat = read_github_pat(&state)?;
    let (local, before) = local_version(&state)?;
    let remote = read_backup(&pat, binding(&saved)?).await?;
    let vault = decrypt_vault(&state, &saved, &master_password, &remote.payload)?;
    let dirty = saved.last_synced_local_hash.as_ref() != Some(&before);
    let rev = remote.payload.remote_rev;
    let mut decision = sync::decide(dirty, Some(&remote.payload), &saved);
    if saved.local_rev == Some(rev) && saved.last_synced_revision.as_ref() != Some(&remote.revision)
    {
        decision = SyncDecision::Conflict;
    }
    // 提交恢复时在写锁内复核。只返回结论时也必须确认网络等待期间没有其他窗口写入。
    if decision != SyncDecision::PullRemote {
        let _guard = local_guard(&state)?;
        let legacy = saved.local_rev == Some(rev)
            && saved.last_synced_payload_hash.is_none()
            && local == vault.assets_store;
        if legacy || decision == SyncDecision::PushLocal {
            decision = review_local_for_pull(&state, &saved, &local, &vault, legacy)?;
        }
        // 读取旧格式凭据时可能完成本机懒迁移，不能继续用迁移前的指纹。
        if local_snapshot(&state)?.1 != before {
            return Err(CHANGED.into());
        }
        if legacy && decision == SyncDecision::NoChange {
            finish(
                &state,
                saved,
                &remote.payload,
                remote.revision,
                before,
                &master_password,
            )?;
            return Ok(SyncPullResult::NoChange);
        }
    }
    match decision {
        SyncDecision::NoChange => Ok(SyncPullResult::NoChange),
        SyncDecision::PushLocal => Ok(SyncPullResult::LocalNewer),
        SyncDecision::Conflict => Ok(SyncPullResult::Conflict {
            local_json: serde_json::to_string(&local).map_err(|_| "本机资产序列化失败")?,
            remote_json: serde_json::to_string(&vault.assets_store)
                .map_err(|_| "云端资产序列化失败")?,
            remote_rev: rev,
            revision: remote.revision.clone(),
            conflict_id: saved.review_id(&before, &remote.revision, &remote.payload, &pat)?,
        }),
        SyncDecision::PullRemote => {
            let assets_json =
                commit_restore(&state, saved, &before, remote, &vault, &master_password)?;
            Ok(SyncPullResult::Pulled {
                assets_json,
                new_rev: rev,
                credentials_failed: 0,
            })
        }
    }
}

#[tauri::command]
pub async fn sync_resolve_conflict(
    state: State<'_, AppState>,
    master_password: String,
    choice: String,
    conflict_id: Option<String>,
) -> Result<(), String> {
    let _write = state.sync_write_lock.lock().await;
    let proof = conflict_id.ok_or(CHANGED)?;
    let saved = load_sync_state(&state)?;
    let pat = read_github_pat(&state)?;
    let (_, before) = local_version(&state)?;
    let remote = read_backup(&pat, binding(&saved)?).await?;
    if saved.review_id(&before, &remote.revision, &remote.payload, &pat)? != proof {
        return Err(CHANGED.into());
    }
    match choice.as_str() {
        "local" => {
            let (vault, hash) = vault_for_push(&state, &saved)?;
            if hash != before {
                return Err(CHANGED.into());
            }
            let payload = pack_existing(&state, &saved, &master_password, &remote.payload, &vault)?;
            publish(&state, saved, &pat, remote, payload, hash, &master_password).await
        }
        "remote" => {
            let vault = decrypt_vault(&state, &saved, &master_password, &remote.payload)?;
            commit_restore(&state, saved, &before, remote, &vault, &master_password)?;
            Ok(())
        }
        _ => Err("请选择要保留的内容".into()),
    }
}

#[tauri::command]
pub async fn sync_reset_master_password(
    state: State<'_, AppState>,
    old_password: String,
    new_password: String,
) -> Result<(), String> {
    let _write = state.sync_write_lock.lock().await;
    if old_password.trim().is_empty() || new_password.trim().is_empty() {
        return Err("主密码不能为空".into());
    }
    let saved = load_sync_state(&state)?;
    let pat = read_github_pat(&state)?;
    let remote = read_backup(&pat, binding(&saved)?).await?;
    saved.check_write_base(&remote.payload, &remote.revision)?;
    let vault = decrypt_vault(&state, &saved, &old_password, &remote.payload)?;
    let payload = sync::pack_vault(&vault, &new_password, next_rev(&remote.payload)?)?;
    let revision = write_backup(&pat, binding(&saved)?, remote, &payload).await?;
    // 改密只重新加密云端内容，不能抹平尚未推送的本机改动或擅自开启免密。
    let _guard = local_guard(&state)?;
    let automatic = saved.auto_sync_enabled;
    let mut updated = saved;
    updated.local_rev = Some(payload.remote_rev);
    updated.last_synced_payload_hash = Some(payload.content_hash());
    updated.last_synced_revision = Some(revision);
    secret_store(&state)
        .with_rollback(&[SESSION_KEY_ID, RECOVERY_PASSWORD_ID], || {
            if automatic {
                let (key, salt) = sync::session_key_for_payload(&payload, &new_password)?;
                store_session_key(&state, &key, &salt)?;
            }
            drop_stale_recovery_password(&state, &new_password)?;
            save_sync_state(&state, &updated)
        })
        .map_err(|_| "云端密码已更新，本机状态未更新。请用新主密码重新拉取".into())
}

#[tauri::command]
pub async fn sync_clear(state: State<'_, AppState>) -> Result<(), String> {
    let _write = state.sync_write_lock.lock().await;
    let _guard = local_guard(&state)?;
    let store = secret_store(&state);
    store.with_rollback(&[SESSION_KEY_ID], || {
        delete_session_key(&state)?;
        match std::fs::remove_file(sync_state_path(&state)?) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err("无法清空本机同步配置".into()),
        }
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct AutoSyncResult {
    pub enabled: bool,
    pub message: String,
}

#[tauri::command]
pub async fn sync_enable_auto_sync(
    state: State<'_, AppState>,
    master_password: String,
) -> Result<AutoSyncResult, String> {
    let _write = state.sync_write_lock.lock().await;
    if master_password.trim().is_empty() {
        return Err("主密码不能为空".into());
    }
    let mut saved = load_sync_state(&state)?;
    let remote = read_backup(&read_github_pat(&state)?, binding(&saved)?).await?;
    decrypt_vault(&state, &saved, &master_password, &remote.payload)?;
    let (key, salt) = sync::session_key_for_payload(&remote.payload, &master_password)?;
    let _guard = local_guard(&state)?;
    secret_store(&state).with_rollback(&[SESSION_KEY_ID], || {
        store_session_key(&state, &key, &salt)?;
        saved.auto_sync_enabled = true;
        save_sync_state(&state, &saved)
    })?;
    Ok(AutoSyncResult {
        enabled: true,
        message: "自动同步已启用".into(),
    })
}

#[tauri::command]
pub async fn sync_disable_auto_sync(state: State<'_, AppState>) -> Result<AutoSyncResult, String> {
    let _write = state.sync_write_lock.lock().await;
    let _guard = local_guard(&state)?;
    let mut saved = load_sync_state(&state)?;
    secret_store(&state).with_rollback(&[SESSION_KEY_ID], || {
        delete_session_key(&state)?;
        saved.auto_sync_enabled = false;
        save_sync_state(&state, &saved)
    })?;
    Ok(AutoSyncResult {
        enabled: false,
        message: "自动同步已关闭".into(),
    })
}
