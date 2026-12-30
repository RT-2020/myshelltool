use super::*;
use crate::mcp::{ApprovalChannel, Operation, editor_write, transfers};
use std::sync::atomic::{AtomicBool, Ordering};

mod group_rules;

struct Profile(PathBuf);

impl Profile {
    fn new() -> Self {
        let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "myshelltool-native-mcp-scope-test-{:032x}",
            rand::random::<u128>()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        if self.0.canonicalize().is_ok_and(|root| root == self.0) {
            for entry in fs::read_dir(&self.0).into_iter().flatten().flatten() {
                let _ = fs::remove_file(entry.path());
            }
            let _ = fs::remove_dir(self.0.join(FILE));
            // The service credential fixture leaves its now-empty storage directory.
            let _ = fs::remove_dir(self.0.join("sudo-credentials"));
            let _ = fs::remove_dir(&self.0);
        }
    }
}

fn policy() -> McpScope {
    McpScope {
        allowed_groups: vec!["演示".into()],
        ..Default::default()
    }
}

#[test]
fn native_mcp_scope_document_rejects_duplicates_and_keeps_group_case_sensitive() {
    let duplicate = serde_json::json!({
        "schema": 1,
        "revision": "a".repeat(32),
        "allowedGroups": ["演示", "演示"],
        "allowedTags": [],
        "deniedAssetIds": [],
        "allowLocalFs": false,
        "denyAll": false
    });
    assert!(Document::decode(&serde_json::to_vec(&duplicate).unwrap()).is_none());
    let scope = McpScope {
        allowed_groups: vec!["演示".into()],
        ..Default::default()
    };
    assert!(
        !McpScopeAsset {
            id: "a".into(),
            group: "Prod".into(),
            tags: Vec::new(),
            identity: None,
            validation: Some(Arc::new(|| true)),
        }
        .matches(&McpScope {
            allowed_groups: vec!["prod".into()],
            ..scope
        })
    );
}

fn asset(id: &str, group: &str, tags: &[&str]) -> McpScopeAsset {
    McpScopeAsset {
        id: id.into(),
        group: group.into(),
        tags: tags.iter().map(|tag| (*tag).into()).collect(),
        identity: None,
        validation: Some(Arc::new(|| true)),
    }
}

#[tokio::test]
async fn native_mcp_scope_component_match_tags_union_and_denied_assets() {
    let profile = Profile::new();
    let store = McpScopeStore::for_profile(&profile.0);
    let channel = ApprovalChannel::with_scope(store.clone());
    let missing = store.read().await;
    assert_eq!(missing.state, McpScopeState::Missing);
    let session = "a".repeat(32);
    channel.set_scope_source(Some(&session), None);
    assert!(channel.scope_allows(None, true));
    let scope = McpScope {
        allowed_tags: vec!["limited".into()],
        denied_asset_ids: vec!["excluded".into()],
        ..policy()
    };
    let version = store.save(&missing, scope.clone()).await.unwrap();
    assert!(!channel.scope_allows(None, false));
    for (candidate, allowed) in [
        (asset("group-child", "演示/测试", &[]), true),
        (asset("group-prefix", "演示测试", &[]), false),
        (asset("tag-only", "other", &["limited"]), true),
        (asset("excluded", "演示/测试", &["limited"]), false),
    ] {
        channel.set_scope_source(Some(&session), Some(candidate));
        assert_eq!(channel.scope_allows(Some(&session), false), allowed);
        assert!(!channel.scope_allows(Some(&"b".repeat(32)), false));
        assert!(!channel.scope_allows(Some(&session), true));
    }
    let open_local = McpScope {
        allow_local_fs: true,
        ..scope
    };
    store.save(&version, open_local).await.unwrap();
    let ready = Arc::new(AtomicBool::new(true));
    let validation = ready.clone();
    channel.set_scope_source(
        Some(&session),
        Some(
            asset("allowed", "演示/测试", &[])
                .with_validation(Arc::new(move || validation.load(Ordering::Acquire))),
        ),
    );
    assert!(channel.scope_allows(Some(&session), true));
    ready.store(false, Ordering::Release);
    assert!(!channel.scope_allows(Some(&session), false));
    assert!(!channel.scope_allows(Some(&session), true));
}

