//! REST 负责发现、创建与读取。已有 Gist 仅允许按 Git 修订更新。
//! HTTP 走 crate::http 单例（connect/整体超时 + 连接池复用）。
use super::*;

pub(super) fn valid_gist_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Serialize)]
pub struct CreateGistRequest<'a> {
    description: &'a str,
    #[serde(rename = "public")]
    _public: bool,
    files: std::collections::HashMap<&'a str, GistFileContent<'a>>,
}

#[derive(Serialize)]
pub struct GistFileContent<'a> {
    content: &'a str,
}

#[derive(Deserialize, Debug)]
pub struct GistResponse {
    id: String,
    updated_at: Option<String>,
}

#[derive(Deserialize, Debug)]
struct GistGetResponse {
    id: String,
    public: bool,
    history: Vec<Revision>,
    files: std::collections::HashMap<String, GistFileMeta>,
}

#[derive(Deserialize, Debug)]
struct Revision {
    version: String,
}

#[derive(Deserialize, Debug)]
struct GistFileMeta {
    content: Option<String>,
    truncated: bool,
}

pub(super) struct RemoteBackup {
    pub revision: String,
    pub content: String,
    pub payload: SyncPayload,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ReadError {
    Missing,
    Unauthorized,
    Invalid,
    Unavailable,
}

impl From<ReadError> for String {
    fn from(error: ReadError) -> Self {
        match error {
            ReadError::Missing => "找不到备份或无权访问，请检查账号和备份绑定",
            ReadError::Unauthorized => "GitHub 授权失效或无权访问，请重新登录",
            ReadError::Invalid => "备份格式、可见性或修订信息异常，已停止同步",
            ReadError::Unavailable => "无法读取完整云端备份，请检查网络后重试",
        }
        .into()
    }
}

/// 创建 Gist（首次推送）。返回 (gist_id, updated_at)。
pub async fn gist_create(pat: &str, content: &str) -> Result<(String, Option<String>), String> {
    let mut files = std::collections::HashMap::new();
    files.insert(GIST_FILENAME, GistFileContent { content });
    let body = CreateGistRequest {
        description: "myshelltool connection assets sync (encrypted)",
        _public: false, // 私有 Gist
        files,
    };
    let client = crate::http::shared_client()?;
    let resp = client
        .post(format!("{GITHUB_API_BASE}/gists"))
        .header("Authorization", format!("Bearer {pat}"))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("Gist create 请求失败: {}", crate::http::error_chain(&e)))?;

    let status = resp.status();
    if !status.is_success() {
        return Err(format!("创建备份失败（HTTP {status}），请先检查备份列表"));
    }
    let gist: GistResponse = resp
        .json()
        .await
        .map_err(|e| format!("Gist create 响应解析失败 (HTTP {status}): {e}"))?;
    if !valid_gist_id(&gist.id) {
        return Err("备份标识异常，请检查备份列表".into());
    }
    Ok((gist.id, gist.updated_at))
}

/// 只信任固定 API 和同一条 Git 提交。大文件从裸库读取，绝不向响应中提供的任意 URL 发送授权。
pub(super) async fn read_backup(pat: &str, id: &str) -> Result<RemoteBackup, ReadError> {
    if !valid_gist_id(id) {
        return Err(ReadError::Invalid);
    }
    let resp = crate::http::shared_client()
        .map_err(|_| ReadError::Unavailable)?
        .get(format!("{GITHUB_API_BASE}/gists/{id}"))
        .bearer_auth(pat)
        .header("Accept", "application/vnd.github+json")
        .header("Cache-Control", "no-cache")
        .send()
        .await
        .map_err(|_| ReadError::Unavailable)?;
    match resp.status().as_u16() {
        200 => {}
        401 | 403 => return Err(ReadError::Unauthorized),
        404 => return Err(ReadError::Missing),
        _ => return Err(ReadError::Unavailable),
    }
    let mut gist: GistGetResponse = resp.json().await.map_err(|_| ReadError::Invalid)?;
    if gist.id != id || gist.public {
        return Err(ReadError::Invalid);
    }
    let revision = gist
        .history
        .into_iter()
        .next()
        .ok_or(ReadError::Invalid)?
        .version;
    if revision.len() != 40 || !revision.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ReadError::Invalid);
    }
    let file = gist.files.remove(GIST_FILENAME).ok_or(ReadError::Invalid)?;
    let content = if file.truncated {
        transport::transfer(id, pat, &revision, None)
            .await
            .map_err(|_| ReadError::Unavailable)?
    } else {
        file.content.ok_or(ReadError::Invalid)?
    };
    let payload: SyncPayload = serde_json::from_str(&content).map_err(|_| ReadError::Invalid)?;
    payload
        .validate_envelope()
        .map_err(|_| ReadError::Invalid)?;
    Ok(RemoteBackup {
        revision,
        content,
        payload,
    })
}

