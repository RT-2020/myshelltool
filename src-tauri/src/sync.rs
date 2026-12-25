//! Gist 同步 Tauri 命令层（v1.3）。
//!
//! 粘合 core 层（crypto + sync 纯逻辑）与 HTTP（reqwest 调 Gist API）+ 本地文件
//! （connection-assets.json + sync-state.json）+ 凭据（SecretStore 读 github-pat）。
//!
//! 命令（前端经 invokeBackend 调用；v1.3 起随版本逐步扩充）：
//! - sync_setup：首次设置（主密码 + 可选 gist_id 拉取已有）
//! - sync_push：加密本地资产 → 上传 Gist
//! - sync_pull：拉 Gist → 解密 → 冲突检测 → 返回决策（前端据此弹窗或直接覆盖）
//! - sync_status：返回同步配置状态（是否已配置/上次同步时间/gist_id）
//! - sync_discover_gists：列出当前 GitHub 账号下的备份候选（换机恢复免填 Gist ID）
//! - sync_reset_master_password：重置主密码（需旧密码验证）
//! - sync_clear：清空同步配置（忘了主密码的逃生口）

use std::path::PathBuf;

use myshelltool_core::sync::{self, RemoteRelation, SyncDecision, SyncPayload, SyncState};
use serde::{Deserialize, Serialize};
use tauri::State;

use crate::AppState;

const GITHUB_API_BASE: &str = "https://api.github.com";
/// Gist 内容的文件名（Gist 用文件名索引内容）。
const GIST_FILENAME: &str = "myshelltool-sync.json";

// ─── sync-state.json 读写 ───

fn sync_state_path(state: &AppState) -> Result<PathBuf, String> {
    state
        .asset_store_path
        .parent()
        .map(|dir| dir.join("sync-state.json"))
        .ok_or_else(|| "无法解析 app_data_dir（asset_store_path 无父目录）".to_string())
}

fn load_sync_state(state: &AppState) -> Result<SyncState, String> {
    let path = sync_state_path(state)?;
    let json = match std::fs::read_to_string(&path) {
        Ok(json) => json,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(SyncState::default()),
        Err(_) => return Err("无法读取本机同步配置，已保留原文件".into()),
    };
    if json.trim().is_empty() {
        // v2.6：**存在但为空 = 损坏**，不再当「首次运行」静默清零。旧实现把 0 字节
        // 文件折叠成默认值，于是 gist_id / last_synced_at / auto_sync_enabled 全部
        // 无声丢失（下次保存还把这份空状态写回，等于确认丢失）。与 read_local_assets
        // 的三态判据保持一致：NotFound 才是首次运行，其余按损坏显式报错。
        return Err(format!(
            "sync-state.json 存在但为空（{}）——疑为上次写入被截断。已停止同步操作以免把空状态写回；\
             请删除该文件重新配置同步（或从 {}.tmp-* 残留中恢复）",
            path.display(),
            path.display()
        ));
    }
    serde_json::from_str(&json).map_err(|e| format!("解析 sync-state.json: {e}"))
}

fn save_sync_state(state: &AppState, sync_state: &SyncState) -> Result<(), String> {
    let path = sync_state_path(state)?;
    let json = serde_json::to_string_pretty(sync_state).map_err(|e| e.to_string())?;
    // 原子写：sync-state 截断会被下次读取判为损坏并中止同步（见 load_sync_state）
    myshelltool_core::write_atomic(path, json).map_err(|e| format!("写 sync-state.json: {e}"))
}

/// 读 GitHub PAT（从 SecretStore，credential id = "github-pat"）。
fn read_github_pat(state: &AppState) -> Result<String, String> {
    let store = myshelltool_core::SecretStore::new(
        &state.secret_store_dir,
        Box::new(crate::dpapi_codec::DpapiCodec),
    );
    store
        .read("github-pat")?
        .ok_or_else(|| "未配置 GitHub PAT（请先在设置中配置）".to_string())
}

// ─── Tauri 命令 ───

