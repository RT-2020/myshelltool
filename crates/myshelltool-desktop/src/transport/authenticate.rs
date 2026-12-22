use std::{path::PathBuf, sync::Arc};

use russh::{
    client,
    keys::{self, key::PrivateKeyWithHashAlg},
};
use sha2::{Digest, Sha256};
use tokio::{
    io::AsyncReadExt,
    sync::{mpsc, oneshot},
};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::auth::{
    AuthMethod, Authentication, IdentityStore, KeyboardChallenge, KeyboardPrompt, PrivateKeySource,
    SecretSource,
};

use super::{SessionResult, WorkerEvent, ssh_handler::SshHandler};

const MAX_PRIVATE_KEY_BYTES: u64 = 1024 * 1024;

#[derive(Clone)]
pub(super) struct CredentialProof {
    key: Arc<Zeroizing<[u8; 32]>>,
    value: [u8; 32],
}

enum Material {
    Password(Zeroizing<String>),
    Key(Zeroizing<String>, Option<Zeroizing<String>>),
}

pub(super) struct Prepared {
    material: Material,
    proof: CredentialProof,
}

const CHANGED_CREDENTIAL: &str = "自动重连的凭据内容已改变或不可核对，请手动重连";

impl Prepared {
    pub(super) async fn load(
        auth: &Authentication,
        identities: Option<&IdentityStore>,
        expected: Option<&CredentialProof>,
    ) -> SessionResult<Option<Self>> {
        let material = match auth {
            Authentication {
                method: AuthMethod::Password,
                password: Some(SecretSource::Stored(id)),
                private_key: None,
                passphrase: None,
                keyboard_fallback: false,
            } => Material::Password(load_secret(id.clone(), identities).await?),
            Authentication {
                method: AuthMethod::PrivateKey,
                password: None,
                private_key: Some(source),
                passphrase,
                keyboard_fallback: false,
            } if !matches!(passphrase, Some(SecretSource::Memory(_))) => {
                let key = match source {
                    PrivateKeySource::Stored(id) => load_secret(id.clone(), identities).await?,
                    PrivateKeySource::File(path) => read_key_file(path.clone()).await?,
                };
                let phrase = match passphrase {
                    Some(SecretSource::Stored(id)) => {
                        Some(load_secret(id.clone(), identities).await?)
                    }
                    _ => None,
                };
                Material::Key(key, phrase)
            }
            _ if expected.is_some() => return Err(CHANGED_CREDENTIAL),
            _ => return Ok(None),
        };
        let key = expected.map_or_else(
            || Arc::new(Zeroizing::new(rand::random())),
            |saved| saved.key.clone(),
        );
        // This comparison value and its random connection-local key never leave memory.
        // Length framing and distinct domains prevent ambiguity between the input parts.
        let mut hash = Sha256::new();
        hash.update(key.as_slice());
        let mut field = |data: &[u8]| {
            hash.update((data.len() as u64).to_le_bytes());
            hash.update(data);
        };
        match &material {
            Material::Password(password) => {
                field(b"password");
                field(password.as_bytes());
            }
            Material::Key(private, phrase) => {
                field(b"private-key");
                field(private.as_bytes());
                if let Some(phrase) = phrase {
                    field(phrase.as_bytes());
                }
            }
        }
        let value: [u8; 32] = hash.finalize().into();
        if expected.is_some_and(|saved| saved.value != value) {
            return Err(CHANGED_CREDENTIAL);
        }
        Ok(Some(Self {
            material,
            proof: CredentialProof { key, value },
        }))
    }

    async fn send(
        self,
        ssh: &mut client::Handle<SshHandler>,
        username: &str,
    ) -> SessionResult<(bool, Option<CredentialProof>)> {
        let authenticated = match self.material {
            Material::Password(password) => authenticate_password(ssh, username, &password).await?,
            Material::Key(clear, phrase) => {
                authenticate_key_material(ssh, username, clear, phrase).await?
            }
        };
        Ok((authenticated, authenticated.then_some(self.proof)))
    }
}