/// 推送得到服务端确认后，再按修订与完整载荷复核。任何不确定结果均不得自动重试。
pub(super) async fn write_backup(
    pat: &str,
    id: &str,
    base: RemoteBackup,
    payload: &SyncPayload,
) -> Result<String, String> {
    let content = serde_json::to_string(payload).map_err(|_| "备份序列化失败")?;
    let revision = transport::transfer(
        id,
        pat,
        &base.revision,
        Some((base.content, content.clone())),
    )
    .await?;
    let confirmed = read_backup(pat, id)
        .await
        .map_err(|_| "提交后无法确认结果，请先检查云端版本，不要重复推送")?;
    if confirmed.revision != revision || confirmed.content != content {
        return Err("提交后云端修订不一致，请先拉取核对，本机改动已保留".into());
    }
    Ok(revision)
}

// ─── 备份发现（换机恢复免填 Gist ID） ───

/// GET /gists 列表项（只声明发现所需字段；files 的 value 在列表响应里是
/// 文件元数据对象，不含 content，结构无需展开）。
#[derive(Deserialize, Debug)]
struct GistListItem {
    public: bool,
    id: String,
    updated_at: Option<String>,
    files: Option<std::collections::HashMap<String, serde_json::Value>>,
}

/// 发现的备份候选（sync_discover_gists 返回项）。
#[derive(Serialize, Debug, Clone)]
pub struct DiscoveredGist {
    pub gist_id: String,
    pub updated_at: Option<String>,
}

/// 列出授权用户自己的 Gist，过滤出含本应用同步文件的备份候选。
///
/// 判定标记是**文件名**（`GIST_FILENAME`，应用写入的稳定键）而非 description——
/// description 用户可以在 GitHub 上随手改掉。分页拉满（per_page=100，返回不足一页
/// 即为末页，硬上限 10 页），只返回元数据不读内容。顺序不做承诺，按时间排序交给
/// 前端解析 updated_at 后比较。
pub async fn gist_list(pat: &str) -> Result<Vec<DiscoveredGist>, String> {
    let client = crate::http::shared_client()?;
    let mut found = Vec::new();
    for page in 1..=10u32 {
        let resp = client
            .get(format!("{GITHUB_API_BASE}/gists?per_page=100&page={page}"))
            .header("Authorization", format!("Bearer {pat}"))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .await
            .map_err(|e| format!("Gist list 请求失败: {}", crate::http::error_chain(&e)))?;

        let status = resp.status();
        if status.as_u16() == 401 {
            // token 被 revoke / 用户改密：明确指向重新登录，而不是笼统的 HTTP 错误
            return Err("GitHub 授权已失效（401），请在同步面板「账号」中重新登录".to_string());
        }
        if !status.is_success() {
            return Err(format!("读取备份列表失败（HTTP {status}）"));
        }
        let page_items: Vec<GistListItem> = resp
            .json()
            .await
            .map_err(|e| format!("Gist list 响应解析失败: {e}"))?;
        let is_last_page = page_items.len() < 100;
        found.extend(
            page_items
                .into_iter()
                .filter(|g| {
                    !g.public
                        && valid_gist_id(&g.id)
                        && g.files
                            .as_ref()
                            .is_some_and(|f| f.contains_key(GIST_FILENAME))
                })
                .map(|g| DiscoveredGist {
                    gist_id: g.id,
                    updated_at: g.updated_at,
                }),
        );
        if is_last_page {
            break;
        }
    }
    Ok(found)
}
