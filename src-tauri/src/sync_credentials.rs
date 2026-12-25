//! 凭据与托管私钥同步辅助层（Full Sync Vault）
//!
//! 从 SecretStore 收集被引用的凭据，写回与回滚在 core::sync::restore 中完成。

use std::collections::HashSet;
use log::info;
use myshelltool_core::sync::SyncCredentialItem;
use myshelltool_core::ConnectionAsset;
use crate::AppState;

/// 凭据收集结果：成功项 + 失败项（id 与原因）。
///
/// 为什么不能只返回成功项：推送时会用收集结果**整体覆盖** Gist 备份，若某条凭据
/// 读不出来却被静默跳过，远端备份就少一项（换机恢复后该资产没密码），而调用方仍
/// 报「已推送」。对照 v2.5 对资产 JSON 的同类处理（损坏即中止同步），凭据方向
/// 必须同样显式失败——**宁可不同步，也不能用不完整的备份覆盖完整的备份**。
#[derive(Debug, Default)]
pub struct CollectOutcome {
    pub items: Vec<SyncCredentialItem>,
    /// (credential_id, 原因)：读取失败（DPAPI 解不开、文件损坏、被占用）。
    pub failed: Vec<(String, String)>,
    /// 资产引用了但本地根本没有的凭据（可能已被清理）——同样阻止推送。
    pub missing: Vec<String>,
}

/// 收集与当前资产列表关联的所有凭据（密码 / passphrase / 托管私钥内容）。
/// 仅读取已存在的凭据项，不泄露给任何日志或非加密通道。
///
/// 三态：读到 → items；**读失败 → failed**（调用方必须据此中止同步）；
/// 不存在 → missing（不能推送残缺备份）。
pub fn collect_sync_credentials(
    state: &AppState,
    assets: &[ConnectionAsset],
) -> Result<CollectOutcome, String> {
    let mut needed_ids = HashSet::new();
    for asset in assets {
        if let Some(ref id) = asset.credential_id {
            if !id.trim().is_empty() {
                needed_ids.insert(id.clone());
            }
        }
        if let Some(ref id) = asset.passphrase_credential_id {
            if !id.trim().is_empty() {
                needed_ids.insert(id.clone());
            }
        }
        if let Some(ref id) = asset.private_key_credential_id {
            if !id.trim().is_empty() {
                needed_ids.insert(id.clone());
            }
        }
    }

    if needed_ids.is_empty() {
        return Ok(CollectOutcome::default());
    }

    let store = myshelltool_core::SecretStore::new(
        &state.secret_store_dir,
        Box::new(crate::dpapi_codec::DpapiCodec),
    );

    let mut outcome = CollectOutcome::default();
    for id in needed_ids {
        match store.read(&id) {
            Ok(Some(secret)) => {
                if secret.is_empty() {
                    // 文件存在但内容为空：等同不可用（不能把空口令推上远端）
                    outcome.failed.push((id, "凭据文件为空".to_string()));
                } else {
                    outcome.items.push(SyncCredentialItem { id, secret });
                }
            }
            Ok(None) => outcome.missing.push(id),
            Err(e) => {
                outcome.failed.push((id, e));
            }
        }
    }

    info!(
        "collect_sync_credentials: 收集 {} 项；读取失败 {} 项；本地缺失 {} 项",
        outcome.items.len(),
        outcome.failed.len(),
        outcome.missing.len()
    );
    Ok(outcome)
}
