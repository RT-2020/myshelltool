use super::*;
use myshelltool_core::{
    sync::{SyncCredentialItem, SyncVaultData},
    ConnectionAssetStore,
};
use std::os::windows::fs::OpenOptionsExt;

fn synthetic() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn sample(name: &str) -> SyncVaultData {
    let assets: ConnectionAssetStore = serde_json::from_value(serde_json::json!({
        "groups": ["fixtures",name],
        "assets": [{
            "id":"fixture", "name":name, "host":"localhost", "port":22,
            "username":"qa", "group":"fixtures", "status":"Idle", "auth_method":"Password",
            "last_connected":"", "tags":[], "credential_id":"fixture:password",
            "private_key_credential_id":"fixture:private_key"
        }]
    }))
    .unwrap();
    SyncVaultData::new(
        assets,
        ["fixture:password", "fixture:private_key"]
            .into_iter()
            .map(|id| SyncCredentialItem {
                id: id.into(),
                secret: synthetic(),
            })
            .collect(),
    )
}

fn remote(vault: &SyncVaultData, pw: &str, rev: u64) -> RemoteBackup {
    let payload = sync::pack_vault(vault, pw, rev).unwrap();
    RemoteBackup {
        content: serde_json::to_string(&payload).unwrap(),
        payload,
        revision: synthetic(),
    }
}

fn seed(state: &AppState, vault: &SyncVaultData) {
    myshelltool_core::save_connection_asset_store(&state.asset_store_path, &vault.assets_store)
        .unwrap();
    for item in &vault.credentials {
        secret_store(state).save(&item.id, &item.secret).unwrap();
    }
}

