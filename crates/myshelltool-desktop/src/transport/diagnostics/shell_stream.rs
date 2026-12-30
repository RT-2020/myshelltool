use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde::Serialize;
use tokio::{sync::oneshot, task::JoinSet, time::timeout};

use super::{
    CLOSE_TIMEOUT, CancellationToken, ChannelMsg, DiagnosticClient, DiagnosticRequest,
    InboundChannels, InboundPackets, OPEN_TIMEOUT, SshChannel, client,
};
use crate::transport::ssh_handler::SshHandler;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ShellState {
    Completed,
    Failed,
    Cancelled,
    Unconfirmed,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub(crate) struct ShellReceipt {
    pub state: ShellState,
    pub exit_code: Option<u32>,
    pub dispatched: bool,
    pub output_complete: bool,
    pub code: &'static str,
    pub message: &'static str,
}

impl ShellReceipt {
    pub fn before_dispatch(code: &'static str, message: &'static str) -> Self {
        Self {
            state: ShellState::Failed,
            exit_code: None,
            dispatched: false,
            output_complete: true,
            code,
            message,
        }
    }

    fn interrupted(dispatched: bool, code: &'static str, message: &'static str) -> Self {
        Self {
            state: if dispatched {
                ShellState::Unconfirmed
            } else {
                ShellState::Cancelled
            },
            exit_code: None,
            dispatched,
            output_complete: !dispatched,
            code,
            message,
        }
    }

    fn exited(exit_code: Option<u32>, output_complete: bool) -> Self {
        let (state, code, message) = match exit_code {
            Some(0) => (ShellState::Completed, "exited", "已收到远端退出码。"),
            Some(_) => (ShellState::Failed, "nonzero_exit", "远端以非零退出码结束。"),
            None => (
                ShellState::Failed,
                "exit_signal",
                "已收到远端进程退出信号。",
            ),
        };
        Self {
            state,
            exit_code,
            dispatched: true,
            output_complete,
            code,
            message,
        }
    }
}

pub(crate) enum ShellEvent<'a> {
    Dispatched,
    Started,
    Stdout(&'a [u8]),
    Stderr(&'a [u8]),
}

pub(in crate::transport) struct Request {
    command: String,
    permit: CancellationToken,
    job_cancel: CancellationToken,
    max_runtime: Duration,
    authorized: Box<dyn Fn() -> bool + Send + Sync>,
    receive: Box<dyn for<'data> FnMut(ShellEvent<'data>) + Send>,
    dispatched: Arc<AtomicBool>,
    reply: oneshot::Sender<ShellReceipt>,
}

impl DiagnosticClient {
    pub(crate) async fn approved_shell_stream(
        &self,
        command: String,
        permit: CancellationToken,
        job_cancel: CancellationToken,
        max_runtime: Duration,
        authorized: impl Fn() -> bool + Send + Sync + 'static,
        receive: impl for<'data> FnMut(ShellEvent<'data>) + Send + 'static,
    ) -> ShellReceipt {
        let (reply, result) = oneshot::channel();
        let dispatched = Arc::new(AtomicBool::new(false));
        let request = Request {
            command,
            permit: permit.clone(),
            job_cancel: job_cancel.clone(),
            max_runtime,
            authorized: Box::new(authorized),
            receive: Box::new(receive),
            dispatched: dispatched.clone(),
            reply,
        };
        let sent = tokio::select! {
            biased;
            _ = permit.cancelled() => return revoked(),
            _ = job_cancel.cancelled() => return cancelled(false),
            _ = self.disconnect.cancelled() => return disconnected(false),
            sent = self.open.send(DiagnosticRequest::Stream(request)) => sent,
        };
        if sent.is_err() {
            return disconnected(false);
        }
        result
            .await
            .unwrap_or_else(|_| disconnected(dispatched.load(Ordering::Acquire)))
    }
}

impl Request {
    pub(super) fn reject(self, code: &'static str, message: &'static str) {
        let _ = self
            .reply
            .send(ShellReceipt::before_dispatch(code, message));
    }

    pub(super) async fn start(
        mut self,
        ssh: &client::Handle<SshHandler>,
        inbound: &InboundChannels,
        disconnect: &CancellationToken,
        streams: &mut JoinSet<()>,
    ) {
        if log::max_level() >= log::LevelFilter::Debug {
            self.reject("ssh_debug_logging", "SSH 调试日志已启用，未发送命令。");
            return;
        }
        if self.reply.is_closed() || self.job_cancel.is_cancelled() {
            let _ = self.reply.send(cancelled(false));
            return;
        }
        if self.permit.is_cancelled() || !(self.authorized)() {
            let _ = self.reply.send(revoked());
            return;
        }
        // Complete the channel-open handshake before acting on cancellation. If
        // it wins during that handshake, close the newly opened, unused channel.
        let opened = tokio::select! {
            biased;
            _ = disconnect.cancelled() => Err(disconnected(false)),
            result = timeout(OPEN_TIMEOUT, ssh.channel_open_session()) => match result {
                Ok(Ok(channel)) => Ok(channel),
                Ok(Err(_)) => Err(ShellReceipt::before_dispatch("ssh_channel_rejected", "无法打开 SSH 执行通道。")),
                Err(_) => Err(ShellReceipt::before_dispatch("ssh_channel_timeout", "打开 SSH 执行通道超时。")),
            },
        };
        let mut channel = match opened {
            Ok(channel) => channel,
            Err(receipt) => {
                let _ = self.reply.send(receipt);
                return;
            }
        };
        let Ok(packets) = inbound.packets(channel.id()) else {
            let _ = timeout(CLOSE_TIMEOUT, channel.close()).await;
            self.reject("ssh_channel_unavailable", "无法初始化 SSH 执行通道。");
            return;
        };
        let disconnect = disconnect.clone();
        streams.spawn(async move {
            let receipt = self.run(&mut channel, &packets, &disconnect).await;
            let _ = self.reply.send(receipt);
        });
    }

