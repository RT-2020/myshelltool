use super::*;
use serde_json::{Value, json};
use std::sync::atomic::AtomicUsize;

fn empty_v1() -> Value {
    json!({
        "schema": 1, "revision": "a".repeat(32),
        "allowedGroups": [], "allowedTags": [], "deniedAssetIds": [],
        "allowLocalFs": false, "denyAll": false
    })
}

fn excluded(path: &str) -> DeniedGroup {
    DeniedGroup {
        path: path.into(),
        except_identities: vec![],
    }
}

fn group_policy() -> McpScope {
    McpScope {
        denied_groups: vec![excluded("生产/数据库")],
        ..Default::default()
    }
}

fn backed_up(profile: &Profile, version: &str, expected: &[u8]) -> bool {
    fs::read_dir(&profile.0).unwrap().flatten().any(|entry| {
        entry
            .file_name()
            .to_string_lossy()
            .starts_with(&format!("native-mcp-scope.{version}-"))
            && fs::read(entry.path()).is_ok_and(|bytes| bytes == expected)
    })
}

#[tokio::test]
async fn v1_modes_survive_an_unrelated_edit_v2_upgrade_and_restart() {
    for (field, mode) in [
        (None, None),
        (Some(Value::Null), None),
        (Some(json!(true)), Some(true)),
        (Some(json!(false)), Some(false)),
    ] {
        let profile = Profile::new();
        let path = profile.0.join(FILE);
        let grants = vec![AgentGrant {
            identity: "b".repeat(64),
            sudo: SudoPolicy::Passwordless,
        }];
        let mut v1 = empty_v1();
        v1["agentAccess"] = json!(grants);
        v1["allowLocalFs"] = json!(true);
        v1["allowedGroups"] = json!(["生产 / 数据库", "生产/数据库"]);
        v1["deniedAssetIds"] = json!(["missing"]);
        if let Some(value) = field {
            v1["allAssets"] = value;
        }
        let bytes = serde_json::to_vec(&v1).unwrap();
        fs::write(&path, &bytes).unwrap();
        let store = McpScopeStore::for_profile(&profile.0);
        let saved = store.read().await;
        assert_eq!(saved.schema(), 1);
        assert_eq!(saved.all_assets, mode);
        let McpScopeState::Configured(mut scope) = saved.state.clone() else {
            panic!()
        };
        assert_eq!(store.save(&saved, scope.clone()).await.unwrap(), saved);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(!profile.0.join(MARKER).exists());
        scope.allowed_tags.push("报表".into());
        let edited = store.save(&saved, scope.clone()).await.unwrap();
        let edited_bytes = fs::read(&path).unwrap();
        let document: Value = serde_json::from_slice(&edited_bytes).unwrap();
        assert_eq!(document["schema"], 1);
        assert!(document.get("deniedGroups").is_none());
        assert_eq!(document.get("allAssets").cloned(), mode.map(Value::Bool));
        assert_eq!(edited.all_assets, mode);
        assert_eq!(edited.grants, grants);
        scope.denied_groups.push(excluded("生产/数据库"));
        let upgraded = store.save(&edited, scope.clone()).await.unwrap();
        assert_eq!(upgraded.schema(), 2);
        assert!(backed_up(&profile, "v1", &edited_bytes));
        assert!(store.save(&upgraded, McpScope::default()).await.is_err());
        drop(store);
        let after = McpScopeStore::for_profile(&profile.0).read().await;
        assert_eq!(after.state, McpScopeState::Configured(scope));
        assert_eq!(after.grants, grants);
        assert_eq!(after.all_assets, mode);
        assert_eq!(after.schema(), 2);
    }
}

