//! 只读连接元数据。CSV 未识别列不进入候选、错误详情、日志或 IPC。
use crate::{ssh_config::SshConfigHost, validate_group_path, ConnectionAssetStore};
use std::{collections::HashMap, net::IpAddr};

/// 只允许客户端选择可导入的元数据，拒绝传入已有 id、凭据或密钥正文。
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MetadataRow {
    original_name: String,
    name: String,
    host: String,
    port: u16,
    username: String,
    group: String,
    identity_file: Option<String>,
    jump_host: Option<String>,
}

pub struct ImportRow {
    pub host: SshConfigHost,
    pub group: Option<String>,
}

pub struct ImportPreview {
    pub rows: Vec<ImportRow>,
    pub warnings: Vec<String>,
}

fn header(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "name" | "alias" | "名称" | "别名" => Some("name"),
        "host" | "hostname" | "主机" | "地址" => Some("host"),
        "user" | "username" | "用户名" => Some("user"),
        "port" | "端口" => Some("port"),
        "group" | "分组" => Some("group"),
        _ => None,
    }
}

pub fn parse_csv(text: &str) -> Result<ImportPreview, String> {
    let mut csv = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_reader(text.trim_start_matches('\u{feff}').as_bytes());
    let fields = csv.headers().map_err(|_| "CSV 表头无效")?;
    let mut columns = HashMap::new();
    for (i, name) in fields.iter().enumerate() {
        if let Some(key) = header(name) {
            if columns.insert(key, i).is_some() {
                return Err("CSV 包含重复的元数据列".into());
            }
        }
    }
    if !columns.contains_key("host") || !columns.contains_key("user") {
        return Err("CSV 缺少主机或用户名列。请使用 host 和 username 表头".into());
    }
    let mut warnings = vec![];
    if columns.len() < fields.len() {
        warnings.push("仅导入名称、主机、用户名、端口和分组。其他列已忽略。".into());
    }
    let mut rows = vec![];
    for (idx, item) in csv.records().enumerate() {
        let line = idx + 2;
        let Ok(row) = item else {
            warnings.push(format!("第 {line} 条记录列数异常，已跳过"));
            continue;
        };
        let value = |name: &str| {
            columns
                .get(name)
                .and_then(|i| row.get(*i))
                .unwrap_or_default()
        };
        let host = value("host");
        let user = value("user");
        let port = if value("port").is_empty() {
            Some(22)
        } else {
            value("port").parse::<u16>().ok().filter(|p| *p > 0)
        };
        let Some(port) = port else {
            warnings.push(format!("第 {line} 条记录端口无效，已跳过"));
            continue;
        };
        if host.is_empty()
            || user.is_empty()
            || host.contains(['@', '/', '\\'])
            || host.contains(char::is_whitespace)
            || user.contains(['@', ':'])
            || user.contains(char::is_whitespace)
            || value("name").contains(char::is_control)
            || value("group").contains(char::is_control)
            || (!value("group").is_empty() && validate_group_path(value("group")).is_err())
        {
            warnings.push(format!(
                "第 {line} 条记录主机、用户名、名称或分组无效，已跳过"
            ));
            continue;
        }
        let alias = if value("name").is_empty() {
            host
        } else {
            value("name")
        };
        rows.push(ImportRow {
            host: SshConfigHost {
                alias: alias.into(),
                host: host.into(),
                port,
                username: Some(user.into()),
                identity_file: None,
                proxy_jump: None,
            },
            group: (!value("group").is_empty()).then(|| value("group").into()),
        });
    }
    Ok(ImportPreview { rows, warnings })
}

fn host_key(host: &str) -> String {
    let raw = host.trim();
    let inner = raw
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw);
    inner
        .parse::<IpAddr>()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|_| raw.to_ascii_lowercase())
}

/// 同时比对本机与批次内候选。端口、账号区分同一地址上的不同连接。
#[derive(Default)]
pub struct ImportIndex {
    names: std::collections::HashSet<String>,
    endpoints: HashMap<(String, u16, String), String>,
}

impl ImportIndex {
    pub fn from_store(store: &ConnectionAssetStore) -> Self {
        let mut index = Self::default();
        for item in &store.assets {
            index.insert(&item.host, item.port, &item.username, &item.name);
        }
        index
    }
    pub fn endpoint(&self, host: &str, port: u16, username: &str) -> Option<&str> {
        self.endpoints
            .get(&(host_key(host), port, username.trim().into()))
            .map(String::as_str)
    }
    pub fn has_name(&self, name: &str) -> bool {
        self.names.contains(&name.trim().to_lowercase())
    }
    pub fn insert(&mut self, host: &str, port: u16, username: &str, name: &str) {
        self.names.insert(name.trim().to_lowercase());
        self.endpoints
            .entry((host_key(host), port, username.trim().into()))
            .or_insert_with(|| name.to_string());
    }
}