fn assert_matches(state: &AppState, v: &SyncVaultData) {
    assert_eq!(local_snapshot(state).unwrap().0, v.assets_store);
    for c in &v.credentials {
        assert!(secret_store(state).read(&c.id).unwrap().as_ref() == Some(&c.secret));
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Flow {
    Setup,
    Pull,
    Resolve,
}

#[test]
fn asset_changes_rollback_credentials_when_windows_denies_replacement() {
    use myshelltool_core::asset_edit::{self, AssetEdit};
    let root = tempfile::tempdir().unwrap();
    let app = make_instance(root.path().to_owned());
    let s = app.state::<AppState>();
    let old = sample("original");
    seed(&s, &old);
    let path = &s.asset_store_path;
    let secrets = secret_store(&s);
    let original = &old.assets_store.assets[0];
    let original_bytes = std::fs::read(path).unwrap();
    let before = local_snapshot(&s).unwrap();
    let mut changed = original.clone();
    changed.name = "edited".into();
    let generated = synthetic();
    let edit = || -> AssetEdit {
        serde_json::from_value(serde_json::json!({
            "previous": original,
            "credentials": {
                "password": generated,
                "clearPrivateKey": true,
                "passphrase": synthetic(),
            }
        }))
        .unwrap()
    };
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1 | 2)
        .open(path)
        .unwrap();
    assert!(asset_edit::save(path, &secrets, changed.clone(), edit()).is_err());
    assert_eq!(local_snapshot(&s).unwrap(), before);
    assert_matches(&s, &old);
    assert!(!secrets.get_status("fixture:passphrase").unwrap().exists);
    assert!(asset_edit::delete(path, &secrets, &original.id, original).is_err());
    assert_eq!(std::fs::read(path).unwrap(), original_bytes);
    assert_eq!(local_snapshot(&s).unwrap(), before);
    assert_matches(&s, &old);
    drop(lock);
    let saved = asset_edit::save(path, &secrets, changed, edit()).unwrap();
    assert!(secrets.read("fixture:password").unwrap().as_ref() == Some(&generated));
    assert!(secrets.get_status("fixture:passphrase").unwrap().exists);
    assert!(!secrets.get_status("fixture:private_key").unwrap().exists);
    assert!(saved.assets[0].private_key_credential_id.is_none());
    assert!(!std::fs::read_to_string(path).unwrap().contains(&generated));
    assert!(asset_edit::delete(path, &secrets, &original.id, original).is_err());
    assert_eq!(local_snapshot(&s).unwrap().0, saved);
    let cleared = asset_edit::delete(path, &secrets, &original.id, &saved.assets[0]).unwrap();
    assert!(cleared.assets.is_empty());
    assert_eq!(cleared.groups, old.assets_store.groups);
    assert!(secrets.list().unwrap().is_empty());
}

#[tokio::test]
async fn another_window_can_edit_during_push_but_password_reset_waits_for_commit() {
    use myshelltool_core::asset_edit::{self, AssetEdit, CredentialChanges};
    let _guard = SCENARIO.lock().await;
    *CLOUD.lock().unwrap() = Remote::default();
    let root = tempfile::tempdir().unwrap();
    let app = make_instance(root.path().join("shared"));
    let s = app.state::<AppState>();
    let password = synthetic();
    let new_password = synthetic();
    let staged = sample("staged");
    seed(&s, &sample("initial"));
    sync_setup(s.clone(), password.clone(), None, None)
        .await
        .unwrap();
    seed(&s, &staged);
    let mut pending = staged.clone();
    pending.assets_store.assets[0].name = "newer".into();
    pending.credentials[0].secret = synthetic();
    let (started, entered) = tokio::sync::oneshot::channel();
    let (resume, released) = tokio::sync::oneshot::channel();
    CLOUD.lock().unwrap().pause_commit = Some((started, released));
    let concurrent = async {
        entered.await.unwrap();
        {
            // 另一窗口可以立即写入本机，不必等网络回执。
            let _local = s
                .local_write_lock
                .try_lock()
                .expect("本机写锁不能跨网络持有");
            let change = AssetEdit {
                previous: Some(staged.assets_store.assets[0].clone()),
                credentials: CredentialChanges {
                    password: Some(pending.credentials[0].secret.clone()),
                    ..Default::default()
                },
            };
            asset_edit::save(
                &s.asset_store_path,
                &secret_store(&s),
                pending.assets_store.assets[0].clone(),
                change,
            )
            .unwrap();
        }
        let reset = sync_reset_master_password(s.clone(), password.clone(), new_password.clone());
        tokio::pin!(reset);
        // 确保改密命令实际被轮询过一次，避免靠调度顺序或 sleep 假设竞争已发生。
        tokio::select! {
            biased;
            _ = &mut reset => panic!("推送在途时不应完成改密"),
            _ = std::future::ready(()) => {}
        }
        assert_eq!(CLOUD.lock().unwrap().writes, 0);
        resume.send(()).unwrap();
        reset.await.unwrap();
    };
    let (push, ()) = tokio::join!(sync_push(s.clone(), String::new()), concurrent);
    assert_eq!(push.unwrap().new_rev, Some(2));
    assert_eq!(CLOUD.lock().unwrap().writes, 2);
    let after_reset = read_backup("", "fixture").await.unwrap();
    assert_eq!(after_reset.payload.remote_rev, 3);
    assert!(sync::unpack_vault(&after_reset.payload, &password).is_err());
    let mut stored = sync::unpack_vault(&after_reset.payload, &new_password).unwrap();
    stored.credentials.sort_by(|a, b| a.id.cmp(&b.id));
    assert!(stored == staged);
    assert_matches(&s, &pending);
    assert_ne!(
        load_sync_state(&s).unwrap().last_synced_local_hash,
        Some(local_snapshot(&s).unwrap().1)
    );
    assert!(matches!(
        sync_pull(s.clone(), String::new()).await,
        Ok(SyncPullResult::LocalNewer)
    ));
    assert_eq!(
        sync_push(s.clone(), String::new()).await.unwrap().new_rev,
        Some(4)
    );
    let fresh = make_instance(root.path().join("fresh"));
    let b = fresh.state::<AppState>();
    apply(b.clone(), Flow::Setup, &new_password, None)
        .await
        .unwrap();
    assert_matches(&b, &pending);
    assert_eq!(load_sync_state(&b).unwrap().local_rev, Some(4));
}

#[tokio::test]
async fn missing_local_secret_requires_review_and_only_remote_can_restore_it() {
    let _guard = SCENARIO.lock().await;
    let pw = synthetic();
    let v = sample("same-assets");
    let head = remote(&v, &pw, 1);
    for legacy in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let app = make_instance(root.path().to_owned());
        let s = app.state::<AppState>();
        seed(&s, &v);
        *CLOUD.lock().unwrap() = Remote {
            head: Some(head.clone()),
            ..Default::default()
        };
        let mut saved = SyncState {
            gist_id: Some("fixture".into()),
            local_rev: Some(1),
            ..Default::default()
        };
        if !legacy {
            saved.record(
                &head.payload,
                head.revision.clone(),
                local_snapshot(&s).unwrap().1,
                "previous".into(),
            );
        }
        save_sync_state(&s, &saved).unwrap();
        secret_store(&s).delete("fixture:private_key").unwrap();
        let before = std::fs::read(sync_state_path(&s).unwrap()).unwrap();
        let token = proof(s.clone(), Flow::Resolve, &pw).await;
        assert!(sync_push(s.clone(), pw.clone()).await.is_err());
        assert!(
            sync_resolve_conflict(s.clone(), pw.clone(), "local".into(), token.clone())
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(sync_state_path(&s).unwrap()).unwrap(), before);
        assert!(secret_store(&s)
            .read("fixture:private_key")
            .unwrap()
            .is_none());
        apply(s.clone(), Flow::Resolve, &pw, token).await.unwrap();
        assert_matches(&s, &v);
        assert_eq!(CLOUD.lock().unwrap().writes, 0);
        assert!(matches!(
            sync_pull(s.clone(), String::new()).await,
            Ok(SyncPullResult::NoChange)
        ));
    }
}