#[tokio::test]
async fn native_mcp_scope_store_can_only_recover_reviewed_data_and_preserves_original() {
    let profile = Profile::new();
    let path = profile.0.join(FILE);
    let first = McpScopeStore::for_profile(&profile.0);
    let second = McpScopeStore::for_profile(&profile.0);
    let initial = first.read().await;
    let mut changes = second.subscribe();
    let saved = first.save(&initial, policy()).await.unwrap();
    changes.changed().await.unwrap();
    assert_eq!(*changes.borrow(), saved.revision());
    assert!(
        second
            .save(&initial, McpScope::unrestricted())
            .await
            .is_err()
    );
    assert_eq!(second.current(), saved);
    let damaged = br#"{"schema":1,"allowedTags":[]}"#;
    fs::write(&path, damaged).unwrap();
    let review = second.read().await;
    assert_eq!(review.state, McpScopeState::Invalid);
    assert!(review.can_recover());
    assert!(second.save(&review, policy()).await.is_err());
    assert!(
        second
            .recover(&review, McpScope::unrestricted())
            .await
            .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), damaged);
    assert_eq!(
        second.recover(&review, policy()).await.unwrap().state,
        McpScopeState::Configured(policy())
    );
    assert!(fs::read_dir(&profile.0).unwrap().flatten().any(|entry| {
        entry
            .file_name()
            .to_string_lossy()
            .starts_with("native-mcp-scope.corrupt-")
            && fs::read(entry.path()).is_ok_and(|contents| contents == damaged)
    }));
    fs::remove_file(path).unwrap();
    assert_eq!(second.read().await.state, McpScopeState::Invalid);
    drop(second);
    drop(first);
    assert_eq!(
        McpScopeStore::for_profile(&profile.0).read().await.state,
        McpScopeState::Invalid
    );
}

#[tokio::test]
async fn native_mcp_scope_store_aliases_share_one_revision_and_invalidation_channel() {
    let profile = Profile::new();
    let alias = profile
        .0
        .join(".")
        .join("..")
        .join(profile.0.file_name().expect("synthetic profile has a name"));
    let first = McpScopeStore::for_profile(&profile.0);
    let second = McpScopeStore::for_profile(&alias);
    let initial = first.read().await;
    assert_eq!(second.current().revision(), initial.revision());
    let saved = first.save(&initial, policy()).await.unwrap();
    assert_eq!(second.read().await, saved);
}

#[tokio::test]
async fn native_mcp_scope_unreadable_path_cannot_be_recovered_or_reset() {
    let profile = Profile::new();
    fs::create_dir(profile.0.join(FILE)).unwrap();
    let store = McpScopeStore::for_profile(&profile.0);
    let reviewed = store.read().await;
    assert_eq!(reviewed.state, McpScopeState::Invalid);
    assert!(!reviewed.can_recover());
    assert!(
        store
            .save(&reviewed, McpScope::unrestricted())
            .await
            .is_err()
    );
    assert!(store.recover(&reviewed, policy()).await.is_err());
    assert!(profile.0.join(FILE).is_dir());
}

