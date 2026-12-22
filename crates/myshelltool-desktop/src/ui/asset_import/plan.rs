use std::collections::{HashMap, HashSet};

use myshelltool_core::{
    ConnectionAsset, ConnectionAssetStore, asset_import::ImportIndex, ensure_asset_group,
    jump_chain::jump_host_of, upsert_connection_asset, validate_group_path,
};

use super::{Target, jump};

pub(super) const MAX_ROWS: usize = 1000;

pub(super) struct Candidate {
    pub(super) asset: ConnectionAsset,
    pub(super) original_name: String,
    pub(super) selected: bool,
    pub(super) blocked: Option<&'static str>,
    pub(super) needs_rename: bool,
    pub(super) expected_hop: Option<String>,
    route: Vec<String>,
    pub(super) route_titles: Vec<String>,
}

impl Candidate {
    pub(super) fn new(asset: ConnectionAsset, blocked: Option<&'static str>) -> Self {
        Self {
            original_name: asset.name.clone(),
            asset,
            selected: false,
            blocked,
            needs_rename: false,
            expected_hop: None,
            route: Vec::new(),
            route_titles: Vec::new(),
        }
    }

    pub(super) fn matches(&self, query: &str) -> bool {
        self.asset.name.to_lowercase().contains(query)
            || self.original_name.to_lowercase().contains(query)
            || self.asset.host.to_lowercase().contains(query)
    }
}

pub(super) struct Preview {
    pub(super) rows: Vec<Candidate>,
    pub(super) groups: Vec<String>,
    pub(super) include_groups: bool,
    pub(super) omitted: usize,
    pub(super) warnings: Vec<String>,
    pub(super) baseline: ConnectionAssetStore,
}

pub(super) fn name_key(value: &str) -> String {
    value.trim().to_lowercase()
}

pub(super) fn validate_metadata(name: &str, group: &str) -> Result<(), &'static str> {
    if name.trim().is_empty() || name.chars().any(char::is_control) || name.len() > 512 {
        return Err("名称不能为空、含控制字符或超过 512 字节。");
    }
    if group.chars().any(char::is_control)
        || group.len() > 512
        || (!group.trim().is_empty()
            && (validate_group_path(group).is_err()
                || group.split('/').any(|part| part.trim().is_empty())))
    {
        return Err("分组路径无效。请用斜杠分隔非空层级，最多 512 字节。");
    }
    Ok(())
}