pub(super) async fn run_observed(
    ssh: &mut client::Handle<SshHandler>,
    username: &str,
    auth: Authentication,
    identities: Option<&IdentityStore>,
    events: &mpsc::Sender<WorkerEvent>,
    stop: &CancellationToken,
    prepared: Option<Prepared>,
) -> SessionResult<(bool, Option<CredentialProof>)> {
    let prepared = match prepared {
        Some(prepared) => Some(prepared),
        None => Prepared::load(&auth, identities, None).await?,
    };
    if stop.is_cancelled() {
        return Err("SSH 连接已取消");
    }
    if let Some(prepared) = prepared {
        return prepared.send(ssh, username).await;
    }
    run(ssh, username, auth, identities, events, stop)
        .await
        .map(|authenticated| (authenticated, None))
}

pub(super) async fn run(
    ssh: &mut client::Handle<SshHandler>,
    username: &str,
    auth: Authentication,
    identities: Option<&IdentityStore>,
    events: &mpsc::Sender<WorkerEvent>,
    stop: &CancellationToken,
) -> SessionResult<bool> {
    let Authentication {
        method,
        password,
        private_key,
        passphrase,
        keyboard_fallback,
    } = auth;
    if method == AuthMethod::KeyboardInteractive {
        return keyboard_interactive(ssh, username, events, stop).await;
    }
    let primary = match method {
        AuthMethod::Password => {
            let password = resolve_secret(password, identities)
                .await?
                .ok_or("请填写或选择已保存的 SSH 密码")?;
            if authenticate_password(ssh, username, &password).await? {
                return Ok(true);
            }
            if let Some(key) = private_key {
                if authenticate_key(ssh, username, key, passphrase, identities).await? {
                    return Ok(true);
                }
                // russh 0.49 combines a partial success and rejection as false.
                // One password retry can finish a configured publickey,password sequence.
                authenticate_password(ssh, username, &password).await?
            } else {
                false
            }
        }
        AuthMethod::PrivateKey => {
            let key = private_key.ok_or("请先选择 SSH 私钥文件或托管私钥")?;
            if authenticate_key(ssh, username, key, passphrase, identities).await? {
                return Ok(true);
            }
            if let Some(password) = resolve_secret(password, identities).await? {
                authenticate_password(ssh, username, &password).await?
            } else {
                false
            }
        }
        AuthMethod::Agent => authenticate_agent(ssh, username).await?,
        AuthMethod::KeyboardInteractive => unreachable!("keyboard interactive handled above"),
    };
    if !primary && keyboard_fallback {
        keyboard_interactive(ssh, username, events, stop).await
    } else {
        Ok(primary)
    }
}