#[tokio::test]
async fn downgrade_requires_an_explicit_compatible_policy_and_preserves_v2_backup() {
    let profile = Profile::new();
    let store = McpScopeStore::for_profile(&profile.0);
    let saved = store
        .save(&store.read().await, group_policy())
        .await
        .unwrap();
    assert_eq!(saved.schema(), 2);
    assert!(!fs::read_dir(&profile.0).unwrap().flatten().any(|entry| {
        entry
            .file_name()
            .to_string_lossy()
            .starts_with("native-mcp-scope.v1-")
    }));
    let path = profile.0.join(FILE);
    let original = fs::read(&path).unwrap();
    assert!(
        store
            .save_v1(&saved, group_policy(), vec![], Some(true))
            .await
            .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    let without_groups = store
        .save_mode(&saved, McpScope::default(), vec![], Some(true))
        .await
        .unwrap();
    assert_eq!(without_groups.schema(), 2);
    let before_downgrade = fs::read(&path).unwrap();
    let declined = store
        .save_v1(&without_groups, McpScope::deny_all(), vec![], Some(false))
        .await
        .unwrap();
    assert_eq!(declined.schema(), 1);
    assert_eq!(declined.all_assets, Some(false));
    assert!(declined.grants.is_empty());
    assert!(
        !declined
            .state
            .permits_preview(Some(&asset("A", "测试", &[])), false)
    );
    assert!(backed_up(&profile, "v2", &before_downgrade));
    let restored: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert!(restored.get("deniedGroups").is_none());
    assert_eq!(restored["denyAll"], true);
    assert_eq!(restored["allowLocalFs"], false);
}

#[test]
fn strict_versions_reject_ambiguous_or_incomplete_rules() {
    let decode = |value: &Value| Document::decode(&serde_json::to_vec(value).unwrap());
    let mut value = empty_v1();
    for invalid in [json!([]), json!(null), json!("")] {
        value["deniedGroups"] = invalid;
        assert!(decode(&value).is_none());
    }
    value = empty_v1();
    value["schema"] = json!(2);
    assert!(decode(&value).is_none());
    for invalid in [
        json!(null),
        json!([["生产", []]]),
        json!([{"path":"生产"}]),
        json!([{"path":"生产","exceptIdentities":null}]),
        json!([{"path":"生产","exceptIdentities":[],"unknown":true}]),
        json!([excluded("甲 / 乙"), excluded("甲/乙")]),
        json!([excluded("甲//乙")]),
        json!([excluded("甲/")]),
        json!([excluded(" ")]),
        json!([excluded("甲\t乙")]),
        json!([{"path":"甲","exceptIdentities":["B".repeat(64)]}]),
        json!([{"path":"甲","exceptIdentities":["a".repeat(63)]}]),
        json!([{"path":"甲","exceptIdentities":["b".repeat(64), "b".repeat(64)]}]),
    ] {
        value["deniedGroups"] = invalid;
        assert!(decode(&value).is_none());
    }
    value["deniedGroups"] = json!([
        {"path":"甲","exceptIdentities":["b".repeat(64)]},
        {"path":"甲 / 乙","exceptIdentities":["b".repeat(64)]}
    ]);
    let policy = decode(&value).unwrap();
    assert_eq!(policy.scope.denied_groups[1].path, "甲/乙");
    let duplicate = value.to_string().replacen('{', r#"{"schema":2,"#, 1);
    assert!(Document::decode(duplicate.as_bytes()).is_none());
}

#[test]
fn rule_limits_count_total_links_and_encoded_size_and_never_truncate() {
    let encode = |scope| Document::encode(2, scope, vec![], Some(true));
    let mut scope = McpScope::default();
    scope.denied_groups = (0..256).map(|i| excluded(&format!("组{i}"))).collect();
    assert!(encode(scope.clone()).is_ok());
    scope.denied_groups.push(excluded("额外组"));
    assert!(encode(scope).is_err());
    let mut scope = group_policy();
    scope.denied_groups[0].except_identities = (0..256).map(|i| format!("{i:064x}")).collect();
    assert!(encode(scope.clone()).is_ok());
    scope.denied_groups.push(DeniedGroup {
        path: "另一个组".into(),
        except_identities: vec!["b".repeat(64)],
    });
    assert!(encode(scope).is_err());
    let mut scope = group_policy();
    scope.denied_groups[0].path = format!("{}ab", "甲".repeat(170));
    assert!(encode(scope.clone()).is_ok());
    scope.denied_groups[0].path.push('c');
    assert!(encode(scope).is_err());
    let mut scope = group_policy();
    scope.denied_groups = (0..150)
        .map(|i| excluded(&format!("{}{}", "甲".repeat(165), i)))
        .collect();
    assert!(encode(scope).is_err());
}

#[tokio::test]
async fn unsupported_version_and_oversized_or_bad_marker_cannot_be_recovered() {
    let profile = Profile::new();
    let path = profile.0.join(FILE);
    let store = McpScopeStore::for_profile(&profile.0);
    let mut bytes = serde_json::to_vec(&empty_v1()).unwrap();
    bytes.resize(MAX_BYTES as usize, b' ');
    fs::write(&path, &bytes).unwrap();
    assert_eq!(store.read().await.schema(), 1);
    bytes.push(b' ');
    let mut future = empty_v1();
    future["schema"] = json!(3);
    future["unrecognized"] = json!(["future"]);
    for (raw, version, bad_marker) in [
        (serde_json::to_vec(&future).unwrap(), 3, false),
        (bytes, 0, false),
        (serde_json::to_vec(&empty_v1()).unwrap(), 0, true),
    ] {
        fs::write(&path, &raw).unwrap();
        if bad_marker {
            fs::write(profile.0.join(MARKER), b"0").unwrap();
        }
        let invalid = store.read().await;
        assert_eq!(invalid.schema(), version);
        assert_eq!(invalid.state, McpScopeState::Invalid);
        assert!(!invalid.can_recover());
        assert!(store.recover(&invalid, policy()).await.is_err());
        assert!(store.save(&invalid, McpScope::default()).await.is_err());
        assert_eq!(fs::read(&path).unwrap(), raw);
    }
}

#[tokio::test]
async fn guarded_save_checks_again_under_both_locks_before_replacing() {
    let profile = Profile::new();
    let store = McpScopeStore::for_profile(&profile.0);
    let current = store.save(&store.read().await, policy()).await.unwrap();
    let raw = fs::read(profile.0.join(FILE)).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let root = profile.0.clone();
    let changed = Arc::new(move || {
        assert!(lock_profile_assets(&root).is_err());
        assert!(lock_profile_file(&root, LOCK, "MCP").is_err());
        observed.fetch_add(1, Ordering::Relaxed) == 0
    });
    let result = store
        .save_reviewed(&current, group_policy(), vec![], None, false, changed)
        .await;
    assert!(result.is_err());
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    assert_eq!(fs::read(profile.0.join(FILE)).unwrap(), raw);
    assert_eq!(store.current(), current);
    let lock = lock_profile_assets(&profile.0).unwrap();
    assert!(
        store
            .save_reviewed(
                &current,
                group_policy(),
                vec![],
                None,
                false,
                Arc::new(|| true)
            )
            .await
            .is_err()
    );
    drop(lock);
    let other = Profile::new();
    let wrong_store = McpScopeStore::for_profile(&other.0);
    assert!(
        wrong_store
            .save_reviewed(
                &current,
                group_policy(),
                vec![],
                None,
                false,
                Arc::new(|| true)
            )
            .await
            .is_err()
    );
    assert!(!other.0.join(FILE).exists());
    let next = store
        .save_reviewed(
            &current,
            group_policy(),
            vec![],
            None,
            false,
            Arc::new(|| true),
        )
        .await
        .unwrap();
    assert_eq!(next.schema(), 2);
    assert_eq!(next.all_assets, None);
    assert!(
        store
            .save_reviewed(
                &current,
                policy(),
                vec![],
                Some(true),
                false,
                Arc::new(|| true)
            )
            .await
            .is_err()
    );
}

#[test]
fn listing_shares_only_identical_proofs_and_always_checks_each_target() {
    let checked = Arc::new(AtomicUsize::new(0));
    let count = checked.clone();
    let proof: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
        count.fetch_add(1, Ordering::Relaxed);
        true
    });
    let policy = McpScopeState::Configured(group_policy());
    let sources = vec![
        (
            "1".into(),
            Some(asset("A", "测试", &[]).with_validation(proof.clone())),
        ),
        (
            "2".into(),
            Some(asset("B", "生产/数据库", &[]).with_validation(proof.clone())),
        ),
    ];
    assert!(!allows_list(&policy, &sources));
    assert_eq!(checked.load(Ordering::Relaxed), 1);
    let mut sources = sources;
    sources[1].1 = Some(asset("B", "生产/应用", &[]).with_validation(Arc::new(|| false)));
    assert!(!allows_list(&policy, &sources));
    sources[1].1 = Some(asset("B", "生产/应用", &[]).with_validation(proof));
    assert!(allows_list(&policy, &sources));
    sources[1].1 = None;
    assert!(!allows_list(&policy, &sources));
}

