//! OpenSSH 与 CSV 共享预览及仅新增的元数据导入。导入时在本机写锁下重新核对，整批一次落盘。
use crate::{AppState, ConnectionAssetList};
use myshelltool_core::asset_import::{append_metadata, MetadataRow};
use myshelltool_core::asset_import::{parse_csv, ImportIndex, ImportPreview, ImportRow};
use serde::Serialize;
use tauri::State;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SshImportCandidate {
    group: Option<String>,
    conflict_reason: Option<String>,
    alias: String,
    host: String,
    port: u16,
    username: Option<String>,
    identity_file: Option<String>,
    proxy_jump: Option<String>,
    /// 与现有资产冲突（同 host:port:username）时的资产 id。
    conflict_existing_id: Option<String>,
    conflict_existing_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshImportPreview {
    source_path: String,
    candidates: Vec<SshImportCandidate>,
    warnings: Vec<String>,
}

/// `import_ssh_config_preview({ path? })`：path 缺省 = ~/.ssh/config。
#[tauri::command]
pub fn import_ssh_config_preview(
    state: State<'_, AppState>,
    path: Option<String>,
    format: Option<String>,
) -> Result<SshImportPreview, String> {
    let raw = path.unwrap_or_else(|| "~/.ssh/config".to_string());
    let resolved = crate::ssh::expand_home_path(&raw).map_err(|_| "无法解析配置路径")?;
    let text =
        std::fs::read_to_string(&resolved).map_err(|_| "读取失败，请选择有效的 UTF-8 配置文件")?;
    let is_csv = match format.as_deref() {
        Some("csv") => true,
        Some("openssh") => false,
        None => std::path::Path::new(&resolved)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("csv")),
        _ => return Err("不支持的导入格式".into()),
    };
    let ImportPreview { rows, mut warnings } = if is_csv {
        parse_csv(&text)?
    } else {
        let hosts = myshelltool_core::ssh_config::parse_ssh_config(&text).map_err(|e| e.0)?;
        ImportPreview {
            rows: hosts
                .into_iter()
                .map(|host| ImportRow { host, group: None })
                .collect(),
            warnings: Vec::new(),
        }
    };
    let store = myshelltool_core::load_connection_asset_store(&state.asset_store_path)?;
    let existing = ImportIndex::from_store(&store);
    let mut batch = ImportIndex::default();
    let local_user = local_username();
    let mut candidates = Vec::new();
    for row in rows {
        let h = row.host;
        let username = h.username.unwrap_or_else(|| local_user.clone());
        if username.trim().is_empty() || h.port == 0 {
            warnings.push("缺少用户名或端口无效，已跳过一条记录".into());
            continue;
        }
        let conflict = existing.endpoint(&h.host, h.port, &username);
        let reason = if conflict.is_some() {
            Some("与本机连接的主机、端口和用户相同")
        } else if existing.has_name(&h.alias) {
            Some("本机已有同名连接")
        } else if batch.endpoint(&h.host, h.port, &username).is_some() {
            Some("文件中已有相同连接")
        } else if batch.has_name(&h.alias) {
            Some("文件中已有同名连接")
        } else {
            None
        };
        let existing_id = conflict
            .and_then(|name| {
                store.assets.iter().find(|a| {
                    a.name == name
                        && a.port == h.port
                        && a.username == username
                        && a.host.eq_ignore_ascii_case(&h.host)
                })
            })
            .map(|a| a.id.clone());
        batch.insert(&h.host, h.port, &username, &h.alias);
        candidates.push(SshImportCandidate {
            alias: h.alias,
            host: h.host,
            port: h.port,
            username: Some(username),
            identity_file: h.identity_file,
            proxy_jump: h.proxy_jump,
            group: row.group,
            conflict_existing_id: existing_id,
            conflict_existing_name: conflict.map(str::to_owned),
            conflict_reason: reason.map(str::to_owned),
        });
    }
    Ok(SshImportPreview {
        source_path: resolved,
        candidates,
        warnings,
    })
}

#[tauri::command]
pub(crate) fn import_connection_metadata(
    state: State<'_, AppState>,
    rows: Vec<MetadataRow>,
) -> Result<ConnectionAssetList, String> {
    let _guard = state
        .local_write_lock
        .lock()
        .map_err(|_| "本机资产锁不可用")?;
    let original = myshelltool_core::load_connection_asset_store(&state.asset_store_path)?;
    let store = append_metadata(original, rows)?;
    myshelltool_core::save_connection_asset_store(&state.asset_store_path, &store)?;
    Ok(ConnectionAssetList {
        source: "local asset store",
        count: store.assets.len(),
        assets: store.assets,
        groups: store.groups,
    })
}

/// 本地用户名（OpenSSH 缺省 User 语义）。取不到时给空串——预览会显示
/// 「用户名: (空)」，用户可在导入后编辑；不猜常见名。
fn local_username() -> String {
    std::env::var("USERNAME").unwrap_or_default()
}
