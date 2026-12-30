//! Dedicated SSH connection for explicitly requested remote loopback forwards.

use std::{
    net::{Ipv4Addr, SocketAddrV4},
    sync::{
        Arc,
        atomic::{AtomicU16, Ordering},
    },
    time::Duration,
};

use russh::{Disconnect, client};
use tokio::{
    net::TcpStream,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use crate::auth::{
    AcceptedHostKey, AuthMethod, Authentication, IdentityStore, SecretSource, endpoint,
};

use super::{
    CONNECT_TIMEOUT, NetworkSettings, SshChannel, authenticate, client_config, connect_deadline,
    connection_phase,
    jump::{self, JumpHost},
    sftp_channel::{ChannelMode, bridge_channel},
    ssh_handler::{HostVerification, InboundChannels, InboundPackets, SshHandler},
    tunnel::{TunnelError, TunnelHandle, TunnelState, failure},
};

const LOOPBACK: &str = "127.0.0.1";
const MAX_REMOTE_PEERS: usize = 16;
const STOP_TIMEOUT: Duration = Duration::from_secs(2);

pub struct RemoteForwardOptions {
    pub remote_listen_port: u16,
    pub local_destination_port: u16,
}

pub struct RemoteForwardConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub authentication: Authentication,
    pub identities: IdentityStore,
    pub jumps: Vec<JumpHost>,
    pub expected_host_key: AcceptedHostKey,
    pub settings: NetworkSettings,
}

// Only the forwarding path installs a relay. Diagnostic sessions cannot accept
// forwarded connections and never open a terminal or a local listener.
async fn connect_saved(
    config: RemoteForwardConfig,
    stop: CancellationToken,
    relay: Option<RemoteRelay>,
) -> Result<(client::Handle<SshHandler>, jump::JumpRoute, InboundChannels), TunnelError> {
    if config.username.is_empty()
        || config.username.chars().any(char::is_control)
        || config.authentication.method == AuthMethod::KeyboardInteractive
        || [
            &config.authentication.password,
            &config.authentication.passphrase,
        ]
        .iter()
        .any(|secret| matches!(secret, Some(SecretSource::Memory(_))))
    {
        return Err(failure("后台连接需要已保存的非交互凭据。"));
    }
    let key = endpoint(&config.host, config.port).map_err(failure)?;
    let direct_deadline = if config.jumps.is_empty() {
        if config.settings.connect_timeout_secs == Some(0) {
            return Err(failure("SSH 建连超时为 0，连接未开始。"));
        }
        connect_deadline(config.settings.connect_timeout_secs)
    } else {
        None
    };
    let (events, _unused) = mpsc::channel(1);
    let inbound = InboundChannels::default();
    let trust = HostVerification::require_expected(
        key,
        config.identities.clone(),
        config.expected_host_key,
    );
    let handler = SshHandler::new(events.clone(), stop.clone(), inbound.clone(), trust.clone());
    let handler = if let Some(relay) = relay {
        handler.accept_remote(relay)
    } else {
        handler
    };
    let (stream, route) = jump::connect_route(
        config.jumps,
        (&config.host, config.port),
        direct_deadline,
        Some(&config.identities),
        &events,
        &stop,
        None,
    )
    .await
    .map_err(|_| failure("无法打开后台独立 SSH 连接。"))?;
    let mut ssh = connection_phase(
        direct_deadline,
        CONNECT_TIMEOUT,
        client::connect_stream(
            Arc::new(client_config(config.settings.keepalive_interval_secs)),
            stream,
            handler,
        ),
    )
    .await
    .map_err(|_| failure("后台 SSH 握手超时。"))?
    .map_err(|_| failure(trust.error().unwrap_or("后台 SSH 握手失败。")))?;
    connection_phase(
        direct_deadline,
        CONNECT_TIMEOUT,
        trust.confirm_signed_key(&stop),
    )
    .await
    .map_err(|_| failure("后台 SSH 主机身份核对超时。"))?
    .map_err(failure)?;
    let mut authentication = config.authentication;
    authentication.keyboard_fallback = false;
    let authenticated = timeout(
        CONNECT_TIMEOUT,
        authenticate::run(
            &mut ssh,
            &config.username,
            authentication,
            Some(&config.identities),
            &events,
            &stop,
        ),
    )
    .await
    .map_err(|_| failure("后台 SSH 认证超时。"))?
    .map_err(failure)?;
    if !authenticated {
        return Err(failure("后台 SSH 认证失败。"));
    }
    Ok((ssh, route, inbound))
}

