//! Preflight structural changes while the caller holds the native asset lock.
//! Individual moves intentionally inherit the new group without migrating rules.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use myshelltool_core::{
    ConnectionAsset, ConnectionAssetStore,
    mcp_scope::{McpScope, canonical_group_path, group_matches},
};

use super::{McpScopeState, McpScopeStore};

#[derive(Debug)]
pub struct GroupConflict {
    pub message: String,
    pub protect: Option<String>,
}

impl From<String> for GroupConflict {
    fn from(message: String) -> Self {
        Self {
            message,
            protect: None,
        }
    }
}

fn scope_for_change(state: McpScopeState) -> Result<Option<McpScope>, String> {
    match state {
        McpScopeState::Invalid => {
            Err("无法核实 MCP 授权范围。请先在 MCP 面板核对，原目录已保留。".into())
        }
        // Lifting a temporary global block must not expose a renamed subtree.
        McpScopeState::Configured(scope)
            if !scope.denied_groups.is_empty()
                || !scope.allowed_groups.is_empty()
                || !scope.allowed_tags.is_empty() =>
        {
            Ok(Some(scope))
        }
        _ => Ok(None),
    }
}

fn path(raw: &str) -> Result<String, String> {
    if raw.trim().is_empty() {
        return Ok("未分组".into());
    }
    canonical_group_path(raw).ok_or_else(|| "无法核实资产分组路径，原目录已保留。".into())
}

// None means no group exclusion. For overlapping rules only the intersection
// of their exceptions can pass. Comparing paths alone would miss a destination
// where the same asset already has a dormant exception.
fn exceptions<'a>(scope: &'a McpScope, group: &str) -> Option<BTreeSet<&'a str>> {
    let mut rules = scope
        .denied_groups
        .iter()
        .filter(|rule| group_matches(&rule.path, group));
    let mut ids: BTreeSet<_> = rules
        .next()?
        .except_identities
        .iter()
        .map(String::as_str)
        .collect();
    for rule in rules {
        ids.retain(|id| rule.except_identities.iter().any(|value| value == id));
    }
    Some(ids)
}

fn loses_protection(scope: &McpScope, source: &str, target: &str) -> bool {
    exceptions(scope, source).is_some_and(|before| {
        exceptions(scope, target).is_none_or(|after| !after.is_subset(&before))
    })
}

fn within_allow_list(scope: &McpScope, group: &str, tags: &[String]) -> bool {
    (scope.allowed_groups.is_empty() && scope.allowed_tags.is_empty())
        || scope
            .allowed_groups
            .iter()
            .any(|rule| group_matches(rule, group))
        || tags.iter().any(|tag| scope.allowed_tags.contains(tag))
}

fn expands_allow_list(
    scope: &McpScope,
    asset: &ConnectionAsset,
    source: &str,
    target: &str,
    tags: &[String],
) -> bool {
    !scope.denied_asset_ids.contains(&asset.id)
        && !within_allow_list(scope, source, &asset.tags)
        && within_allow_list(scope, target, tags)
        && exceptions(scope, target).is_none_or(|ids| !ids.is_empty())
}

/// `None` dissolves a group into its parent, including all its descendants.
pub fn guard_group_change(
    root: &Path,
    store: &ConnectionAssetStore,
    old: &str,
    rename: Option<&str>,
) -> Result<(), GroupConflict> {
    let Some(scope) = scope_for_change(McpScopeStore::for_profile(root).refresh().state)? else {
        return Ok(());
    };
    check_group_change(&scope, store, old, rename)
}

fn check_group_change(
    scope: &McpScope,
    store: &ConnectionAssetStore,
    old: &str,
    rename: Option<&str>,
) -> Result<(), GroupConflict> {
    let source = path(old)?;
    let target = path(rename.unwrap_or_else(|| old.rsplit_once('/').map_or("未分组", |(p, _)| p)))?;
    let destination = |p: &str| {
        if rename.is_some() {
            format!("{target}{}", &p[source.len()..])
        } else {
            target.clone()
        }
    };
    let mut paths: BTreeMap<String, Vec<&ConnectionAsset>> = BTreeMap::new();
    paths.entry(source.clone()).or_default();
    for rule in &scope.denied_groups {
        if group_matches(&source, &rule.path) {
            paths.entry(path(&rule.path)?).or_default();
        }
    }
    for asset in &store.assets {
        if group_matches(&source, &asset.group) {
            paths.entry(path(&asset.group)?).or_default().push(asset);
        }
    }
    for (before, members) in &paths {
        let after = destination(before);
        if !loses_protection(scope, before, &after)
            && !members
                .iter()
                .any(|asset| expands_allow_list(scope, asset, before, &after, &asset.tags))
        {
            continue;
        }
        let count: usize = paths
            .iter()
            .filter(|(group, _)| group_matches(before, group))
            .map(|(_, assets)| assets.len())
            .sum();
        let existing = store
            .assets
            .iter()
            .filter(|asset| {
                !group_matches(&source, &asset.group)
                    && group_matches(
                        &after,
                        if asset.group.trim().is_empty() {
                            "未分组"
                        } else {
                            &asset.group
                        },
                    )
            })
            .count();
        let already_excluded = scope.denied_groups.iter().any(|rule| rule.path == after);
        let action = if already_excluded {
            "请先核对目标组的单机放行。"
        } else {
            "请先排除目标分组，再重试。"
        };
        return Err(GroupConflict {
            message: format!(
                "「{before}」移至「{after}」可能扩大 MCP 访问。涉及 {count} 台，目标另有 {existing} 台。{action}"
            ),
            protect: (!already_excluded).then_some(after),
        });
    }
    Ok(())
}

