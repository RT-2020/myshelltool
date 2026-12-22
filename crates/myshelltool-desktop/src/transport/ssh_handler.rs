use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use async_trait::async_trait;
use russh::{
    ChannelId, ChannelMsg, Error, Sig,
    client::{Handler, Session},
    keys::ssh_key::{HashAlg, PublicKey},
};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::{HostKey, SessionResult, SshChannel, WorkerEvent, remote_forward::RemoteRelay};
use crate::auth::{AcceptedHostKey, HostKeyDecision, IdentityStore};

pub(super) const MAX_PACKET_BYTES: u32 = 32 * 1024;
const INBOUND_PACKET_CAPACITY: usize = 16;

#[derive(Clone)]
pub(super) struct InboundPackets {
    permits: Arc<Semaphore>,
    close: CancellationToken,
    closed_by_peer: Arc<AtomicBool>,
}

impl InboundPackets {
    pub(super) fn new() -> Self {
        Self {
            permits: Arc::new(Semaphore::new(INBOUND_PACKET_CAPACITY)),
            close: CancellationToken::new(),
            closed_by_peer: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(super) fn close_token(&self) -> CancellationToken {
        self.close.clone()
    }

    pub(super) fn closed_by_peer(&self) -> bool {
        self.closed_by_peer.load(Ordering::Acquire)
    }

    pub(super) async fn next(&self, channel: &mut SshChannel) -> Option<ChannelMsg> {
        let packet = channel.wait().await?;
        // Keep this list paired with the gated callbacks below. russh queues
        // each of these packets before invoking its corresponding callback.
        if matches!(
            packet,
            ChannelMsg::Data { .. }
                | ChannelMsg::ExtendedData { .. }
                | ChannelMsg::Success
                | ChannelMsg::Failure
                | ChannelMsg::Eof
                | ChannelMsg::WindowAdjusted { .. }
                | ChannelMsg::XonXoff { .. }
                | ChannelMsg::ExitStatus { .. }
                | ChannelMsg::ExitSignal { .. }
        ) {
            self.permits.add_permits(1);
        }
        Some(packet)
    }
}

#[derive(Clone, Default)]
pub(super) struct InboundChannels(Arc<Mutex<HashMap<ChannelId, InboundPackets>>>);

impl InboundChannels {
    pub(super) fn packets(&self, channel: ChannelId) -> Result<InboundPackets, Error> {
        Ok(self
            .0
            .lock()
            .map_err(|_| Error::Inconsistent)?
            .entry(channel)
            .or_insert_with(InboundPackets::new)
            .clone())
    }

    fn get(&self, channel: ChannelId) -> Result<InboundPackets, Error> {
        self.0
            .lock()
            .map_err(|_| Error::Inconsistent)?
            .get(&channel)
            .cloned()
            .ok_or(Error::Inconsistent)
    }
}

pub(super) struct SshHandler {
    events: mpsc::Sender<WorkerEvent>,
    stop: CancellationToken,
    inbound: InboundChannels,
    host: HostVerification,
    remote: Option<RemoteRelay>,
}

#[derive(Clone)]
pub(super) struct HostVerification {
    endpoint: Arc<str>,
    identities: Option<IdentityStore>,
    requirement: TrustRequirement,
    exchange: Arc<Mutex<KeyExchange>>,
}

#[derive(Clone)]
enum TrustRequirement {
    Interactive,
    Known,
    Expected(AcceptedHostKey),
}

#[derive(Default)]
struct KeyExchange {
    accepted: Option<(AcceptedHostKey, bool)>,
    error: Option<&'static str>,
}

impl HostVerification {
    pub(super) fn new(endpoint: String, identities: Option<IdentityStore>) -> Self {
        Self {
            endpoint: endpoint.into(),
            identities,
            requirement: TrustRequirement::Interactive,
            exchange: Arc::new(Mutex::new(KeyExchange::default())),
        }
    }

    pub(super) fn require_known(endpoint: String, identities: IdentityStore) -> Self {
        let mut verification = Self::new(endpoint, Some(identities));
        verification.requirement = TrustRequirement::Known;
        verification
    }

    pub(super) fn require_expected(
        endpoint: String,
        identities: IdentityStore,
        expected: AcceptedHostKey,
    ) -> Self {
        let mut verification = Self::new(endpoint, Some(identities));
        verification.requirement = TrustRequirement::Expected(expected);
        verification
    }

    pub(super) fn error(&self) -> Option<&'static str> {
        self.exchange.lock().ok()?.error
    }

    pub(super) async fn confirm_signed_key(
        &self,
        cancel: &CancellationToken,
    ) -> SessionResult<AcceptedHostKey> {
        let (key, remember) = self
            .exchange
            .lock()
            .map_err(|_| "无法检查 SSH 主机身份")?
            .accepted
            .take()
            .ok_or("SSH 握手缺少已验证的主机密钥")?;
        if let Some(identities) = self.identities.clone() {
            let endpoint = self.endpoint.clone();
            let signed = key.clone();
            let cancel = cancel.clone();
            let requires_stored = !matches!(self.requirement, TrustRequirement::Interactive);
            tokio::task::spawn_blocking(move || {
                if cancel.is_cancelled() {
                    return Err("SSH 连接已取消");
                }
                if requires_stored {
                    return match identities.find_host(&endpoint) {
                        Ok(Some(current)) if current == signed => Ok(()),
                        _ => Err("SSH 信任记录已变化或无法核对，连接已阻止"),
                    };
                }
                identities
                    .verify_host(&endpoint, &signed, remember)
                    .map_err(|_| "无法确认或保存 SSH 主机身份，连接已阻止")
            })
            .await
            .map_err(|_| "无法检查 SSH 主机身份")??;
        }
        Ok(key)
    }

    async fn approve(
        &self,
        key: AcceptedHostKey,
        stop: &CancellationToken,
        events: &mpsc::Sender<WorkerEvent>,
    ) -> Result<bool, Error> {
        let current = if let Some(store) = self.identities.clone() {
            let endpoint = self.endpoint.clone();
            match tokio::task::spawn_blocking(move || store.find_host(&endpoint)).await {
                Ok(Ok(value)) => value,
                _ => {
                    self.exchange.lock().map_err(|_| Error::Inconsistent)?.error =
                        Some("无法读取本机 SSH 主机信任记录，连接已阻止");
                    return Err(Error::Inconsistent);
                }
            }
        } else {
            None
        };
        if stop.is_cancelled() {
            return Ok(false);
        }
        if let TrustRequirement::Expected(expected) = &self.requirement
            && (expected != &key || current.as_ref() != Some(expected))
        {
            self.exchange.lock().map_err(|_| Error::Inconsistent)?.error =
                Some("后台 SSH 连接要求远端密钥与存档均匹配预检身份，连接已阻止");
            return Err(Error::Inconsistent);
        }
        if current.as_ref() == Some(&key) {
            self.exchange
                .lock()
                .map_err(|_| Error::Inconsistent)?
                .accepted = Some((key, false));
            return Ok(true);
        }
        if !matches!(self.requirement, TrustRequirement::Interactive) {
            self.exchange.lock().map_err(|_| Error::Inconsistent)?.error =
                Some("中转 SSH 主机密钥尚未保存或已改变，请单独核对后重试");
            return Err(Error::Inconsistent);
        }

        let previous_fingerprint = current.map(|identity| identity.fingerprint);
        let changed = previous_fingerprint.is_some();
        let can_remember = !changed && self.identities.is_some();
        let (answer, decision) = oneshot::channel();
        let event = WorkerEvent::ConfirmHostKey {
            key: HostKey {
                algorithm: key.algorithm.clone(),
                fingerprint: key.fingerprint.clone(),
                previous_fingerprint,
                can_remember,
            },
            answer,
        };
        let decision = tokio::select! {
            biased;
            _ = stop.cancelled() => return Ok(false),
            result = async {
                events.send(event).await.ok()?;
                decision.await.ok()
            } => result,
        };
        let remember = match decision {
            Some(HostKeyDecision::TrustOnce) if !changed => false,
            Some(HostKeyDecision::Remember) if can_remember => true,
            _ => return Ok(false),
        };
        self.exchange
            .lock()
            .map_err(|_| Error::Inconsistent)?
            .accepted = Some((key, remember));
        Ok(!stop.is_cancelled())
    }
}

impl SshHandler {
    pub(super) fn new(
        events: mpsc::Sender<WorkerEvent>,
        stop: CancellationToken,
        inbound: InboundChannels,
        host: HostVerification,
    ) -> Self {
        Self {
            events,
            stop,
            inbound,
            host,
            remote: None,
        }
    }