    async fn run(
        &mut self,
        channel: &mut SshChannel,
        packets: &InboundPackets,
        disconnect: &CancellationToken,
    ) -> ShellReceipt {
        let mut exit = None;
        let mut accepted = false;
        let mut eof = false;
        let executed = async {
            if !(self.authorized)() {
                return Err(revoked());
            }
            channel
                .exec(true, std::mem::take(&mut self.command))
                .await
                .map_err(|_| disconnected(false))?;
            self.dispatched.store(true, Ordering::Release);
            (self.receive)(ShellEvent::Dispatched);
            // Managed Shell has no stdin. There is no terminal involved.
            channel.eof().await.map_err(|_| disconnected(true))?;
            while let Some(message) = packets.next(channel).await {
                match message {
                    ChannelMsg::Success if !accepted => {
                        accepted = true;
                        (self.receive)(ShellEvent::Started);
                    }
                    ChannelMsg::Data { data } if accepted => {
                        (self.receive)(ShellEvent::Stdout(&data))
                    }
                    ChannelMsg::ExtendedData { data, ext: 1 } if accepted => {
                        (self.receive)(ShellEvent::Stderr(&data))
                    }
                    ChannelMsg::ExitStatus { exit_status } if accepted && exit.is_none() => {
                        exit = Some(Some(exit_status))
                    }
                    ChannelMsg::ExitSignal { .. } if accepted && exit.is_none() => {
                        exit = Some(None)
                    }
                    ChannelMsg::Eof => eof = true,
                    ChannelMsg::Close => break,
                    ChannelMsg::Failure if !accepted => {
                        let mut receipt = ShellReceipt::before_dispatch(
                            "ssh_exec_rejected",
                            "远端 SSH 服务拒绝执行命令。",
                        );
                        receipt.dispatched = true;
                        return Err(receipt);
                    }
                    ChannelMsg::Data { .. }
                    | ChannelMsg::ExtendedData { ext: 1, .. }
                    | ChannelMsg::ExitStatus { .. }
                    | ChannelMsg::ExitSignal { .. }
                    | ChannelMsg::Success
                    | ChannelMsg::Failure => {
                        exit = None;
                        return Err(ShellReceipt::interrupted(
                            true,
                            "invalid_ssh_receipt",
                            "远端 SSH 返回的执行状态无效。",
                        ));
                    }
                    _ => {}
                }
            }
            exit.map(|code| ShellReceipt::exited(code, eof || packets.closed_by_peer()))
                .ok_or_else(|| disconnected(true))
        };
        let get_dispatched = || self.dispatched.load(Ordering::Acquire);
        let receipt = tokio::select! {
            biased;
            _ = disconnect.cancelled() => Err(disconnected(get_dispatched())),
            _ = self.permit.cancelled() => Err(if get_dispatched() {
                ShellReceipt::interrupted(true, "authorization_revoked", "授权已撤销，远端执行结果待核对。")
            } else { revoked() }),
            _ = self.job_cancel.cancelled() => Err(cancelled(get_dispatched())),
            _ = self.reply.closed() => Err(cancelled(get_dispatched())),
            result = timeout(self.max_runtime, executed) => match result {
                Ok(receipt) => receipt,
                Err(_) => Err(ShellReceipt::interrupted(get_dispatched(), "job_timeout", "命令达到作业时限，未收到完整执行回执。")),
            },
        };
        match receipt {
            Ok(receipt) => receipt,
            Err(receipt) => {
                let _ = timeout(CLOSE_TIMEOUT, async {
                    if !packets.closed_by_peer() {
                        let _ = channel.close().await;
                    }
                    while exit.is_none() && accepted {
                        match packets.next(channel).await {
                            Some(ChannelMsg::ExitStatus { exit_status }) => {
                                exit = Some(Some(exit_status))
                            }
                            Some(ChannelMsg::ExitSignal { .. }) => exit = Some(None),
                            Some(ChannelMsg::Close) | None => break,
                            _ => {}
                        }
                    }
                })
                .await;
                // A peer that continues sending after close must not block
                // packet processing for the shared SSH connection.
                packets.close_token().cancel();
                exit.map_or(receipt, |code| ShellReceipt::exited(code, false))
            }
        }
    }
}

fn revoked() -> ShellReceipt {
    ShellReceipt::interrupted(
        false,
        "authorization_revoked",
        "当前授权已失效，命令未发送。",
    )
}

fn cancelled(dispatched: bool) -> ShellReceipt {
    ShellReceipt::interrupted(
        dispatched,
        "cancel_requested",
        if dispatched {
            "已请求关闭执行通道，远端进程退出待核对。"
        } else {
            "命令发送前已取消作业。"
        },
    )
}

fn disconnected(dispatched: bool) -> ShellReceipt {
    if dispatched {
        ShellReceipt::interrupted(
            true,
            "missing_ssh_receipt",
            "SSH 执行通道中断或没有返回远端退出回执。",
        )
    } else {
        ShellReceipt::before_dispatch("ssh_disconnected", "SSH 执行通道已断开，命令未发送。")
    }
}