/// Bulk restore may change paths and labels together. New IDs inherit normal
/// policy. Never migrate a grant by display name or by matching an endpoint.
#[cfg(feature = "sync")]
pub(crate) fn guard_restore(
    root: &Path,
    before: &ConnectionAssetStore,
    after: &ConnectionAssetStore,
) -> Result<(), String> {
    if before == after {
        return Ok(());
    }
    let Some(scope) = scope_for_change(McpScopeStore::for_profile(root).refresh().state)? else {
        return Ok(());
    };
    check_restore(&scope, before, after)
}

#[cfg(any(test, feature = "sync"))]
fn check_restore(
    scope: &McpScope,
    before: &ConnectionAssetStore,
    after: &ConnectionAssetStore,
) -> Result<(), String> {
    let mut previous = std::collections::HashMap::new();
    for asset in &before.assets {
        if previous.insert(&asset.id, asset).is_some() {
            return Err("原目录存在重复资产标识，无法核实 MCP 分组保护。".into());
        }
    }
    for asset in &after.assets {
        let Some(old) = previous.get(&asset.id) else {
            continue;
        };
        let source = path(&old.group)?;
        let target = path(&asset.group)?;
        if loses_protection(scope, &source, &target)
            || expands_allow_list(scope, old, &source, &target, &asset.tags)
        {
            return Err(format!(
                "恢复「{source}」到「{target}」可能扩大 MCP 访问。请先在本机授权范围中保护目标分组并核对例外。"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use myshelltool_core::mcp_scope::DeniedGroup;

    fn group(path: &str) -> DeniedGroup {
        DeniedGroup {
            path: path.into(),
            except_identities: Vec::new(),
        }
    }

    fn catalog(path: &str) -> ConnectionAssetStore {
        let asset = serde_json::from_value(serde_json::json!({
            "id": "demo", "name": "合成主机", "group": path, "tags": [], "host": "demo.invalid",
            "username": "test", "port": 22, "auth_method": "Password", "status": "Idle",
            "last_connected": ""
        }))
        .unwrap();
        ConnectionAssetStore {
            assets: vec![asset],
            groups: vec![path.into()],
        }
    }

    #[test]
    fn temporary_deny_all_does_not_suspend_group_protection() {
        let scope = scope_for_change(McpScopeState::Configured(McpScope {
            denied_groups: vec![group("生产/数据库")],
            ..McpScope::deny_all()
        }))
        .unwrap()
        .unwrap();
        let store = catalog("生产/数据库/容灾");
        let conflict = check_group_change(&scope, &store, "生产", Some("新区")).unwrap_err();
        assert_eq!(conflict.protect.as_deref(), Some("新区/数据库"));
        assert!(conflict.message.contains("涉及 1 台"));
        assert!(check_restore(&scope, &store, &catalog("新区/数据库/容灾")).is_err());
        assert!(scope_for_change(McpScopeState::Invalid).is_err());
    }

    #[test]
    fn rename_guards_descendants_and_empty_protected_paths_before_any_write() {
        let mut scope = McpScope {
            denied_groups: vec![group("生产/数据库")],
            ..Default::default()
        };
        let mut store = catalog("生产/数据库/容灾");
        for _ in 0..2 {
            let conflict = check_group_change(&scope, &store, "生产", Some("归档")).unwrap_err();
            assert_eq!(conflict.protect.as_deref(), Some("归档/数据库"));
            assert!(check_group_change(&scope, &store, "生产测试", Some("演示")).is_ok());
            store.assets.clear();
        }
        scope.denied_groups.push(group("归档/数据库"));
        check_group_change(&scope, &store, "生产", Some("归档")).unwrap();
        assert_eq!(scope.denied_groups.len(), 2);
    }

    #[test]
    fn dissolve_and_merge_never_activate_a_dormant_destination_exception() {
        let mut scope = McpScope {
            denied_groups: vec![group("生产/数据库"), group("生产")],
            ..Default::default()
        };
        let store = catalog("生产/数据库/容灾");
        check_group_change(&scope, &store, "生产/数据库", None).unwrap();
        scope.denied_groups[1]
            .except_identities
            .push("b".repeat(64));
        assert!(check_group_change(&scope, &store, "生产/数据库", None).is_err());
        assert!(check_group_change(&scope, &store, "生产/数据库", Some("生产/应用")).is_err());
        assert_eq!(
            check_group_change(&scope, &store, "生产", None)
                .unwrap_err()
                .protect
                .as_deref(),
            Some("未分组")
        );
    }

    #[test]
    fn bulk_restore_checks_group_and_tag_expansion_but_keeps_individual_moves_separate() {
        let before = catalog("生产/数据库");
        let mut after = catalog("测试");
        let mut scope = McpScope {
            denied_groups: vec![group("生产")],
            ..Default::default()
        };
        assert!(check_restore(&scope, &before, &after).is_err());
        scope.denied_groups.push(group("测试"));
        check_restore(&scope, &before, &after).unwrap();
        scope.denied_groups.clear();
        scope.allowed_tags.push("报表".into());
        after.assets[0].tags.push("报表".into());
        assert!(check_restore(&scope, &before, &after).is_err());
        scope.denied_asset_ids.push("demo".into());
        check_restore(&scope, &before, &after).unwrap();
    }
}