#[tokio::test]
async fn legacy_baseline_requires_matching_readable_credentials() {
    let _guard = SCENARIO.lock().await;
    let root = tempfile::tempdir().unwrap();
    let app = make_instance(root.path().to_owned());
    let s = app.state::<AppState>();
    let pw = synthetic();
    let mut v = sample("legacy");
    seed(&s, &v);
    v.credentials.reverse();
    let head = remote(&v, &pw, 1);
    *CLOUD.lock().unwrap() = Remote {
        head: Some(head.clone()),
        ..Default::default()
    };
    let saved = SyncState {
        gist_id: Some("fixture".into()),
        local_rev: Some(1),
        ..Default::default()
    };
    save_sync_state(&s, &saved).unwrap();
    let store = secret_store(&s);
    let path = s
        .secret_store_dir
        .join(store.get_status("fixture:password").unwrap().id);
    let broken = b"DPAPI1invalid";
    std::fs::write(&path, broken).unwrap();
    assert!(sync_pull(s.clone(), pw.clone()).await.is_err());
    assert!(std::fs::read(&path).unwrap() == broken);
    store.save("fixture:password", &synthetic()).unwrap();
    assert!(matches!(
        sync_pull(s.clone(), pw.clone()).await,
        Ok(SyncPullResult::Conflict { .. })
    ));
    assert!(load_sync_state(&s)
        .unwrap()
        .last_synced_payload_hash
        .is_none());
    seed(&s, &v);
    assert!(matches!(
        sync_pull(s.clone(), pw).await,
        Ok(SyncPullResult::NoChange)
    ));
    let current = load_sync_state(&s).unwrap();
    current
        .check_write_base(&head.payload, &head.revision)
        .unwrap();
    assert_eq!(
        current.last_synced_local_hash,
        Some(local_snapshot(&s).unwrap().1)
    );
    assert_eq!(CLOUD.lock().unwrap().writes, 0);
}