#[tokio::test]
async fn failed_commit_verification_blocks_automatic_refresh_until_reviewed_again() {
    let profile = Profile::new();
    let store = McpScopeStore::for_profile(&profile.0);
    let empty = store.read().await;
    assert_eq!(
        store.save(&empty, McpScope::default()).await.unwrap(),
        empty
    );
    assert!(!profile.0.join(FILE).exists());
    assert!(!profile.0.join(MARKER).exists());
    let existing = store.save(&empty, policy()).await.unwrap();
    {
        let mut state = store.0.state.lock().unwrap();
        assert!(store.confirm_commit(&mut state, b"different").is_err());
    }
    assert_eq!(store.current().state, McpScopeState::Invalid);
    assert_eq!(store.refresh().state, McpScopeState::Invalid);
    assert!(store.save(&existing, McpScope::default()).await.is_err());
    let resumed = store.read().await;
    assert_eq!(resumed.state, existing.state);
    assert!(resumed.revision() > existing.revision());
}

#[tokio::test]
async fn damaged_policy_recovery_is_restricted_and_catalog_checked() {
    let profile = Profile::new();
    let path = profile.0.join(FILE);
    let damaged = br#"{"schema":2,"deniedGroups":[]} "#;
    fs::write(&path, damaged).unwrap();
    let store = McpScopeStore::for_profile(&profile.0);
    let invalid = store.read().await;
    assert!(invalid.can_recover());
    assert!(
        store
            .recover_reviewed(&invalid, group_policy(), Arc::new(|| false))
            .await
            .is_err()
    );
    assert!(
        store
            .recover_reviewed(&invalid, McpScope::default(), Arc::new(|| true))
            .await
            .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), damaged);
    let restricted = store
        .recover_reviewed(&invalid, group_policy(), Arc::new(|| true))
        .await
        .unwrap();
    assert_eq!(restricted.schema(), 2);
    assert_eq!(restricted.all_assets, Some(false));
    assert!(restricted.grants.is_empty());
    assert!(backed_up(&profile, "corrupt", damaged));
}