async fn keyboard_interactive(
    ssh: &mut client::Handle<SshHandler>,
    username: &str,
    events: &mpsc::Sender<WorkerEvent>,
    stop: &CancellationToken,
) -> SessionResult<bool> {
    const MAX_ROUNDS: usize = 8;
    const MAX_PROMPTS: usize = 16;
    let mut response = ssh
        .authenticate_keyboard_interactive_start(username, None::<String>)
        .await
        .map_err(|_| "无法开始 SSH 键盘交互认证")?;
    for _ in 0..MAX_ROUNDS {
        use client::KeyboardInteractiveAuthResponse as Reply;
        let (name, instructions, prompts) = match response {
            Reply::Success => return Ok(true),
            Reply::Failure => return Ok(false),
            Reply::InfoRequest {
                name,
                instructions,
                prompts,
            } => (name, instructions, prompts),
        };
        if prompts.len() > MAX_PROMPTS {
            return Err("SSH 键盘交互提示超出数量上限");
        }
        let responses = if prompts.is_empty() {
            Vec::new()
        } else {
            let challenge = KeyboardChallenge {
                name: safe_prompt(&name, 512),
                instructions: safe_prompt(&instructions, 4096),
                prompts: prompts
                    .into_iter()
                    .map(|prompt| KeyboardPrompt {
                        text: safe_prompt(&prompt.prompt, 1024),
                        echo: prompt.echo,
                    })
                    .collect(),
            };
            let (answer, waiting) = oneshot::channel();
            let mut response = tokio::select! {
                biased;
                _ = stop.cancelled() => return Err("SSH 键盘交互已取消"),
                result = async {
                    events.send(WorkerEvent::KeyboardInteractive { challenge, answer }).await.ok()?;
                    waiting.await.ok().flatten()
                } => result.ok_or("SSH 键盘交互已取消")?,
            };
            std::mem::take(&mut *response)
        };
        response = ssh
            .authenticate_keyboard_interactive_respond(responses)
            .await
            .map_err(|_| "SSH 键盘交互应答通信失败")?;
    }
    use client::KeyboardInteractiveAuthResponse as Reply;
    match response {
        Reply::Success => Ok(true),
        Reply::Failure => Ok(false),
        Reply::InfoRequest { .. } => Err("SSH 键盘交互超出轮次上限"),
    }
}

fn safe_prompt(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).map(|ch| {
        if (ch.is_control() && !matches!(ch, '\n' | '\t'))
            || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            '\u{fffd}'
        } else {
            ch
        }
    }).collect()
}

#[cfg(windows)]
async fn authenticate_agent(
    ssh: &mut client::Handle<SshHandler>,
    username: &str,
) -> SessionResult<bool> {
    use keys::agent::client::AgentClient;
    use std::time::Duration;
    use tokio::time::timeout;

    let mut tried = std::collections::HashSet::new();
    let pipe = timeout(
        Duration::from_secs(3),
        AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent"),
    )
    .await;
    if let Ok(Ok(mut client)) = pipe
        && try_agent_keys(ssh, username, &mut client, &mut tried).await?
    {
        return Ok(true);
    }
    let mut pageant = AgentClient::connect_pageant().await;
    if try_agent_keys(ssh, username, &mut pageant, &mut tried).await? {
        return Ok(true);
    }
    if tried.is_empty() {
        return Err("未能从 Windows OpenSSH Agent 或 Pageant 读取密钥");
    }
    Ok(false)
}

#[cfg(windows)]
pub(super) async fn try_agent_keys<S>(
    ssh: &mut client::Handle<SshHandler>,
    username: &str,
    agent: &mut keys::agent::client::AgentClient<S>,
    tried: &mut std::collections::HashSet<String>,
) -> SessionResult<bool>
where
    S: keys::agent::client::AgentStream + Send + Unpin + 'static,
{
    const MAX_KEYS: usize = 5;
    let Ok(Ok(identities)) = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        agent.request_identities(),
    )
    .await
    else {
        return Ok(false);
    };
    for identity in identities {
        if tried.len() >= MAX_KEYS {
            break;
        }
        if !tried.insert(identity.fingerprint(keys::HashAlg::Sha256).to_string()) {
            continue;
        }
        if ssh
            .authenticate_publickey_with(username, identity, agent)
            .await
            .map_err(|_| "SSH Agent 签名无法完成")?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(not(windows))]
async fn authenticate_agent(_: &mut client::Handle<SshHandler>, _: &str) -> SessionResult<bool> {
    Err("此平台未提供 Windows OpenSSH Agent 或 Pageant")
}

async fn authenticate_password(
    ssh: &mut client::Handle<SshHandler>,
    username: &str,
    password: &str,
) -> SessionResult<bool> {
    ssh.authenticate_password(username, password)
        .await
        .map_err(|_| "SSH 密码认证通信失败")
}

