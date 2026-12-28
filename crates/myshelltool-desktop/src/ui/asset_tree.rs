use std::collections::{BTreeMap, HashSet};

use myshelltool_core::{ConnectionAsset, ConnectionAssetStore, ConnectionStatus};
use myshelltool_desktop::gateway_asset::is_gateway_tag;

use super::Target;
use crate::assets::UNGROUPED;

const FAVORITE_TAG: &str = "favorite";

pub(super) fn favorite(asset: &ConnectionAsset) -> bool {
    asset
        .tags
        .iter()
        .any(|tag| tag.eq_ignore_ascii_case(FAVORITE_TAG))
}

pub(super) fn set_favorite(tags: &mut Vec<String>, enabled: bool) {
    tags.retain(|tag| !tag.eq_ignore_ascii_case(FAVORITE_TAG));
    if enabled {
        tags.push(FAVORITE_TAG.into());
    }
}

pub(super) fn tag_input(tags: &[String]) -> String {
    tags.iter()
        .filter(|tag| !tag.eq_ignore_ascii_case(FAVORITE_TAG) && !is_gateway_tag(tag))
        .cloned()
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn edited_tags(
    text: &str,
    existing: &[String],
    starred: bool,
) -> Result<Vec<String>, &'static str> {
    let mut tags = if text == tag_input(existing) {
        existing.to_vec()
    } else {
        let mut seen = HashSet::new();
        existing
            .iter()
            .filter(|tag| is_gateway_tag(tag))
            .cloned()
            .chain(
                text.split(|ch: char| ch.is_whitespace() || matches!(ch, '·' | ',' | '，' | '、'))
                    .filter(|part| !part.is_empty() && !is_gateway_tag(part) && seen.insert(*part))
                    .map(str::to_owned),
            )
            .collect()
    };
    let set = starred
        || tags
            .iter()
            .any(|tag| tag.eq_ignore_ascii_case(FAVORITE_TAG))
            && text != tag_input(existing);
    set_favorite(&mut tags, set);
    if tags.len() > 64
        || tags
            .iter()
            .any(|tag| tag.chars().count() > 80 || tag.chars().any(char::is_control))
    {
        return Err("标签最多 64 个，每个最多 80 个字符，且不能包含控制字符。");
    }
    Ok(tags)
}

pub(super) fn duplicate(asset: &ConnectionAsset, new_id: String) -> ConnectionAsset {
    let mut copy = asset.clone();
    copy.id = new_id;
    copy.name = format!("{} (副本)", asset.name);
    copy.status = ConnectionStatus::Idle;
    copy.last_connected.clear();
    copy.private_key_path = None;
    copy.credential_id = None;
    copy.passphrase_credential_id = None;
    copy.private_key_credential_id = None;
    copy
}

#[derive(Default)]
pub(super) struct Group<'a> {
    pub(super) name: &'a str,
    pub(super) path: String,
    pub(super) children: BTreeMap<&'a str, Group<'a>>,
    pub(super) assets: Vec<&'a ConnectionAsset>,
    pub(super) count: usize,
    order: usize,
    declared: bool,
}

impl<'a> Group<'a> {
    fn child(&mut self, path: &'a str, order: usize) -> &mut Self {
        if path.split('/').take(25).count() > 24 {
            return self.children.entry(path).or_insert_with(|| Group {
                name: path,
                path: path.to_owned(),
                order,
                ..Group::default()
            });
        }
        let mut parent = self;
        let mut full = String::new();
        for part in path.split('/').filter(|part| !part.is_empty()) {
            if !full.is_empty() {
                full.push('/');
            }
            full.push_str(part);
            parent = parent.children.entry(part).or_insert_with(|| Group {
                name: part,
                path: full.clone(),
                order,
                ..Group::default()
            });
        }
        parent
    }

    fn prune_and_count(&mut self) -> bool {
        self.children.retain(|_, child| child.prune_and_count());
        self.count = self.assets.len()
            + self
                .children
                .values()
                .map(|child| child.count)
                .sum::<usize>();
        self.declared || self.count > 0 || !self.children.is_empty()
    }

    pub(super) fn ordered_children(&self) -> impl Iterator<Item = &Self> {
        let mut children = self.children.values().collect::<Vec<_>>();
        children.sort_by_key(|child| (child.path == UNGROUPED, child.order));
        children.into_iter()
    }