#[tokio::test]
async fn group_rule_rechecks_gui_and_background_exceptions_and_revokes_previous_bindings() {
    let profile = Profile::new();
    let store = McpScopeStore::for_profile(&profile.0);
    let channel = ApprovalChannel::with_scope(store.clone());
    let identity = "b".repeat(64);
    let saved = asset("B", "生产/数据库", &[]);
    let verified = saved.clone().with_identity(identity.clone());
    let changed = saved.clone().with_identity("c".repeat(64));
    assert!(!saved.same_asset(&saved));
    assert!(!saved.same_asset(&verified));
    assert!(!verified.same_asset(&changed));
    assert!(verified.same_asset(&verified));
    let mut scope = group_policy();
    scope.denied_groups[0].except_identities.push(identity);
    let version = store.save(&store.read().await, scope).await.unwrap();
    let gui_id = "a".repeat(32);
    let agent_id = "b".repeat(32);
    for candidate in [
        None,
        Some(saved),
        Some(changed),
        Some(verified.clone().with_validation(Arc::new(|| false))),
    ] {
        channel.set_scope_source(Some(&gui_id), candidate);
        assert!(!channel.scope_allows(Some(&gui_id), false));
    }
    channel.set_scope_source(Some(&gui_id), Some(verified.clone()));
    channel.set_agents(
        version.revision(),
        vec![(agent_id.clone(), verified.clone())],
        true,
    );
    assert!(channel.scope_allows(Some(&gui_id), false));
    assert!(!channel.scope_allows(Some(&gui_id), true));
    assert!(channel.agent_allowed(Some(&agent_id)));
    assert!(channel.agent_allowed(None));
    let next = store
        .save_mode(&version, group_policy(), vec![], Some(true))
        .await
        .unwrap();
    assert!(!channel.agent_allowed(Some(&agent_id)));
    assert!(!channel.scope_allows(Some(&gui_id), false));
    channel.set_agents(next.revision(), vec![(agent_id.clone(), verified)], true);
    assert!(!channel.agent_allowed(Some(&agent_id)));
    assert!(!channel.agent_allowed(None));
}

