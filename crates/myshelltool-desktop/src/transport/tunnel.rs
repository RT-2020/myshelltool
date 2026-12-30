//! Local loopback TCP forwarding on the active, authenticated SSH session.

use std::{
    fmt,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::Arc,
    time::Duration,
};

use russh::client;
use tokio::{
    io::DuplexStream,
    net::{TcpListener, TcpStream},
    sync::{Semaphore, mpsc, oneshot, watch},
    task::JoinSet,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use crate::auth::endpoint;

use super::{
    remote_forward::{RemoteForwardConfig, RemoteForwardOptions, start_remote_forward},
    sftp_channel::{ChannelMode, bridge_channel},
    socks5,
    ssh_handler::{InboundChannels, SshHandler},
};

const MAX_LISTENERS: usize = 8;
const MAX_CLIENTS: usize = 16;
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone)]
enum LocalMode {
    Fixed { host: String, port: u16 },
    Socks5,
}

pub struct LocalForwardOptions {
    /// Local TCP port to listen on, or zero for an OS-assigned port.
    pub listen_port: u16,
    pub destination_host: String,
    pub destination_port: u16,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TunnelState {
    Listening,
    Stopped,
    Failed(String),
}

#[derive(Debug, Eq, PartialEq)]
pub struct TunnelError {
    message: String,
    unconfirmed: bool,
}

impl TunnelError {
    pub(super) fn with_unconfirmed(mut self) -> Self {
        self.unconfirmed = true;
        self
    }

    #[cfg(all(feature = "desktop", feature = "mcp"))]
    pub(crate) fn is_unconfirmed(&self) -> bool {
        self.unconfirmed
    }
}

impl fmt::Display for TunnelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.message.fmt(f)
    }
}

impl std::error::Error for TunnelError {}

pub struct TunnelHandle {
    pub(super) local_address: SocketAddrV4,
    pub(super) stop: CancellationToken,
    pub(super) state: watch::Receiver<TunnelState>,
}

impl TunnelHandle {
    pub fn local_address(&self) -> SocketAddrV4 {
        self.local_address
    }

    pub fn bound_address(&self) -> SocketAddrV4 {
        self.local_address
    }

    pub fn state(&self) -> TunnelState {
        self.state.borrow().clone()
    }

    pub fn stop(&self) {
        self.stop.cancel();
    }

    #[cfg(all(feature = "desktop", feature = "mcp"))]
    pub(crate) async fn stop_confirmed(&self) -> TunnelState {
        self.stop();
        timeout(Duration::from_secs(5), self.wait_stopped()).await.unwrap_or_else(|_| {
            TunnelState::Failed("等待远端释放监听超时，请核对服务器端口。".into())
        })
    }

    #[cfg(all(feature = "desktop", feature = "mcp"))]
    pub(crate) async fn wait_stopped(&self) -> TunnelState {
        let mut state = self.state.clone();
        loop {
            let current = state.borrow_and_update().clone();
            if current != TunnelState::Listening {
                return current;
            }
            if state.changed().await.is_err() {
                break;
            }
        }
        TunnelState::Failed("隧道状态通道已关闭，无法确认远端监听已释放。".into())
    }
}

impl Drop for TunnelHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone)]
pub struct TunnelClient {
    requests: mpsc::Sender<ForwardRequest>,
    session: CancellationToken,
    listeners: Arc<Semaphore>,
}

impl TunnelClient {
    pub(super) fn new(requests: mpsc::Sender<ForwardRequest>, session: CancellationToken) -> Self {
        Self {
            requests,
            session,
            listeners: Arc::new(Semaphore::new(MAX_LISTENERS)),
        }
    }

    pub async fn local_forward(
        &self,
        options: LocalForwardOptions,
    ) -> Result<TunnelHandle, TunnelError> {
        if options.destination_host.len() > 253
            || endpoint(&options.destination_host, options.destination_port).is_err()
        {
            return Err(failure("转发目标必须是有效的主机和端口。"));
        }
        self.listen(
            options.listen_port,
            LocalMode::Fixed {
                host: options.destination_host,
                port: options.destination_port,
            },
        )
        .await
    }

    pub async fn dynamic_forward(&self, listen_port: u16) -> Result<TunnelHandle, TunnelError> {
        self.listen(listen_port, LocalMode::Socks5).await
    }

    pub async fn remote_forward(
        &self,
        config: RemoteForwardConfig,
        options: RemoteForwardOptions,
    ) -> Result<TunnelHandle, TunnelError> {
        start_remote_forward(config, options, self.session.clone()).await
    }