    pub(super) fn find(&self, path: &str) -> Option<&Self> {
        if self.path == path {
            return Some(self);
        }
        let relative = if self.path.is_empty() {
            path
        } else {
            path.strip_prefix(&self.path)?.strip_prefix('/')?
        };
        self.children
            .get(relative)
            .or_else(|| self.children.get(relative.split('/').next()?))
            .and_then(|group| group.find(path))
    }
}

pub(super) fn group_parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

pub(super) fn unique_asset_index(store: &ConnectionAssetStore, id: &str) -> Option<usize> {
    let mut entries = store
        .assets
        .iter()
        .enumerate()
        .filter(|(_, asset)| asset.id == id);
    entries
        .next()
        .filter(|_| entries.next().is_none())
        .map(|(index, _)| index)
}

pub(super) fn move_asset_group(
    store: &mut ConnectionAssetStore,
    id: &str,
    expected: Option<&ConnectionAsset>,
    target: &str,
) -> Result<(), String> {
    super::asset_editor::validate_group(target, true)?;
    let index = unique_asset_index(store, id)
        .filter(|&index| expected.is_none_or(|expected| &store.assets[index] == expected))
        .ok_or("无法唯一核对要移动的资产，请刷新后重试。")?;
    let target = if target.is_empty() { UNGROUPED } else { target };
    if target != UNGROUPED {
        myshelltool_core::ensure_asset_group(store, target)?;
    }
    store.assets[index].group = target.to_owned();
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum GroupPlacement {
    Before,
    After,
}

pub(super) fn can_reorder_group(source: &str, target: &str) -> bool {
    !source.is_empty()
        && !target.is_empty()
        && source != UNGROUPED
        && target != UNGROUPED
        && source != target
        && group_parent(source) == group_parent(target)
}

pub(super) fn reorder_groups(
    store: &mut ConnectionAssetStore,
    source: &str,
    target: &str,
    placement: GroupPlacement,
) -> Result<(), String> {
    let invalid = "请选择同一级中仍存在的分组。";
    if !can_reorder_group(source, target) {
        return Err(invalid.into());
    }
    super::asset_editor::validate_group(source, false)?;
    super::asset_editor::validate_group(target, false)?;
    let parent = group_parent(source);
    let tree = tree(store, "", false, None);
    let mut siblings = tree
        .find(parent)
        .ok_or(invalid)?
        .ordered_children()
        .filter(|child| child.path != UNGROUPED)
        .map(|child| child.path.clone())
        .collect::<Vec<_>>();
    let from = siblings
        .iter()
        .position(|path| path == source)
        .ok_or(invalid)?;
    let target_index = siblings
        .iter()
        .position(|path| path == target)
        .ok_or(invalid)?;
    let to = target_index - usize::from(from < target_index)
        + usize::from(placement == GroupPlacement::After);
    if !super::tab_drag::reorder_to(&mut siblings, from, to) {
        return Ok(());
    }

    let sibling_key = |path: &str| -> Option<String> {
        let relative = if parent.is_empty() {
            path
        } else {
            path.strip_prefix(parent)?.strip_prefix('/')?
        };
        let name = relative.split('/').next()?;
        Some(if parent.is_empty() {
            name.into()
        } else {
            format!("{parent}/{name}")
        })
    };
    let mut buckets = siblings
        .iter()
        .cloned()
        .map(|path| (path, Vec::new()))
        .collect::<BTreeMap<_, _>>();
    for path in &store.groups {
        if let Some(bucket) = sibling_key(path).and_then(|key| buckets.get_mut(&key)) {
            bucket.push(path.clone());
        }
    }
    // Paths backed only by assets need a declaration to retain their new position.
    for path in &siblings {
        if buckets[path].is_empty() {
            super::asset_editor::validate_group(path, false)?;
            myshelltool_core::ensure_asset_group(store, path)?;
            buckets
                .get_mut(path)
                .expect("known sibling")
                .push(path.clone());
        }
    }
    let mut ranked = siblings
        .iter()
        .flat_map(|path| buckets[path].iter().cloned());
    let ordered = store
        .groups
        .iter()
        .map(|path| {
            if sibling_key(path).is_some_and(|key| buckets.contains_key(&key)) {
                ranked.next().expect("one entry per affected declaration")
            } else {
                path.clone()
            }
        })
        .collect::<Vec<_>>();
    myshelltool_core::reorder_asset_groups(store, &ordered)
        .map_err(|_| "分组顺序无法保存，原分组已保留。".into())
}

#[derive(Clone, Copy)]
enum Filter<'a> {
    General(&'a str),
    Tag(&'a str),
    Group(&'a str),
}

impl<'a> Filter<'a> {
    fn parse(query: &'a str) -> Self {
        if let Some(tag) = query
            .strip_prefix("tag:")
            .or_else(|| query.strip_prefix("标签:"))
        {
            return Self::Tag(tag.trim());
        }
        if let Some(group) = query
            .strip_prefix("group:")
            .or_else(|| query.strip_prefix("分组:"))
        {
            return Self::Group(group.trim());
        }
        Self::General(query)
    }

    fn declared(self, group: &str) -> bool {
        match self {
            Self::General(value) | Self::Group(value) => group.to_lowercase().contains(value),
            Self::Tag(_) => false,
        }
    }

    fn includes(self, asset: &ConnectionAsset) -> bool {
        let tag_contains = |query: &str| {
            asset
                .tags
                .iter()
                .any(|tag| tag.to_lowercase().contains(query))
        };
        let group = if asset.group.is_empty() {
            UNGROUPED
        } else {
            &asset.group
        };
        match self {
            Self::General(value) => {
                value.is_empty()
                    || asset.name.to_lowercase().contains(value)
                    || Target::from_asset(asset)
                        .title()
                        .to_lowercase()
                        .contains(value)
                    || group.to_lowercase().contains(value)
                    || tag_contains(value)
                    || match asset.auth_method {
                        myshelltool_core::AuthMethod::Password => "password 密码",
                        myshelltool_core::AuthMethod::PrivateKey => "private key 私钥",
                        myshelltool_core::AuthMethod::Token => "token 键盘交互",
                        myshelltool_core::AuthMethod::Agent => "agent 代理",
                    }
                    .contains(value)
            }
            Self::Tag(value) => tag_contains(value),
            Self::Group(value) => group.to_lowercase().contains(value),
        }
    }
}

pub(super) fn asset_matches(asset: &ConnectionAsset, normalized_query: &str) -> bool {
    Filter::parse(normalized_query).includes(asset)
}

pub(super) fn tree<'a>(
    store: &'a ConnectionAssetStore,
    query: &str,
    only_favorites: bool,
    settings: Option<&crate::jump_settings::JumpSettings>,
) -> Group<'a> {
    let filter = Filter::parse(query);
    let mut root = Group::default();
    // Insert every path in catalogue order before pruning so a search cannot
    // change the ordering of implicit parents or asset-derived groups.
    for (order, group) in store.groups.iter().enumerate() {
        root.child(group, order).declared |= !only_favorites && filter.declared(group);
    }
    for (order, asset) in store.assets.iter().enumerate() {
        if crate::jump_settings::jump_only(asset, settings) {
            continue;
        }
        let path = if asset.group.is_empty() {
            UNGROUPED
        } else {
            &asset.group
        };
        let group = root.child(path, store.groups.len() + order);
        if (!only_favorites || favorite(asset)) && filter.includes(asset) {
            group.assets.push(asset);
        }
    }
    root.prune_and_count();
    root
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::asset_metadata;

    fn asset(id: &str, group: &str, tags: Vec<&str>) -> ConnectionAsset {
        let mut asset = asset_metadata(
            id.into(),
            id.into(),
            format!("{id}.example"),
            22,
            "test".into(),
            group.into(),
        );
        asset.tags = tags.into_iter().map(str::to_owned).collect();
        asset
    }

    #[test]
    fn hierarchy_preserves_empty_groups_and_prunes_by_tag_group_and_favorite() {
        let store = ConnectionAssetStore {
            groups: vec!["运维/空组".into()],
            assets: vec![
                asset("db", "运维/数据库", vec!["生产", "favorite"]),
                asset("cache", "运维/数据库", vec!["测试"]),
                asset("misc", "", vec![]),
            ],
        };
        let all = tree(&store, "", false, None);
        assert_eq!(all.children["运维"].count, 2);
        assert_eq!(all.children["运维"].children["空组"].count, 0);
        assert_eq!(all.children[UNGROUPED].count, 1);
        let tagged = tree(&store, "tag:生产", false, None);
        assert_eq!(
            tagged.children["运维"].children["数据库"].assets[0].id,
            "db"
        );
        assert_eq!(tree(&store, "group:数据库", true, None).count, 1);
        assert_eq!(tree(&store, "tag:未知", true, None).count, 0);
    }

    #[test]
    fn sibling_order_moves_complete_subtrees_and_survives_filtering() {
        let mut store = ConnectionAssetStore {
            groups: ["Z/First", "A/Root", "Z/Second", "A/Root/Empty", "A/Peer"]
                .map(str::to_owned)
                .to_vec(),
            assets: vec![
                asset("visible", "Z/Second", vec!["selected"]),
                asset("other", "A/Peer", vec!["selected"]),
                asset("asset-only", "C/Child", vec![]),
                asset("ungrouped", "", vec![]),
            ],
        };
        let paths = |tree: &Group<'_>| {
            tree.ordered_children()
                .map(|item| item.path.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(paths(&tree(&store, "tag:selected", false, None)), ["Z", "A"]);
        assert_eq!(paths(&tree(&store, "", false, None)), ["Z", "A", "C", UNGROUPED]);
        reorder_groups(&mut store, "C", "A", GroupPlacement::Before).unwrap();
        assert_eq!(paths(&tree(&store, "", false, None)), ["Z", "C", "A", UNGROUPED]);
        assert_eq!(
            store.groups,
            [
                "Z/First",
                "Z/Second",
                "C",
                "A/Root",
                "A/Root/Empty",
                "A/Peer"
            ]
        );
        reorder_groups(&mut store, "A/Root", "A/Peer", GroupPlacement::After).unwrap();
        let all = tree(&store, "", false, None);
        assert_eq!(paths(all.find("A").unwrap()), ["A/Peer", "A/Root"]);
        assert!(all.find("A/Root/Empty").is_some() && all.find("C/Child").is_some());
        assert_eq!(paths(&tree(&store, "tag:selected", false, None)), ["Z", "A"]);
        let previous = store.clone();
        assert!(reorder_groups(&mut store, "Z", "A/Peer", GroupPlacement::After).is_err());
        assert!(reorder_groups(&mut store, "Z", UNGROUPED, GroupPlacement::After).is_err());
        assert_eq!(store, previous);
    }

    #[test]
    fn favorite_uses_shared_tags_and_copy_never_retains_credential_references() {
        let mut source = asset("db", "ops", vec!["existing tag", "Favorite"]);
        source.credential_id = Some("db:password".into());
        source.private_key_credential_id = Some("db:private_key".into());
        source.passphrase_credential_id = Some("db:passphrase".into());
        source.last_connected = "some time".into();
        assert!(favorite(&source));
        assert_eq!(
            edited_tags(&tag_input(&source.tags), &source.tags, false).unwrap(),
            ["existing tag"]
        );
        assert_eq!(
            edited_tags("生产、开发，prod prod", &[], true).unwrap(),
            ["生产", "开发", "prod", "favorite"]
        );
        let copy = duplicate(&source, "copy".into());
        assert!(copy.last_connected.is_empty());
        assert!(
            copy.credential_id.is_none()
                && copy.private_key_credential_id.is_none()
                && copy.passphrase_credential_id.is_none()
        );
        assert_eq!(copy.tags, source.tags);
    }

    #[test]
    fn ordinary_tag_edits_cannot_add_or_replace_gateway_restrictions() {
        let existing = vec![
            "gateway".into(),
            "gateway-allow:192.0.2.1:22".into(),
            "old".into(),
        ];
        assert_eq!(tag_input(&existing), "old");
        assert_eq!(
            edited_tags("new, gateway-allow:192.0.2.2:22", &existing, false).unwrap(),
            ["gateway", "gateway-allow:192.0.2.1:22", "new"]
        );
        assert_eq!(
            edited_tags("tag, gateway, gateway-allow:", &[], false).unwrap(),
            ["tag"]
        );
    }
}