#[cfg(any(all(feature = "mcp", feature = "desktop"), test))]
impl super::DiagnosticClient {
    pub(crate) async fn background(
        config: RemoteForwardConfig,
        request: &CancellationToken,
    ) -> Result<Self, String> {
        let stop = request.child_token();
        let lifetime = stop.clone().drop_guard();
        let (ssh, route, inbound) = timeout(
            Duration::from_secs(10),
            connect_saved(config, stop.clone(), None),
        )
        .await
        .map_err(|_| "后台 SSH 建连超时。")?
        .map_err(|_| "后台 SSH 认证或主机身份核对失败。")?;
        let (send, receive) = mpsc::channel(1);
        let client = Self::new(send, stop.clone());
        tokio::spawn(async move {
            let _route = route;
            let _lifetime = lifetime;
            tokio::select! {
                biased;
                _ = stop.cancelled()=>{},
                _ = super::diagnostics::serve(&ssh,&inbound,receive,&stop)=>{},
            }
            let _ = timeout(
                STOP_TIMEOUT,
                ssh.disconnect(Disconnect::ByApplication, "", ""),
            )
            .await;
        });
        Ok(client)
    }
}

#[cfg(all(feature = "mcp", feature = "desktop"))]
impl crate::files::FileClient {
    pub(crate) async fn background(
        config: RemoteForwardConfig,
        request: &CancellationToken,
    ) -> Result<Self, String> {
        let stop = request.child_token();
        let lifetime = stop.clone().drop_guard();
        let (send, receive) = mpsc::channel(4);
        let files = Self::new(send, stop.clone());
        if !files.bind_remote_transfer_identity(
            &config.host,
            config.port,
            &config.expected_host_key.fingerprint,
        ) {
            return Err("无法核实远端传输身份。".into());
        }
        let (ssh, route, inbound) = tokio::select! {
            biased;
            _ = stop.cancelled() => return Err("后台文件连接已撤销。".into()),
            result = timeout(Duration::from_secs(30), connect_saved(config, stop.clone(), None)) =>
                result.map_err(|_| "后台文件连接超时。")?.map_err(|_| "无法核实后台文件连接、主机身份或认证。")?,
        };
        tokio::spawn(async move {
            let _route = route;
            let _lifetime = lifetime;
            tokio::select! {
                biased;
                _ = stop.cancelled() => {},
                _ = super::sftp_channel::serve(&ssh, &inbound, receive, &stop) => {},
            }
            let _ = timeout(
                STOP_TIMEOUT,
                ssh.disconnect(Disconnect::ByApplication, "", ""),
            )
            .await;
        });
        Ok(files)
    }
}

pub async fn start_remote_forward(
    config: RemoteForwardConfig,
    options: RemoteForwardOptions,
    parent: CancellationToken,
) -> Result<TunnelHandle, TunnelError> {
    start_remote_forward_checked(config, options, parent, || true).await
}