#[tokio::test]
async fn pull_rejects_a_local_edit_while_awaiting_remote_even_without_a_write() {
    let _guard = SCENARIO.lock().await;
    let pw = synthetic();
    let v = sample("initial");
    let head = remote(&v, &pw, 1);
    for dirty in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let app = make_instance(root.path().to_owned());
        let s = app.state::<AppState>();
        seed(&s, &v);
        let mut saved = SyncState {
            gist_id: Some("fixture".into()),
            ..Default::default()
        };
        saved.record(
            &head.payload,
            head.revision.clone(),
            local_snapshot(&s).unwrap().1,
            "previous".into(),
        );
        save_sync_state(&s, &saved).unwrap();
        if dirty {
            seed(&s, &sample("pending"));
        }
        let path = s.asset_store_path.clone();
        let mut edited = local_snapshot(&s).unwrap().0;
        edited.groups.push("another-window".into());
        let updated = edited.clone();
        *CLOUD.lock().unwrap() = Remote {
            head: Some(head.clone()),
            during_read: Some(Box::new(move || {
                myshelltool_core::save_connection_asset_store(path, &updated).unwrap();
            })),
            ..Default::default()
        };
        assert!(sync_pull(s.clone(), pw.clone()).await.is_err());
        assert_eq!(local_snapshot(&s).unwrap().0, edited);
        assert_eq!(
            load_sync_state(&s).unwrap().last_synced_at.as_deref(),
            Some("previous")
        );
        assert!(matches!(
            sync_pull(s.clone(), pw.clone()).await,
            Ok(SyncPullResult::LocalNewer)
        ));
    }
}

async fn proof(s: State<'_, AppState>, flow: Flow, pw: &str) -> Option<String> {
    match flow {
        Flow::Setup => match sync_setup(s, pw.into(), Some("fixture".into()), None)
            .await
            .unwrap()
        {
            SyncSetupResult::ConfirmRestore { token, .. } => Some(token),
            _ => panic!("existing assets require confirmation"),
        },
        Flow::Resolve => match sync_pull(s, pw.into()).await.unwrap() {
            SyncPullResult::Conflict { conflict_id, .. } => Some(conflict_id),
            _ => panic!("expected conflict"),
        },
        Flow::Pull => None,
    }
}

async fn apply(
    s: State<'_, AppState>,
    flow: Flow,
    pw: &str,
    token: Option<String>,
) -> Result<(), String> {
    match flow {
        Flow::Setup => sync_setup(s, pw.into(), Some("fixture".into()), token)
            .await
            .map(|r| assert!(matches!(r, SyncSetupResult::PulledRemote { .. }))),
        Flow::Pull => sync_pull(s, pw.into())
            .await
            .map(|r| assert!(matches!(r, SyncPullResult::Pulled { .. }))),
        Flow::Resolve => sync_resolve_conflict(s, pw.into(), "remote".into(), token).await,
    }
}

#[tokio::test]
async fn failed_writes_preserve_complete_snapshot_then_retry() {
    let _guard = SCENARIO.lock().await;
    let pw = synthetic();
    let old = sample("previous");
    let new = sample("incoming");
    let head = remote(&new, &pw, 2);
    *CLOUD.lock().unwrap() = Remote {
        head: Some(head),
        ..Default::default()
    };
    for flow in [Flow::Setup, Flow::Pull, Flow::Resolve] {
        for fail in ["credential", "assets", "state"] {
            let root = tempfile::tempdir().unwrap();
            let app = make_instance(root.path().to_owned());
            let s = app.state::<AppState>();
            seed(&s, &old);
            let state_path = sync_state_path(&s).unwrap();
            let base = SyncState {
                gist_id: (flow != Flow::Setup).then(|| "fixture".into()),
                local_rev: (flow != Flow::Setup).then_some(1),
                last_synced_at: Some("2026-01-01T00:00:00Z".into()),
                last_synced_local_hash: Some(if flow == Flow::Resolve {
                    "unsent".into()
                } else {
                    local_snapshot(&s).unwrap().1
                }),
                ..Default::default()
            };
            save_sync_state(&s, &base).unwrap();
            let before = std::fs::read(&state_path).unwrap();
            let original = local_snapshot(&s).unwrap().1;
            let token = proof(s.clone(), flow, &pw).await;
            let target = match fail {
                "assets" => s.asset_store_path.clone(),
                "state" => state_path.clone(),
                _ => s.secret_store_dir.join(
                    secret_store(&s)
                        .get_status("fixture:private_key")
                        .unwrap()
                        .id,
                ),
            };
            // 允许读取，但不授予 FILE_SHARE_DELETE，使文件替换确实失败。
            let lock = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1 | 2)
                .open(target)
                .unwrap();
            let outcome = apply(s.clone(), flow, &pw, token.clone()).await;
            assert!(outcome.is_err(), "{flow:?} {fail} must reject");
            drop(lock);
            assert_eq!(std::fs::read(&state_path).unwrap(), before);
            assert_eq!(local_snapshot(&s).unwrap().1, original);
            assert_matches(&s, &old);
            assert!(read_session_key(&s).unwrap().is_none());
            apply(s.clone(), flow, &pw, token).await.unwrap();
            assert_matches(&s, &new);
            assert_eq!(load_sync_state(&s).unwrap().local_rev, Some(2));
        }
    }
}

