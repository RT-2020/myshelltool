use std::collections::BTreeSet;

use myshelltool_core::{ConnectionAsset, ConnectionAssetStore, jump_chain::jump_host_of};
use myshelltool_desktop::auth::{IdentityStore, ServiceCredential, TrustedHost};

use super::{Target, jump};
use crate::jump_settings::{GroupRoute, JumpSettings, jump_only, unique_asset};

pub(super) struct Row {
    pub id: String,
    pub name: String,
    pub old_path: String,
    pub new_path: String,
    pub issue: Option<String>,
    pub affected: Vec<String>,
}

pub(super) struct Batch {
    pub assets: ConnectionAssetStore,
    pub settings: JumpSettings,
    pub group: String,
    pub route: GroupRoute,
    pub rows: Vec<Row>,
    pub selected: BTreeSet<String>,
    pins: Vec<TrustedHost>,
}

impl Batch {
    pub fn preview(
        assets: &ConnectionAssetStore,
        settings: &JumpSettings,
        group: &str,
        identity: &IdentityStore,
    ) -> Result<Self, String> {
        let (_, route) = settings
            .default_for(group)
            .ok_or("请先设置此分组的默认路径。")?;
        let pins = identity.trusted_hosts()?;
        let dependencies = jump::Dependencies::new(&assets.assets);
        let rows = assets
            .assets
            .iter()
            .filter(|asset| in_group(asset, group) && !jump_only(asset, Some(settings)))
            .map(|asset| {
                let old_path = jump::path_label(&assets.assets, asset).unwrap_or_else(|_| {
                    format!(
                        "无法核对 · {}",
                        asset.jump_host.as_deref().unwrap_or("直连")
                    )
                });
                let proposal = proposed(assets, asset, route, identity, &pins);
                let (new_path, issue) = match proposal {
                    Ok(next) => match jump::path_label(&assets.assets, &next) {
                        Ok(path) => (path, None),
                        Err(issue) => (String::new(), Some(issue)),
                    },
                    Err(issue) => (String::new(), Some(issue)),
                };
                Row {
                    id: asset.id.clone(),
                    name: asset.name.clone(),
                    old_path,
                    new_path,
                    issue,
                    affected: dependencies
                        .for_entry(asset)
                        .iter()
                        .map(|item| item.name.clone())
                        .collect(),
                }
            })
            .collect();
        Ok(Self {
            assets: assets.clone(),
            settings: settings.clone(),
            group: group.into(),
            route: route.clone(),
            rows,
            selected: BTreeSet::new(),
            pins,
        })
    }

    pub fn apply(
        &self,
        assets: &mut ConnectionAssetStore,
        settings: &JumpSettings,
        identity: &IdentityStore,
    ) -> Result<(), String> {
        let pins = identity.trusted_hosts()?;
        if *assets != self.assets
            || *settings != self.settings
            || self.selected.is_empty()
            || self.pins != pins
        {
            return Err("预览已失效或尚未选择主机，请重新预览。".into());
        }
        let mut next = assets.clone();
        let dependencies = jump::Dependencies::new(&assets.assets);
        for id in &self.selected {
            let old = unique_asset(&assets.assets, id)
                .filter(|asset| in_group(asset, &self.group) && !jump_only(asset, Some(settings)))
                .ok_or("所选主机已变化，请重新核对。")?;
            let unselected = dependencies
                .for_entry(old)
                .into_iter()
                .filter(|item| !self.selected.contains(&item.id))
                .map(|item| item.name.as_str())
                .collect::<Vec<_>>();
            if !unselected.is_empty() {
                return Err(format!(
                    "「{}」仍被未选中的主机引用：{}",
                    old.name,
                    unselected.join("、")
                ));
            }
            let changed = proposed(assets, old, &self.route, identity, &pins)?;
            let index = next
                .assets
                .iter()
                .position(|asset| asset.id == *id)
                .ok_or("所选主机已不存在。")?;
            next.assets[index] = changed;
        }
        for item in next
            .assets
            .iter()
            .filter(|item| self.selected.contains(&item.id))
        {
            jump::validate_jump_setting(&next.assets, item)?;
            require_ready(&next, item, &pins)?;
        }
        *assets = next;
        Ok(())
    }
}

