use std::{
    fs,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use myshelltool_core::sync as core_sync;
use myshelltool_core::{ConnectionAsset, ConnectionAssetStore, save_connection_asset_store};

use super::*;

const BACKUP_ID: &str = "563f74e2bc133bdf9ea17b8fe09befa8";
const TOKEN: &str = "synthetic-local-test-token";
const PASSWORD: &str = "synthetic local master password";

#[derive(Default)]
struct MockCloud {
    backup_id: Option<&'static str>,
    records: Mutex<Vec<String>>,
    commit_response_missing: AtomicBool,
    create_response_missing: AtomicBool,
    account_reads: AtomicUsize,
}

impl MockCloud {
    fn backup_id(&self) -> &str {
        self.backup_id.unwrap_or(BACKUP_ID)
    }
}

fn revision(number: usize) -> String {
    format!("{number:040x}")
}

#[async_trait]
impl Backend for MockCloud {
    async fn account(&self, token: &str) -> Result<Account, String> {
        self.account_reads.fetch_add(1, Ordering::SeqCst);
        if token != TOKEN {
            return Err("fixture rejected authorization".into());
        }
        Ok(Account {
            id: 41,
            login: "local-fixture".into(),
        })
    }

    async fn discover(&self, _: &str) -> Result<Vec<BackupItem>, String> {
        Ok((!self.records.lock().unwrap().is_empty())
            .then(|| BackupItem {
                id: self.backup_id().into(),
                updated_at: None,
            })
            .into_iter()
            .collect())
    }

    async fn read(&self, _: &str, id: &str, at: Option<&str>) -> Result<Backup, String> {
        if id != self.backup_id() {
            return Err("fixture backup absent".into());
        }
        let entries = self.records.lock().unwrap();
        let index = match at {
            Some(at) => (1..=entries.len())
                .find(|index| revision(*index) == at)
                .ok_or("fixture revision absent")?,
            None => entries.len(),
        };
        let content = index
            .checked_sub(1)
            .and_then(|index| entries.get(index))
            .ok_or("fixture backup absent")?;
        Backup::from_ciphertext(revision(index), content.clone())
    }

    async fn history(&self, _: &str, _: &str) -> Result<Vec<HistoryItem>, String> {
        Ok((1..=self.records.lock().unwrap().len())
            .rev()
            .map(|index| HistoryItem {
                revision: revision(index),
                committed_at: None,
            })
            .collect())
    }

    async fn create(&self, _: &str, content: &str) -> Result<String, String> {
        let mut entries = self.records.lock().unwrap();
        assert!(entries.is_empty());
        entries.push(content.into());
        if self.create_response_missing.swap(false, Ordering::SeqCst) {
            return Err("fixture creation response missing".into());
        }
        Ok(self.backup_id().into())
    }

    async fn update(
        &self,
        _: &str,
        id: &str,
        base: &Backup,
        content: &str,
    ) -> Result<String, String> {
        let mut entries = self.records.lock().unwrap();
        if id != self.backup_id()
            || revision(entries.len()) != base.revision
            || entries.last() != Some(&base.content)
        {
            return Err("fixture revision was changed".into());
        }
        entries.push(content.into());
        if self.commit_response_missing.swap(false, Ordering::SeqCst) {
            return Err("fixture committed without confirming".into());
        }
        Ok(revision(entries.len()))
    }
}

fn isolated_cloud() -> (tempfile::TempDir, SyncService, Arc<MockCloud>) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let cloud = Arc::new(MockCloud::default());
    let service = SyncService::new(root, cloud.clone()).unwrap();
    (fixture, service, cloud)
}

fn edit_asset(fixture: &tempfile::TempDir, name: &str) {
    let asset: ConnectionAsset = serde_json::from_value(serde_json::json!({
        "id": "fixture", "name": name, "host": "fixture.invalid", "port": 22,
        "username": "demo", "auth_method": "password", "group": "Fixtures", "tags": [],
        "status": "idle", "last_connected": "",
    }))
    .unwrap();
    save_connection_asset_store(
        fixture.path().join("connection-assets.json"),
        &ConnectionAssetStore {
            assets: vec![asset],
            groups: vec!["Fixtures".into()],
        },
    )
    .unwrap();
}

fn master() -> Option<MasterPassword> {
    Some(Zeroizing::new(PASSWORD.into()))
}

fn native_store(fixture: &tempfile::TempDir) -> crate::auth::IdentityStore {
    crate::auth::IdentityStore::new(fixture.path().canonicalize().unwrap()).unwrap()
}

