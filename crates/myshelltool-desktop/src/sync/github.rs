use std::{collections::HashMap, sync::OnceLock, time::Duration};

use async_trait::async_trait;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::{
    Account, Backend, Backup, BackupItem, GIST_FILENAME, HistoryItem, MAX_PAYLOAD_BYTES, git,
    valid_gist_id, valid_revision,
};

const API: &str = "https://api.github.com";
const MAX_RESPONSE_BYTES: usize = MAX_PAYLOAD_BYTES * 2 + 1024 * 1024;
const MAX_PAGES: u32 = 10;

/// Only the native launcher creates this backend outside an isolated profile.
pub struct GitHub;

#[derive(Deserialize)]
struct AccountResponse {
    id: u64,
    login: String,
}

#[derive(Deserialize)]
struct Gist {
    id: String,
    public: bool,
    owner: Option<AccountResponse>,
    updated_at: Option<String>,
    #[serde(default)]
    files: HashMap<String, GistFile>,
    #[serde(default)]
    history: Vec<Commit>,
}

#[derive(Deserialize)]
struct GistFile {
    content: Option<String>,
    #[serde(default)]
    truncated: bool,
}

#[derive(Deserialize)]
struct Commit {
    version: String,
    committed_at: Option<String>,
}

#[derive(Serialize)]
struct CreateGist<'a> {
    description: &'static str,
    public: bool,
    files: HashMap<&'static str, Content<'a>>,
}

#[derive(Serialize)]
struct Content<'a> {
    content: &'a str,
}

#[async_trait]
impl Backend for GitHub {
    fn device_flow_available(&self) -> bool {
        true
    }

    async fn account(&self, token: &str) -> Result<Account, String> {
        let response: AccountResponse = get(token, "/user").await?;
        if response.id == 0
            || response.login.is_empty()
            || response.login.len() > 128
            || !response.login.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'[' | b']')
            })
        {
            return Err("无法确认 GitHub 账号身份。".into());
        }
        Ok(Account {
            id: response.id,
            login: response.login,
        })
    }

    async fn discover(&self, token: &str) -> Result<Vec<BackupItem>, String> {
        let owner = self.account(token).await?;
        let mut items = Vec::new();
        for page in 1..=MAX_PAGES {
            let batch: Vec<Gist> = get(token, &format!("/gists?per_page=100&page={page}")).await?;
            let last = batch.len() < 100;
            items.extend(
                batch
                    .into_iter()
                    .filter(|gist| {
                        owned_private(gist, &owner) && gist.files.contains_key(GIST_FILENAME)
                    })
                    .map(|gist| BackupItem {
                        id: gist.id,
                        updated_at: gist.updated_at,
                    }),
            );
            if last {
                break;
            }
        }
        Ok(items)
    }

    async fn read(&self, token: &str, id: &str, revision: Option<&str>) -> Result<Backup, String> {
        if !valid_gist_id(id) || revision.is_some_and(|value| !valid_revision(value)) {
            return Err("备份或修订标识无效。".into());
        }
        let owner = self.account(token).await?;
        let suffix = revision
            .map(|revision| format!("/{revision}"))
            .unwrap_or_default();
        let mut gist: Gist = get(token, &format!("/gists/{id}{suffix}")).await?;
        if gist.id != id || !owned_private(&gist, &owner) {
            return Err("无法确认此备份归当前 GitHub 账号所有，或备份不是私有 Gist。".into());
        }
        let commit = match revision {
            Some(revision) if gist.history.iter().any(|entry| entry.version == revision) => {
                revision.to_owned()
            }
            Some(_) => return Err("无法确认请求的历史备份修订。".into()),
            None => gist
                .history
                .first()
                .map(|entry| entry.version.clone())
                .ok_or("备份缺少 Git 修订。")?,
        };
        let file = gist
            .files
            .remove(GIST_FILENAME)
            .ok_or("Gist 缺少 myshelltool 加密备份文件。")?;
        let content = if file.truncated {
            if revision.is_some() {
                return Err("历史备份超出 GitHub 直接读取范围。请下载该历史修订后核对。".into());
            }
            git::transfer(id, token, &commit, None).await?
        } else {
            file.content.ok_or("GitHub 返回的备份内容不完整。")?
        };
        Backup::from_ciphertext(commit, content)
    }

    async fn history(&self, token: &str, id: &str) -> Result<Vec<HistoryItem>, String> {
        self.read(token, id, None).await?;
        let commits: Vec<Commit> = get(token, &format!("/gists/{id}/commits?per_page=100")).await?;
        if commits.iter().any(|item| !valid_revision(&item.version)) {
            return Err("备份历史包含无法验证的修订。".into());
        }
        Ok(commits
            .into_iter()
            .map(|item| HistoryItem {
                revision: item.version,
                committed_at: item.committed_at,
            })
            .collect())
    }

    async fn create(&self, token: &str, encrypted: &str) -> Result<String, String> {
        if encrypted.len() > MAX_PAYLOAD_BYTES {
            return Err("备份超过原生客户端支持的大小。".into());
        }
        let payload = CreateGist {
            description: "myshelltool connection assets sync (encrypted)",
            public: false,
            files: HashMap::from([(GIST_FILENAME, Content { content: encrypted })]),
        };
        let response = request(token, reqwest::Method::POST, "/gists")?
            .json(&payload)
            .send()
            .await
            .map_err(|_| "未确认备份创建结果。请先检查备份列表，再决定是否重试。")?;
        let gist: Gist = json_response(response).await?;
        if !valid_gist_id(&gist.id) || gist.public {
            return Err("创建返回的备份身份异常。请检查备份列表。".into());
        }
        Ok(gist.id)
    }

    async fn update(
        &self,
        token: &str,
        id: &str,
        base: &Backup,
        encrypted: &str,
    ) -> Result<String, String> {
        if encrypted.len() > MAX_PAYLOAD_BYTES {
            return Err("备份超过原生客户端支持的大小。".into());
        }
        let revision = git::transfer(
            id,
            token,
            &base.revision,
            Some((base.content.clone(), encrypted.to_owned())),
        )
        .await?;
        let actual = self
            .read(token, id, None)
            .await
            .map_err(|_| "提交后无法确认结果。请先检查云端版本，不要重复推送。")?;
        if actual.revision != revision || actual.content != encrypted {
            return Err("提交后的版本或内容不一致。请先拉取核对。".into());
        }
        Ok(revision)
    }
}

