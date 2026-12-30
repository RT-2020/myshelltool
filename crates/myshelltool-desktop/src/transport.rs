//! SSH PTY transport for the native desktop prototype.

mod authenticate;
mod diagnostics;
pub mod fixture;
mod jump;
mod remote_forward;
mod sftp_channel;
mod socks5;
mod ssh_handler;
mod tunnel;

pub(crate) use diagnostics::validate_sudo_password;
pub use diagnostics::{
    DiagnosticClient, JournalQuery, ProcessListQuery, ProcessListSnapshot, ProcessRow, ProcessSort,
    ServiceAction, journal_query_command, port_listen_command, service_control_command,
    service_status_command,
};
#[cfg(all(feature = "mcp", feature = "desktop"))]
pub(crate) use diagnostics::{
    MAX_SUDO_PASSWORD_BYTES, SUDO_LOGGING_UNSAFE, ShellEvent, ShellReceipt, ShellState,
};
pub use jump::JumpHost;
#[cfg(all(feature = "mcp", feature = "desktop"))]
pub(crate) use remote_forward::start_remote_forward_checked;
pub use remote_forward::{RemoteForwardConfig, RemoteForwardOptions, start_remote_forward};
pub use tunnel::{LocalForwardOptions, TunnelClient, TunnelError, TunnelHandle, TunnelState};

use std::{
    net::Shutdown,
    sync::{Arc, Mutex},
    time::Duration,
};

