//! Windows 隔离同步命令集成测试。执行正式命令及 SecretStore，仅替换网络端点和应用目录。
#![cfg(windows)]
use myshelltool_core::sync::{self, SyncDecision, SyncPayload, SyncState};
use serde::Serialize;
use std::{path::PathBuf, sync::Mutex};
use tauri::{Manager, State};

struct AppState {
    asset_store_path: PathBuf,
    secret_store_dir: PathBuf,
    sync_write_lock: tokio::sync::Mutex<()>,
    local_write_lock: Mutex<()>,
}

#[allow(dead_code)]
#[path = "../src/dpapi_codec.rs"]
mod dpapi_codec;
#[allow(dead_code)]
#[path = "../src/sync/secrets.rs"]
mod secrets;
#[path = "../src/sync_credentials.rs"]
mod sync_credentials;
use secrets::*;
#[allow(dead_code)]
#[path = "../src/sync/ops.rs"]
mod ops;
use ops::*;

#[derive(Serialize)]
enum SyncSetupResult {
    ConfirmRestore {
        token: String,
        assets: usize,
        groups: usize,
    },
    Created {
        gist_id_masked: String,
    },
    AlreadyConfigured {
        gist_id_masked: String,
    },
    PulledRemote {
        assets_json: String,
    },
}

#[derive(Clone)]
struct RemoteBackup {
    content: String,
    payload: SyncPayload,
    revision: String,
}
#[derive(Default)]
struct Remote {
    head: Option<RemoteBackup>,
    writes: u64,
    lose_response: bool,
    competing: Option<RemoteBackup>,
    during_read: Option<Box<dyn FnOnce() + Send>>,
    pause_commit: Option<(
        tokio::sync::oneshot::Sender<()>,
        tokio::sync::oneshot::Receiver<()>,
    )>,
}
static CLOUD: Mutex<Remote> = Mutex::new(Remote {
    head: None,
    writes: 0,
    lose_response: false,
    competing: None,
    during_read: None,
    pause_commit: None,
});

fn local_guard(state: &AppState) -> Result<std::sync::MutexGuard<'_, ()>, String> {
    state.local_write_lock.lock().map_err(|_| "lock".into())
}

fn sync_state_path(state: &AppState) -> Result<PathBuf, String> {
    Ok(state.asset_store_path.with_file_name("sync-state.json"))
}

fn load_sync_state(state: &AppState) -> Result<SyncState, String> {
    let path = sync_state_path(state)?;
    if !path.exists() {
        return Ok(SyncState::default());
    }
    serde_json::from_slice(&std::fs::read(path).unwrap()).map_err(|_| "invalid state".into())
}

fn save_sync_state(state: &AppState, saved: &SyncState) -> Result<(), String> {
    myshelltool_core::write_atomic(sync_state_path(state)?, serde_json::to_vec(saved).unwrap())
}

