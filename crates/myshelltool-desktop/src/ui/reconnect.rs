use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use gpui_kit::Context;
use myshelltool_desktop::auth::{
    AcceptedHostKey, AuthMethod, Authentication, IdentityStore, PrivateKeySource, SecretSource,
};
use myshelltool_desktop::transport::{
    self, ConnectOptions, JumpHost, NetworkSettings, TerminalSize,
};

use super::{
    Session, SessionState, Target, Workbench, jump::noninteractive_authentication,
    sessions::HostTrust,
};
use crate::assets::AssetBook;

const RETRY_DELAYS: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
];
const STABLE_CONNECTION: Duration = Duration::from_secs(20);

#[derive(Debug, PartialEq, Eq)]
enum KeyReference {
    Stored(String),
    File(PathBuf),
}

#[derive(Debug, PartialEq, Eq)]
enum CredentialReference {
    Password(String),
    PrivateKey(KeyReference, Option<String>),
    Agent,
}

impl CredentialReference {
    fn capture(auth: &Authentication) -> Option<Self> {
        if auth.keyboard_fallback {
            return None;
        }
        match auth.method {
            AuthMethod::Password => match auth.password.as_ref()? {
                SecretSource::Stored(id) => Some(Self::Password(id.clone())),
                SecretSource::Memory(_) => None,
            },
            AuthMethod::PrivateKey => {
                // The reconnect proof below covers the key and its passphrase.
                // It does not bind an additional password authentication step.
                if auth.password.is_some() {
                    return None;
                }
                let key = match auth.private_key.as_ref()? {
                    PrivateKeySource::Stored(id) => KeyReference::Stored(id.clone()),
                    PrivateKeySource::File(path) => KeyReference::File(path.clone()),
                };
                let passphrase = match &auth.passphrase {
                    Some(SecretSource::Stored(id)) => Some(id.clone()),
                    Some(SecretSource::Memory(_)) => return None,
                    None => None,
                };
                Some(Self::PrivateKey(key, passphrase))
            }
            AuthMethod::Agent => Some(Self::Agent),
            AuthMethod::KeyboardInteractive => None,
        }
    }
}

#[derive(PartialEq, Eq)]
struct JumpIdentity {
    target: Target,
    credential: CredentialReference,
    timeout_secs: Option<u32>,
    keepalive_secs: Option<u32>,
}

#[derive(PartialEq, Eq)]
pub(super) struct ReconnectIdentity {
    credential: CredentialReference,
    route: Vec<JumpIdentity>,
    settings: NetworkSettings,
}