pub(crate) async fn start_remote_forward_checked(
    config: RemoteForwardConfig,
    options: RemoteForwardOptions,
    parent: CancellationToken,
    authorized: impl FnOnce() -> bool,
) -> Result<TunnelHandle, TunnelError> {
    if options.local_destination_port == 0 {
        return Err(failure("远程转发需要有效的目标端口。"));
    }
    let stop = parent.child_token();
    let lifetime = stop.clone().drop_guard();
    let relay = RemoteRelay::new(options.local_destination_port, stop.clone());
    let (mut ssh, route, _) = tokio::select! {
        biased;
        _ = stop.cancelled() => return Err(failure("远程转发已取消。")),
        result = connect_saved(config, stop.clone(), Some(relay.clone())) => result?,
    };
    if stop.is_cancelled() || !authorized() {
        return Err(failure("当前转发授权已失效，未请求远端监听。"));
    }
    // Once a request is sent, finish checking its receipt even on revocation.
    // If the listener exists, its already-cancelled handle will release it.
    let bound = async {
        let requested = u32::from(options.remote_listen_port);
        let returned_port =
            match timeout(CONNECT_TIMEOUT, ssh.tcpip_forward(LOOPBACK, requested)).await {
                Ok(Ok(port)) => port,
                Ok(Err(russh::Error::RequestDenied)) => {
                    return Err(failure("SSH 服务端拒绝远程回环监听。"));
                }
                Ok(Err(_)) | Err(_) => {
                    return Err(failure("远端未返回回环监听建立回执，请核对服务器端口。")
                        .with_unconfirmed());
                }
            };
        u16::try_from(if requested == 0 {
            returned_port
        } else {
            requested
        })
        .ok()
        .filter(|port| *port != 0)
        .ok_or_else(|| {
            failure("SSH 服务端没有返回有效的监听端口，请核对服务器端口。").with_unconfirmed()
        })
    }
    .await;
    let actual_port = match bound {
        Ok(port) => port,
        Err(error) => {
            let _ = timeout(
                STOP_TIMEOUT,
                ssh.disconnect(Disconnect::ByApplication, "", ""),
            )
            .await;
            return Err(error);
        }
    };
    relay.port.store(actual_port, Ordering::Release);
    let (state_tx, state) = watch::channel(TunnelState::Listening);
    let cancel = stop.clone();
    tokio::spawn(async move {
        let _route = route;
        let ended = tokio::select! {
            biased;
            _ = cancel.cancelled() => false,
            _ = &mut ssh => true,
        };
        relay.port.store(0, Ordering::Release);
        let state = if ended {
            TunnelState::Failed("远程转发的 SSH 连接已断开。".into())
        } else {
            let released = timeout(
                STOP_TIMEOUT,
                ssh.cancel_tcpip_forward(LOOPBACK, u32::from(actual_port)),
            )
            .await;
            let _ = timeout(
                STOP_TIMEOUT,
                ssh.disconnect(Disconnect::ByApplication, "", ""),
            )
            .await;
            match released {
                Ok(Ok(())) => TunnelState::Stopped,
                _ => TunnelState::Failed("远端未确认释放回环监听，请核对服务器端口。".into()),
            }
        };
        drop(lifetime);
        state_tx.send_replace(state);
    });
    Ok(TunnelHandle {
        local_address: SocketAddrV4::new(Ipv4Addr::LOCALHOST, actual_port),
        stop,
        state,
    })
}

#[derive(Clone)]
pub(super) struct RemoteRelay {
    port: Arc<AtomicU16>,
    local: SocketAddrV4,
    peers: Arc<Semaphore>,
    stop: CancellationToken,
}

impl RemoteRelay {
    fn new(local_port: u16, stop: CancellationToken) -> Self {
        Self {
            port: Arc::new(AtomicU16::new(0)),
            local: SocketAddrV4::new(Ipv4Addr::LOCALHOST, local_port),
            peers: Arc::new(Semaphore::new(MAX_REMOTE_PEERS)),
            stop,
        }
    }

    pub(super) fn match_peer(
        &self,
        address: &str,
        port: u32,
    ) -> Option<(Self, OwnedSemaphorePermit)> {
        let expected = self.port.load(Ordering::Acquire);
        if self.stop.is_cancelled()
            || address != LOOPBACK
            || expected == 0
            || port != u32::from(expected)
        {
            return None;
        }
        Some((self.clone(), self.peers.clone().try_acquire_owned().ok()?))
    }

    pub(super) fn start(
        &self,
        channel: SshChannel,
        packets: InboundPackets,
        permit: OwnedSemaphorePermit,
    ) {
        let local = self.local;
        let stop = self.stop.child_token();
        let owner = stop.clone().drop_guard();
        let relay = bridge_channel(
            channel,
            packets,
            self.stop.clone(),
            stop.clone(),
            ChannelMode::Bytes,
        );
        tokio::spawn(async move {
            let _permit = permit;
            let mut stream = relay.stream;
            let forward = async {
                if let Ok(Ok(mut destination)) =
                    timeout(CONNECT_TIMEOUT, TcpStream::connect(local)).await
                {
                    return tokio::io::copy_bidirectional(&mut destination, &mut stream)
                        .await
                        .is_ok();
                }
                false
            };
            let complete = tokio::select! {
                _ = stop.cancelled() => false,
                complete = forward => complete,
            };
            if complete {
                // The SSH writer can still be draining the last local TCP bytes.
                owner.disarm();
            }
        });
    }
}
