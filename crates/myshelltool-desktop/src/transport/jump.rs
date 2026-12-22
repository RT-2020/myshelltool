//! Connect explicitly configured SSH jumps using direct-tcpip channels.

use std::{collections::HashSet, sync::Arc};

use myshelltool_core::jump_chain::MAX_JUMP_HOPS;
use russh::client;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    sync::mpsc,
    time::Instant,
};
use tokio_util::sync::CancellationToken;

use crate::auth::{AuthMethod, Authentication, IdentityStore, endpoint};

use super::{
    CONNECT_TIMEOUT, HANDSHAKE_TIMEOUT, PeerProof, SessionFailure, SocketGuard, WorkerEvent,
    authenticate, client_config, connect_deadline, connection_phase,
    sftp_channel::{ChannelMode, bridge_channel},
    ssh_handler::{HostVerification, InboundChannels, SshHandler},
};

pub struct JumpHost {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub authentication: Authentication,
    pub connect_timeout_secs: Option<u32>,
    pub keepalive_interval_secs: Option<u32>,
}

pub(super) trait SshStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> SshStream for T {}

pub(super) struct JumpRoute {
    _socket_guard: SocketGuard,
    _connections: Vec<client::Handle<SshHandler>>,
    stop: CancellationToken,
    proofs: Option<Vec<PeerProof>>,
}

impl JumpRoute {
    pub(super) fn take_proofs(&mut self) -> Option<Vec<PeerProof>> {
        self.proofs.take()
    }
}

pub(super) type PreparedRoute = Vec<(crate::auth::AcceptedHostKey, authenticate::Prepared)>;

