use std::{
    collections::HashSet,
    fs::File,
    io::{ErrorKind, Read},
    path::Path,
};

use myshelltool_core::{AuthMethod, ConnectionAsset, ConnectionAssetStore, write_atomic};
use serde::{Deserialize, Serialize};

use myshelltool_desktop::{
    asset_lock::{verify_directory, verify_path},
    gateway_asset::{is_gateway_asset, is_gateway_tag},
};

const FILE: &str = "jump-settings.json";
const MAX_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryIdentity {
    pub id: String,
    host: String,
    port: u16,
    username: String,
    method: AuthMethod,
    upstream: Option<String>,
    scope: Vec<String>,
}

impl EntryIdentity {
    pub fn of(asset: &ConnectionAsset) -> Self {
        let mut scope: Vec<_> = asset
            .tags
            .iter()
            .filter(|tag| is_gateway_tag(tag))
            .cloned()
            .collect();
        scope.sort_unstable();
        Self {
            id: asset.id.clone(),
            host: asset.host.clone(),
            port: asset.port,
            username: asset.username.clone(),
            method: asset.auth_method.clone(),
            upstream: asset.jump_host.clone(),
            scope,
        }
    }

    pub fn resolve<'a>(&self, assets: &'a [ConnectionAsset]) -> Option<&'a ConnectionAsset> {
        let asset = unique_asset(assets, &self.id)?;
        (Self::of(asset) == *self).then_some(asset)
    }
}