fn secret_store(state: &AppState) -> myshelltool_core::SecretStore {
    myshelltool_core::SecretStore::new(&state.secret_store_dir, Box::new(dpapi_codec::DpapiCodec))
}
fn local_snapshot(
    state: &AppState,
) -> Result<(myshelltool_core::ConnectionAssetStore, String), String> {
    let assets = myshelltool_core::load_connection_asset_store(&state.asset_store_path)?;
    let hash = sync::local_fingerprint(&assets, &secret_store(state))?;
    Ok((assets, hash))
}
fn read_github_pat(_: &AppState) -> Result<String, String> {
    Ok(String::new())
}
fn mask_gist_id(_: &str) -> String {
    String::new()
}
async fn gist_create(_: &str, json: &str) -> Result<(String, Option<String>), String> {
    let mut remote = CLOUD.lock().unwrap();
    assert!(remote.head.is_none());
    remote.head = Some(RemoteBackup {
        revision: "initial".into(),
        content: json.into(),
        payload: serde_json::from_str(json).unwrap(),
    });
    Ok(("fixture".into(), None))
}
async fn read_backup(_: &str, id: &str) -> Result<RemoteBackup, String> {
    assert!(matches!(id, "fixture" | "other"));
    let (head, edit) = {
        let mut cloud = CLOUD.lock().unwrap();
        (cloud.head.clone(), cloud.during_read.take())
    };
    if let Some(edit) = edit {
        edit();
    }
    head.ok_or("missing".into())
}
async fn write_backup(
    _: &str,
    id: &str,
    base: RemoteBackup,
    payload: &SyncPayload,
) -> Result<String, String> {
    assert_eq!(id, "fixture");
    let pause = CLOUD.lock().unwrap().pause_commit.take();
    if let Some((started, resume)) = pause {
        started.send(()).unwrap();
        resume.await.unwrap();
    }
    let mut remote = CLOUD.lock().unwrap();
    // 精确插入竞争写：应用已读取旧修订，即将提交时，另一端先提交。
    if let Some(new_head) = remote.competing.take() {
        remote.head = Some(new_head);
    }
    if remote.head.as_ref().unwrap().revision != base.revision {
        return Err("stale".into());
    }
    remote.writes += 1;
    let revision = remote.writes.to_string();
    remote.head = Some(RemoteBackup {
        revision: revision.clone(),
        content: serde_json::to_string(payload).unwrap(),
        payload: payload.clone(),
    });
    if remote.lose_response {
        return Err("unknown".into());
    }
    Ok(revision)
}

// 每个场景独占内存云端；凭据和资产始终使用本场景的临时目录。
static SCENARIO: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn make_instance(dir: PathBuf) -> tauri::App<tauri::test::MockRuntime> {
    let app = tauri::test::mock_app();
    app.manage(AppState {
        asset_store_path: dir.join("assets.json"),
        secret_store_dir: dir.join("credentials"),
        sync_write_lock: Default::default(),
        local_write_lock: Default::default(),
    });
    app
}

#[path = "support/sync_failures.rs"]
mod failure_cases;