    async fn listen(&self, listen_port: u16, mode: LocalMode) -> Result<TunnelHandle, TunnelError> {
        if self.session.is_cancelled() {
            return Err(failure("SSH 会话已断开。"));
        }
        let permit = self
            .listeners
            .clone()
            .try_acquire_owned()
            .map_err(|_| failure("当前 SSH 会话的转发数量已达上限。"))?;
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, listen_port))
            .await
            .map_err(|_| failure("无法监听本机回环端口。"))?;
        let SocketAddr::V4(local_address) = listener
            .local_addr()
            .map_err(|_| failure("无法核对本机转发端口。"))?
        else {
            return Err(failure("无法核对本机转发端口。"));
        };
        if self.session.is_cancelled() {
            return Err(failure("SSH 会话已断开。"));
        }
        let stop = self.session.child_token();
        let cancel = stop.clone();
        let requests = self.requests.clone();
        let (state_tx, state) = watch::channel(TunnelState::Listening);
        tokio::spawn(async move {
            let _permit = permit;
            let result = listener_loop(listener, mode, requests, &cancel).await;
            cancel.cancel();
            state_tx.send_replace(match result {
                Ok(()) => TunnelState::Stopped,
                Err(error) => TunnelState::Failed(error.message),
            });
        });
        Ok(TunnelHandle {
            local_address,
            stop,
            state,
        })
    }
}

pub(super) struct ForwardRequest {
    host: String,
    port: u16,
    peer: SocketAddr,
    stop: CancellationToken,
    reply: oneshot::Sender<Result<DuplexStream, TunnelError>>,
}

async fn listener_loop(
    listener: TcpListener,
    mode: LocalMode,
    requests: mpsc::Sender<ForwardRequest>,
    stop: &CancellationToken,
) -> Result<(), TunnelError> {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => return Ok(()),
            _ = connections.join_next(), if !connections.is_empty() => {}
            item = listener.accept(), if connections.len() < MAX_CLIENTS => {
                let (client, peer) = item.map_err(|_| failure("本机 TCP 转发监听已中断。"))?;
                if !peer.ip().is_loopback() {
                    continue;
                }
                let requests = requests.clone();
                let stop = stop.child_token();
                let mode = mode.clone();
                connections.spawn(async move { forward_one(client, peer, mode, stop, requests).await; });
            }
        }
    }
}

async fn forward_one(
    mut client: TcpStream,
    peer: SocketAddr,
    mode: LocalMode,
    stop: CancellationToken,
    requests: mpsc::Sender<ForwardRequest>,
) {
    let close = stop.clone().drop_guard();
    let relay = async {
        let socks = matches!(mode, LocalMode::Socks5);
        let (host, port) = match mode {
            LocalMode::Fixed { host, port } => (host, port),
            LocalMode::Socks5 => timeout(OPEN_TIMEOUT, socks5::destination(&mut client))
                .await
                .ok()?
                .ok()?,
        };
        let (reply, ws) = oneshot::channel();
        requests
            .send(ForwardRequest {
                host,
                port,
                peer,
                stop: stop.clone(),
                reply,
            })
            .await
            .ok()?;
        let mut remote = match ws.await.ok()? {
            Ok(stream) => stream,
            Err(_) => {
                if socks {
                    let _ = socks5::reply(&mut client, 5).await;
                }
                return None;
            }
        };
        if socks {
            socks5::reply(&mut client, 0).await.ok()?;
        }
        tokio::io::copy_bidirectional(&mut client, &mut remote)
            .await
            .ok()?;
        Some(())
    };
    let complete = tokio::select! {
        _ = stop.cancelled() => false,
        result = relay => result.is_some(),
    };
    if complete {
        close.disarm();
    }
}

pub(super) async fn serve(
    ssh: &client::Handle<SshHandler>,
    inbound: &InboundChannels,
    mut requests: mpsc::Receiver<ForwardRequest>,
    session: &CancellationToken,
) {
    while let Some(request) = requests.recv().await {
        if request.reply.is_closed() || request.stop.is_cancelled() {
            continue;
        }
        let channel = timeout(
            OPEN_TIMEOUT,
            ssh.channel_open_direct_tcpip(
                request.host,
                u32::from(request.port),
                request.peer.ip().to_string(),
                u32::from(request.peer.port()),
            ),
        )
        .await;
        let channel = match channel {
            Ok(Ok(channel)) => channel,
            Ok(Err(_)) => {
                let _ = request
                    .reply
                    .send(Err(failure("SSH 服务端拒绝了 TCP 转发。")));
                continue;
            }
            Err(_) => {
                let _ = request.reply.send(Err(failure("打开 SSH 转发通道超时。")));
                continue;
            }
        };
        let Ok(packets) = inbound.packets(channel.id()) else {
            let _ = request
                .reply
                .send(Err(failure("无法初始化 SSH 转发通道。")));
            continue;
        };
        let relay = bridge_channel(
            channel,
            packets,
            session.clone(),
            request.stop,
            ChannelMode::Bytes,
        );
        if request.reply.send(Ok(relay.stream)).is_err() {
            relay.close.cancel();
        }
    }
}

pub(super) fn failure(message: &str) -> TunnelError {
    TunnelError {
        message: message.to_owned(),
        unconfirmed: false,
    }
}