impl ReconnectIdentity {
    fn capture(
        auth: &Authentication,
        jumps: &[JumpHost],
        settings: NetworkSettings,
    ) -> Option<Self> {
        let credential = CredentialReference::capture(auth)?;
        if credential == CredentialReference::Agent {
            // A system agent can offer a different set of identities on the next attempt.
            return None;
        }
        let route = jumps
            .iter()
            .map(|hop| {
                Some(JumpIdentity {
                    target: Target {
                        host: hop.host.clone(),
                        port: hop.port,
                        username: hop.username.clone(),
                    },
                    credential: match CredentialReference::capture(&hop.authentication)? {
                        CredentialReference::Agent => return None,
                        credential => credential,
                    },
                    timeout_secs: hop.connect_timeout_secs,
                    keepalive_secs: hop.keepalive_interval_secs,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            credential,
            route,
            settings,
        })
    }

    pub(super) fn from_connection(
        asset: &myshelltool_core::ConnectionAsset,
        auth: &Authentication,
        jumps: &[JumpHost],
    ) -> Option<Self> {
        let settings = NetworkSettings::from_asset(asset);
        let actual = Self::capture(auth, jumps, settings)?;
        let configured = noninteractive_authentication(asset).ok()?;
        (Self::capture(&configured, jumps, settings)? == actual).then_some(actual)
    }
}

#[derive(Default)]
pub(super) struct RetryWindow {
    attempts: usize,
    connected_since: Option<Instant>,
    pub(super) handshake_key: Option<AcceptedHostKey>,
}

impl RetryWindow {
    pub(super) fn connected(&mut self, now: Instant) {
        self.connected_since = Some(now);
        self.handshake_key = None;
    }

    fn deadline(&mut self, now: Instant) -> Option<Instant> {
        if self
            .connected_since
            .take()
            .is_some_and(|start| now.saturating_duration_since(start) >= STABLE_CONNECTION)
        {
            self.attempts = 0;
        }
        let delay = RETRY_DELAYS.get(self.attempts)?;
        self.attempts += 1;
        Some(now + *delay)
    }
}

pub(super) struct ReconnectPlan {
    pub(super) deadline: Instant,
    key: AcceptedHostKey,
}

impl Workbench {
    pub(super) fn toggle_reconnect(&mut self, id: usize, cx: &mut Context<Self>) {
        if let Some(session) = self
            .sessions
            .iter_mut()
            .find(|session| session.id == id && session.reconnect_identity.is_some())
        {
            session.auto_reconnect = !session.auto_reconnect;
            if !session.auto_reconnect
                && (matches!(session.state, SessionState::ReconnectWaiting(_))
                    || session.retry_window.handshake_key.is_some())
            {
                self.disconnect(id, cx);
            }
            cx.notify();
        }
    }
}

pub(super) fn schedule(session: &mut Session, key: Option<AcceptedHostKey>) -> bool {
    if !session.auto_reconnect
        || session.reconnect_identity.is_none()
        || session.reconnect_evidence.is_none()
        || !matches!(session.host_trust, HostTrust::Remembered)
    {
        return false;
    }
    let Some(key) = key else { return false };
    let Some(deadline) = session.retry_window.deadline(Instant::now()) else {
        return false;
    };
    session.retry_window.handshake_key = None;
    session.state = SessionState::ReconnectWaiting(ReconnectPlan { deadline, key });
    true
}

pub(super) fn retry(
    session: &mut Session,
    assets: &AssetBook,
    identity: Result<&IdentityStore, &str>,
    runtime: &tokio::runtime::Handle,
    cx: &mut Context<Workbench>,
) -> Result<(), String> {
    let SessionState::ReconnectWaiting(plan) = &session.state else {
        return Ok(());
    };
    let identity = identity?;
    let asset_id = session.asset_id.as_ref().ok_or("会话未绑定已保存资产。")?;
    let current = assets.reload()?;
    let mut matching = current.assets.iter().filter(|asset| asset.id == *asset_id);
    let asset = matching.next().ok_or("找不到用于重连的已保存资产。")?;
    if matching.next().is_some() {
        return Err("用于重连的资产标识存在重复，请先核对资产。".into());
    }
    if current
        .assets
        .iter()
        .any(|asset| super::gateway::is_gateway_target(asset, &session.target))
    {
        return Err("网关资产只能作为跳板使用，不能直接打开终端。".into());
    }
    if super::Target::from_asset(asset) != session.target || asset.jump_host != session.jump_host {
        return Err("资产端点或跳板设置已改变，请手动重连。".into());
    }
    let endpoint = session.target.endpoint();
    let matching = identity
        .trusted_hosts()?
        .into_iter()
        .any(|host| host.endpoint.eq_ignore_ascii_case(&endpoint) && host.key == plan.key);
    if !matching {
        return Err("没有与原会话一致的已保存主机指纹，请手动重连。".into());
    }
    let (columns, rows) = session.terminal.read(cx).dimensions();
    let options = ConnectOptions {
        host: session.target.host.clone(),
        port: session.target.port,
        username: session.target.username.clone(),
        password: None,
        size: TerminalSize { columns, rows },
        settings: NetworkSettings::from_asset(asset),
    };
    let authentication = noninteractive_authentication(asset)?;
    let route = super::jump::configured_route(&current.assets, asset, &session.target)?;
    if ReconnectIdentity::capture(&authentication, &route, options.settings).as_ref()
        != session.reconnect_identity.as_ref()
    {
        return Err("资产凭据引用或跳板链已改变，请手动重连。".into());
    }
    let evidence = session
        .reconnect_evidence
        .clone()
        .ok_or("不存在经过验证的原会话认证证明")?;
    session.transport = Some(transport::spawn_verified_reconnect(
        runtime,
        options,
        authentication,
        identity.clone(),
        route,
        evidence,
    ));
    session.retry_window.handshake_key = Some(plan.key.clone());
    session.state = SessionState::Connecting;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_deadlines_follow_the_bounded_backoff() {
        let now = Instant::now();
        let mut retry = RetryWindow::default();
        for delay in RETRY_DELAYS {
            assert_eq!(retry.deadline(now), Some(now + delay));
        }
        assert_eq!(retry.deadline(now), None);
    }

    #[test]
    fn short_sessions_do_not_reset_backoff_but_a_stable_one_does() {
        let now = Instant::now();
        let mut retry = RetryWindow::default();
        assert_eq!(retry.deadline(now), Some(now + RETRY_DELAYS[0]));
        retry.connected(now);
        let short = now + Duration::from_secs(19);
        assert_eq!(retry.deadline(short), Some(short + RETRY_DELAYS[1]));
        retry.connected(short);
        let stable = short + STABLE_CONNECTION;
        assert_eq!(retry.deadline(stable), Some(stable + RETRY_DELAYS[0]));
    }

    #[test]
    fn successful_connection_clears_the_previous_handshake_marker() {
        let mut retry = RetryWindow {
            handshake_key: Some(AcceptedHostKey {
                algorithm: "fixture".into(),
                fingerprint: "fixture".into(),
            }),
            ..RetryWindow::default()
        };
        retry.connected(Instant::now());
        assert!(retry.handshake_key.is_none());
    }

    #[test]
    fn entered_password_or_passphrase_cannot_be_reused_in_background() {
        let typed = Authentication::password(SecretSource::Memory("synthetic-input".into()));
        let settings = NetworkSettings::default();
        assert!(ReconnectIdentity::capture(&typed, &[], settings).is_none());
        let stored = Authentication::password(SecretSource::Stored("asset-credential".into()));
        assert!(ReconnectIdentity::capture(&stored, &[], settings).is_some());
        let private_key = Authentication {
            method: AuthMethod::PrivateKey,
            password: None,
            private_key: Some(PrivateKeySource::Stored("asset-key".into())),
            passphrase: Some(SecretSource::Memory("synthetic-input".into())),
            keyboard_fallback: false,
        };
        assert!(ReconnectIdentity::capture(&private_key, &[], settings).is_none());
    }

    #[test]
    fn private_key_plus_password_second_factor_requires_manual_reauthentication() {
        let settings = NetworkSettings::default();
        let auth = Authentication {
            method: AuthMethod::PrivateKey,
            password: Some(SecretSource::Stored("synthetic-password-ref".into())),
            private_key: Some(PrivateKeySource::Stored("synthetic-key-ref".into())),
            passphrase: Some(SecretSource::Stored("synthetic-passphrase-ref".into())),
            keyboard_fallback: false,
        };

        assert!(CredentialReference::capture(&auth).is_none());
        assert!(ReconnectIdentity::capture(&auth, &[], settings).is_none());
    }

    #[test]
    fn reconnect_snapshots_distinguish_credentials_and_jump_users() {
        let credential = |id: &str| Authentication::password(SecretSource::Stored(id.into()));
        let hop = |username: &str| JumpHost {
            host: "jump.example".into(),
            port: 22,
            username: username.into(),
            authentication: credential("jump-credential"),
            connect_timeout_secs: None,
            keepalive_interval_secs: None,
        };
        let settings = NetworkSettings::default();
        let original = ReconnectIdentity::capture(&credential("first"), &[hop("pilot")], settings);
        assert!(original.is_some());
        assert!(
            original
                != ReconnectIdentity::capture(&credential("second"), &[hop("pilot")], settings)
        );
        assert!(
            original != ReconnectIdentity::capture(&credential("first"), &[hop("other")], settings)
        );
        assert!(
            original
                != ReconnectIdentity::capture(
                    &credential("first"),
                    &[hop("pilot")],
                    NetworkSettings {
                        connect_timeout_secs: Some(5),
                        ..settings
                    }
                )
        );
    }
}