#[tokio::test]
async fn setup_pull_review_reset_and_unknown_commit() {
    let _guard = SCENARIO.lock().await;
    *CLOUD.lock().unwrap() = Remote::default();
    let root = tempfile::tempdir().unwrap();
    let make = |key: &str| make_instance(root.path().join(key));
    let left = make("a");
    let right = make("b");
    let a = left.state::<AppState>();
    let b = right.state::<AppState>();
    let edit = |state: &AppState, name: &str| {
        let mut assets = local_snapshot(state).unwrap().0;
        assets.groups.push(name.to_string());
        myshelltool_core::save_connection_asset_store(&state.asset_store_path, &assets).unwrap();
    };
    let pw = uuid::Uuid::new_v4().to_string();
    edit(&a, "first");
    assert!(matches!(
        sync_setup(a.clone(), pw.clone(), None, None).await,
        Ok(SyncSetupResult::Created { .. })
    ));
    let source = Some("fixture".to_string());
    assert!(sync_setup(
        b.clone(),
        uuid::Uuid::new_v4().to_string(),
        source.clone(),
        None
    )
    .await
    .is_err());
    assert!(!b.asset_store_path.exists() && !sync_state_path(&b).unwrap().exists());
    assert!(matches!(
        sync_setup(b.clone(), pw.clone(), source, None).await,
        Ok(SyncSetupResult::PulledRemote { .. })
    ));
    edit(&a, "left");
    sync_push(a.clone(), String::new()).await.unwrap();
    assert!(matches!(
        sync_pull(b.clone(), String::new()).await,
        Ok(SyncPullResult::Pulled { .. })
    ));
    assert_eq!(local_snapshot(&a).unwrap().0, local_snapshot(&b).unwrap().0);
    edit(&b, "right");
    sync_push(b.clone(), String::new()).await.unwrap();
    assert!(matches!(
        sync_pull(a.clone(), String::new()).await,
        Ok(SyncPullResult::Pulled { .. })
    ));
    edit(&a, "unsent-a");
    edit(&b, "unsent-b");
    sync_push(a.clone(), String::new()).await.unwrap();
    assert!(sync_push(b.clone(), String::new()).await.is_err());
    let conflict = || async {
        match sync_pull(b.clone(), String::new()).await.unwrap() {
            SyncPullResult::Conflict { conflict_id, .. } => Some(conflict_id),
            _ => panic!("conflict required"),
        }
    };
    let old = conflict().await;
    edit(&a, "advance");
    sync_push(a.clone(), String::new()).await.unwrap();
    let before = load_sync_state(&b).unwrap();
    let snapshot = local_snapshot(&b).unwrap();
    for choice in ["local", "remote"] {
        assert!(
            sync_resolve_conflict(b.clone(), String::new(), choice.into(), old.clone())
                .await
                .is_err()
        );
        assert_eq!(local_snapshot(&b).unwrap(), snapshot);
        assert_eq!(
            load_sync_state(&b).unwrap().last_synced_at,
            before.last_synced_at
        );
    }
    let valid = conflict().await;
    sync_resolve_conflict(b.clone(), String::new(), "remote".into(), valid)
        .await
        .unwrap();
    assert_eq!(local_snapshot(&a).unwrap().0, local_snapshot(&b).unwrap().0);
    edit(&a, "new-a");
    edit(&b, "new-b");
    sync_push(a.clone(), String::new()).await.unwrap();
    let stale_local = conflict().await;
    edit(&b, "after-dialog");
    let edited = local_snapshot(&b).unwrap();
    for choice in ["local", "remote"] {
        assert!(sync_resolve_conflict(
            b.clone(),
            String::new(),
            choice.into(),
            stale_local.clone()
        )
        .await
        .is_err());
        assert_eq!(local_snapshot(&b).unwrap(), edited);
    }
    sync_resolve_conflict(b.clone(), String::new(), "local".into(), conflict().await)
        .await
        .unwrap();
    assert!(matches!(
        sync_pull(a.clone(), String::new()).await,
        Ok(SyncPullResult::Pulled { .. })
    ));
    assert_eq!(local_snapshot(&a).unwrap().0, edited.0);
    let third = make("fresh");
    let fresh = third.state::<AppState>();
    edit(&fresh, "must-confirm");
    let proof = match sync_setup(fresh.clone(), pw.clone(), Some("fixture".into()), None)
        .await
        .unwrap()
    {
        SyncSetupResult::ConfirmRestore { token, .. } => token,
        _ => panic!("cannot overwrite preexisting groups"),
    };
    edit(&fresh, "changed");
    assert!(sync_setup(
        fresh.clone(),
        pw.clone(),
        Some("fixture".into()),
        Some(proof)
    )
    .await
    .is_err());
    assert!(!sync_state_path(&fresh).unwrap().exists());
    let changed = uuid::Uuid::new_v4().to_string();
    sync_reset_master_password(a.clone(), pw.clone(), changed.clone())
        .await
        .unwrap();
    let head = read_backup("", "fixture").await.unwrap();
    assert!(sync::unpack_vault(&head.payload, &pw).is_err());
    assert!(sync::unpack_vault(&head.payload, &changed).is_ok());
    edit(&a, "after-reset");
    sync_push(a.clone(), String::new()).await.unwrap();
    assert!(
        sync::unpack_vault(&read_backup("", "fixture").await.unwrap().payload, &changed).is_ok()
    );
    let previous = load_sync_state(&a).unwrap();
    edit(&a, "response-lost");
    CLOUD.lock().unwrap().lose_response = true;
    assert!(sync_push(a.clone(), String::new()).await.is_err());
    let count = CLOUD.lock().unwrap().writes;
    assert!(sync_push(a.clone(), String::new()).await.is_err());
    assert_eq!(CLOUD.lock().unwrap().writes, count);
    assert_eq!(load_sync_state(&a).unwrap().local_rev, previous.local_rev);
    assert_eq!(
        load_sync_state(&a).unwrap().last_synced_at,
        previous.last_synced_at
    );
}