#[tokio::test]
async fn whitelist_requires_current_binding_and_same_verified_gui_identity() {
    let profile = Profile::new();
    let store = McpScopeStore::for_profile(&profile.0);
    let channel = ApprovalChannel::with_scope(store.clone());
    let hash = "b".repeat(64);
    let target = asset("B", "生产", &[]).with_identity(hash.clone());
    let gui_id = "a".repeat(32);
    let agent_id = "b".repeat(32);
    let legacy = store
        .save_mode(&store.read().await, McpScope::default(), vec![], None)
        .await
        .unwrap();
    channel.set_scope_source(Some(&gui_id), Some(target.clone()));
    assert!(channel.scope_allows(Some(&gui_id), false));
    let empty = store
        .save_mode(&legacy, McpScope::default(), vec![], Some(false))
        .await
        .unwrap();
    assert!(!channel.scope_allows(Some(&gui_id), false));
    let whitelist = store
        .save_mode(
            &empty,
            McpScope::default(),
            vec![AgentGrant {
                identity: hash.clone(),
                sudo: SudoPolicy::Disabled,
            }],
            Some(false),
        )
        .await
        .unwrap();
    assert!(!channel.scope_allows(Some(&gui_id), false));
    channel.set_agents(
        whitelist.revision(),
        vec![(agent_id.clone(), target.clone())],
        false,
    );
    assert!(channel.scope_allows(Some(&gui_id), false));
    for candidate in [
        None,
        Some(asset("B", "生产", &[])),
        Some(asset("B", "生产", &[]).with_identity("a".repeat(64))),
        Some(asset("C", "生产", &[]).with_identity(hash)),
    ] {
        channel.set_scope_source(Some(&gui_id), candidate);
        assert!(!channel.scope_allows(Some(&gui_id), false));
        assert!(channel.scope_stamp(&gui_id).is_none());
    }
    channel.set_scope_source(Some(&gui_id), Some(target.clone()));
    let valid = Arc::new(AtomicBool::new(true));
    let check = valid.clone();
    let binding = target
        .clone()
        .with_validation(Arc::new(move || check.load(Ordering::Acquire)));
    channel.set_agents(
        whitelist.revision(),
        vec![(agent_id.clone(), binding)],
        false,
    );
    assert!(channel.scope_allows(Some(&gui_id), false));
    valid.store(false, Ordering::Release);
    assert!(!channel.scope_allows(Some(&gui_id), false));
    assert!(!channel.agent_allowed(Some(&agent_id)));
    channel.set_agents(
        whitelist.revision(),
        vec![(agent_id.clone(), target)],
        false,
    );
    let stamp = channel.scope_stamp(&gui_id).unwrap();
    let revoked = store
        .save_mode(&whitelist, McpScope::default(), vec![], Some(false))
        .await
        .unwrap();
    assert!(revoked.revision() > whitelist.revision());
    assert!(!channel.scope_allows(Some(&gui_id), false));
    assert!(!channel.agent_allowed(Some(&agent_id)));
    assert!(
        channel
            .scoped(Some(&gui_id), false, Some(stamp), |_| Ok(()))
            .is_err()
    );
}