    pub(super) fn accept_remote(mut self, relay: RemoteRelay) -> Self {
        self.remote = Some(relay);
        self
    }

    /// Stop pulling from the socket when russh's unbounded channel queue is full.
    async fn receive(&self, channel: ChannelId, size: usize) -> Result<(), Error> {
        if size > MAX_PACKET_BYTES as usize {
            return Err(Error::Inconsistent);
        }
        let packets = self.inbound.get(channel)?;
        let permit = tokio::select! {
            biased;
            _ = self.stop.cancelled() => return Err(Error::Disconnect),
            _ = packets.close.cancelled() => return Ok(()),
            result = packets.permits.acquire() => result.map_err(|_| Error::Disconnect)?,
        };
        permit.forget();
        Ok(())
    }
}

#[async_trait]
impl Handler for SshHandler {
    type Error = Error;

    async fn check_server_key(&mut self, public_key: &PublicKey) -> Result<bool, Self::Error> {
        self.host
            .approve(
                AcceptedHostKey {
                    algorithm: public_key.algorithm().to_string(),
                    fingerprint: public_key.fingerprint(HashAlg::Sha256).to_string(),
                },
                &self.stop,
                &self.events,
            )
            .await
    }

    async fn channel_open_confirmation(
        &mut self,
        channel: ChannelId,
        _: u32,
        _: u32,
        _: &mut Session,
    ) -> Result<(), Error> {
        self.inbound.packets(channel)?;
        Ok(())
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: SshChannel,
        connected_address: &str,
        connected_port: u32,
        _: &str,
        _: u32,
        _: &mut Session,
    ) -> Result<(), Error> {
        let packets = self.inbound.packets(channel.id())?;
        let accepted = self
            .remote
            .as_ref()
            .and_then(|relay| relay.match_peer(connected_address, connected_port));
        if let Some((relay, permit)) = accepted {
            relay.start(channel, packets, permit);
        } else {
            packets.close_token().cancel();
            tokio::spawn(async move {
                let _ =
                    tokio::time::timeout(std::time::Duration::from_millis(500), channel.close())
                        .await;
            });
        }
        Ok(())
    }