#[tokio::test]
async fn generated_password_fresh_restore_and_restart() {
    let _guard = SCENARIO.lock().await;
    *CLOUD.lock().unwrap() = Remote::default();
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("source");
    let v = sample("generated");
    let pw = {
        let app = make_instance(src.clone());
        let a = app.state::<AppState>();
        seed(&a, &v);
        let pw = sync_generate_recovery_password(a.clone()).await.unwrap();
        sync_setup(a.clone(), pw.clone(), None, None).await.unwrap();
        assert!(
            sync_reveal_recovery_password(a.clone())
                .await
                .unwrap()
                .as_ref()
                == Some(&pw)
        );
        pw
    };
    let changed = sample("restart");
    let restarted = make_instance(src);
    let a = restarted.state::<AppState>();
    assert!(load_sync_state(&a).unwrap().auto_sync_enabled);
    seed(&a, &changed);
    sync_push(a.clone(), String::new()).await.unwrap();
    let empty = make_instance(root.path().join("fresh"));
    let b = empty.state::<AppState>();
    assert!(read_session_key(&b).unwrap().is_none());
    let attempt = sync_setup(b.clone(), synthetic(), Some("fixture".into()), None).await;
    assert!(attempt.is_err());
    assert!(!b.asset_store_path.exists() && !b.secret_store_dir.exists());
    apply(b.clone(), Flow::Setup, &pw, None).await.unwrap();
    assert_matches(&b, &changed);
    assert!(sync_reveal_recovery_password(b.clone())
        .await
        .unwrap()
        .is_none());
    assert_eq!(load_sync_state(&b).unwrap().local_rev, Some(2));
}

#[tokio::test]
async fn a_concurrent_commit_wins_over_each_write_path() {
    let _guard = SCENARIO.lock().await;
    for op in ["manual", "automatic", "resolve", "reset"] {
        *CLOUD.lock().unwrap() = Remote::default();
        let root = tempfile::tempdir().unwrap();
        let app = make_instance(root.path().to_owned());
        let s = app.state::<AppState>();
        let pw = synthetic();
        seed(&s, &sample("start"));
        sync_setup(s.clone(), pw.clone(), None, None).await.unwrap();
        let pending = sample("pending");
        seed(&s, &pending);
        let state_path = sync_state_path(&s).unwrap();
        let before = std::fs::read(&state_path).unwrap();
        let token = if op == "resolve" {
            CLOUD.lock().unwrap().head = Some(remote(&sample("conflict"), &pw, 2));
            proof(s.clone(), Flow::Resolve, &pw).await
        } else {
            None
        };
        let winner = sample("winner");
        let competitive = remote(&winner, &pw, if op == "resolve" { 3 } else { 2 });
        CLOUD.lock().unwrap().competing = Some(competitive.clone());
        let denied = match op {
            "manual" => sync_push(s.clone(), pw.clone()).await.is_err(),
            "automatic" => sync_push(s.clone(), String::new()).await.is_err(),
            "resolve" => sync_resolve_conflict(s.clone(), pw.clone(), "local".into(), token)
                .await
                .is_err(),
            "reset" => sync_reset_master_password(s.clone(), pw.clone(), synthetic())
                .await
                .is_err(),
            _ => unreachable!(),
        };
        assert!(denied);
        let actual = read_backup("", "fixture").await.unwrap();
        assert_eq!(actual.revision, competitive.revision);
        assert!(sync::unpack_vault(&actual.payload, &pw).unwrap() == winner);
        assert_matches(&s, &pending);
        assert_eq!(std::fs::read(&state_path).unwrap(), before);
        assert_eq!(CLOUD.lock().unwrap().writes, 0);
    }
}