impl Drop for JumpRoute {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

pub(super) async fn connect_route(
    jumps: Vec<JumpHost>,
    (target_host, target_port): (&str, u16),
    direct_deadline: Option<Instant>,
    identities: Option<&IdentityStore>,
    events: &mpsc::Sender<WorkerEvent>,
    cancel: &CancellationToken,
    prepared_route: Option<PreparedRoute>,
) -> Result<(Box<dyn SshStream>, JumpRoute), SessionFailure> {
    let target_endpoint = endpoint(target_host, target_port)?;
    if jumps.len() > MAX_JUMP_HOPS {
        return Err("SSH 跳板超过 4 跳上限".into());
    }
    let mut distinct = HashSet::from([target_endpoint]);
    for hop in &jumps {
        if !distinct.insert(endpoint(&hop.host, hop.port)?) {
            return Err("SSH 跳板链包含重复端点，连接已阻止".into());
        }
        if hop.username.trim().is_empty() || hop.username.chars().any(char::is_control) {
            return Err("SSH 跳板用户名无效".into());
        }
        if hop.authentication.method == AuthMethod::KeyboardInteractive {
            return Err("SSH 跳板需要已配置的非交互凭据".into());
        }
        if hop.connect_timeout_secs == Some(0) {
            return Err("SSH 跳板建连超时为 0，连接未开始".into());
        }
    }

    let first_host = jumps.first().map_or(target_host, |hop| hop.host.as_str());
    let first_port = jumps.first().map_or(target_port, |hop| hop.port);
    let first_jump_deadline =
        connect_deadline(jumps.first().and_then(|hop| hop.connect_timeout_secs));
    let socket = connection_phase(
        first_jump_deadline.or(direct_deadline),
        CONNECT_TIMEOUT,
        TcpStream::connect((first_host, first_port)),
    )
    .await
    .map_err(|_| SessionFailure::NetworkUnreachable)?
    .map_err(|error| match error.kind() {
        std::io::ErrorKind::ConnectionRefused
        | std::io::ErrorKind::TimedOut
        | std::io::ErrorKind::NetworkUnreachable
        | std::io::ErrorKind::HostUnreachable
        | std::io::ErrorKind::NetworkDown => SessionFailure::NetworkUnreachable,
        _ => SessionFailure::Message("无法连接 SSH 主机"),
    })?;
    let (socket, socket_guard) = SocketGuard::attach(socket).map_err(|_| "无法初始化 SSH 连接")?;
    let stop = cancel.child_token();
    let mut route = JumpRoute {
        _socket_guard: socket_guard,
        _connections: Vec::new(),
        stop,
        proofs: Some(Vec::new()),
    };
    let mut stream: Box<dyn SshStream> = Box::new(socket);
    let mut jumps = jumps.into_iter().peekable();
    let mut prepared_route = prepared_route.map(Vec::into_iter);
    let mut deadline = first_jump_deadline;
    while let Some(mut jump) = jumps.next() {
        let identities = identities.ok_or("SSH 跳板需要本机主机信任和凭据库")?;
        let endpoint = endpoint(&jump.host, jump.port)?;
        let (verification, prepared) = if let Some(route) = &mut prepared_route {
            let (expected, prepared) = route.next().ok_or("自动重连的跳板链不完整")?;
            (
                HostVerification::require_expected(endpoint.clone(), identities.clone(), expected),
                Some(prepared),
            )
        } else {
            (
                HostVerification::require_known(endpoint.clone(), identities.clone()),
                None,
            )
        };
        let inbound = InboundChannels::default();
        let handler = SshHandler::new(
            events.clone(),
            route.stop.clone(),
            inbound.clone(),
            verification.clone(),
        );
        let mut ssh = connection_phase(
            deadline,
            HANDSHAKE_TIMEOUT,
            client::connect_stream(
                Arc::new(client_config(jump.keepalive_interval_secs)),
                stream,
                handler,
            ),
        )
        .await
        .map_err(|_| "SSH 跳板握手超时")?
        .map_err(|_| verification.error().unwrap_or("SSH 跳板握手失败"))?;
        let key = connection_phase(
            deadline,
            HANDSHAKE_TIMEOUT,
            verification.confirm_signed_key(&route.stop),
        )
        .await
        .map_err(|_| "SSH 跳板主机身份核对超时")??;
        jump.authentication.keyboard_fallback = false;
        let (authenticated, credential) = connection_phase(
            deadline,
            CONNECT_TIMEOUT,
            authenticate::run_observed(
                &mut ssh,
                &jump.username,
                jump.authentication,
                Some(identities),
                events,
                &route.stop,
                prepared,
            ),
        )
        .await
        .map_err(|_| "SSH 跳板认证超时")??;
        if !authenticated {
            return Err("SSH 跳板认证失败".into());
        }
        if let Some(credential) = credential {
            if let Some(proofs) = &mut route.proofs {
                proofs.push(PeerProof {
                    endpoint,
                    username: jump.username,
                    key,
                    credential,
                });
            }
        } else {
            route.proofs = None;
        }
        let (next_host, next_port, next_seconds) = jumps
            .peek()
            .map_or((target_host, target_port, None), |hop| {
                (hop.host.as_str(), hop.port, hop.connect_timeout_secs)
            });
        deadline = connect_deadline(next_seconds);
        // There is no accepted local socket for this logical ProxyJump channel.
        // Its originator fields describe the local application, not the destination.
        let channel = connection_phase(
            deadline,
            CONNECT_TIMEOUT,
            ssh.channel_open_direct_tcpip(next_host, u32::from(next_port), "127.0.0.1", 0),
        )
        .await
        .map_err(|_| "SSH 跳板建立下一跳超时")?
        .map_err(|_| "SSH 跳板拒绝连接下一跳")?;
        let packets = inbound
            .packets(channel.id())
            .map_err(|_| "无法初始化 SSH 跳板通道")?;
        let bridge = bridge_channel(
            channel,
            packets,
            route.stop.clone(),
            route.stop.clone(),
            ChannelMode::Bytes,
        );
        stream = Box::new(bridge.stream);
        route._connections.push(ssh);
    }
    Ok((stream, route))
}