    async fn channel_close(&mut self, channel: ChannelId, _: &mut Session) -> Result<(), Error> {
        let closed = self
            .inbound
            .0
            .lock()
            .map_err(|_| Error::Inconsistent)?
            .remove(&channel);
        if let Some(closed) = closed {
            closed.closed_by_peer.store(true, Ordering::Release);
        }
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        _: &mut Session,
    ) -> Result<(), Error> {
        self.receive(channel, data.len()).await
    }

    async fn extended_data(
        &mut self,
        channel: ChannelId,
        _: u32,
        data: &[u8],
        _: &mut Session,
    ) -> Result<(), Error> {
        self.receive(channel, data.len()).await
    }

    async fn channel_success(&mut self, channel: ChannelId, _: &mut Session) -> Result<(), Error> {
        self.receive(channel, 0).await
    }

    async fn channel_failure(&mut self, channel: ChannelId, _: &mut Session) -> Result<(), Error> {
        self.receive(channel, 0).await
    }

    async fn channel_eof(&mut self, channel: ChannelId, _: &mut Session) -> Result<(), Error> {
        self.receive(channel, 0).await
    }

    async fn window_adjusted(
        &mut self,
        channel: ChannelId,
        _: u32,
        _: &mut Session,
    ) -> Result<(), Error> {
        self.receive(channel, 0).await
    }

    async fn xon_xoff(
        &mut self,
        channel: ChannelId,
        _: bool,
        _: &mut Session,
    ) -> Result<(), Error> {
        self.receive(channel, 0).await
    }

    async fn exit_status(
        &mut self,
        channel: ChannelId,
        _: u32,
        _: &mut Session,
    ) -> Result<(), Error> {
        self.receive(channel, 0).await
    }

    async fn exit_signal(
        &mut self,
        channel: ChannelId,
        _: Sig,
        _: bool,
        message: &str,
        language: &str,
        _: &mut Session,
    ) -> Result<(), Error> {
        self.receive(channel, message.len().saturating_add(language.len()))
            .await
    }
}