fn in_group(asset: &ConnectionAsset, group: &str) -> bool {
    asset.group == group
        || asset
            .group
            .strip_prefix(group)
            .is_some_and(|tail| tail.starts_with('/'))
}

fn proposed(
    assets: &ConnectionAssetStore,
    old: &ConnectionAsset,
    route: &GroupRoute,
    identity: &IdentityStore,
    pins: &[TrustedHost],
) -> Result<ConnectionAsset, String> {
    if unique_asset(&assets.assets, &old.id).is_none() {
        return Err("主机标识有歧义。".into());
    }
    let mut next = old.clone();
    next.jump_host = match route {
        GroupRoute::Direct => None,
        GroupRoute::Jump(entry) => Some(jump::checked_choice(&assets.assets, old, entry)?),
    };
    let unchanged = match (jump_host_of(old), jump_host_of(&next)) {
        (None, None) => true,
        (Some(a), Some(b)) => myshelltool_core::jump_chain::parse_jump_host(a)
            .ok()
            .zip(myshelltool_core::jump_chain::parse_jump_host(b).ok())
            .is_some_and(|(a, b)| {
                a.1 == b.1 && jump::normalized_host(&a.0) == jump::normalized_host(&b.0)
            }),
        _ => false,
    };
    if unchanged {
        return Err("路径相同，无需更改。".into());
    }
    if !ServiceCredential::for_asset(identity, old)
        .services()?
        .is_empty()
        || !ServiceCredential::for_asset(identity, &next)
            .services()?
            .is_empty()
    {
        return Err("路径关联本机 sudo 配置，请单独编辑该主机。".into());
    }
    require_ready(assets, &next, pins)?;
    Ok(next)
}

fn require_ready(
    assets: &ConnectionAssetStore,
    target: &ConnectionAsset,
    pins: &[TrustedHost],
) -> Result<(), String> {
    let Some(value) = jump_host_of(target) else {
        return Ok(());
    };
    for hop in jump::scoped_route(&assets.assets, value, &Target::from_asset(target))? {
        jump::noninteractive_authentication(hop)
            .map_err(|reason| format!("跳板「{}」：{reason}", hop.name))?;
        let mut endpoint = Target::from_asset(hop);
        endpoint.host = jump::normalized_host(&endpoint.host);
        if !pins.iter().any(|pin| pin.endpoint == endpoint.endpoint()) {
            return Err(format!("尚未核对跳板「{}」的主机指纹。", hop.name));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::asset_metadata;

    fn asset(id: &str, upstream: Option<&str>) -> ConnectionAsset {
        let mut asset = asset_metadata(
            id.into(),
            id.into(),
            format!("{id}.invalid"),
            22,
            "ops".into(),
            "验收环境".into(),
        );
        asset.jump_host = upstream.map(str::to_owned);
        asset
    }

    #[test]
    fn batch_rejects_indirect_changes_and_stale_preview_then_updates_only_selected_paths() {
        let root = std::env::temp_dir().canonicalize().unwrap()
            .join(format!("mst-jump-preview-{:032x}", rand::random::<u128>()));
        assert!(!root.exists());
        let identities = IdentityStore::new(root).unwrap();
        let mut assets = ConnectionAssetStore {
            groups: vec!["验收环境".into()],
            assets: vec![
                asset("first", None),
                asset("middle", Some("first.invalid:22")),
                asset("target", Some("middle.invalid:22")),
                asset("other", Some("first.invalid:22")),
            ],
        };
        let old = assets.clone();
        let mut prefs = JumpSettings::default();
        prefs.set_default("验收环境", Some(GroupRoute::Direct));
        let mut batch = Batch::preview(&assets, &prefs, "验收环境", &identities).unwrap();
        assert!(batch.selected.is_empty());
        batch.selected.insert("middle".into());
        assert!(batch.apply(&mut assets, &prefs, &identities).is_err());
        assert_eq!(assets, old);
        batch.selected.insert("target".into());
        let mut stale = prefs.clone();
        stale.set_default("验收环境", None);
        assert!(batch.apply(&mut assets, &stale, &identities).is_err());
        assert_eq!(assets, old);
        batch.apply(&mut assets, &prefs, &identities).unwrap();
        assert!(assets.assets[1].jump_host.is_none());
        assert!(assets.assets[2].jump_host.is_none());
        assert_eq!(assets.assets[3], old.assets[3]);
    }
}