fn asset_store(fixture: &tempfile::TempDir) -> ConnectionAssetStore {
    myshelltool_core::load_connection_asset_store(fixture.path().join("connection-assets.json"))
        .unwrap()
}

fn seed_old_backup(cloud: &MockCloud, vault: &core_sync::SyncVaultData, version: u64) {
    let payload = core_sync::pack_vault(vault, PASSWORD, version).unwrap();
    cloud
        .records
        .lock()
        .unwrap()
        .push(serde_json::to_string(&payload).unwrap());
}

#[tokio::test]
async fn historical_review_enumerates_all_safe_differences_and_checks_live_head() {
    let (fixture, service, cloud) = isolated_cloud();
    edit_asset(&fixture, "本机连接");
    let template = asset_store(&fixture).assets.pop().unwrap();
    let mut backup = ConnectionAssetStore {
        assets: (1..=205)
            .map(|i| ConnectionAsset {
                id: format!("internal-review-{i}"),
                name: format!("远端连接 {i}"),
                ..template.clone()
            })
            .collect(),
        groups: vec!["Fixtures".into(), "空分组/计划".into()],
    };
    backup.assets[0].name = TOKEN.into();
    backup.assets[1].name = "C:\\Synthetic\\private.pem".into();
    backup.assets[2].name = backup.assets[2].id.clone();
    backup.assets[3].name = "同名连接".into();
    backup.assets[4].name = "同名连接".into();
    seed_old_backup(
        &cloud,
        &core_sync::SyncVaultData::new(backup.clone(), vec![]),
        7,
    );
    seed_old_backup(
        &cloud,
        &core_sync::SyncVaultData::new(asset_store(&fixture), vec![]),
        8,
    );
    service
        .login_pat(Zeroizing::new(TOKEN.into()))
        .await
        .unwrap();
    let historic = revision(1);
    let review = service
        .review(
            Change::Pull,
            Some(BACKUP_ID.into()),
            Some(historic.clone()),
            master(),
        )
        .await
        .unwrap();
    assert!(review.is_historical());
    assert_eq!(review.backup_version, Some(7));
    let diff = &review.details;
    assert_eq!(diff.backup_only, 205);
    assert_eq!(diff.backup.unwrap().empty_groups, 2);
    assert_eq!(diff.backup_only_groups, 2);
    assert!(diff.rows.iter().any(|row| {
        row.backup
            .as_ref()
            .is_some_and(|item| item.name == "远端连接 201")
    }));
    let namesake_positions: Vec<_> = diff
        .rows
        .iter()
        .filter_map(|row| row.backup.as_ref())
        .filter(|item| item.name == "同名连接")
        .map(|item| item.position)
        .collect();
    assert_eq!(namesake_positions, [4, 5]);
    let display = format!("{diff:?}");
    for secret in [
        TOKEN,
        BACKUP_ID,
        historic.as_str(),
        "internal-review-3",
        "private.pem",
    ] {
        assert!(!display.contains(secret));
        assert!(!format!("{review:?}").contains(secret));
    }
    let mut expired = review.clone();
    expired.reviewed_at -= std::time::Duration::from_secs(601);
    assert!(!service.review_is_current(&expired).unwrap());
    assert!(
        service
            .apply(expired, master(), None)
            .await
            .unwrap_err()
            .contains("审阅已过期")
    );
    seed_old_backup(&cloud, &core_sync::SyncVaultData::new(backup, vec![]), 9);
    assert!(service.apply(review, master(), None).await.is_err());
    assert_eq!(asset_store(&fixture).assets[0].name, "本机连接");
}

#[test]
fn review_distinguishes_relative_moves_and_rejects_duplicate_or_malformed_groups() {
    let fixture = tempfile::tempdir().unwrap();
    edit_asset(&fixture, "一个连接");
    let mut local = asset_store(&fixture);
    let other = ConnectionAsset {
        id: "other-id".into(),
        name: "另一个连接".into(),
        ..local.assets[0].clone()
    };
    local.assets.push(other);
    local.groups.push("空分组".into());
    let mut backup = local.clone();
    backup.assets.reverse();
    backup.groups.reverse();
    let view = super::review::compare(&local, Some(&backup), None, &[], true).unwrap();
    assert!(view.order_only && view.connection_order_changed && view.group_order_changed);
    assert_eq!(view.changed_connections, 0);
    assert_eq!(view.rows.len(), 4);
    let no_upload = super::review::compare(&local, Some(&backup), None, &[], false).unwrap();
    assert!(no_upload.rows.is_empty());
    backup.groups.push("空分组".into());
    assert!(
        super::review::compare(&local, Some(&backup), None, &[], true)
            .unwrap_err()
            .contains("分组重复")
    );
    backup.groups.pop();
    backup.groups.push("无效//路径".into());
    assert!(
        super::review::compare(&local, Some(&backup), None, &[], true)
            .unwrap_err()
            .contains("分组路径无效")
    );
}