#[derive(Debug, Clone, Serialize)]
pub struct SyncStatusResult {
    /// 是否已配置同步（有 gist_id）。
    pub configured: bool,
    /// 上次同步时间（ISO8601）。
    pub last_synced_at: Option<String>,
    /// Gist ID（脱敏，只显示后 6 位 + ...）。
    pub gist_id_masked: Option<String>,
    /// 完整 Gist ID（数据定位符，非密钥）：供「换机恢复」复制，新电脑填它找回同一份备份。
    pub gist_id: Option<String>,
    /// 是否配置了 GitHub PAT。
    pub pat_configured: bool,
    /// v1.6：是否启用自动同步（会话密钥已派生）。
    pub auto_sync_enabled: bool,
    /// 是否启用凭据与私钥同步。
    pub sync_credentials: bool,
    /// 【v2.7】本机资产自上次同步后是否有改动（保守判定，见 has_local_changes_since_last_sync）。
    ///
    /// 面板据此把「推送到云端」提为主操作并显示「有改动待推送」——此前这个信号只服务于
    /// pull 的冲突判定，前端拿不到，用户面对两个等重按钮不知道该按哪个。
    pub local_has_changes: bool,
    /// 【v2.7】本机是否保存了自动生成的恢复密码（供「查看恢复密码」入口显隐）。
    pub recovery_password_saved: bool,
}

#[tauri::command]
pub async fn sync_status(state: State<'_, AppState>) -> Result<SyncStatusResult, String> {
    let _guard = local_guard(&state)?;
    let sync_state = load_sync_state(&state)?;
    let pat_configured = {
        let store = myshelltool_core::SecretStore::new(
            &state.secret_store_dir,
            Box::new(crate::dpapi_codec::DpapiCodec),
        );
        store.get_status("github-pat")?.exists
    };
    let gist_id_masked = sync_state.gist_id.as_deref().map(mask_gist_id);
    Ok(SyncStatusResult {
        configured: sync_state.gist_id.is_some(),
        last_synced_at: sync_state.last_synced_at.clone(),
        gist_id_masked,
        gist_id: sync_state.gist_id.clone(),
        pat_configured,
        auto_sync_enabled: sync_state.auto_sync_enabled,
        sync_credentials: sync_state.sync_credentials,
        // 未配置同步时谈不上"待推送"（面板此时不显示动作区），给 false 更少歧义
        local_has_changes: sync_state.gist_id.is_some()
            && has_local_changes_since_last_sync(&state, &sync_state),
        recovery_password_saved: recovery_password_saved(&state),
    })
}

/// 切换是否同步凭据与托管私钥。
#[tauri::command]
pub async fn sync_set_credentials_enabled(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<bool, String> {
    let _write = state.sync_write_lock.lock().await;
    let mut sync_state = load_sync_state(&state)?;
    sync_state.sync_credentials = enabled;
    save_sync_state(&state, &sync_state)?;
    Ok(enabled)
}

/// sync_setup 返回结果（前端据此决定下一步）。
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind")]
pub enum SyncSetupResult {
    /// 首次设置成功（创建了新 Gist 并推送）。
    Created { gist_id_masked: String },
    ConfirmRestore {
        token: String,
        assets: usize,
        groups: usize,
    },
    /// 拉取到已有 Gist 数据（用户填了 gist_id），返回解密后的资产 JSON 供前端确认导入。
    PulledRemote { assets_json: String },
    /// 已存在同步配置，无需重复 setup。
    AlreadyConfigured { gist_id_masked: String },
}

/// 保留旧字段供旧前端读取。新前端依赖明确状态，不能把 has_updates=false 当作一致。
#[derive(Debug, Serialize)]
pub struct RemoteUpdateStatus {
    pub status: &'static str,
    pub has_updates: bool,
    pub local_rev: Option<u64>,
    pub remote_rev: Option<u64>,
    pub revision: Option<String>,
    pub gist_id: Option<String>,
}

#[tauri::command]
pub async fn sync_check_remote_updates(
    state: State<'_, AppState>,
) -> Result<RemoteUpdateStatus, String> {
    let saved = load_sync_state(&state)?;
    let mut check = RemoteUpdateStatus {
        status: "unconfigured",
        has_updates: false,
        local_rev: saved.local_rev,
        remote_rev: None,
        revision: None,
        gist_id: saved.gist_id.clone(),
    };
    let Some(id) = saved.gist_id.as_deref() else {
        return Ok(check);
    };
    let pat = match read_github_pat(&state) {
        Ok(value) => value,
        Err(_) => {
            check.status = "unauthorized";
            return Ok(check);
        }
    };
    check.status = match read_backup(&pat, id).await {
        Err(ReadError::Missing) => "missing",
        Err(ReadError::Invalid) => "invalid",
        Err(ReadError::Unauthorized) => "unauthorized",
        Err(ReadError::Unavailable) => "unavailable",
        Ok(remote) => {
            check.remote_rev = Some(remote.payload.remote_rev);
            check.revision = Some(remote.revision.clone());
            match saved.relation(&remote.payload) {
                RemoteRelation::Newer => "newer",
                RemoteRelation::Diverged => "diverged",
                RemoteRelation::Rewound => "rewound",
                RemoteRelation::Equal
                    if saved.last_synced_revision.as_ref() == Some(&remote.revision) =>
                {
                    "equal"
                }
                RemoteRelation::Unknown | RemoteRelation::Equal => "unverified",
            }
        }
    };
    check.has_updates = matches!(check.status, "newer" | "diverged");
    Ok(check)
}

/// 列出当前 GitHub 账号下的备份候选（换机恢复免填 Gist ID）。
///
/// 纯元数据发现：按文件名标记过滤（见 gist_list），不读 Gist 内容、不触碰加密
/// 载荷。PAT 未配置 → Err 引导先登录；401（token 失效）由 gist_list 给出重登指引。
#[tauri::command]
pub async fn sync_discover_gists(
    state: State<'_, AppState>,
) -> Result<Vec<DiscoveredGist>, String> {
    let pat = read_github_pat(&state)?;
    gist_list(&pat).await
}

// ─── 辅助 ───

fn mask_gist_id(id: &str) -> String {
    let tail = id
        .chars()
        .skip(id.chars().count().saturating_sub(6))
        .collect::<String>();
    format!("...{tail}")
}

fn local_guard(state: &AppState) -> Result<std::sync::MutexGuard<'_, ()>, String> {
    state
        .local_write_lock
        .lock()
        .map_err(|_| "本机资产锁不可用".into())
}

