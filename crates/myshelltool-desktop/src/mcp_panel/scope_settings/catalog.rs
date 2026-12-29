//! Read-only, ordered and credential-free projection of the asset book.
//! The workbench supplies the identity proof after projecting connection metadata.
use super::safe_label;
use myshelltool_core::{ConnectionAssetStore, mcp_scope::canonical_group_path};
use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    sync::Arc,
};

pub(super) type Validation = Arc<dyn Fn() -> bool + Send + Sync>;

#[derive(Clone, Default)]
pub struct McpPolicyCatalog {
    pub(super) data: Rc<Catalog>,
    pub(super) guard: Option<Validation>,
}

impl PartialEq for McpPolicyCatalog {
    fn eq(&self, other: &Self) -> bool {
        self.guard.is_some() == other.guard.is_some() && self.data == other.data
    }
}
impl Eq for McpPolicyCatalog {}

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Catalog {
    pub groups: Vec<Group>,
    pub paths: BTreeMap<String, usize>,
    pub roots: Vec<usize>,
    pub tags: BTreeSet<String>,
    pub assets: Vec<Asset>,
    pub ids: BTreeMap<String, Option<usize>>,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Group {
    pub path: String,
    pub label: String,
    pub depth: usize,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub assets: Vec<usize>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Asset {
    pub id: String,
    pub name: String,
    pub address: String,
    pub group: usize,
    pub tags: Vec<String>,
    search: String,
    pub jump_only: bool,
    pub identity: Option<String>,
    pub unavailable: Option<String>,
}

impl Asset {
    pub fn matches(&self, query: &str, group: &str) -> bool {
        if let Some(tag) = query
            .strip_prefix("tag:")
            .or_else(|| query.strip_prefix("标签:"))
        {
            self.tags
                .iter()
                .any(|value| value.to_lowercase().contains(tag.trim()))
        } else if let Some(path) = query
            .strip_prefix("group:")
            .or_else(|| query.strip_prefix("分组:"))
        {
            group.to_lowercase().contains(path.trim())
        } else {
            self.search.contains(query)
        }
    }
}

impl Catalog {
    fn insert_group(&mut self, raw: &str) -> usize {
        let path = if raw.trim().is_empty() {
            "未分组".to_owned()
        } else {
            canonical_group_path(raw).unwrap_or_else(|| raw.to_owned())
        };
        if let Some(id) = self.paths.get(&path) {
            return *id;
        }
        let mut parent = None;
        let mut prefix = String::new();
        // Keep every valid ancestor for scope totals; only indentation is capped.
        let parts: Vec<_> = if path.split('/').any(|p| p.trim().is_empty()) {
            vec![path.as_str()]
        } else {
            path.split('/').collect()
        };
        for (depth, part) in parts.into_iter().enumerate() {
            if depth > 0 {
                prefix.push('/');
            }
            prefix.push_str(part);
            let id = *self.paths.entry(prefix.clone()).or_insert_with(|| {
                let index = self.groups.len();
                self.groups.push(Group {
                    path: prefix.clone(),
                    label: safe_label(part),
                    depth,
                    parent,
                    ..Default::default()
                });
                match parent {
                    Some(p) => self.groups[p].children.push(index),
                    None => self.roots.push(index),
                }
                index
            });
            parent = Some(id);
        }
        parent.expect("a group always has a component")
    }

    pub fn ancestors(&self, group: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(Some(group), |idx| self.groups[*idx].parent)
    }
}

impl McpPolicyCatalog {
    pub fn from_store(store: &ConnectionAssetStore) -> Self {
        let mut data = Catalog::default();
        for path in &store.groups {
            data.insert_group(path);
        }
        for asset in &store.assets {
            if crate::gateway_asset::is_gateway_asset(asset) {
                continue;
            }
            let group = data.insert_group(&asset.group);
            let idx = data.assets.len();
            data.groups[group].assets.push(idx);
            data.tags.extend(asset.tags.iter().cloned());
            let name = safe_label(&asset.name);
            let name = if name.is_empty()
                || name == asset.id
                || asset.id.len() >= 8 && name.contains(&asset.id)
            {
                "资产名称已隐藏".to_owned()
            } else {
                name
            };
            let address = format!(
                "{}@{}:{}",
                safe_label(&asset.username),
                safe_label(&asset.host),
                asset.port
            );
            let search = format!(
                "{name} {address} {} {}",
                data.groups[group].path,
                asset.tags.join(" ")
            )
            .to_lowercase();
            data.assets.push(Asset {
                id: asset.id.clone(),
                name,
                address,
                group,
                tags: asset.tags.clone(),
                search,
                jump_only: false,
                identity: None,
                unavailable: Some("暂不可后台连接".into()),
            });
            let id = data.ids.entry(asset.id.clone()).or_insert(Some(idx));
            if *id != Some(idx) {
                if let Some(previous) = *id {
                    data.assets[previous].unavailable = Some("资产标识重复".into());
                }
                data.assets[idx].unavailable = Some("资产标识重复".into());
                *id = None;
            }
        }
        data.roots.sort_by_key(|&i| data.groups[i].path == "未分组");
        Self {
            data: Rc::new(data),
            guard: None,
        }
    }
    pub fn set_asset_context(
        &mut self,
        id: &str,
        jump_only: bool,
        identity: Option<String>,
        unavailable: Option<String>,
    ) {
        let Some(&Some(index)) = self.data.ids.get(id) else {
            return;
        };
        let asset = &mut Rc::make_mut(&mut self.data).assets[index];
        asset.jump_only = jump_only;
        asset.identity = identity;
        asset.unavailable = unavailable;
    }
    pub fn set_validation(&mut self, guard: Validation) {
        self.guard = Some(guard);
    }
}