#[tokio::test]
async fn password_reset_with_incomplete_confirmation_can_be_reconciled_without_losing_local_changes(
) {
    let _guard = SCENARIO.lock().await;
    for lose_response in [false, true] {
        *CLOUD.lock().unwrap() = Remote::default();
        let root = tempfile::tempdir().unwrap();
        let app = make_instance(root.path().to_owned());
        let client = app.state::<AppState>();
        let original = sample("already-synced");
        seed(&client, &original);
        let old_password = sync_generate_recovery_password(client.clone())
            .await
            .unwrap();
        let new_password = synthetic();
        sync_setup(client.clone(), old_password.clone(), None, None)
            .await
            .unwrap();

        let pending = sample("pending-local-edit");
        seed(&client, &pending);
        let config = sync_state_path(&client).unwrap();
        let before = std::fs::read(&config).unwrap();
        let previous_session_key = read_session_key_material(&client).unwrap();
        let lock = if lose_response {
            CLOUD.lock().unwrap().lose_response = true;
            None
        } else {
            // Windows allows reading the state but denies replacing it.
            Some(
                std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(1 | 2)
                    .open(&config)
                    .unwrap(),
            )
        };
        let error =
            sync_reset_master_password(client.clone(), old_password.clone(), new_password.clone())
                .await
                .unwrap_err();
        assert!(if lose_response {
            error == "unknown"
        } else {
            error.contains("云端密码已更新，本机状态未更新")
        });
        assert_eq!(std::fs::read(&config).unwrap(), before);
        assert!(read_session_key_material(&client).unwrap() == previous_session_key);
        assert_matches(&client, &pending);
        let reset = read_backup("", "fixture").await.unwrap();
        assert_eq!(reset.payload.remote_rev, 2);
        assert!(sync::unpack_vault(&reset.payload, &old_password).is_err());
        let mut stored = sync::unpack_vault(&reset.payload, &new_password).unwrap();
        stored.credentials.sort_by(|a, b| a.id.cmp(&b.id));
        assert!(stored == original);
        drop(lock);
        CLOUD.lock().unwrap().lose_response = false;

        assert!(
            sync_reset_master_password(client.clone(), old_password, synthetic())
                .await
                .is_err()
        );
        assert!(sync_push(client.clone(), String::new()).await.is_err());
        assert_eq!(CLOUD.lock().unwrap().writes, 1);
        let conflict = proof(client.clone(), Flow::Resolve, &new_password).await;
        sync_resolve_conflict(
            client.clone(),
            new_password.clone(),
            "local".into(),
            conflict,
        )
        .await
        .unwrap();
        assert_matches(&client, &pending);
        assert!(sync_reveal_recovery_password(client.clone())
            .await
            .unwrap()
            .is_none());
        let recovered = read_backup("", "fixture").await.unwrap();
        let mut stored = sync::unpack_vault(&recovered.payload, &new_password).unwrap();
        stored.credentials.sort_by(|a, b| a.id.cmp(&b.id));
        assert!(stored == pending);
        assert_eq!(recovered.payload.remote_rev, 3);
        let state = load_sync_state(&client).unwrap();
        assert_eq!(state.local_rev, Some(3));
        assert_eq!(
            state.last_synced_revision.as_deref(),
            Some(recovered.revision.as_str())
        );
        let (active_key, _) = read_session_key_material(&client).unwrap().unwrap();
        assert!(sync::unpack_vault_with_key(&recovered.payload, &active_key).is_ok());
    }
}