impl Preview {
    pub(super) fn new(
        mut rows: Vec<Candidate>,
        groups: Vec<String>,
        omitted: usize,
        mut warnings: Vec<String>,
        store: &ConnectionAssetStore,
    ) -> Result<Self, String> {
        if rows.len() + omitted > MAX_ROWS {
            return Err(format!("本次导入最多 {MAX_ROWS} 条记录，请拆分文件。"));
        }
        if warnings.len() > 50 {
            let remaining = warnings.len() - 50;
            warnings.truncate(50);
            warnings.push(format!("另有 {remaining} 条解析提示，请按较小文件预览。"));
        }
        for row in &mut rows {
            let target = Target::from_asset(&row.asset);
            if store
                .assets
                .iter()
                .any(|asset| crate::ui::gateway::is_gateway_target(asset, &target))
            {
                row.blocked = Some("本机已有同一网关端点。请使用专用网关向导管理。");
            }
        }
        let mut combined = store.assets.clone();
        combined.extend(rows.iter().map(|row| row.asset.clone()));
        let expected: HashMap<_, _> = rows
            .iter()
            .filter(|row| row.blocked.is_none())
            .map(|row| (row.asset.id.clone(), row.expected_hop.clone()))
            .collect();
        let mut index = ImportIndex::from_store(store);
        for row in &mut rows {
            if row.blocked.is_some() {
                continue;
            }
            let asset = &row.asset;
            if let Some(first) = jump_host_of(asset) {
                match jump::ordered_assets(&combined, first, &Target::from_asset(asset)) {
                    Ok(hops) if matches_source_route(&asset.id, &hops, &expected) => {
                        row.route = hops.iter().map(|hop| hop.id.clone()).collect();
                        row.route_titles = hops
                            .iter()
                            .map(|hop| Target::from_asset(hop).title())
                            .collect();
                    }
                    _ => {
                        row.blocked = Some(
                            "完整跳板链必须由本文件中无歧义的新资产组成，已有资产不能代替跳板。",
                        );
                        continue;
                    }
                }
            }
            row.needs_rename = index.has_name(&asset.name)
                || index
                    .endpoint(&asset.host, asset.port, &asset.username)
                    .is_some();
            if !row.needs_rename {
                row.selected = true;
                index.insert(&asset.host, asset.port, &asset.username, &asset.name);
            }
        }
        let mut preview = Self {
            rows,
            include_groups: !groups.is_empty(),
            groups,
            omitted,
            warnings,
            baseline: store.clone(),
        };
        // Dependency conflicts default to skipped. The user can select the required hop first.
        loop {
            let selected = preview.selected_ids();
            let mut changed = false;
            for row in &mut preview.rows {
                if row.selected && row.route.iter().any(|id| !selected.contains(id)) {
                    row.selected = false;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        Ok(preview)
    }

    pub(super) fn selected_names(&self) -> HashMap<String, usize> {
        let mut names = HashMap::new();
        for row in self.rows.iter().filter(|row| row.selected) {
            *names.entry(name_key(&row.asset.name)).or_default() += 1;
        }
        names
    }

    pub(super) fn selected_ids(&self) -> HashSet<String> {
        self.rows
            .iter()
            .filter(|row| row.selected)
            .map(|row| row.asset.id.clone())
            .collect()
    }

    pub(super) fn row_issue(
        row: &Candidate,
        existing: &ImportIndex,
        selected: &HashMap<String, usize>,
    ) -> Option<&'static str> {
        if let Some(blocked) = row.blocked {
            return Some(blocked);
        }
        if let Err(error) = validate_metadata(&row.asset.name, &row.asset.group) {
            return Some(error);
        }
        let name = name_key(&row.asset.name);
        if row.needs_rename && name == name_key(&row.original_name) {
            return Some("同名或重复端点，默认跳过。改名后可勾选并新增为独立连接。");
        }
        if existing.has_name(&row.asset.name) {
            return Some("名称已存在，请改名。");
        }
        if selected.get(&name).copied().unwrap_or(0) > usize::from(row.selected) {
            return Some("与本批已选项重名，请改名。");
        }
        None
    }

    pub(super) fn route_missing(row: &Candidate, selected: &HashSet<String>) -> bool {
        row.route.iter().any(|id| !selected.contains(id))
    }

    pub(super) fn select_usable(&mut self, query: &str) {
        let existing = ImportIndex::from_store(&self.baseline);
        let mut selected = self.selected_names();
        let mut ids = self.selected_ids();
        loop {
            let mut changed = false;
            for row in &mut self.rows {
                if !row.selected
                    && row.matches(query)
                    && Self::row_issue(row, &existing, &selected).is_none()
                    && !Self::route_missing(row, &ids)
                {
                    row.selected = true;
                    *selected.entry(name_key(&row.asset.name)).or_default() += 1;
                    ids.insert(row.asset.id.clone());
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    pub(super) fn apply(
        &self,
        store: &mut ConnectionAssetStore,
        default_group: &str,
    ) -> Result<(), String> {
        if *store != self.baseline {
            return Err("资产已在预览后变化，确认已失效。请重新预览。".into());
        }
        let default_group = default_group.trim();
        validate_metadata("导入", default_group)?;
        let selected = self.selected_names();
        let ids = self.selected_ids();
        let existing = ImportIndex::from_store(store);
        if ids.is_empty() && !self.include_groups {
            return Err("请选择需要导入的连接或分组。".into());
        }
        let mut next = store.clone();
        if self.include_groups {
            for group in &self.groups {
                ensure_asset_group(&mut next, group).map_err(|_| "导入分组校验失败。")?;
            }
        }
        for (i, row) in self.rows.iter().enumerate().filter(|(_, row)| row.selected) {
            if let Some(reason) = Self::row_issue(row, &existing, &selected) {
                return Err(format!("第 {} 项：{reason}", i + 1));
            }
            if Self::route_missing(row, &ids) {
                return Err(format!("第 {} 项缺少已选跳板。请选择完整跳板链。", i + 1));
            }
            if next.assets.iter().any(|asset| asset.id == row.asset.id) {
                return Err("新连接标识冲突，请重新预览。".into());
            }
            let mut asset = row.asset.clone();
            if asset.group.is_empty() {
                asset.group = default_group.into();
            }
            upsert_connection_asset(&mut next, asset).map_err(|_| "导入资产校验失败。")?;
        }
        for row in self
            .rows
            .iter()
            .filter(|row| row.selected && !row.route.is_empty())
        {
            let asset = &row.asset;
            let first = jump_host_of(asset).ok_or("无法核对已选跳板链。")?;
            let route = jump::ordered_assets(&next.assets, first, &Target::from_asset(asset));
            if !route.is_ok_and(|hops| hops.iter().map(|hop| &hop.id).eq(row.route.iter())) {
                return Err("勾选的连接使跳板地址不唯一，请取消重复端点。".into());
            }
        }
        for (asset, first) in store
            .assets
            .iter()
            .filter_map(|asset| jump_host_of(asset).map(|hop| (asset, hop)))
        {
            let target = Target::from_asset(asset);
            let route_changed = match (
                jump::ordered_assets(&store.assets, first, &target),
                jump::ordered_assets(&next.assets, first, &target),
            ) {
                (Ok(before), Ok(after)) => !after
                    .iter()
                    .map(|hop| &hop.id)
                    .eq(before.iter().map(|hop| &hop.id)),
                (Err(_), Err(_)) => false,
                _ => true,
            };
            if route_changed {
                return Err("选中的连接会改变既有资产的跳板链。请取消对应跳板端点后重试。".into());
            }
        }
        *store = next;
        Ok(())
    }
}

fn matches_source_route(
    target: &str,
    hops_from_target: &[&ConnectionAsset],
    expected: &HashMap<String, Option<String>>,
) -> bool {
    let mut dependent = target;
    for hop in hops_from_target {
        if expected.get(dependent).and_then(Option::as_deref) != Some(hop.id.as_str()) {
            return false;
        }
        dependent = &hop.id;
    }
    expected.get(dependent).is_some_and(Option::is_none)
}
