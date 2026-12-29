use super::*;
use draft::Node;
use myshelltool_core::ConnectionAssetStore;
use rules::{Change, State};
use std::sync::Arc;

fn editor(mode: Option<bool>) -> Editing {
    let store:ConnectionAssetStore=serde_json::from_value(serde_json::json!({
        "groups":["测试","生产/数据库","生产/数据库/容灾"],
        "assets":[
            {"id":"fixture-a","name":"主库","host":"a.invalid","port":22,"username":"a","auth_method":"password","group":"生产/数据库","tags":["关键"],"status":"idle","last_connected":""},
            {"id":"fixture-b","name":"副本","host":"b.invalid","port":22,"username":"b","auth_method":"password","group":"生产/数据库/容灾","tags":["查询"],"status":"idle","last_connected":""},
            {"id":"fixture-g","name":"网关","host":"g.invalid","port":22,"username":"g","auth_method":"password","group":"测试","tags":["gateway"],"status":"idle","last_connected":""}
        ]
    })).unwrap();
    let mut catalog = McpPolicyCatalog::from_store(&store);
    catalog.set_asset_context("fixture-a", false, Some("a".repeat(64)), None);
    catalog.set_asset_context("fixture-b", true, Some("b".repeat(64)), None);
    catalog.set_validation(Arc::new(|| true));
    // In-memory reviewed snapshot only. No policy read/write.
    let mut reviewed = McpScopeStore::for_profile(
        &std::env::temp_dir().join(format!("mcp-draft-{:032x}", rand::random::<u128>())),
    )
    .current();
    reviewed.state = McpScopeState::Configured(McpScope::default());
    reviewed.all_assets = mode;
    Editing::new(reviewed, catalog, false)
}

#[test]
fn policy_tree_keeps_hidden_members_and_parent_totals_when_changing_one_host() {
    let mut edit = editor(Some(true));
    let data = edit.catalog.data.clone();
    let db = data.paths["生产/数据库"];
    let parent = data.paths["生产"];
    assert_eq!(edit.visible.first(), Some(&Node::Group(data.paths["测试"])));
    assert_eq!(edit.before.counts.total, 2);
    assert!(data.assets[1].jump_only);
    edit.toggle(parent);
    edit.search("tag:查询".to_owned());
    assert_eq!(edit.filtered_count(db), 1);
    edit.draft.toggle_group("生产/数据库".into());
    edit.modified(None);
    assert_eq!(edit.preview.groups[parent].denied, 2);
    assert_eq!(edit.filtered_count(db), 1);
    let blocked = edit.draft.clone();
    let asset = &data.assets[1];
    let path = &data.groups[asset.group].path;
    edit.draft.change(asset, path, Change::Except);
    edit.modified(Some(1));
    assert_eq!(edit.preview.groups[parent].allowed, 1);
    assert_eq!(edit.preview.groups[db].denied, 1);
    assert_eq!(edit.preview.delta(&edit.before), (0, 1));
    assert!(edit.draft.needs_review(&blocked));
    assert!(edit.draft.grants.is_empty());
    edit.search(String::new());
    assert_eq!(edit.filtered_count(db), 0);
    edit.exceptions = true;
    edit.search(String::new());
    assert!(edit.visible.contains(&Node::Asset(1)));
    assert!(!edit.visible.contains(&Node::Asset(0)));
    assert!(edit.visible.contains(&Node::Group(parent)));
}

#[test]
fn policy_tree_honors_all_matching_rules_and_separate_grants() {
    for mode in [Some(false), None] {
        let mut edit = editor(mode);
        let asset = &edit.catalog.data.assets[1];
        let path = "生产/数据库/容灾";
        let rules = &mut edit.draft;
        rules.toggle_group("生产".into());
        rules.change(asset, path, Change::Except);
        assert_eq!(rules.evaluate(asset, path).state, State::MissingGrant);
        assert_eq!(rules.all_assets, mode);
        rules.toggle_group("生产/数据库".into());
        assert_eq!(rules.evaluate(asset, path).state, State::Denied);
        rules.change(asset, path, Change::Except);
        rules.change(asset, path, Change::Grant);
        assert_eq!(rules.evaluate(asset, path).state, State::Available);
        assert_eq!(rules.grants[0].sudo, SudoPolicy::Disabled);
        rules.change(asset, path, Change::Exclude);
        assert!(
            rules
                .scope
                .denied_groups
                .iter()
                .all(|g| g.except_identities.is_empty())
        );
        rules.change(asset, path, Change::Inherit);
        assert_eq!(rules.evaluate(asset, path).state, State::Denied);
        assert_eq!(rules.evaluate(asset, "测试").state, State::Available);
        assert_eq!(rules.all_assets, mode);
    }
}

#[test]
fn policy_tree_empty_future_groups_and_dormant_sudo_are_reviewed() {
    let mut edit = editor(Some(true));
    let data = edit.catalog.data.clone();
    edit.draft
        .set_grant(&data.assets[1], Some(SudoPolicy::Saved));
    edit.draft.toggle_group("未来".into());
    edit.draft.toggle_group("生产".into());
    edit.modified(None);
    assert_eq!(edit.pending_count, 1);
    let protected = edit.draft.clone();
    edit.draft.toggle_group("未来".into());
    assert!(edit.draft.needs_review(&protected));
    edit.draft.toggle_group("生产".into());
    edit.modified(None);
    assert_eq!(edit.preview.outcomes[1].sudo, Some(SudoPolicy::Saved));
    assert!(edit.draft.needs_review(&protected));
    assert_eq!(edit.pending_count, 0);
}