fn owned_private(gist: &Gist, account: &Account) -> bool {
    valid_gist_id(&gist.id)
        && !gist.public
        && gist
            .owner
            .as_ref()
            .is_some_and(|owner| owner.id == account.id)
}

pub(super) fn client() -> Result<reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .user_agent("myshelltool-native")
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(20))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|_| "无法初始化 GitHub HTTPS 客户端。".into())
        })
        .clone()
}

fn request(
    token: &str,
    method: reqwest::Method,
    pathname: &str,
) -> Result<reqwest::RequestBuilder, String> {
    Ok(client()?
        .request(method, format!("{API}{pathname}"))
        .bearer_auth(token)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("Cache-Control", "no-cache"))
}

async fn get<T: DeserializeOwned>(token: &str, pathname: &str) -> Result<T, String> {
    let response = request(token, reqwest::Method::GET, pathname)?
        .send()
        .await
        .map_err(|_| "GitHub 请求未完成。请检查网络或代理。")?;
    json_response(response).await
}

async fn json_response<T: DeserializeOwned>(response: reqwest::Response) -> Result<T, String> {
    let status = response.status();
    if !status.is_success() {
        return Err(match status.as_u16() {
            401 | 403 => "GitHub 授权无效或无权访问该备份。".into(),
            404 => "找不到该备份或当前账号无权访问。".into(),
            status => format!("GitHub 返回 HTTP {status}，请检查备份状态后重试。"),
        });
    }
    let bytes = bounded_body(response, MAX_RESPONSE_BYTES).await?;
    serde_json::from_slice(&bytes).map_err(|_| "GitHub 返回的数据格式无效。".into())
}

pub(super) async fn bounded_body(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        return Err("GitHub 响应超过读取上限。".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "读取 GitHub 响应中断。")?
    {
        if bytes.len() + chunk.len() > limit {
            return Err("GitHub 响应超过读取上限。".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