#[tokio::test]
async fn repopulates_missing_dpapi_credentials_from_old_format_and_writes_a_portable_vault() {
    let (fixture, service, cloud) = isolated_cloud();
    edit_asset(&fixture, "old source");
    let mut assets = asset_store(&fixture);
    assets.assets[0].credential_id = Some("historical-shared:password".into());
    assets.groups.push("old empty group".into());
    let synthetic = Zeroizing::new(format!("{:032x}", rand::random::<u128>()));
    let vault = core_sync::SyncVaultData::new(
        assets,
        vec![core_sync::SyncCredentialItem {
            id: "historical-shared:password".into(),
            secret: synthetic.to_string(),
        }],
    );
    seed_old_backup(&cloud, &vault, 7);

    let mut local = asset_store(&fixture);
    local.assets[0].credential_id = Some("fixture:password".into());
    save_connection_asset_store(fixture.path().join("connection-assets.json"), &local).unwrap();
    service
        .login_pat(Zeroizing::new(TOKEN.into()))
        .await
        .unwrap();
    let review = service
        .review(Change::Pull, Some(BACKUP_ID.into()), None, master())
        .await
        .unwrap();
    assert_eq!(review.missing_local_credentials, 1);
    assert_eq!(review.credential_writes, 1);
    assert!(review.remote_includes_credentials);
    assert!(!review.retains_auto_sync_on_restore);
    assert!(
        native_store(&fixture)
            .read_protected("fixture:password")
            .unwrap()
            .is_none()
    );
    service.apply(review, master(), None).await.unwrap();
    let status = service.status().unwrap();
    assert!(!status.auto_sync_enabled);
    assert!(!status.automatic_push_enabled);
    let cache = fixture.path().join("sync-secrets/sync-session-key.cred");
    assert!(!cache.exists());
    let recovered = native_store(&fixture)
        .read_protected("fixture:password")
        .unwrap()
        .unwrap();
    assert!(recovered.as_str() == synthetic.as_str());
    assert!(
        asset_store(&fixture)
            .groups
            .contains(&"old empty group".into())
    );
    assert!(
        service
            .review(Change::Pull, None, None, None)
            .await
            .is_err()
    );
    service.set_auto_sync(master()).await.unwrap();
    assert!(cache.is_file());
    assert!(!service.status().unwrap().automatic_push_enabled);

    let mut changed = asset_store(&fixture);
    changed.assets[0].name = "native edited name".into();
    save_connection_asset_store(fixture.path().join("connection-assets.json"), &changed).unwrap();
    let review = service
        .review(Change::Push, None, None, None)
        .await
        .unwrap();
    service.apply(review, None, None).await.unwrap();
    let backup = cloud.read(TOKEN, BACKUP_ID, None).await.unwrap();
    let restored_by_existing_core = core_sync::unpack_vault(&backup.payload, PASSWORD).unwrap();
    core_sync::validate_vault(&restored_by_existing_core).unwrap();
    assert_eq!(restored_by_existing_core.assets_store, changed);
    assert!(restored_by_existing_core.credentials[0].secret == synthetic.as_str());
    assert_eq!(backup.payload.remote_rev, 8);
    let before = service.status().unwrap().last_synced_at;
    let credential = fixture.path().join("credentials/fixturepassword.cred");
    fs::remove_file(&credential).unwrap();
    assert!(
        service
            .review(Change::Push, None, None, master())
            .await
            .is_err()
    );
    assert!(
        service
            .review(Change::ChooseLocal, None, None, master())
            .await
            .is_err()
    );
    assert_eq!(service.status().unwrap().last_synced_at, before);

    fs::write(&credential, b"broken synthetic DPAPI").unwrap();
    assert!(
        service
            .review(Change::Pull, None, None, master())
            .await
            .is_err()
    );
    assert_eq!(fs::read(&credential).unwrap(), b"broken synthetic DPAPI");
    assert_eq!(cloud.records.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn restore_preserves_only_a_verified_unlock_for_the_current_binding() {
    const NEXT_BACKUP_ID: &str = "9ac4c6c4f26f2efebb8f0f63a3eddd4c";
    let (fixture, service, first_cloud) = isolated_cloud();
    edit_asset(&fixture, "fixture");
    let mut assets = asset_store(&fixture);
    assets.assets[0].credential_id = Some("fixture:password".into());
    let mut vault = core_sync::SyncVaultData::new(
        assets,
        vec![core_sync::SyncCredentialItem {
            id: "fixture:password".into(),
            secret: "synthetic fixture secret".into(),
        }],
    );
    seed_old_backup(&first_cloud, &vault, 1);
    service
        .login_pat(Zeroizing::new(TOKEN.into()))
        .await
        .unwrap();
    let review = service
        .review(Change::Pull, Some(BACKUP_ID.into()), None, master())
        .await
        .unwrap();
    service.apply(review, master(), None).await.unwrap();
    service.set_auto_sync(master()).await.unwrap();
    let approval = service.status().unwrap().background_confirmation.unwrap();
    service.set_background_sync(true, Some(&approval)).unwrap();

    let same_backup = service
        .review(Change::Pull, None, None, master())
        .await
        .unwrap();
    assert!(same_backup.retains_auto_sync_on_restore);
    service.apply(same_backup, master(), None).await.unwrap();
    assert!(service.status().unwrap().auto_sync_enabled);
    assert!(service.status().unwrap().automatic_push_enabled);

    let cache = fixture.path().join("sync-secrets/sync-session-key.cred");
    vault.assets_store.assets[0].name = "reviewed replacement".into();
    seed_old_backup(&first_cloud, &vault, 2);
    let stale = service
        .review(Change::Pull, None, None, master())
        .await
        .unwrap();
    assert!(stale.retains_auto_sync_on_restore);
    fs::write(&cache, b"invalid fixture cache").unwrap();
    assert!(service.apply(stale, master(), None).await.is_err());
    assert_eq!(asset_store(&fixture).assets[0].name, "fixture");
    let without_cache = service
        .review(Change::Pull, None, None, master())
        .await
        .unwrap();
    assert!(!without_cache.retains_auto_sync_on_restore);
    service.apply(without_cache, master(), None).await.unwrap();
    assert_eq!(fs::read(&cache).unwrap(), b"invalid fixture cache");
    assert_eq!(asset_store(&fixture).assets[0].name, "reviewed replacement");
    let status = service.status().unwrap();
    assert!(!status.auto_sync_enabled);
    assert!(!status.automatic_push_enabled);

    service.set_auto_sync(master()).await.unwrap();
    let approval = service.status().unwrap().background_confirmation.unwrap();
    service.set_background_sync(true, Some(&approval)).unwrap();
    let next_cloud = Arc::new(MockCloud {
        backup_id: Some(NEXT_BACKUP_ID),
        ..MockCloud::default()
    });
    vault.assets_store.assets[0].name = "replacement binding".into();
    seed_old_backup(&next_cloud, &vault, 1);
    let other =
        SyncService::new(fixture.path().canonicalize().unwrap(), next_cloud.clone()).unwrap();
    let switch = other
        .review(Change::Pull, Some(NEXT_BACKUP_ID.into()), None, master())
        .await
        .unwrap();
    assert!(!switch.retains_auto_sync_on_restore);
    other.apply(switch, master(), None).await.unwrap();
    let status = other.status().unwrap();
    assert_eq!(status.gist_id.as_deref(), Some(NEXT_BACKUP_ID));
    assert!(!status.auto_sync_enabled);
    assert!(!status.automatic_push_enabled);
    assert!(!cache.exists());
    assert_eq!(asset_store(&fixture).assets[0].name, "replacement binding");
    assert_eq!(first_cloud.records.lock().unwrap().len(), 2);
    assert_eq!(next_cloud.records.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn metadata_restore_retains_only_same_login_and_never_auto_uploads_local_secrets() {
    let (fixture, service, cloud) = isolated_cloud();
    edit_asset(&fixture, "local");
    let mut assets = asset_store(&fixture);
    assets.assets[0].credential_id = Some("fixture:password".into());
    let mut other = assets.assets[0].clone();
    other.id = "other".into();
    other.credential_id = Some("other:password".into());
    assets.assets.push(other);
    save_connection_asset_store(fixture.path().join("connection-assets.json"), &assets).unwrap();
    let identities = native_store(&fixture);
    let secrets = identities.secret_store_for_asset_edit().unwrap();
    let synthetic = Zeroizing::new(format!("{:032x}", rand::random::<u128>()));
    for id in ["fixture:password", "other:password"] {
        secrets.save(id, &synthetic).unwrap();
    }
    let mut remote = assets.clone();
    remote.assets[0].name = "remote metadata".into();
    remote.assets[1].jump_host = Some("another-route.invalid".into());
    super::local::strip_references(&mut remote);
    seed_old_backup(&cloud, &core_sync::SyncVaultData::new(remote, vec![]), 3);
    service
        .login_pat(Zeroizing::new(TOKEN.into()))
        .await
        .unwrap();
    let review = service
        .review(Change::Pull, Some(BACKUP_ID.into()), None, master())
        .await
        .unwrap();
    assert!(!review.remote_includes_credentials);
    assert_eq!(review.details.rows.len(), 2);
    service.apply(review, master(), None).await.unwrap();
    let current = asset_store(&fixture);
    assert_eq!(
        current.assets[0].credential_id.as_deref(),
        Some("fixture:password")
    );
    assert!(current.assets[1].credential_id.is_none());
    assert!(
        identities
            .read_protected("other:password")
            .unwrap()
            .is_some()
    );
    assert!(!service.status().unwrap().sync_credentials);
    assert!(!service.status().unwrap().auto_sync_enabled);
    service.set_sync_credentials(true).unwrap();
    assert!(!service.auto_tick().await.unwrap());
    assert_eq!(cloud.records.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn unconfirmed_create_and_stale_cross_window_review_cannot_write_again() {
    let (fixture, first, cloud) = isolated_cloud();
    first.login_pat(Zeroizing::new(TOKEN.into())).await.unwrap();
    edit_asset(&fixture, "fixture");
    cloud.create_response_missing.store(true, Ordering::SeqCst);
    let create = first
        .review(Change::Create, None, None, master())
        .await
        .unwrap();
    assert!(first.apply(create, master(), None).await.is_err());
    let other = SyncService::new(fixture.path().canonicalize().unwrap(), cloud.clone()).unwrap();
    assert!(other.status().unwrap().unconfirmed_creation);
    assert!(
        other
            .review(Change::Create, None, None, master())
            .await
            .is_err()
    );
    assert_eq!(other.discover().await.unwrap().len(), 1);
    let restore = other
        .review(Change::Pull, Some(BACKUP_ID.into()), None, master())
        .await
        .unwrap();
    assert!(first.review_is_current(&restore).unwrap());
    first.logout().unwrap();
    assert!(!other.review_is_current(&restore).unwrap());
    other.login_pat(Zeroizing::new(TOKEN.into())).await.unwrap();
    assert!(!other.review_is_current(&restore).unwrap());
    assert!(other.apply(restore, master(), None).await.is_err());
    assert_eq!(cloud.records.lock().unwrap().len(), 1);

    let restore = other
        .review(Change::Pull, Some(BACKUP_ID.into()), None, master())
        .await
        .unwrap();
    other.apply(restore, master(), None).await.unwrap();
    assert!(!other.status().unwrap().unconfirmed_creation);
    other.unbind().unwrap();
    assert!(!other.status().unwrap().auto_sync_enabled);
    assert!(other.status().unwrap().gist_id.is_none());
    assert!(
        !fixture
            .path()
            .join("sync-secrets/sync-session-key.cred")
            .exists()
    );
}

#[tokio::test]
async fn cloud_revision_content_drift_and_metadata_policy_stop_unreviewed_overwrites() {
    let (fixture, service, cloud) = isolated_cloud();
    edit_asset(&fixture, "existing");
    let mut assets = asset_store(&fixture);
    assets.assets[0].credential_id = Some("fixture:password".into());
    let synthetic = Zeroizing::new(format!("{:032x}", rand::random::<u128>()));
    save_connection_asset_store(fixture.path().join("connection-assets.json"), &assets).unwrap();
    native_store(&fixture)
        .secret_store_for_asset_edit()
        .unwrap()
        .save("fixture:password", &synthetic)
        .unwrap();
    let vault = core_sync::SyncVaultData::new(
        assets,
        vec![core_sync::SyncCredentialItem {
            id: "fixture:password".into(),
            secret: synthetic.to_string(),
        }],
    );
    seed_old_backup(&cloud, &vault, 2);
    service
        .login_pat(Zeroizing::new(TOKEN.into()))
        .await
        .unwrap();
    let reviewed = service
        .review(Change::Pull, Some(BACKUP_ID.into()), None, master())
        .await
        .unwrap();
    assert_eq!(reviewed.credential_writes, 0);
    let previous_asset_bytes = fs::read(fixture.path().join("connection-assets.json")).unwrap();
    let previous_cred_bytes =
        fs::read(fixture.path().join("credentials/fixturepassword.cred")).unwrap();
    // Reformat the same envelope without changing the selected cloud revision.
    {
        let mut entries = cloud.records.lock().unwrap();
        entries[0].push(' ');
    }
    assert!(service.apply(reviewed, master(), None).await.is_err());
    assert!(service.status().unwrap().gist_id.is_none());
    let checked = service
        .review(Change::Pull, Some(BACKUP_ID.into()), None, master())
        .await
        .unwrap();
    service.apply(checked, master(), None).await.unwrap();
    assert_eq!(
        fs::read(fixture.path().join("connection-assets.json")).unwrap(),
        previous_asset_bytes
    );
    assert_eq!(
        fs::read(fixture.path().join("credentials/fixturepassword.cred")).unwrap(),
        previous_cred_bytes
    );

    service.set_sync_credentials(false).unwrap();
    assert!(service.set_auto_sync(master()).await.is_err());
    assert!(
        service
            .review(Change::Push, None, None, master())
            .await
            .is_err()
    );
    let manual = service
        .review(Change::ChooseLocal, None, None, master())
        .await
        .unwrap();
    assert!(manual.drops_remote_credentials);
    assert_eq!(cloud.records.lock().unwrap().len(), 1);
}

#[test]
fn dpapi_restore_rolls_back_assets_and_credentials_on_final_state_failure() {
    let (fixture, service, _) = isolated_cloud();
    edit_asset(&fixture, "prior");
    let mut assets = asset_store(&fixture);
    assets.assets[0].credential_id = Some("fixture:password".into());
    let assets_path = fixture.path().join("connection-assets.json");
    save_connection_asset_store(&assets_path, &assets).unwrap();
    let secrets = native_store(&fixture)
        .secret_store_for_asset_edit()
        .unwrap();
    let old = Zeroizing::new(format!("{:032x}", rand::random::<u128>()));
    secrets.save("fixture:password", &old).unwrap();
    let credential_path = fixture.path().join("credentials/fixturepassword.cred");
    let previous_cred_bytes = fs::read(&credential_path).unwrap();
    let previous_asset_bytes = fs::read(&assets_path).unwrap();
    assets.assets[0].name = "replacement".into();
    let changed = Zeroizing::new(format!("{:032x}", rand::random::<u128>()));
    let backup = core_sync::SyncVaultData::new(
        assets,
        vec![core_sync::SyncCredentialItem {
            id: "fixture:password".into(),
            secret: changed.to_string(),
        }],
    );
    let before = service.data.snapshot().unwrap();
    assert!(
        service
            .data
            .restore(&before.fingerprint, &backup, |_| Err(
                "synthetic state failure".into()
            ))
            .is_err()
    );
    assert_eq!(fs::read(&credential_path).unwrap(), previous_cred_bytes);
    assert_eq!(fs::read(&assets_path).unwrap(), previous_asset_bytes);
    assert!(service.data.state().unwrap().last_synced_at.is_none());
}

#[tokio::test]
async fn create_push_history_and_review_reject_stale_local_assets() {
    let (fixture, service, cloud) = isolated_cloud();
    service
        .login_pat(Zeroizing::new(TOKEN.into()))
        .await
        .unwrap();
    edit_asset(&fixture, "first");
    let create = service
        .review(Change::Create, None, None, master())
        .await
        .unwrap();
    assert!(cloud.records.lock().unwrap().is_empty());
    assert_eq!(
        service.apply(create, master(), None).await.unwrap(),
        ChangeResult::UpdatedRemote
    );
    assert!(!cloud.records.lock().unwrap()[0].contains("fixture.invalid"));
    assert_eq!(
        service.status().unwrap().gist_id.as_deref(),
        Some(BACKUP_ID)
    );
    assert!(service.status().unwrap().recovery_stamp.is_none());
    assert!(service.reveal_recovery_password().await.unwrap().is_none());
    edit_asset(&fixture, "second");
    let stale = service
        .review(Change::Push, None, None, master())
        .await
        .unwrap();
    edit_asset(&fixture, "third");
    assert!(service.apply(stale, master(), None).await.is_err());
    assert_eq!(cloud.records.lock().unwrap().len(), 1);
    let push = service
        .review(Change::Push, None, None, master())
        .await
        .unwrap();
    service.apply(push, master(), None).await.unwrap();
    let history = service.history().await.unwrap();
    assert_eq!(history.len(), 2);
    let restore = service
        .review(
            Change::ChooseRemote,
            None,
            Some(history[1].revision.clone()),
            master(),
        )
        .await
        .unwrap();
    assert_eq!(
        service.apply(restore, master(), None).await.unwrap(),
        ChangeResult::RestoredLocal
    );
    let assets = myshelltool_core::load_connection_asset_store(
        fixture.path().join("connection-assets.json"),
    )
    .unwrap();
    assert_eq!(assets.assets[0].name, "first");
    assert!(
        service
            .review(Change::Push, None, None, master())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn generated_recovery_is_dpapi_protected_and_cannot_outlive_a_remote_password_change() {
    let (fixture, service, cloud) = isolated_cloud();
    service
        .login_pat(Zeroizing::new(TOKEN.into()))
        .await
        .unwrap();
    edit_asset(&fixture, "fixture");
    let generated = GeneratedRecoveryPassword::generate();
    let first = generated.master_password();
    let review = service
        .review(Change::Create, None, None, Some(first.clone()))
        .await
        .unwrap();
    service
        .apply_with_recovery(review, Some(first.clone()), None, Some(generated))
        .await
        .unwrap();
    let record = fixture
        .path()
        .join("sync-secrets/sync-recovery-password.cred");
    let ciphertext = fs::read(&record).unwrap();
    assert!(ciphertext.starts_with(b"DPAPI1"));
    assert!(
        !ciphertext
            .windows(first.len())
            .any(|value| value == first.as_bytes())
    );
    assert!(service.reveal_recovery_password().await.unwrap().as_deref() == Some(&*first));
    assert!(service.clear_recovery_password("old-stamp").is_err());
    let stamp = service.status().unwrap().recovery_stamp.unwrap();
    service.clear_recovery_password(&stamp).unwrap();
    assert!(!record.exists());
    assert!(service.reveal_recovery_password().await.unwrap().is_none());

    let generated = GeneratedRecoveryPassword::generate();
    let second = generated.master_password();
    assert!(
        service
            .review(Change::ChangePassword, None, None, None)
            .await
            .is_err()
    );
    let review = service
        .review(Change::ChangePassword, None, None, Some(first.clone()))
        .await
        .unwrap();
    service
        .apply_with_recovery(review, Some(first), Some(second.clone()), Some(generated))
        .await
        .unwrap();
    assert!(service.clear_recovery_password(&stamp).is_err());
    assert!(service.status().unwrap().auto_sync_enabled);
    assert!(service.reveal_recovery_password().await.unwrap().as_deref() == Some(&*second));
    let other_profile = tempfile::tempdir().unwrap();
    let other =
        SyncService::new(other_profile.path().canonicalize().unwrap(), cloud.clone()).unwrap();
    other.login_pat(Zeroizing::new(TOKEN.into())).await.unwrap();
    let restore = other
        .review(
            Change::Pull,
            Some(BACKUP_ID.into()),
            None,
            Some(second.clone()),
        )
        .await
        .unwrap();
    other
        .apply(restore, Some(second.clone()), None)
        .await
        .unwrap();
    let password_change = other
        .review(Change::ChangePassword, None, None, Some(second.clone()))
        .await
        .unwrap();
    other
        .apply(password_change, Some(second), master())
        .await
        .unwrap();
    assert!(other.status().unwrap().recovery_stamp.is_none());
    let before_check = cloud.records.lock().unwrap().len();
    assert_eq!(
        service.check().await.unwrap().relation,
        RemoteRelation::Newer
    );
    assert_eq!(cloud.records.lock().unwrap().len(), before_check);
    assert!(service.reveal_recovery_password().await.unwrap().is_none());
    assert!(!record.exists());
}

#[tokio::test]
async fn automatic_sync_pushes_with_dpapi_material_and_device_flow_never_touches_the_network() {
    let (fixture, service, cloud) = isolated_cloud();
    assert!(service.begin_device_login().await.is_err());
    service
        .login_pat(Zeroizing::new(TOKEN.into()))
        .await
        .unwrap();
    edit_asset(&fixture, "first");
    let create = service
        .review(Change::Create, None, None, master())
        .await
        .unwrap();
    service.apply(create, master(), None).await.unwrap();
    service.set_auto_sync(master()).await.unwrap();
    let encrypted = fs::read(fixture.path().join("sync-secrets/sync-session-key.cred")).unwrap();
    assert!(encrypted.starts_with(b"DPAPI1"));
    assert!(
        !encrypted
            .windows(PASSWORD.len())
            .any(|bytes| bytes == PASSWORD.as_bytes())
    );
    assert!(!service.auto_tick().await.unwrap());
    edit_asset(&fixture, "pending");
    let reads = cloud.account_reads.load(Ordering::SeqCst);
    assert!(service.status().unwrap().auto_sync_enabled);
    assert!(!service.status().unwrap().automatic_push_enabled);
    assert!(!service.auto_tick().await.unwrap());
    assert!(!service.auto_tick().await.unwrap());
    assert_eq!(cloud.account_reads.load(Ordering::SeqCst), reads);
    let approval = service.status().unwrap().background_confirmation.unwrap();
    service.set_background_sync(true, Some(&approval)).unwrap();
    let restarted =
        SyncService::new(fixture.path().canonicalize().unwrap(), cloud.clone()).unwrap();
    assert!(restarted.status().unwrap().automatic_push_enabled);
    assert!(!restarted.auto_tick().await.unwrap());
    edit_asset(&fixture, "new snapshot replaces pending");
    assert!(!restarted.auto_tick().await.unwrap());
    assert_eq!(cloud.account_reads.load(Ordering::SeqCst), reads);
    assert!(restarted.auto_tick().await.unwrap());
    assert_eq!(cloud.records.lock().unwrap().len(), 2);
    assert!(service.status().unwrap().auto_sync_enabled);
    let second_window =
        SyncService::new(fixture.path().canonicalize().unwrap(), cloud.clone()).unwrap();
    let held = service.data.sync_lock().unwrap();
    assert!(!second_window.auto_tick().await.unwrap());
    drop(held);
    edit_asset(&fixture, "uncertain");
    cloud.commit_response_missing.store(true, Ordering::SeqCst);
    assert!(!service.auto_tick().await.unwrap());
    assert!(service.auto_tick().await.is_err());
    assert!(!second_window.status().unwrap().auto_sync_enabled);
    assert!(!second_window.status().unwrap().automatic_push_enabled);
    assert!(!second_window.auto_tick().await.unwrap());
    assert_eq!(cloud.records.lock().unwrap().len(), 3);
    // The new revision can be acknowledged only through a verified manual operation.
    assert!(second_window.set_auto_sync(master()).await.is_err());
    service.set_auto_sync(None).await.unwrap();
    assert!(
        !fixture
            .path()
            .join("sync-secrets/sync-session-key.cred")
            .exists()
    );
}

#[tokio::test]
async fn background_policy_never_contacts_transport_with_clean_unverified_or_reauthorized_state() {
    let (fixture, service, cloud) = isolated_cloud();
    service
        .login_pat(Zeroizing::new(TOKEN.into()))
        .await
        .unwrap();
    edit_asset(&fixture, "fixture");
    let create = service
        .review(Change::Create, None, None, master())
        .await
        .unwrap();
    service.apply(create, master(), None).await.unwrap();
    let approval = service.status().unwrap().background_confirmation.unwrap();
    service.set_background_sync(true, Some(&approval)).unwrap();
    let reads = cloud.account_reads.load(Ordering::SeqCst);
    for _ in 0..2 {
        assert!(!service.auto_tick().await.unwrap());
    }
    assert_eq!(cloud.account_reads.load(Ordering::SeqCst), reads);
    edit_asset(&fixture, "unverified");
    let state = service.data.state().unwrap();
    let mut legacy = state.clone();
    legacy.last_synced_payload_hash = None;
    service.data.write_state(&legacy).unwrap();
    assert!(!service.auto_tick().await.unwrap());
    assert!(!service.auto_tick().await.unwrap());
    assert_eq!(cloud.account_reads.load(Ordering::SeqCst), reads);
    service.data.write_state(&state).unwrap();
    service
        .login_pat(Zeroizing::new(TOKEN.into()))
        .await
        .unwrap();
    let after_login = cloud.account_reads.load(Ordering::SeqCst);
    assert!(service.set_background_sync(true, Some(&approval)).is_err());
    assert!(!service.status().unwrap().automatic_push_enabled);
    assert!(!service.auto_tick().await.unwrap());
    assert!(!service.auto_tick().await.unwrap());
    assert_eq!(cloud.account_reads.load(Ordering::SeqCst), after_login);
    assert_eq!(cloud.records.lock().unwrap().len(), 1);
}
