use std::collections::{BTreeMap, BTreeSet};

use myshelltool_core::{ConnectionAsset, ConnectionAssetStore, sync::SyncVaultData};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SideChange {
    LocalOnly,
    BackupOnly,
    Both,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReviewKind {
    Connection,
    Group,
}

#[derive(Clone, Debug)]
pub struct ReviewRow {
    pub kind: ReviewKind,
    pub change: SideChange,
    pub local: Option<ReviewEntry>,
    pub backup: Option<ReviewEntry>,
    pub changes: Vec<&'static str>,
    pub moved: bool,
}

#[derive(Clone, Debug)]
pub struct ReviewEntry {
    pub name: String,
    pub position: usize,
    pub group: Option<String>,
    pub empty_group: Option<bool>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ReviewCounts {
    pub connections: usize,
    pub groups: usize,
    pub empty_groups: usize,
}

#[derive(Debug, Default)]
pub struct ReviewDetails {
    pub local: ReviewCounts,
    pub backup: Option<ReviewCounts>,
    pub rows: Vec<ReviewRow>,
    pub local_only: usize,
    pub backup_only: usize,
    pub changed_connections: usize,
    pub local_only_groups: usize,
    pub backup_only_groups: usize,
    pub connection_order_changed: bool,
    pub group_order_changed: bool,
    pub order_only: bool,
}

#[derive(Clone, Copy, Default)]
struct Group {
    declared: bool,
    count: usize,
    position: usize,
}

pub(super) fn compare(
    local: &ConnectionAssetStore,
    backup: Option<&ConnectionAssetStore>,
    vault: Option<&SyncVaultData>,
    sensitive: &[&str],
    compare_contents: bool,
) -> Result<ReviewDetails, String> {
    let local_connections = connections(local)?;
    let local_groups = groups(local)?;
    let mut result = ReviewDetails {
        local: counts(local, &local_groups),
        ..ReviewDetails::default()
    };
    let Some(backup) = backup else {
        return Ok(result);
    };
    let backup_connections = connections(backup)?;
    let backup_groups = groups(backup)?;
    result.backup = Some(counts(backup, &backup_groups));
    if !compare_contents {
        return Ok(result);
    }
    let names = SafeNames::new(local, backup, vault, sensitive);
    let (local_order, backup_order) = relative_order(&local_connections, &backup_connections);
    let (local_group_order, backup_group_order) = relative_order(
        &local_groups
            .iter()
            .filter(|(_, group)| group.declared)
            .map(|(path, group)| (*path, (group.position, ())))
            .collect(),
        &backup_groups
            .iter()
            .filter(|(_, group)| group.declared)
            .map(|(path, group)| (*path, (group.position, ())))
            .collect(),
    );
    let mut content_changed = false;
    for id in local.assets.iter().map(|asset| asset.id.as_str()).chain(
        backup
            .assets
            .iter()
            .map(|asset| asset.id.as_str())
            .filter(|id| !local_connections.contains_key(id)),
    ) {
        let local = local_connections.get(id);
        let backup = backup_connections.get(id);
        let change = side(local, backup);
        let changes = match (local, backup) {
            (Some((_, local)), Some((_, backup))) => connection_changes(local, backup),
            _ => Vec::new(),
        };
        let moved = local_order.get(id) != backup_order.get(id);
        result.connection_order_changed |= moved;
        match change {
            SideChange::LocalOnly => result.local_only += 1,
            SideChange::BackupOnly => result.backup_only += 1,
            SideChange::Both => result.changed_connections += usize::from(!changes.is_empty()),
        }
        if change != SideChange::Both || !changes.is_empty() || moved {
            let entry = |(position, asset): &(usize, &ConnectionAsset)| ReviewEntry {
                name: names.display_name(&asset.name),
                position: *position,
                group: grouped(&asset.group).then(|| names.display_name(&asset.group)),
                empty_group: None,
            };
            content_changed |= change != SideChange::Both || !changes.is_empty();
            result.rows.push(ReviewRow {
                kind: ReviewKind::Connection,
                change,
                local: local.map(entry),
                backup: backup.map(entry),
                changes,
                moved,
            });
        }
    }
    let group_paths: BTreeSet<_> = local_groups
        .keys()
        .chain(backup_groups.keys())
        .copied()
        .collect();
    for path in group_paths {
        let local = local_groups.get(path);
        let backup = backup_groups.get(path);
        let change = side(local, backup);
        let moved = local_group_order.get(path) != backup_group_order.get(path);
        result.group_order_changed |= moved;
        let mut changes = Vec::new();
        if let (Some(local), Some(backup)) = (local, backup) {
            if local.declared != backup.declared {
                changes.push("显式分组声明");
            }
            if (local.count == 0) != (backup.count == 0) {
                changes.push("空分组状态");
            }
        }
        match change {
            SideChange::LocalOnly => result.local_only_groups += 1,
            SideChange::BackupOnly => result.backup_only_groups += 1,
            SideChange::Both => {}
        }
        if change != SideChange::Both || !changes.is_empty() || moved {
            let entry = |group: &Group| ReviewEntry {
                name: names.display_name(path),
                position: group.position,
                group: None,
                empty_group: Some(group.count == 0),
            };
            content_changed |= change != SideChange::Both || !changes.is_empty();
            result.rows.push(ReviewRow {
                kind: ReviewKind::Group,
                change,
                local: local.map(entry),
                backup: backup.map(entry),
                changes,
                moved,
            });
        }
    }
    result.order_only =
        !content_changed && (result.connection_order_changed || result.group_order_changed);
    Ok(result)
}

fn side<T>(local: Option<&T>, backup: Option<&T>) -> SideChange {
    match (local, backup) {
        (Some(_), None) => SideChange::LocalOnly,
        (None, Some(_)) => SideChange::BackupOnly,
        _ => SideChange::Both,
    }
}

fn connections(
    store: &ConnectionAssetStore,
) -> Result<BTreeMap<&str, (usize, &ConnectionAsset)>, String> {
    let mut result = BTreeMap::new();
    for (index, asset) in store.assets.iter().enumerate() {
        if asset.id.trim().is_empty()
            || result
                .insert(asset.id.as_str(), (index + 1, asset))
                .is_some()
        {
            return Err("连接标识为空或重复，无法审阅同步。原有数据未改动。".into());
        }
    }
    Ok(result)
}

fn groups(store: &ConnectionAssetStore) -> Result<BTreeMap<&str, Group>, String> {
    let mut result = BTreeMap::new();
    let mut insert = |path, position, declared, count| -> Result<(), String> {
        myshelltool_core::asset_store::validate_group_path(path)
            .map_err(|_| "分组路径无效，无法审阅同步。原有数据未改动。")?;
        for (end, separator) in path
            .match_indices('/')
            .chain(std::iter::once((path.len(), "")))
        {
            let entry = result.entry(&path[..end]).or_insert(Group::default());
            entry.count += count;
            if declared && separator.is_empty() {
                if entry.declared {
                    return Err("显式分组重复，无法审阅同步。原有数据未改动。".into());
                }
                entry.declared = true;
                entry.position = position;
            }
        }
        Ok(())
    };
    for (index, path) in store.groups.iter().enumerate() {
        if !grouped(path) {
            return Err("备份分组声明无效，无法审阅同步。原有数据未改动。".into());
        }
        insert(path.as_str(), index + 1, true, 0)?;
    }
    for asset in &store.assets {
        if grouped(&asset.group) {
            insert(asset.group.as_str(), 0, false, 1)?;
        }
    }
    for (index, group) in result
        .values_mut()
        .filter(|group| !group.declared)
        .enumerate()
    {
        group.position = store.groups.len() + index + 1;
    }
    Ok(result)
}

fn grouped(path: &str) -> bool {
    !path.is_empty() && path != "未分组"
}

fn counts(store: &ConnectionAssetStore, groups: &BTreeMap<&str, Group>) -> ReviewCounts {
    ReviewCounts {
        connections: store.assets.len(),
        groups: groups.len(),
        empty_groups: groups.values().filter(|group| group.count == 0).count(),
    }
}

fn relative_order<'a, T>(
    local: &BTreeMap<&'a str, (usize, T)>,
    backup: &BTreeMap<&'a str, (usize, T)>,
) -> (BTreeMap<&'a str, usize>, BTreeMap<&'a str, usize>) {
    let ranks = |side: &BTreeMap<&'a str, (usize, T)>, other: &BTreeMap<&'a str, (usize, T)>| {
        let mut shared: Vec<_> = side
            .iter()
            .filter(|(id, _)| other.contains_key(**id))
            .map(|(id, (position, _))| (*position, *id))
            .collect();
        shared.sort_unstable();
        shared
            .into_iter()
            .enumerate()
            .map(|(rank, (_, id))| (id, rank))
            .collect()
    };
    (ranks(local, backup), ranks(backup, local))
}

fn connection_changes(local: &ConnectionAsset, backup: &ConnectionAsset) -> Vec<&'static str> {
    [
        (local.name != backup.name, "显示名称"),
        (
            local.host != backup.host
                || local.port != backup.port
                || local.username != backup.username,
            "登录身份",
        ),
        (local.auth_method != backup.auth_method, "认证方式"),
        (
            local.private_key_path != backup.private_key_path
                || local.credential_id != backup.credential_id
                || local.passphrase_credential_id != backup.passphrase_credential_id
                || local.private_key_credential_id != backup.private_key_credential_id,
            "凭据或引用",
        ),
        (local.group != backup.group, "所属分组"),
        (local.tags != backup.tags, "标签"),
        (local.jump_host != backup.jump_host, "跳板设置"),
        (
            local.connect_timeout_secs != backup.connect_timeout_secs
                || local.keepalive_interval_secs != backup.keepalive_interval_secs,
            "连接参数",
        ),
        (
            local.status != backup.status || local.last_connected != backup.last_connected,
            "记录状态",
        ),
    ]
    .into_iter()
    .filter_map(|(changed, label)| changed.then_some(label))
    .collect()
}