use russh::{Channel, ChannelMsg, Disconnect, client};
use ssh_handler::{HostVerification, InboundChannels, InboundPackets, SshHandler};
use tokio::{
    io::AsyncWriteExt,
    net::TcpStream,
    runtime::Handle,
    sync::{mpsc, oneshot, watch},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use crate::{
    auth::{
        AcceptedHostKey, Authentication, HostKeyDecision, IdentityStore, KeyboardChallenge,
        SecretSource, endpoint,
    },
    files::{FileClient, MonitorClient, SftpRequest},
};

pub const MAX_INPUT_BYTES: usize = 64 * 1024;
const INPUT_QUEUE_CAPACITY: usize = 16;
const EVENT_QUEUE_CAPACITY: usize = 32;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(60);
const CLOSE_TIMEOUT: Duration = Duration::from_millis(500);

pub struct ConnectOptions {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Option<String>,
    pub size: TerminalSize,
    pub settings: NetworkSettings,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NetworkSettings {
    pub connect_timeout_secs: Option<u32>,
    pub keepalive_interval_secs: Option<u32>,
}

impl NetworkSettings {
    pub fn from_asset(asset: &myshelltool_core::ConnectionAsset) -> Self {
        Self {
            connect_timeout_secs: asset.connect_timeout_secs,
            keepalive_interval_secs: asset.keepalive_interval_secs,
        }
    }
}

fn connect_deadline(seconds: Option<u32>) -> Option<tokio::time::Instant> {
    seconds.map(|seconds| tokio::time::Instant::now() + Duration::from_secs(seconds.into()))
}

async fn connection_phase<T>(
    deadline: Option<tokio::time::Instant>,
    fallback: Duration,
    operation: impl std::future::Future<Output = T>,
) -> Result<T, tokio::time::error::Elapsed> {
    match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, operation).await,
        None => timeout(fallback, operation).await,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalSize {
    pub columns: u16,
    pub rows: u16,
}

impl TerminalSize {
    fn nonzero(self) -> Self {
        Self {
            columns: self.columns.max(1),
            rows: self.rows.max(1),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct HostKey {
    pub algorithm: String,
    pub fingerprint: String,
    pub previous_fingerprint: Option<String>,
    pub can_remember: bool,
}

#[derive(Debug)]
pub enum TransportEvent {
    HostKey(HostKey),
    KeyboardInteractive(KeyboardChallenge),
    Connected,
    Output(Vec<u8>),
    Closed,
    TransportLost,
    NetworkUnreachable,
    Error(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum InputError {
    Full,
    Closed,
    TooLarge,
}

enum WorkerEvent {
    Event(TransportEvent),
    ConfirmHostKey {
        key: HostKey,
        answer: oneshot::Sender<HostKeyDecision>,
    },
    KeyboardInteractive {
        challenge: KeyboardChallenge,
        answer: oneshot::Sender<Option<zeroize::Zeroizing<Vec<String>>>>,
    },
}

pub struct TransportHandle {
    events: mpsc::Receiver<WorkerEvent>,
    host_key_answer: Option<PendingHostKey>,
    keyboard_answer: Option<PendingKeyboard>,
    accepted_host_key: Arc<Mutex<Option<AcceptedHostKey>>>,
    reconnect_evidence: Arc<Mutex<Option<ReconnectEvidence>>>,
    input: mpsc::Sender<Vec<u8>>,
    size: watch::Sender<TerminalSize>,
    stop: CancellationToken,
    files: FileClient,
    diagnostics: DiagnosticClient,
    tunnels: TunnelClient,
}

struct PendingHostKey {
    answer: oneshot::Sender<HostKeyDecision>,
    may_accept: bool,
    may_remember: bool,
}

struct PendingKeyboard {
    answer: oneshot::Sender<Option<zeroize::Zeroizing<Vec<String>>>>,
    expected: usize,
}

impl TransportHandle {
    pub fn try_next_event(&mut self) -> Result<TransportEvent, mpsc::error::TryRecvError> {
        loop {
            match self.events.try_recv()? {
                WorkerEvent::ConfirmHostKey { key, answer }
                    if !self.stop.is_cancelled() && !answer.is_closed() =>
                {
                    self.host_key_answer = Some(PendingHostKey {
                        answer,
                        may_accept: key.previous_fingerprint.is_none(),
                        may_remember: key.can_remember,
                    });
                    return Ok(TransportEvent::HostKey(key));
                }
                WorkerEvent::ConfirmHostKey { .. } => {}
                WorkerEvent::KeyboardInteractive { challenge, answer }
                    if !self.stop.is_cancelled() && !answer.is_closed() =>
                {
                    self.keyboard_answer = Some(PendingKeyboard {
                        answer,
                        expected: challenge.prompts.len(),
                    });
                    return Ok(TransportEvent::KeyboardInteractive(challenge));
                }
                WorkerEvent::KeyboardInteractive { .. } => {}
                WorkerEvent::Event(event) => {
                    if matches!(
                        event,
                        TransportEvent::Closed
                            | TransportEvent::TransportLost
                            | TransportEvent::NetworkUnreachable
                            | TransportEvent::Error(_)
                    ) {
                        self.host_key_answer = None;
                        self.keyboard_answer = None;
                    }
                    return Ok(event);
                }
            }
        }
    }

    /// An answer can only be delivered to the pending handshake that supplied the fingerprint.
    pub fn answer_host_key(&mut self, accept: bool) -> bool {
        self.answer_host_key_decision(if accept {
            HostKeyDecision::TrustOnce
        } else {
            HostKeyDecision::Reject
        })
    }

    pub fn answer_host_key_decision(&mut self, decision: HostKeyDecision) -> bool {
        let Some(pending) = self.host_key_answer.as_ref() else {
            return false;
        };
        let allowed = match decision {
            HostKeyDecision::Reject => true,
            HostKeyDecision::TrustOnce => pending.may_accept,
            HostKeyDecision::Remember => pending.may_remember,
        };
        allowed
            && !self.stop.is_cancelled()
            && self
                .host_key_answer
                .take()
                .is_some_and(|pending| pending.answer.send(decision).is_ok())
    }

    pub fn accepted_host_key(&self) -> Option<AcceptedHostKey> {
        self.accepted_host_key.lock().ok()?.clone()
    }

    /// Returns an in-memory proof only after a reusable identity authenticated and PTY opened.
    pub fn reconnect_evidence(&self) -> Option<ReconnectEvidence> {
        self.reconnect_evidence.lock().ok()?.clone()
    }

    /// Whether the worker can still receive input. Callers must additionally
    /// check their session state to distinguish active from connecting.
    pub fn is_active(&self) -> bool {
        !self.stop.is_cancelled() && !self.input.is_closed()
    }

    pub fn answer_keyboard_interactive(&mut self, responses: Option<Vec<String>>) -> bool {
        let responses = responses.map(zeroize::Zeroizing::new);
        let Some(pending) = self.keyboard_answer.as_ref() else {
            return false;
        };
        let valid = responses.as_ref().is_none_or(|responses| {
            responses.len() == pending.expected
                && responses.iter().all(|response| {
                    response.len() <= 4096 && !response.contains(['\0', '\n', '\r'])
                })
        });
        valid
            && !self.stop.is_cancelled()
            && self
                .keyboard_answer
                .take()
                .is_some_and(|pending| pending.answer.send(responses).is_ok())
    }

    pub fn try_send_input(&self, bytes: &[u8]) -> Result<(), InputError> {
        if self.stop.is_cancelled() {
            return Err(InputError::Closed);
        }
        if bytes.len() > MAX_INPUT_BYTES {
            return Err(InputError::TooLarge);
        }
        if bytes.is_empty() {
            return Ok(());
        }
        let slot = self.input.try_reserve().map_err(|error| match error {
            mpsc::error::TrySendError::Full(()) => InputError::Full,
            mpsc::error::TrySendError::Closed(()) => InputError::Closed,
        })?;
        slot.send(bytes.to_vec());
        Ok(())
    }

    pub fn resize(&self, size: TerminalSize) {
        self.size.send_if_modified(|current| {
            let size = size.nonzero();
            let changed = *current != size;
            *current = size;
            changed
        });
    }

    pub fn close(&self) {
        self.stop.cancel();
    }

    pub fn file_client(&self) -> FileClient {
        self.files.clone()
    }

    pub fn monitor_client(&self) -> MonitorClient {
        self.files.monitor()
    }

    pub fn diagnostic_client(&self) -> DiagnosticClient {
        self.diagnostics.clone()
    }

    pub fn tunnel_client(&self) -> TunnelClient {
        self.tunnels.clone()
    }
}

impl Drop for TransportHandle {
    fn drop(&mut self) {
        self.close();
    }
}

pub fn spawn(runtime: &Handle, mut options: ConnectOptions) -> TransportHandle {
    let authentication = options
        .password
        .take()
        .map(|password| Authentication::password(SecretSource::Memory(password)));
    spawn_inner(runtime, options, authentication, None, Vec::new(), None)
}

pub fn spawn_authenticated(
    runtime: &Handle,
    options: ConnectOptions,
    authentication: Authentication,
    identities: Option<IdentityStore>,
) -> TransportHandle {
    spawn_inner(
        runtime,
        options,
        Some(authentication),
        identities,
        Vec::new(),
        None,
    )
}

pub fn spawn_with_jump_chain(
    runtime: &Handle,
    options: ConnectOptions,
    authentication: Authentication,
    identities: IdentityStore,
    jumps: Vec<JumpHost>,
) -> TransportHandle {
    spawn_inner(
        runtime,
        options,
        Some(authentication),
        Some(identities),
        jumps,
        None,
    )
}

pub fn spawn_verified_reconnect(
    runtime: &Handle,
    options: ConnectOptions,
    authentication: Authentication,
    identities: IdentityStore,
    jumps: Vec<JumpHost>,
    evidence: ReconnectEvidence,
) -> TransportHandle {
    spawn_inner(
        runtime,
        options,
        Some(authentication),
        Some(identities),
        jumps,
        Some(ReconnectPolicy::Verified(evidence)),
    )
}

#[cfg(test)]
fn spawn_reconnect(
    runtime: &Handle,
    options: ConnectOptions,
    mut authentication: Authentication,
    identities: IdentityStore,
    jumps: Vec<JumpHost>,
    expected: AcceptedHostKey,
) -> TransportHandle {
    authentication.keyboard_fallback = false;
    spawn_inner(
        runtime,
        options,
        Some(authentication),
        Some(identities),
        jumps,
        Some(ReconnectPolicy::TestKey(expected)),
    )
}

fn spawn_inner(
    runtime: &Handle,
    options: ConnectOptions,
    authentication: Option<Authentication>,
    identities: Option<IdentityStore>,
    jumps: Vec<JumpHost>,
    reconnect: Option<ReconnectPolicy>,
) -> TransportHandle {
    let mut options = options;
    if let Some(mut unused_password) = options.password.take() {
        zeroize::Zeroize::zeroize(&mut unused_password);
    }
    let (events_tx, events) = mpsc::channel(EVENT_QUEUE_CAPACITY);
    let (input, input_rx) = mpsc::channel(INPUT_QUEUE_CAPACITY);
    let (size, size_rx) = watch::channel(options.size.nonzero());
    let (open_files, file_requests) = mpsc::channel(1);
    let (open_diagnostics, diagnostic_requests) = mpsc::channel(1);
    let (open_forward, forward_requests) = mpsc::channel(8);
    let stop = CancellationToken::new();
    let cancel = stop.clone();
    let files = FileClient::new(open_files, stop.clone());
    let diagnostics = DiagnosticClient::new(open_diagnostics, stop.clone());
    let tunnels = TunnelClient::new(open_forward, stop.clone());
    let accepted_host_key = Arc::new(Mutex::new(None));
    let verified_key = accepted_host_key.clone();
    let reconnect_evidence = Arc::new(Mutex::new(None));
    let verified_reconnect = reconnect_evidence.clone();

    runtime.spawn(async move {
        let result = run(
            options,
            IdentityAttempt {
                authentication,
                identities,
                verified_key,
                jumps,
                reconnect,
                verified_reconnect,
            },
            &events_tx,
            input_rx,
            size_rx,
            SessionRequests {
                files: file_requests,
                diagnostics: diagnostic_requests,
                forwards: forward_requests,
            },
            &cancel,
        )
        .await;
        cancel.cancel();
        let event = match result {
            Ok(event) => event,
            Err(SessionFailure::Message(message)) => TransportEvent::Error(message.to_owned()),
            Err(SessionFailure::NetworkUnreachable) => TransportEvent::NetworkUnreachable,
        };
        let _ = events_tx.send(WorkerEvent::Event(event)).await;
    });

    TransportHandle {
        events,
        host_key_answer: None,
        keyboard_answer: None,
        accepted_host_key,
        reconnect_evidence,
        input,
        size,
        stop,
        files,
        diagnostics,
        tunnels,
    }
}

type SessionResult<T> = Result<T, &'static str>;
type SshChannel = Channel<client::Msg>;

enum SessionFailure {
    Message(&'static str),
    NetworkUnreachable,
}

impl From<&'static str> for SessionFailure {
    fn from(message: &'static str) -> Self {
        Self::Message(message)
    }
}

struct IdentityAttempt {
    authentication: Option<Authentication>,
    identities: Option<IdentityStore>,
    verified_key: Arc<Mutex<Option<AcceptedHostKey>>>,
    jumps: Vec<JumpHost>,
    reconnect: Option<ReconnectPolicy>,
    verified_reconnect: Arc<Mutex<Option<ReconnectEvidence>>>,
}

#[derive(Clone)]
struct PeerProof {
    endpoint: String,
    username: String,
    key: AcceptedHostKey,
    credential: authenticate::CredentialProof,
}

/// Opaque evidence bound to the authenticated target and every jump in route order.
#[derive(Clone)]
pub struct ReconnectEvidence {
    target: PeerProof,
    route: Vec<PeerProof>,
}

#[cfg(feature = "mcp")]
impl ReconnectEvidence {
    /// Match the live SSH route, in order, without exposing credential proofs.
    pub fn matches_jump_keys(&self, trusted: &[(String, AcceptedHostKey)]) -> bool {
        self.route.len() == trusted.len()
            && self.route.iter().zip(trusted).all(|(hop, (endpoint, key))| {
                hop.endpoint == *endpoint && hop.key == *key
            })
    }
}

enum ReconnectPolicy {
    Verified(ReconnectEvidence),
    #[cfg(test)]
    TestKey(AcceptedHostKey),
}

impl ReconnectPolicy {
    fn target_key(&self) -> &AcceptedHostKey {
        match self {
            Self::Verified(evidence) => &evidence.target.key,
            #[cfg(test)]
            Self::TestKey(key) => key,
        }
    }
}

struct SessionRequests {
    files: mpsc::Receiver<SftpRequest>,
    diagnostics: mpsc::Receiver<diagnostics::DiagnosticRequest>,
    forwards: mpsc::Receiver<tunnel::ForwardRequest>,
}

async fn run(
    options: ConnectOptions,
    identity: IdentityAttempt,
    events: &mpsc::Sender<WorkerEvent>,
    input: mpsc::Receiver<Vec<u8>>,
    mut size: watch::Receiver<TerminalSize>,
    requests: SessionRequests,
    cancel: &CancellationToken,
) -> Result<TransportEvent, SessionFailure> {
    let inbound = InboundChannels::default();
    let initial = async {
        if options.host.trim().is_empty() || options.port == 0 || options.username.trim().is_empty()
        {
            return Err("请填写有效的 SSH 主机、端口和用户名".into());
        }
        if identity.authentication.is_none()
            && (options.host != fixture::HOST || options.username != fixture::USERNAME)
        {
            return Err("此连接需要 SSH 密码".into());
        }
        let endpoint = endpoint(&options.host, options.port)?;
        let host_verification = if let Some(policy) = &identity.reconnect {
            if identity
                .authentication
                .as_ref()
                .is_some_and(|auth| auth.method == crate::auth::AuthMethod::KeyboardInteractive)
            {
                return Err("自动重连不支持键盘交互认证".into());
            }
            let store = identity
                .identities
                .clone()
                .ok_or("自动重连缺少本机信任记录")?;
            HostVerification::require_expected(endpoint.clone(), store, policy.target_key().clone())
        } else {
            HostVerification::new(endpoint.clone(), identity.identities.clone())
        };
        let (prepared_target, prepared_route) = if let Some(ReconnectPolicy::Verified(evidence)) =
            &identity.reconnect
        {
            let store = identity
                .identities
                .as_ref()
                .ok_or("自动重连缺少本机信任记录")?;
            if evidence.route.len() != identity.jumps.len() {
                return Err("自动重连的跳板链已改变，请手动重连".into());
            }
            let pins = store
                .trusted_hosts()
                .map_err(|_| "无法读取自动重连的本机信任记录")?;
            let confirmed = |endpoint: &str, key: &AcceptedHostKey| {
                pins.iter()
                    .any(|pin| pin.endpoint == endpoint && pin.key == *key)
            };
            if !confirmed(&endpoint, &evidence.target.key) {
                return Err("自动重连的目标主机信任已改变，请手动重连".into());
            }
            if evidence.target.endpoint != endpoint || evidence.target.username != options.username
            {
                return Err("自动重连的目标身份已改变，请手动重连".into());
            }
            let mut route = Vec::with_capacity(identity.jumps.len());
            for (hop, proof) in identity.jumps.iter().zip(&evidence.route) {
                let endpoint = crate::auth::endpoint(&hop.host, hop.port)?;
                if endpoint != proof.endpoint
                    || hop.username != proof.username
                    || !confirmed(&endpoint, &proof.key)
                {
                    return Err("自动重连的跳板主机信任已改变，请手动重连".into());
                }
                let prepared = authenticate::Prepared::load(
                    &hop.authentication,
                    Some(store),
                    Some(&proof.credential),
                )
                .await?
                .ok_or("无法核对自动重连的跳板凭据")?;
                route.push((proof.key.clone(), prepared));
            }
            let target = authenticate::Prepared::load(
                identity.authentication.as_ref().ok_or("自动重连缺少认证")?,
                Some(store),
                Some(&evidence.target.credential),
            )
            .await?
            .ok_or("无法核对自动重连的目标凭据")?;
            (Some(target), Some(route))
        } else {
            (None, None)
        };

        let deadline = if identity.jumps.is_empty() {
            if options.settings.connect_timeout_secs == Some(0) {
                return Err("SSH 建连超时为 0，连接未开始".into());
            }
            connect_deadline(options.settings.connect_timeout_secs)
        } else {
            None
        };
        let (stream, mut route) = jump::connect_route(
            identity.jumps,
            (&options.host, options.port),
            deadline,
            identity.identities.as_ref(),
            events,
            cancel,
            prepared_route,
        )
        .await?;
        let handler = SshHandler::new(
            events.clone(),
            cancel.clone(),
            inbound.clone(),
            host_verification.clone(),
        );
        let mut ssh = connection_phase(
            deadline,
            HANDSHAKE_TIMEOUT,
            client::connect_stream(
                Arc::new(client_config(options.settings.keepalive_interval_secs)),
                stream,
                handler,
            ),
        )
        .await
        .map_err(|_| "SSH 握手或主机密钥确认超时")?
        .map_err(|error| match error {
            russh::Error::UnknownKey => "未接受 SSH 主机密钥",
            _ => host_verification.error().unwrap_or("SSH 握手失败"),
        })?;
        let key = connection_phase(
            deadline,
            HANDSHAKE_TIMEOUT,
            host_verification.confirm_signed_key(cancel),
        )
        .await
        .map_err(|_| "SSH 主机身份核对超时")??;
        *identity
            .verified_key
            .lock()
            .map_err(|_| "无法记录已验证的 SSH 主机密钥")? = Some(key.clone());

        let auth_timeout = if identity.authentication.as_ref().is_some_and(|auth| {
            auth.keyboard_fallback || auth.method == crate::auth::AuthMethod::KeyboardInteractive
        }) {
            Duration::from_secs(120)
        } else {
            CONNECT_TIMEOUT
        };
        let (authenticated, proof) = timeout(auth_timeout, async {
            let authenticated = match identity.authentication {
                Some(authentication) => {
                    authenticate::run_observed(
                        &mut ssh,
                        &options.username,
                        authentication,
                        identity.identities.as_ref(),
                        events,
                        cancel,
                        prepared_target,
                    )
                    .await?
                }
                None => (
                    ssh.authenticate_none(&options.username)
                        .await
                        .map_err(|_| "SSH 认证连接已中断")?,
                    None,
                ),
            };
            Ok::<_, &'static str>(authenticated)
        })
        .await
        .map_err(|_| "SSH 认证超时")??;
        if !authenticated {
            return Err("SSH 认证失败".into());
        }
        let channel = timeout(CONNECT_TIMEOUT, async {
            let mut channel = ssh
                .channel_open_session()
                .await
                .map_err(|_| "无法打开 SSH 会话通道")?;
            let packets = inbound
                .packets(channel.id())
                .map_err(|_| "无法初始化 SSH 会话通道")?;

            let initial_size = *size.borrow_and_update();
            channel
                .request_pty(
                    true,
                    "xterm-256color",
                    initial_size.columns.into(),
                    initial_size.rows.into(),
                    0,
                    0,
                    &[],
                )
                .await
                .map_err(|_| "无法请求远程 PTY")?;
            if !wait_for_request(&mut channel, &packets, events).await? {
                return Err("SSH 服务端拒绝了 PTY 请求");
            }
            channel
                .request_shell(true)
                .await
                .map_err(|_| "无法请求远程 shell")?;
            if !wait_for_request(&mut channel, &packets, events).await? {
                return Err("SSH 服务端拒绝了 shell 请求");
            }

            Ok((channel, packets))
        })
        .await
        .map_err(|_| "打开 SSH PTY 超时")??;
        if let Some(credential) = proof
            && let Some(jumps) = route.take_proofs()
            && let Ok(mut evidence) = identity.verified_reconnect.lock()
        {
            *evidence = Some(ReconnectEvidence {
                target: PeerProof {
                    endpoint,
                    username: options.username,
                    key,
                    credential,
                },
                route: jumps,
            });
        }
        Ok::<_, SessionFailure>((ssh, channel.0, channel.1, route))
    };

    let (mut ssh, mut channel, packets, _socket_guard) = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Ok(TransportEvent::Closed),
        result = initial => result?,
    };

    let terminal = async {
        emit(events, TransportEvent::Connected).await?;
        tokio::select! {
            result = pump_terminal(&mut channel, &packets, events, input, size) => result,
            () = sftp_channel::serve(&ssh, &inbound, requests.files, cancel) => Ok(TerminalEnd::Clean),
            () = diagnostics::serve(&ssh, &inbound, requests.diagnostics, cancel) => Ok(TerminalEnd::Clean),
            () = tunnel::serve(&ssh, &inbound, requests.forwards, cancel) => Ok(TerminalEnd::Clean),
        }
    };
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Ok(TerminalEnd::Clean),
        result = terminal => result,
    };
    if matches!(result, Ok(TerminalEnd::Unclassified))
        && !cancel.is_cancelled()
        && let Ok(joined) = timeout(CLOSE_TIMEOUT, &mut ssh).await
    {
        cancel.cancel();
        return if joined.is_err_and(is_connection_failure) {
            Ok(TransportEvent::TransportLost)
        } else {
            Ok(TransportEvent::Closed)
        };
    }
    cancel.cancel();
    let _ = timeout(CLOSE_TIMEOUT, async {
        let _ = ssh.disconnect(Disconnect::ByApplication, "", "").await;
        drop(channel);
        let _ = (&mut ssh).await;
    })
    .await;
    result
        .and_then(|end| match end {
            TerminalEnd::Clean => Ok(TransportEvent::Closed),
            TerminalEnd::Unclassified => Err("SSH 终端通道异常结束"),
        })
        .map_err(SessionFailure::from)
}

fn client_config(keepalive_interval_secs: Option<u32>) -> client::Config {
    let interval = u64::from(keepalive_interval_secs.unwrap_or(30).max(1));
    client::Config {
        keepalive_interval: Some(Duration::from_secs(interval)),
        inactivity_timeout: Some(Duration::from_secs(interval.saturating_mul(10))),
        maximum_packet_size: ssh_handler::MAX_PACKET_BYTES,
        ..Default::default()
    }
}

enum TerminalEnd {
    Clean,
    Unclassified,
}

fn is_connection_failure(error: russh::Error) -> bool {
    let network_io = |error: std::io::Error| {
        matches!(
            error.kind(),
            std::io::ErrorKind::UnexpectedEof
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::TimedOut
                | std::io::ErrorKind::BrokenPipe
        )
    };
    match error {
        russh::Error::IO(error) | russh::Error::Keys(russh::keys::Error::IO(error)) => {
            network_io(error)
        }
        russh::Error::Disconnect
        | russh::Error::HUP
        | russh::Error::KeepaliveTimeout
        | russh::Error::InactivityTimeout
        | russh::Error::ConnectionTimeout => true,
        _ => false,
    }
}

async fn emit(events: &mpsc::Sender<WorkerEvent>, event: TransportEvent) -> SessionResult<()> {
    events
        .send(WorkerEvent::Event(event))
        .await
        .map_err(|_| "终端窗口已关闭")
}

async fn wait_for_request(
    channel: &mut SshChannel,
    packets: &InboundPackets,
    events: &mpsc::Sender<WorkerEvent>,
) -> SessionResult<bool> {
    loop {
        match packets.next(channel).await {
            Some(ChannelMsg::Success) => return Ok(true),
            Some(ChannelMsg::Failure) => return Ok(false),
            Some(ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. }) => {
                emit(events, TransportEvent::Output(data.to_vec())).await?;
            }
            Some(ChannelMsg::Eof | ChannelMsg::Close) | None => return Err("SSH 会话通道提前关闭"),
            _ => {}
        }
    }
}

async fn pump_terminal(
    channel: &mut SshChannel,
    packets: &InboundPackets,
    events: &mpsc::Sender<WorkerEvent>,
    mut input: mpsc::Receiver<Vec<u8>>,
    mut size: watch::Receiver<TerminalSize>,
) -> SessionResult<TerminalEnd> {
    let mut writer = channel.make_writer();
    let mut pending = Vec::new();
    let mut written = 0;
    let mut remote_exit = false;
    loop {
        tokio::select! {
            message = packets.next(channel) => match message {
                Some(ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. }) => {
                    emit(events, TransportEvent::Output(data.to_vec())).await?;
                }
                Some(ChannelMsg::Eof | ChannelMsg::Close) => return Ok(TerminalEnd::Clean),
                Some(ChannelMsg::ExitStatus { .. } | ChannelMsg::ExitSignal { .. }) => remote_exit = true,
                None if remote_exit || packets.closed_by_peer() => return Ok(TerminalEnd::Clean),
                None => return Ok(TerminalEnd::Unclassified),
                _ => {}
            },
            item = input.recv(), if written == pending.len() => match item {
                Some(bytes) => {
                    pending = bytes;
                    written = 0;
                }
                None => return Ok(TerminalEnd::Clean),
            },
            result = writer.write(&pending[written..]), if written < pending.len() => {
                let count = match result {
                    Ok(count) => count,
                    Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => return Ok(TerminalEnd::Unclassified),
                    Err(_) => return Err("SSH 终端输入发送失败"),
                };
                if count == 0 {
                    return Err("SSH 终端已停止接收输入");
                }
                written += count;
            },
            change = size.changed() => {
                if change.is_err() {
                    return Ok(TerminalEnd::Clean);
                }
                let current = *size.borrow_and_update();
                timeout(
                    CONNECT_TIMEOUT,
                    channel.window_change(current.columns.into(), current.rows.into(), 0, 0),
                )
                .await
                .map_err(|_| "更新远程 PTY 尺寸超时")?
                .map_err(|_| "更新远程 PTY 尺寸失败")?;
            },
        }
    }
}

// russh owns a background task after KEX starts. A socket clone lets the
// caller shut it down even when an SSH message or a network write is stalled.
struct SocketGuard(std::net::TcpStream);

impl SocketGuard {
    fn attach(socket: TcpStream) -> std::io::Result<(TcpStream, Self)> {
        socket.set_nodelay(true)?;
        let socket = socket.into_std()?;
        let guard = Self(socket.try_clone()?);
        Ok((TcpStream::from_std(socket)?, guard))
    }
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

#[cfg(test)]
mod tests;