#[tokio::test]
async fn expired_agent_id_cannot_select_or_read_another_gui_session_even_without_scope_limits() {
    let profile = Profile::new();
    let store = McpScopeStore::for_profile(&profile.0);
    let channel = ApprovalChannel::with_scope(store.clone());
    let initial = store.read().await;
    let gui_id = "a".repeat(32);
    let agent_id = "b".repeat(32);
    channel.set_scope_source(Some(&gui_id), Some(asset("A", "测试", &[])));
    channel.set_agents(
        initial.revision(),
        vec![(agent_id.clone(), asset("B", "生产", &[]))],
        true,
    );
    assert!(channel.agent_allowed(Some(&agent_id)));
    let request = json!({"asset_id":agent_id});
    let pending = tokio::spawn({
        let channel = channel.clone();
        let args = request.as_object().cloned();
        async move { channel.request(Operation::SelectAsset, args).await }
    });
    let prompt = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if let Some(prompt) = channel.pending() {
                break prompt;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    channel.set_agents(initial.revision(), vec![], true);
    assert!(!channel.respond(prompt.id, Ok(json!({"selected":true}))));
    assert!(pending.await.unwrap().is_err());
    assert!(channel.agent_allowed(None));
    assert!(channel.scope_allows(Some(&gui_id), false));
    assert!(!channel.agent_allowed(Some(&agent_id)));
    assert!(!channel.scope_allows(Some(&agent_id), false));
    for operation in [
        Operation::SelectAsset,
        Operation::SftpList,
        Operation::ProcessList,
    ] {
        let refused = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            channel.request(operation, request.as_object().cloned()),
        )
        .await
        .expect("a stale ID must be rejected before opening an approval");
        assert!(matches!(refused, Err(DENIED)));
        assert!(channel.pending().is_none());
    }
}

#[tokio::test]
async fn invalidated_background_proof_cancels_pending_diagnostic_at_claim() {
    let profile = Profile::new();
    let store = McpScopeStore::for_profile(&profile.0);
    let channel = ApprovalChannel::with_scope(store.clone());
    let initial = store.read().await;
    let id = "c".repeat(32);
    let valid = Arc::new(AtomicBool::new(true));
    let check = valid.clone();
    let target =
        asset("B", "测试", &[]).with_validation(Arc::new(move || check.load(Ordering::Acquire)));
    channel.set_agents(initial.revision(), vec![(id.clone(), target)], true);
    let request = tokio::spawn({
        let channel = channel.clone();
        async move {
            let args = json!({"asset_id": id, "service": "sample.service"});
            channel
                .request(Operation::ServiceStatus, args.as_object().cloned())
                .await
        }
    });
    let limit = std::time::Duration::from_secs(2);
    let prompt = tokio::time::timeout(limit, async {
        loop {
            if let Some(prompt) = channel.pending() {
                break prompt;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    // Only the catalog proof changes. No policy write or GUI source event can cancel this.
    valid.store(false, Ordering::Release);
    assert!(channel.claim_diagnostic(prompt.id + 1, false).is_none());
    assert_eq!(channel.pending().unwrap().id, prompt.id);
    assert!(channel.claim_diagnostic(prompt.id, false).is_none());
    assert!(channel.pending().is_none());
    assert!(!channel.respond(prompt.id, Ok(Value::Null)));
    let refused = tokio::time::timeout(limit, request)
        .await
        .expect("the revoked request must be cancelled before its approval timeout")
        .unwrap();
    assert_eq!(refused.err(), Some("本机审批已取消。"));
}