#[tokio::test]
async fn native_mcp_scope_rejects_sent_approval_and_revokes_transfer_and_suggestion() {
    let profile = Profile::new();
    let store = McpScopeStore::for_profile(&profile.0);
    let channel = ApprovalChannel::with_scope(store.clone());
    let session = "a".repeat(32);
    channel.set_scope_source(Some(&session), Some(asset("allowed", "演示/测试", &[])));
    let initial = store.read().await;
    let configured = store
        .save(
            &initial,
            McpScope {
                allow_local_fs: true,
                ..policy()
            },
        )
        .await
        .unwrap();
    let operation = Operation::SftpUpload;
    let path = "/demo/sample.txt";
    let request = transfers::Request {
        id: "b".repeat(32),
        local: r"C:\fixture\sample.txt".into(),
        remote: path.into(),
        intent: "测试".into(),
    };
    let stamp = channel.scoped(Some(&session), true, None, Ok).unwrap();
    assert!(channel.arm_transfer(
        operation,
        session.clone(),
        request.local.clone(),
        request.remote.clone(),
        std::time::Instant::now() + std::time::Duration::from_secs(10)
    ));
    let guard = channel.job_guard(session.clone(), true, stamp);
    let job = channel
        .transfer_jobs()
        .create_scoped(operation, request, session.clone(), stamp, guard)
        .unwrap();
    assert!(job.grant());
    let _ticket = channel
        .arm_editor_suggestion(session.clone(), path.into())
        .unwrap();
    let suggestion = channel.editor_writes().submit(
        serde_json::json!({"asset_id": session, "path": path, "content":"ordinary synthetic text","intent":"测试"})
            .as_object().unwrap().clone()
    ).unwrap();
    let read = tokio::spawn({
        let channel = channel.clone();
        async move { channel.request(Operation::ListAssets, None).await.unwrap() }
    });
    let prompt = loop {
        if let Some(prompt) = channel.pending() {
            break prompt;
        }
        tokio::task::yield_now().await;
    };
    assert!(channel.respond(prompt.id, Ok(serde_json::json!("previous result"))));
    let sent = read.await.unwrap();
    let another_window = McpScopeStore::for_profile(&profile.0);
    // Even a policy edit that matches the same asset invalidates old decisions.
    another_window
        .save(
            &configured,
            McpScope {
                allowed_tags: vec!["extra".into()],
                allow_local_fs: true,
                ..policy()
            },
        )
        .await
        .unwrap();
    assert!(
        channel
            .finalize(sent, || panic!(
                "stale approval must not be audited as released"
            ))
            .is_err()
    );
    assert!(
        channel
            .request_scoped(Operation::ListAssets, None, Some(stamp))
            .await
            .is_err()
    );
    assert!(channel.pending().is_none());
    assert!(!job.start());
    assert!(!job.scope_current());
    assert_eq!(job.state(), transfers::State::Cancelled);
    assert_eq!(suggestion.state(), editor_write::State::Stale);
    assert!(channel.scope_allows(None, true));
}

#[tokio::test]
async fn agent_grants_are_local_revision_bound_and_never_authorize_gui_files() {
    let profile = Profile::new();
    let store = McpScopeStore::for_profile(&profile.0);
    let channel = ApprovalChannel::with_scope(store.clone());
    let initial = store.read().await;
    let legacy = store.save(&initial, policy()).await.unwrap();
    assert!(legacy.grants.is_empty());
    let grant = AgentGrant {
        identity: "b".repeat(64),
        sudo: SudoPolicy::Passwordless,
    };
    assert!(
        store
            .save_access(&legacy, policy(), vec![grant.clone(), grant.clone()])
            .await
            .is_err()
    );
    let saved = store
        .save_access(&legacy, policy(), vec![grant.clone()])
        .await
        .unwrap();
    assert_eq!(store.read().await.grants, vec![grant]);
    let id = "c".repeat(32);
    let allowed = Arc::new(AtomicBool::new(true));
    let current = allowed.clone();
    let target = asset("approved", "演示", &[])
        .with_validation(Arc::new(move || current.load(Ordering::Acquire)));
    channel.set_agents(saved.revision(), vec![(id.clone(), target)], false);
    assert!(channel.agent_allowed(Some(&id)));
    assert!(!channel.scope_allows(Some(&id), true));
    let args = serde_json::json!({"asset_id":id,"path":"/tmp/approved.txt"});
    assert!(
        channel
            .request(Operation::SftpRead, args.as_object().cloned())
            .await
            .is_err()
    );
    let request = tokio::spawn({
        let channel = channel.clone();
        async move { channel.request(Operation::ListAssets, None).await.unwrap() }
    });
    let prompt = loop {
        if let Some(prompt) = channel.pending() {
            break prompt;
        }
        tokio::task::yield_now().await;
    };
    assert!(channel.respond(prompt.id, Ok(serde_json::json!([]))));
    let approved = request.await.unwrap();
    allowed.store(false, Ordering::Release);
    assert!(channel.finalize(approved, || true).is_err());
    assert!(!channel.agent_allowed(Some(&id)));
    allowed.store(true, Ordering::Release);
    let revoked = store.save_access(&saved, policy(), vec![]).await.unwrap();
    assert!(revoked.grants.is_empty());
    assert!(!channel.agent_allowed(Some(&id)));
    assert!(store.save(&saved, policy()).await.is_err());
}