struct SafeNames<'a> {
    exact: BTreeSet<&'a str>,
    embedded: BTreeMap<usize, BTreeSet<&'a str>>,
}

impl<'a> SafeNames<'a> {
    fn new(
        local: &'a ConnectionAssetStore,
        backup: &'a ConnectionAssetStore,
        vault: Option<&'a SyncVaultData>,
        sensitive: &[&'a str],
    ) -> Self {
        let mut names = Self {
            exact: BTreeSet::new(),
            embedded: BTreeMap::new(),
        };
        for asset in local.assets.iter().chain(backup.assets.iter()).chain(
            vault
                .into_iter()
                .flat_map(|vault| &vault.assets_store.assets),
        ) {
            for value in [
                Some(asset.id.as_str()),
                asset.credential_id.as_deref(),
                asset.passphrase_credential_id.as_deref(),
                asset.private_key_credential_id.as_deref(),
                asset.private_key_path.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                names.protect(value, 8);
            }
        }
        for item in vault.into_iter().flat_map(|vault| &vault.credentials) {
            names.protect(&item.id, 8);
            names.protect(&item.secret, 4);
        }
        for value in sensitive {
            names.protect(value, 4);
        }
        names
    }

    fn protect(&mut self, value: &'a str, embedded_min: usize) {
        if value.is_empty() || value.len() > 400 || value.chars().count() > 100 {
            return;
        }
        self.exact.insert(value);
        if value.chars().count() >= embedded_min {
            self.embedded.entry(value.len()).or_default().insert(value);
        }
    }

    fn contains_protected(&self, name: &str) -> bool {
        self.exact.contains(name.trim())
            || name.char_indices().any(|(start, _)| {
                self.embedded
                    .range(..=name.len() - start)
                    .any(|(length, values)| {
                        name.get(start..start + length)
                            .is_some_and(|part| values.contains(part))
                    })
            })
    }

    fn display_name(&self, name: &str) -> String {
        if name.chars().take(101).count() > 100 || self.contains_protected(name) {
            return "名称已隐藏".to_owned();
        }
        let lower = name.to_ascii_lowercase();
        let raw = name.trim();
        if raw.is_empty()
            || name.chars().any(|ch| ch.is_control() || matches!(ch, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'))
            || myshelltool_core::redact::redact_output(name) != name
            || ["ghp_", "github_pat_", "gho_", "ghu_", "ghs_", "ghr_", "private key", "bearer ", "authorization:", "password=", "token=", "secret=", ":password", ":passphrase", ":private_key", ".ssh", ".pem", ".ppk", ".key", "file://"].iter().any(|fragment| lower.contains(fragment))
            || raw.starts_with(['/', '\\', '~']) || raw.contains('\\')
            || raw.as_bytes().get(1..3) == Some(b":/")
            || (raw.len() >= 24 && raw.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'-'))
        {
            "名称已隐藏".to_owned()
        } else {
            raw.to_owned()
        }
    }
}