#[tokio::test]
async fn review_is_invalidated_by_credentials_binding_or_same_revision_change() {
    let _guard = SCENARIO.lock().await;
    for change in [
        "credential",
        "binding",
        "same-rev-content",
        "same-content-revision",
    ] {
        let root = tempfile::tempdir().unwrap();
        let app = make_instance(root.path().to_owned());
        let client = app.state::<AppState>();
        let pw = synthetic();
        seed(&client, &sample("local"));
        let mut saved = SyncState {
            gist_id: Some("fixture".into()),
            local_rev: Some(1),
            ..Default::default()
        };
        save_sync_state(&client, &saved).unwrap();
        *CLOUD.lock().unwrap() = Remote {
            head: Some(remote(&sample("remote"), &pw, 2)),
            ..Default::default()
        };
        let review = proof(client.clone(), Flow::Resolve, &pw).await;
        match change {
            "credential" => secret_store(&client)
                .save("fixture:password", &synthetic())
                .unwrap(),
            "binding" => {
                // 两个不同的绑定返回同一份云端内容，单独验证绑定也在校验范围内。
                saved.gist_id = Some("other".into());
                save_sync_state(&client, &saved).unwrap();
            }
            "same-rev-content" => {
                let mut cloud = CLOUD.lock().unwrap();
                let h = cloud.head.as_mut().unwrap();
                let changed = remote(&sample("changed"), &pw, 2);
                h.payload = changed.payload;
                h.content = changed.content;
            }
            "same-content-revision" => {
                CLOUD.lock().unwrap().head.as_mut().unwrap().revision = synthetic()
            }
            _ => unreachable!(),
        }
        let original = local_snapshot(&client).unwrap();
        let before = std::fs::read(sync_state_path(&client).unwrap()).unwrap();
        let current = read_backup("", "fixture").await.unwrap();
        for choice in ["local", "remote"] {
            let result =
                sync_resolve_conflict(client.clone(), pw.clone(), choice.into(), review.clone())
                    .await;
            assert!(result.is_err(), "{change}/{choice}");
            assert_eq!(local_snapshot(&client).unwrap(), original);
            assert_eq!(
                std::fs::read(sync_state_path(&client).unwrap()).unwrap(),
                before
            );
            let cloud = CLOUD.lock().unwrap();
            assert_eq!(cloud.writes, 0);
            assert_eq!(cloud.head.as_ref().unwrap().revision, current.revision);
            assert!(cloud.head.as_ref().unwrap().payload == current.payload);
        }
    }
}

#[tokio::test]
async fn failed_preflight_never_changes_disk() {
    let _guard = SCENARIO.lock().await;
    let pw = synthetic();
    let valid = remote(&sample("incoming"), &pw, 2);
    for flow in [Flow::Setup, Flow::Pull, Flow::Resolve] {
        for bad in ["invalid-payload", "wrong-password", "incomplete-vault"] {
            let root = tempfile::tempdir().unwrap();
            let app = make_instance(root.path().to_owned());
            let s = app.state::<AppState>();
            let old = sample("local");
            seed(&s, &old);
            let state_path = sync_state_path(&s).unwrap();
            let local = local_snapshot(&s).unwrap();
            let saved = SyncState {
                gist_id: (flow != Flow::Setup).then(|| "fixture".to_string()),
                local_rev: Some(1),
                last_synced_local_hash: (flow == Flow::Pull).then(|| local.1.clone()),
                ..Default::default()
            };
            save_sync_state(&s, &saved).unwrap();
            let before = std::fs::read(&state_path).unwrap();
            *CLOUD.lock().unwrap() = Remote {
                head: Some(valid.clone()),
                ..Default::default()
            };
            let token = proof(s.clone(), flow, &pw).await;
            let mut h = valid.clone();
            if bad == "invalid-payload" {
                h.payload.blob.nonce.clear();
            }
            if bad == "incomplete-vault" {
                let mut incomplete = sample("broken");
                incomplete.credentials.pop();
                h = remote(&incomplete, &pw, 2);
            }
            CLOUD.lock().unwrap().head = Some(h);
            let input = if bad == "wrong-password" {
                synthetic()
            } else {
                pw.clone()
            };
            assert!(
                apply(s.clone(), flow, &input, token).await.is_err(),
                "{flow:?}/{bad}"
            );
            assert_eq!(local_snapshot(&s).unwrap(), local);
            assert_eq!(std::fs::read(state_path).unwrap(), before);
            assert_matches(&s, &old);
            assert!(read_session_key(&s).unwrap().is_none());
            assert_eq!(CLOUD.lock().unwrap().writes, 0);
        }
    }
}
