use std::collections::{BTreeMap, HashMap, HashSet};

use myshelltool_core::{
    AuthMethod, ConnectionAsset, ConnectionAssetStore, ConnectionStatus,
    jump_chain::{jump_host_of, parse_jump_host},
    validate_connection_asset,
};
use serde::{Deserialize, de::IgnoredAny};

use super::{
    Target, jump,
    plan::{Candidate, MAX_ROWS, Preview, validate_metadata},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    assets: Vec<Row>,
    #[serde(default)]
    groups: Vec<String>,
}

#[derive(Deserialize)]
struct Row {
    #[serde(flatten)]
    asset: ConnectionAsset,
    #[serde(flatten)]
    unknown: BTreeMap<String, IgnoredAny>,
}

pub(super) fn preview(text: &str, current: &ConnectionAssetStore) -> Result<Preview, String> {
    let source: Source = serde_json::from_str(text)
        .map_err(|_| "所选 JSON 不是支持的连接资产格式，未导入任何数据。")?;
    let source_count = source.assets.len();
    if source_count > MAX_ROWS || source.groups.len() > MAX_ROWS {
        return Err(format!(
            "本次导入最多 {MAX_ROWS} 条连接和分组记录，请拆分文件。"
        ));
    }
    let mut warnings = Vec::new();
    let mut groups = Vec::new();
    let mut existing_groups = current
        .groups
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    for group in &source.groups {
        if group != group.trim() || group.is_empty() || validate_metadata("导入", group).is_err()
        {
            return Err("JSON 中存在无效分组路径。未导入任何连接。".into());
        }
        if group != "未分组" && existing_groups.insert(group) {
            groups.push(group.clone());
        }
    }
    let sources: Vec<_> = source
        .assets
        .into_iter()
        .map(|row| (row, format!("import-{:032x}", rand::random::<u128>())))
        .collect();
    let mut endpoints = HashMap::new();
    for (row, id) in &sources {
        let key = (jump::normalized_host(row.asset.host.trim()), row.asset.port);
        endpoints
            .entry(key)
            .and_modify(|prior| *prior = None)
            .or_insert_with(|| Some(id.clone()));
    }
    let mut rows = Vec::new();
    for (mut row, id) in sources {
        if !row.unknown.is_empty() || !supported(&row.asset) {
            continue;
        }
        let asset = &mut row.asset;
        // Source IDs, key paths and credential references have no authority in a native profile.
        asset.id = id;
        asset.credential_id = None;
        asset.private_key_credential_id = None;
        asset.passphrase_credential_id = None;
        asset.private_key_path = None;
        asset.status = ConnectionStatus::Idle;
        asset.last_connected.clear();
        let (expected_hop, blocked) = if let Some(first) = jump_host_of(asset) {
            let expected = parse_jump_host(first)
                .ok()
                .and_then(|(host, port)| endpoints.get(&(jump::normalized_host(&host), port)))
                .and_then(Clone::clone);
            let blocked = expected
                .is_none()
                .then_some("旧 JSON 中的跳板端点缺失或有歧义，不能替换成其他连接。");
            (expected, blocked)
        } else {
            (None, None)
        };
        let mut candidate = Candidate::new(row.asset, blocked);
        candidate.expected_hop = expected_hop;
        rows.push(candidate);
    }
    let omitted = source_count - rows.len();
    if omitted > 0 {
        warnings.push(
            "含未知字段、无效地址、网关标记或不受支持设置的连接已跳过。网关请使用专用向导。".into(),
        );
    }
    warnings
        .push("保留已识别的分组、标签、认证方式与网络时限。请重新配置凭据和核对主机指纹。".into());
    Preview::new(rows, groups, omitted, warnings, current)
}