/// 先在独立副本上验证整批，调用方最后原子保存一次。绝不根据输入更新已有 ID。
pub fn append_metadata(
    mut store: ConnectionAssetStore,
    rows: Vec<MetadataRow>,
) -> Result<ConnectionAssetStore, String> {
    use crate::{AuthMethod, ConnectionAsset, ConnectionStatus};
    if rows.is_empty() {
        return Err("请选择连接".into());
    }
    let mut index = ImportIndex::from_store(&store);
    for (i, row) in rows.into_iter().enumerate() {
        let name = row.name.trim();
        let host = row.host.trim();
        let username = row.username.trim();
        if index.has_name(name)
            || (index.endpoint(host, row.port, username).is_some()
                && name.eq_ignore_ascii_case(row.original_name.trim()))
        {
            return Err(format!(
                "已选第 {} 项与本机或本批次重复，未导入任何连接。请重新预览或改名",
                i + 1
            ));
        }
        let id = format!("import-{:032x}", rand::random::<u128>());
        if store.assets.iter().any(|a| a.id == id) {
            return Err("新连接标识冲突，已停止导入".into());
        }
        let identity = row.identity_file.filter(|s| !s.trim().is_empty());
        let asset = ConnectionAsset {
            id,
            name: name.into(),
            host: host.into(),
            username: username.into(),
            port: row.port,
            group: row.group.trim().to_string(),
            tags: vec![],
            status: ConnectionStatus::Idle,
            auth_method: if identity.is_some() {
                AuthMethod::PrivateKey
            } else {
                AuthMethod::Password
            },
            private_key_path: identity,
            jump_host: row.jump_host,
            last_connected: String::new(),
            credential_id: None,
            passphrase_credential_id: None,
            private_key_credential_id: None,
            connect_timeout_secs: None,
            keepalive_interval_secs: None,
        };
        crate::upsert_connection_asset(&mut store, asset)?;
        index.insert(host, row.port, username, name);
    }
    Ok(store)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bom_quotes_embedded_newline_and_ignored_columns() {
        let csv = "\u{feff}名称,host,username,port,group,extra\r\n\"a,\"\"b\"\"\",example.org,qa,,test,\"first\nsecond\"\r\n";
        let p = parse_csv(csv).unwrap();
        assert_eq!(p.rows.len(), 1);
        assert_eq!(p.rows[0].host.alias, "a,\"b\"");
        assert_eq!(p.rows[0].host.port, 22);
        assert_eq!(p.rows[0].group.as_deref(), Some("test"));
        assert_eq!(p.warnings.len(), 1);
        assert!(!p.warnings[0].contains("first"));
    }

    #[test]
    fn bad_rows_skipped_and_bad_headers_refused() {
        let csv =
            "host,user,port\none,qa,0\ntwo,qa,65536\n,,22\nok,qa,65535\nbad,too,many,columns\n";
        let result = parse_csv(csv).unwrap();
        assert_eq!(result.rows.len(), 1);
        assert_eq!(result.warnings.len(), 4);
        assert!(parse_csv("host,HostName,user").is_err());
        assert!(parse_csv("host,port").is_err());
    }

    #[test]
    fn batch_requires_explicit_rename_and_rejects_sensitive_fields() {
        let make = |name: &str| {
            serde_json::json!({
                "originalName":"test","name":name,"host":"example.invalid","username":"fixture","port":22,"group":"demo"
            })
        };
        let row = |name: &str| serde_json::from_value::<MetadataRow>(make(name)).unwrap();
        let baseline = ConnectionAssetStore {
            assets: vec![],
            groups: vec![],
        };
        assert!(append_metadata(baseline.clone(), vec![row("test"), row("test")]).is_err());
        let first = append_metadata(baseline, vec![row("test")]).unwrap();
        assert!(append_metadata(first.clone(), vec![row("test")]).is_err());
        let second = append_metadata(first.clone(), vec![row("renamed")]).unwrap();
        assert_eq!(second.assets[0], first.assets[0]);
        assert_ne!(second.assets[0].id, second.assets[1].id);
        assert!(second
            .assets
            .iter()
            .all(|a| a.credential_id.is_none() && a.private_key_credential_id.is_none()));
        for field in ["password", "privateKey", "passphrase", "credentialId", "id"] {
            let mut input = make("new");
            input[field] = serde_json::Value::Null;
            assert!(serde_json::from_value::<MetadataRow>(input).is_err());
        }
    }

    #[test]
    fn duplicate_checks_preserve_account_case_and_port() {
        let mut idx = ImportIndex::default();
        idx.insert("Example.ORG", 22, "Ops", "Old");
        assert!(idx.has_name("old"));
        assert_eq!(idx.endpoint("example.org", 22, "Ops"), Some("Old"));
        assert_eq!(idx.endpoint("example.org", 22, "ops"), None);
        assert_eq!(idx.endpoint("example.org", 2222, "Ops"), None);
        idx.insert("[::1]", 2222, "dev", "IPv6");
        assert!(idx.endpoint("0:0:0:0:0:0:0:1", 2222, "dev").is_some());
    }
}