pub fn unique_asset<'a>(assets: &'a [ConnectionAsset], id: &str) -> Option<&'a ConnectionAsset> {
    let mut matches = assets
        .iter()
        .filter(|asset| asset.id.eq_ignore_ascii_case(id));
    let asset = matches.next()?;
    (asset.id == id && matches.next().is_none()).then_some(asset)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JumpRole {
    Shared,
    JumpOnly,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RoleSetting {
    entry: EntryIdentity,
    role: JumpRole,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupRoute {
    Direct,
    Jump(EntryIdentity),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupSetting {
    group: String,
    route: GroupRoute,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayLink {
    pub entry: EntryIdentity,
    pub instance: String,
    pub address: std::net::Ipv4Addr,
    pub control_port: u16,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JumpSettings {
    version: u8,
    roles: Vec<RoleSetting>,
    groups: Vec<GroupSetting>,
    relays: Vec<RelayLink>,
}

impl Default for JumpSettings {
    fn default() -> Self {
        Self {
            version: 1,
            roles: Vec::new(),
            groups: Vec::new(),
            relays: Vec::new(),
        }
    }
}

impl JumpSettings {
    pub fn role(&self, asset: &ConnectionAsset) -> Option<JumpRole> {
        self.roles
            .iter()
            .find(|item| item.entry.id == asset.id && item.entry == EntryIdentity::of(asset))
            .map(|item| item.role)
    }

    pub fn set_role(&mut self, asset: &ConnectionAsset, role: Option<JumpRole>) {
        self.roles.retain(|item| item.entry.id != asset.id);
        if let Some(role) = role {
            self.roles.push(RoleSetting {
                entry: EntryIdentity::of(asset),
                role,
            });
        }
    }

    pub fn default_for(&self, group: &str) -> Option<(&str, &GroupRoute)> {
        let mut current = group;
        loop {
            if let Some(item) = self.groups.iter().find(|item| item.group == current) {
                return Some((&item.group, &item.route));
            }
            current = current.rsplit_once('/')?.0;
        }
    }

    pub fn set_default(&mut self, group: &str, route: Option<GroupRoute>) {
        self.groups.retain(|item| item.group != group);
        if let Some(route) = route {
            self.groups.push(GroupSetting {
                group: group.into(),
                route,
            });
        }
    }

    pub fn linked_groups(&self, entry: &str) -> impl Iterator<Item = &str> {
        self.groups
            .iter()
            .filter_map(move |item| match &item.route {
                GroupRoute::Jump(id) if id.id == entry => Some(item.group.as_str()),
                _ => None,
            })
    }

    pub fn groups_under(&self, path: &str) -> impl Iterator<Item = &str> {
        self.groups
            .iter()
            .filter(move |item| {
                item.group == path
                    || item
                        .group
                        .strip_prefix(path)
                        .is_some_and(|tail| tail.starts_with('/'))
            })
            .map(|item| item.group.as_str())
    }

    pub fn relay(&self, asset: &ConnectionAsset) -> Option<&RelayLink> {
        self.relays
            .iter()
            .find(|link| link.entry.id == asset.id && link.entry == EntryIdentity::of(asset))
    }

    pub fn link_relay(&mut self, link: RelayLink) {
        self.relays.retain(|item| item.entry.id != link.entry.id);
        self.relays.push(link);
    }

    pub fn unlink_relay(&mut self, id: &str) {
        self.relays.retain(|item| item.entry.id != id);
    }

    fn validate(&self) -> Result<(), String> {
        fn unique<'a>(keys: impl Iterator<Item = &'a str>) -> bool {
            let mut seen = HashSet::new();
            keys.into_iter()
                .all(|key| !key.is_empty() && seen.insert(key))
        }
        if self.version != 1
            || !unique(self.roles.iter().map(|item| item.entry.id.as_str()))
            || !unique(self.groups.iter().map(|item| item.group.as_str()))
            || !unique(self.relays.iter().map(|item| item.entry.id.as_str()))
            || self
                .groups
                .iter()
                .any(|item| myshelltool_core::validate_group_path(&item.group).is_err())
            || self.relays.iter().any(|item| {
                item.control_port == 0
                    || item.instance.is_empty()
                    || item.instance.len() > 255
                    || item.instance.chars().any(char::is_control)
            })
        {
            return Err("跳板设置的格式或版本无效，原文件已保留。".into());
        }
        Ok(())
    }
}

pub fn jump_only(asset: &ConnectionAsset, settings: Option<&JumpSettings>) -> bool {
    is_gateway_asset(asset)
        || settings.and_then(|value| value.role(asset)) == Some(JumpRole::JumpOnly)
}

pub fn load(root: &Path) -> Result<JumpSettings, String> {
    let path = root.join(FILE);
    verify_directory(root)?;
    verify_path(&path, false)?;
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(JumpSettings::default()),
        Err(_) => return Err("无法读取跳板设置，原文件已保留。".into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "无法读取跳板设置，原文件已保留。")?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("跳板设置超出大小上限，原文件已保留。".into());
    }
    let settings: JumpSettings =
        serde_json::from_slice(&bytes).map_err(|_| "跳板设置无法解析，原文件已保留。")?;
    settings.validate()?;
    Ok(settings)
}

pub fn save(root: &Path, settings: &JumpSettings) -> Result<(), String> {
    settings.validate()?;
    let path = root.join(FILE);
    verify_path(&path, false)?;
    let bytes = serde_json::to_vec_pretty(settings).map_err(|_| "无法编码跳板设置。")?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("跳板设置超出大小上限。".into());
    }
    write_atomic(path, bytes).map_err(|_| "无法保存跳板设置，原文件已保留。".into())
}

pub fn group_exists(book: &ConnectionAssetStore, group: &str) -> bool {
    book.groups
        .iter()
        .map(String::as_str)
        .chain(book.assets.iter().map(|asset| asset.group.as_str()))
        .any(|path| {
            path == group
                || path
                    .strip_prefix(group)
                    .is_some_and(|tail| tail.starts_with('/'))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::asset_metadata;

    #[test]
    fn defaults_use_ancestors_by_component_and_direct_stops_inheritance() {
        let mut settings = JumpSettings::default();
        let host = asset_metadata(
            "id".into(),
            "Jump".into(),
            "jump.invalid".into(),
            22,
            "user".into(),
            String::new(),
        );
        settings.set_default("项目甲", Some(GroupRoute::Jump(EntryIdentity::of(&host))));
        settings.set_default("项目甲/测试", Some(GroupRoute::Direct));
        assert!(matches!(
            settings.default_for("项目甲/测试/应用"),
            Some(("项目甲/测试", GroupRoute::Direct))
        ));
        assert!(matches!(
            settings.default_for("项目甲/生产"),
            Some(("项目甲", GroupRoute::Jump(_)))
        ));
        assert!(settings.default_for("项目甲二").is_none());
    }
}