#[tokio::test]
async fn missing_policy_uses_all_assets_and_missing_saved_policy_fails_closed() {
    let profile = Profile::new();
    let store = McpScopeStore::for_profile(&profile.0);
    let first = store.read().await;
    assert_eq!(first.state, McpScopeState::Missing);
    assert_eq!(first.all_assets, Some(true));
    let restricted = store
        .save_mode(&first, policy(), vec![], Some(false))
        .await
        .unwrap();
    assert_eq!(store.read().await.all_assets, Some(false));
    store
        .save_mode(&restricted, policy(), vec![], Some(true))
        .await
        .unwrap();
    assert_eq!(store.read().await.all_assets, Some(true));
    fs::remove_file(profile.0.join(FILE)).unwrap();
    let invalid = store.read().await;
    assert_eq!(invalid.state, McpScopeState::Invalid);
    assert_eq!(invalid.all_assets, Some(false));
}

#[cfg(windows)]
#[test]
fn service_credential_is_local_scoped_and_transactional() {
    use crate::auth::{IdentityStore, ServiceCredential};
    let profile = Profile::new();
    let store = IdentityStore::new(profile.0.clone()).unwrap();
    let asset: ConnectionAsset = serde_json::from_value(serde_json::json!({
        "id":"synthetic-service", "name":"fixture", "host":"fixture.invalid", "port":22,
        "username":"fixture", "auth_method":"password","group":"", "status":"idle", "last_connected":"", "tags":[]
    }))
    .unwrap();
    let current = ServiceCredential::for_asset(&store, &asset);
    let value = zeroize::Zeroizing::new(format!("{:032x}", rand::random::<u128>()));
    let edit = |units: &str, password: &str, ok: bool| {
        ServiceCredential::edit(&store, Some(&asset), Some(&asset), units, password, || {
            if ok {
                Ok(())
            } else {
                Err("synthetic transaction failure".into())
            }
        })
    };
    assert!(edit("*.service", &value, true).is_err());
    edit("sample.service", &value, true).unwrap();
    assert!(current.password_for("other.service").is_err());
    assert!(current.password_for("sample.service").unwrap().as_str() == value.as_str());
    assert!(edit("other.service", "", false).is_err());
    assert_eq!(current.services().unwrap(), "sample.service");
    let mut changed = asset.clone();
    changed.username = "alternate".into();
    assert!(
        ServiceCredential::for_asset(&store, &changed)
            .password_for("sample.service")
            .is_err()
    );
    let encrypted = fs::read(
        fs::read_dir(profile.0.join("sudo-credentials"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path(),
    )
    .unwrap();
    assert!(
        !encrypted
            .windows(value.len())
            .any(|w| w == value.as_bytes())
    );
    assert!(edit("", "", false).is_err());
    assert_eq!(current.services().unwrap(), "sample.service");
    edit("", "", true).unwrap();
    assert!(current.password_for("sample.service").is_err());
}