fn supported(asset: &ConnectionAsset) -> bool {
    asset.auth_method != AuthMethod::Token
        && !myshelltool_desktop::gateway_asset::is_gateway_asset(asset)
        && validate_connection_asset(asset).is_ok()
        && Target::validate(&asset.host, &asset.port.to_string(), &asset.username)
            .is_ok_and(|target| target.host == asset.host && target.username == asset.username)
        && validate_metadata(&asset.name, &asset.group).is_ok()
        && !asset.host.contains(['%', '*', '?'])
        && !asset.username.chars().any(char::is_whitespace)
        && asset
            .tags
            .iter()
            .all(|tag| !tag.chars().any(char::is_control))
        && (asset.group.is_empty() || asset.group == asset.group.trim())
        && asset.jump_host.as_ref().is_none_or(|value| {
            !value.chars().any(char::is_control)
                && !value.trim().is_empty()
                && myshelltool_core::jump_chain::parse_jump_host(value).is_ok()
        })
        && asset.connect_timeout_secs.is_none_or(|value| value != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn store() -> ConnectionAssetStore {
        ConnectionAssetStore {
            assets: vec![],
            groups: vec![],
        }
    }

    fn row(name: &str, host: &str, jump: Option<&str>) -> Value {
        json!({
            "id": format!("old-{name}"), "name":name, "host":host,"port":22,"username":"synthetic",
            "auth_method":"PrivateKey","group":"测试/一组","tags":["example"],"status":"Connected",
            "last_connected":"synthetic-time","credentialId":"old-secret-ref",
            "passphraseCredentialId":"old-passphrase-ref","privateKeyCredentialId":"old-key-ref",
            "private_key_path":"<previous-key-path>","jumpHost":jump,
            "connectTimeoutSecs":12,"keepaliveIntervalSecs":40,
        })
    }

    #[test]
    fn manual_legacy_preview_retains_metadata_and_complete_jump_route_but_no_local_identity() {
        let target = row(
            "目标",
            "target.example.invalid",
            Some("jump.example.invalid"),
        );
        let jump = row("跳板", "jump.example.invalid", None);
        let text =
            json!({"assets":[target,jump], "groups":["测试/一组","测试/空分组"]}).to_string();
        let existing = store();
        let prepared = preview(&text, &existing).unwrap();
        assert_eq!(prepared.rows.len(), 2);
        assert_eq!(prepared.groups, ["测试/一组", "测试/空分组"]);
        let host = &prepared.rows[0].asset;
        assert!(host.id.starts_with("import-"));
        assert_eq!(host.tags, ["example"]);
        assert_eq!(host.jump_host.as_deref(), Some("jump.example.invalid"));
        assert_eq!(host.connect_timeout_secs, Some(12));
        assert_eq!(host.keepalive_interval_secs, Some(40));
        assert_eq!(host.status, ConnectionStatus::Idle);
        assert!(
            host.credential_id.is_none()
                && host.passphrase_credential_id.is_none()
                && host.private_key_credential_id.is_none()
                && host.private_key_path.is_none()
                && host.last_connected.is_empty()
        );
        assert!(existing.assets.is_empty());
    }

    #[test]
    fn missing_or_duplicate_jump_and_unsupported_fields_do_not_downgrade_to_direct() {
        let mut existing = store();
        let hop = row("既有跳板", "jump.example.invalid", None);
        existing.assets.push(serde_json::from_value(hop).unwrap());
        let target = row(
            "目标",
            "target.example.invalid",
            Some("jump.example.invalid"),
        );
        let duplicate = row("另一跳板", "jump.example.invalid", None);
        let mut unsupported = row("未知字段", "other.example.invalid", None);
        unsupported["proxy_command"] = Value::String("synthetic marker".into());
        let text = json!({"assets":[target,duplicate,unsupported]}).to_string();
        let prepared = preview(&text, &existing).unwrap();
        assert!(prepared.rows.iter().all(|row| !row.selected));
        assert!(prepared.rows[0].blocked.is_some());
        assert!(prepared.rows[1].needs_rename);
        assert_eq!(prepared.omitted, 1);
        assert!(!prepared.warnings.join(" ").contains("synthetic marker"));
    }

    #[test]
    fn filtered_legacy_hop_still_makes_its_raw_endpoint_ambiguous() {
        let target = row(
            "目标",
            "target.example.invalid",
            Some("relay.example.invalid"),
        );
        let valid = row("有效跳板", "relay.example.invalid", None);
        let mut filtered = row("被过滤的同端点跳板", "RELAY.example.invalid", None);
        filtered["auth_method"] = Value::String("Token".into());
        filtered["username"] = Value::String("unrelated-user".into());
        let data = json!({"assets":[target, valid, filtered]}).to_string();
        let prepared = preview(&data, &store()).unwrap();
        assert!(prepared.rows[0].blocked.is_some());
        assert!(!prepared.rows[0].selected);
        assert!(prepared.rows[1].selected);
        assert_eq!(prepared.omitted, 1);
    }
}