fn secret_store(state: &AppState) -> myshelltool_core::SecretStore {
    myshelltool_core::SecretStore::new(
        &state.secret_store_dir,
        Box::new(crate::dpapi_codec::DpapiCodec),
    )
}

fn local_snapshot(
    state: &AppState,
) -> Result<(myshelltool_core::ConnectionAssetStore, String), String> {
    let assets = serde_json::from_str(&read_local_assets(state)?)
        .map_err(|_| "无法解析本机资产，已停止同步")?;
    let hash = sync::local_fingerprint(&assets, &secret_store(state))?;
    Ok((assets, hash))
}

fn has_local_changes_since_last_sync(state: &AppState, saved: &SyncState) -> bool {
    !matches!(local_snapshot(state), Ok((_, hash)) if saved.last_synced_local_hash.as_ref() == Some(&hash))
}

/// 读本地资产 JSON。
///
/// **文件不存在 → 降级为空资产**（首次使用、尚未创建 connection-assets.json 的合法场景）。
/// **其他 IO 错误（权限/磁盘/损坏）→ 返回 Err**（绝不能静默降级成空资产再覆盖远端，
/// 那会静默销毁 Gist 上的备份）。
///
/// 这是对原 `unwrap_or_else(|_| empty)` masking fallback 的根因修复：
/// 原版把 NotFound 和真错误一并吞了，sync_push 会在资产文件损坏时把空资产推到 Gist。
fn read_local_assets(state: &AppState) -> Result<String, String> {
    match std::fs::read_to_string(&state.asset_store_path) {
        Ok(json) => Ok(json),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(r#"{"assets":[],"groups":[]}"#.to_string())
        }
        Err(e) => Err(format!(
            "读取本地资产文件失败（{}）：{e}",
            state.asset_store_path.display()
        )),
    }
}

// ─── 按域拆出的子模块（v2.8 第四轮；命令名不变，generate_handler 零改动）───
mod gist;
mod ops;
mod secrets;
mod transport;

// glob 再导出：tauri generate_handler 的隐藏宏（__cmd__X）随 glob 可见
pub use gist::DiscoveredGist;
use gist::{
    gist_create, gist_list, read_backup, valid_gist_id, write_backup, ReadError, RemoteBackup,
};
pub use ops::*;
pub use secrets::*;