async fn authenticate_key(
    ssh: &mut client::Handle<SshHandler>,
    username: &str,
    source: PrivateKeySource,
    passphrase: Option<SecretSource>,
    identities: Option<&IdentityStore>,
) -> SessionResult<bool> {
    let clear = match source {
        PrivateKeySource::Stored(reference) => load_secret(reference, identities).await?,
        PrivateKeySource::File(path) => read_key_file(path).await?,
    };
    let passphrase = resolve_secret(passphrase, identities).await?;
    authenticate_key_material(ssh, username, clear, passphrase).await
}

async fn authenticate_key_material(
    ssh: &mut client::Handle<SshHandler>,
    username: &str,
    clear: Zeroizing<String>,
    passphrase: Option<Zeroizing<String>>,
) -> SessionResult<bool> {
    let key = tokio::task::spawn_blocking(move || {
        keys::decode_secret_key(&clear, passphrase.as_ref().map(|secret| secret.as_str()))
            .map_err(|_| "无法解析 SSH 私钥，请核对格式与口令")
    })
    .await
    .map_err(|_| "无法读取 SSH 私钥")??;
    let hash = key.algorithm().is_rsa().then_some(keys::HashAlg::Sha256);
    let key =
        PrivateKeyWithHashAlg::new(Arc::new(key), hash).map_err(|_| "SSH 私钥签名算法不受支持")?;
    ssh.authenticate_publickey(username, key)
        .await
        .map_err(|_| "SSH 公钥认证通信失败")
}

async fn resolve_secret(
    source: Option<SecretSource>,
    identities: Option<&IdentityStore>,
) -> SessionResult<Option<Zeroizing<String>>> {
    match source {
        None => Ok(None),
        Some(mut source) => match &mut source {
            SecretSource::Memory(secret) if secret.is_empty() => Ok(None),
            SecretSource::Memory(secret) => Ok(Some(Zeroizing::new(std::mem::take(secret)))),
            SecretSource::Stored(reference) => Ok(Some(
                load_secret(std::mem::take(reference), identities).await?,
            )),
        },
    }
}

async fn load_secret(
    reference: String,
    identities: Option<&IdentityStore>,
) -> SessionResult<Zeroizing<String>> {
    let identities = identities.cloned().ok_or("此连接没有可用的本机凭据库")?;
    tokio::task::spawn_blocking(move || identities.read_protected(&reference))
        .await
        .map_err(|_| "无法读取存储的 SSH 凭据")?
        .map_err(|_| "本机凭据读取或解密失败，未继续认证")?
        .ok_or("本机保存的 SSH 凭据不存在")
}

async fn read_key_file(path: PathBuf) -> SessionResult<Zeroizing<String>> {
    let path = if path.is_absolute() {
        path
    } else if let Some(suffix) = path
        .strip_prefix("~")
        .ok()
        .filter(|suffix| !suffix.as_os_str().is_empty())
    {
        let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let home = std::env::var_os(variable)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or("无法定位本机用户目录，请使用 SSH 私钥绝对路径")?;
        home.join(suffix)
    } else {
        return Err("请选择 SSH 私钥的绝对路径");
    };
    let metadata = tokio::fs::metadata(&path)
        .await
        .map_err(|_| "无法读取所选 SSH 私钥文件")?;
    if !metadata.is_file() || metadata.len() > MAX_PRIVATE_KEY_BYTES {
        return Err("SSH 私钥必须是有效的普通文件");
    }
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|_| "无法读取所选 SSH 私钥文件")?;
    let mut content = Zeroizing::new(String::new());
    file.take(MAX_PRIVATE_KEY_BYTES + 1)
        .read_to_string(&mut content)
        .await
        .map_err(|_| "SSH 私钥文件无法读取或编码无效")?;
    if content.is_empty() || content.len() as u64 > MAX_PRIVATE_KEY_BYTES {
        return Err("SSH 私钥文件为空或超过大小上限");
    }
    Ok(content)
}
