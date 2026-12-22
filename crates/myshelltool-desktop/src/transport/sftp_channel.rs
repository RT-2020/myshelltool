use std::{io, time::Duration};

use russh::{ChannelMsg, client};
use tokio::{io::AsyncWriteExt, sync::mpsc, time::timeout};
use tokio_util::sync::CancellationToken;

use crate::files::{FileError, SftpRequest, SftpStream, other};

use super::{
    SshChannel,
    ssh_handler::{InboundChannels, InboundPackets, SshHandler},
};

const PIPE_BYTES: usize = 64 * 1024;
const MAX_SFTP_FRAME: u32 = 256 * 1024;
const CLOSE_TIMEOUT: Duration = Duration::from_millis(500);
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy)]
pub(super) enum ChannelMode {
    Sftp,
    Bytes,
}

pub(super) async fn serve(
    ssh: &client::Handle<SshHandler>,
    inbound: &InboundChannels,
    mut requests: mpsc::Receiver<SftpRequest>,
    cancel: &CancellationToken,
) {
    while let Some(SftpRequest { reply, close }) = requests.recv().await {
        if reply.is_closed() || close.is_cancelled() {
            continue;
        }
        let result = open(ssh, inbound, cancel, close).await;
        if let Err(Ok(unclaimed)) = reply.send(result) {
            unclaimed.close.cancel();
        }
    }
}

async fn open(
    ssh: &client::Handle<SshHandler>,
    inbound: &InboundChannels,
    cancel: &CancellationToken,
    client_cancel: CancellationToken,
) -> Result<SftpStream, FileError> {
    let mut channel = timeout(OPEN_TIMEOUT, ssh.channel_open_session())
        .await
        .map_err(|_| other("打开 SFTP 通道超时。"))?
        .map_err(|_| other("无法打开 SFTP 通道。"))?;
    let packets = inbound
        .packets(channel.id())
        .map_err(|_| other("无法初始化 SFTP 通道。"))?;
    let close = packets.close_token();
    let close_guard = close.clone().drop_guard();
    let response = tokio::select! {
        biased;
        _ = client_cancel.cancelled() => Err(FileError::Disconnected),
        result = timeout(OPEN_TIMEOUT, async {
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|_| other("无法请求 SFTP 子系统。"))?;
        loop {
            match packets.next(&mut channel).await {
                Some(ChannelMsg::Success) => return Ok(()),
                Some(ChannelMsg::Failure) => return Err(other("SSH 服务端拒绝了 SFTP 子系统。")),
                Some(ChannelMsg::Close | ChannelMsg::Eof) | None => {
                    return Err(other("SFTP 通道提前关闭。"));
                }
                Some(ChannelMsg::Data { .. } | ChannelMsg::ExtendedData { .. }) => {
                    return Err(other("SFTP 子系统提前发送了数据。"));
                }
                _ => {}
            }
        }
        }) => result.unwrap_or_else(|_| Err(other("请求 SFTP 子系统超时。"))),
    };
    if let Err(error) = response {
        close.cancel();
        let _ = timeout(CLOSE_TIMEOUT, channel.close()).await;
        return Err(error);
    }
    close_guard.disarm();
    Ok(bridge_channel(
        channel,
        packets,
        cancel.clone(),
        client_cancel,
        ChannelMode::Sftp,
    ))
}

pub(super) fn bridge_channel(
    mut channel: SshChannel,
    packets: InboundPackets,
    cancel: CancellationToken,
    client_cancel: CancellationToken,
    mode: ChannelMode,
) -> SftpStream {
    let (stream, bridge) = tokio::io::duplex(PIPE_BYTES);
    let close = packets.close_token();
    let close_guard = close.clone().drop_guard();
    tokio::spawn(async move {
        let (mut outgoing, mut incoming) = tokio::io::split(bridge);
        let mut channel_tx = channel.make_writer();
        let send = async {
            tokio::io::copy(&mut outgoing, &mut channel_tx).await?;
            channel_tx.shutdown().await
        };
        let receive = async {
            let mut frames = SftpFrames::default();
            while let Some(packet) = packets.next(&mut channel).await {
                match packet {
                    ChannelMsg::Data { data } => {
                        if matches!(mode, ChannelMode::Sftp) {
                            frames.accept(&data)?;
                        }
                        incoming.write_all(&data).await?;
                    }
                    ChannelMsg::Eof if matches!(mode, ChannelMode::Bytes) => {
                        return incoming.shutdown().await;
                    }
                    ChannelMsg::Close | ChannelMsg::Eof => break,
                    _ => {}
                }
            }
            // Drop both halves when the peer closed the channel rather than
            // leaving an idle TCP writer attached to a dead SSH stream.
            Err::<(), _>(io::Error::from(io::ErrorKind::BrokenPipe))
        };
        let end = packets.close_token();
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {}
            _ = client_cancel.cancelled() => {}
            _ = end.cancelled() => {}
            _ = async { tokio::try_join!(send, receive) } => {}
        }
        drop(close_guard);
        let _ = timeout(CLOSE_TIMEOUT, channel.close()).await;
    });
    SftpStream { stream, close }
}

// The library's stream decoder accepts a 32-bit packet length. Validate the
// framed bytes before they reach it, including a header split over SSH packets.
#[derive(Default)]
struct SftpFrames {
    header: [u8; 4],
    header_bytes: usize,
    remaining: usize,
}

impl SftpFrames {
    fn accept(&mut self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            if self.remaining > 0 {
                let count = self.remaining.min(data.len());
                self.remaining -= count;
                data = &data[count..];
            } else {
                let count = (self.header.len() - self.header_bytes).min(data.len());
                self.header[self.header_bytes..self.header_bytes + count]
                    .copy_from_slice(&data[..count]);
                self.header_bytes += count;
                data = &data[count..];
                if self.header_bytes == self.header.len() {
                    let size = u32::from_be_bytes(self.header);
                    if size == 0 || size > MAX_SFTP_FRAME {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "invalid SFTP frame length",
                        ));
                    }
                    self.remaining = size as usize;
                    self.header_bytes = 0;
                }
            }
        }
        Ok(())
    }
}
