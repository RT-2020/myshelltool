//! Diagnostics and approved operations over a dedicated SSH exec channel.

use std::time::Duration;

use rand::{RngCore, rngs::OsRng};
use russh::{ChannelMsg, CryptoVec, client};
use serde::Serialize;
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use super::{
    SshChannel,
    ssh_handler::{InboundChannels, InboundPackets},
};

#[cfg(any(all(feature = "desktop", feature = "mcp"), test))]
mod shell_stream;
#[cfg(any(all(feature = "desktop", feature = "mcp"), test))]
pub(crate) use shell_stream::{ShellEvent, ShellState};
#[cfg(all(feature = "desktop", feature = "mcp"))]
pub(crate) use shell_stream::ShellReceipt;

const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
const EXEC_TIMEOUT: Duration = Duration::from_secs(15);
const CLOSE_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_OUTPUT_BYTES: usize = 128 * 1024;
const MAX_LIMIT: usize = 200;
const MAX_SUDO_STATUS_BYTES: usize = 1024;
pub(crate) const MAX_SUDO_PASSWORD_BYTES: usize = 512;
pub(crate) const SUDO_LOGGING_UNSAFE: &str = "SSH 调试日志已启用，无法安全传输 sudo 密码。";
const SUDO_FAILED: &str = "sudo 服务操作失败，或远端结果无法核实。";
const SUDO_PROMPT_INVALID: &str = "远端 sudo 认证提示不受支持。";

fn validate_sudo_logging(max_level: log::LevelFilter) -> Result<(), &'static str> {
    // russh may log packet contents at verbose levels, including raw SSH data.
    if max_level >= log::LevelFilter::Debug {
        return Err(SUDO_LOGGING_UNSAFE);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProcessSort {
    Cpu,
    Mem,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProcessListQuery {
    pub sort_by: ProcessSort,
    pub limit: usize,
}

impl ProcessListQuery {
    pub fn new(sort_by: ProcessSort, limit: usize) -> Result<Self, &'static str> {
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err("进程数量上限必须在 1 到 200 之间。");
        }
        Ok(Self { sort_by, limit })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ProcessRow {
    pub pid: u32,
    pub ppid: u32,
    pub user: String,
    pub cpu_percent: Option<String>,
    pub mem_percent: Option<String>,
    pub rss_kb: u64,
    pub stat: String,
    pub elapsed: String,
    pub command: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ProcessListSnapshot {
    pub sort_by: ProcessSort,
    pub limit: usize,
    pub rows: Vec<ProcessRow>,
    pub degraded: Option<String>,
}

pub(super) struct CommandOutput {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    exit_code: u32,
}

#[cfg(any(all(feature = "desktop", feature = "mcp"), test))]
#[derive(Serialize)]
pub(crate) struct ShellOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: u32,
}

pub(super) enum DiagnosticRequest {
    #[cfg(any(all(feature = "desktop", feature = "mcp"), test))]
    Stream(shell_stream::Request),
    Processes(
        ProcessListQuery,
        oneshot::Sender<Result<ProcessListSnapshot, String>>,
    ),
    Command(
        String,
        Option<CancellationToken>,
        oneshot::Sender<Result<CommandOutput, String>>,
    ),
    SudoService(
        String,
        ServiceAction,
        Zeroizing<String>,
        oneshot::Sender<Result<String, String>>,
    ),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JournalQuery {
    pub unit: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub grep: Option<String>,
    pub limit: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServiceAction {
    Start,
    Stop,
    Restart,
    Reload,
}

impl ServiceAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Reload => "reload",
        }
    }
}

/// Builds the fixed, read-only systemd status query. No caller supplied shell
/// text is accepted, and the unit is a single validated systemd identifier.
pub fn service_status_command(unit: &str) -> Result<String, &'static str> {
    if unit.is_empty()
        || unit.len() > 128
        || !unit
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_@:.".contains(&b))
    {
        return Err("service 参数格式无效。");
    }
    Ok(format!(
        "env LC_ALL=C systemctl show --no-pager --property=Id,LoadState,ActiveState,SubState,UnitFileState -- {unit}; __r=$?; echo rc_systemctl=$__r"
    ))
}

pub fn service_control_command(unit: &str, action: ServiceAction) -> Result<String, &'static str> {
    validate_service_unit(unit)?;
    Ok(format!(
        "env LC_ALL=C systemctl --no-ask-password {} -- {unit}; __a=$?; if [ $__a -eq 0 ]; then env LC_ALL=C systemctl show --no-pager --property=Id,ActiveState,SubState -- {unit}; __r=$?; else __r=$__a; fi; echo rc_service_control=$__r",
        action.as_str()
    ))
}

fn validate_service_unit(unit: &str) -> Result<(), &'static str> {
    if !valid_unit(unit)
        || unit.starts_with('-')
        || !unit.ends_with(".service")
        || unit == ".service"
    {
        return Err("service 必须是带 .service 后缀的完整服务单元名。");
    }
    Ok(())
}

pub(crate) fn validate_sudo_password(password: &str) -> Result<(), &'static str> {
    if !(1..=MAX_SUDO_PASSWORD_BYTES).contains(&password.len())
        || password
            .bytes()
            .any(|byte| matches!(byte, b'\r' | b'\n' | 0))
    {
        return Err("sudo 密码须为 1 到 512 字节，且不能包含换行、回车或 NUL。");
    }
    Ok(())
}

pub(super) fn sudo_service_command(unit: &str, action: ServiceAction, prompt: &str) -> String {
    // With a command, sudo -k ignores cached credentials and skips updating its timestamp.
    // The status query runs unprivileged only after sudo and systemctl both succeed.
    format!(
        "/usr/bin/env LC_ALL=C /usr/bin/sudo -k -S -p '{prompt}' -- /usr/bin/systemctl --no-ask-password {} -- {unit} && /usr/bin/env LC_ALL=C /usr/bin/systemctl show --no-pager --property=Id,ActiveState,SubState -- {unit}",
        action.as_str()
    )
}

fn new_sudo_prompt() -> Result<String, &'static str> {
    use std::fmt::Write;

    let mut nonce = [0; 16];
    OsRng
        .try_fill_bytes(&mut nonce)
        .map_err(|_| "无法生成 sudo 认证提示。")?;
    let mut prompt = String::from("myshelltool-sudo-");
    for byte in nonce {
        write!(&mut prompt, "{byte:02x}").expect("formatting a String cannot fail");
    }
    prompt.push(':');
    Ok(prompt)
}

fn valid_unit(unit: &str) -> bool {
    !unit.is_empty()
        && unit.len() <= 128
        && unit
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-@:.".contains(&b))
}

fn valid_since(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" -:+TZtz.".contains(&b))
}

impl JournalQuery {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.unit.as_ref().is_some_and(|value| !valid_unit(value))
            || self.since.as_ref().is_some_and(|value| !valid_since(value))
            || self.until.as_ref().is_some_and(|value| !valid_since(value))
            || self.grep.as_ref().is_some_and(|value| {
                value.is_empty() || value.len() > 256 || value.chars().any(char::is_control)
            })
            || !(1..=200).contains(&self.limit)
        {
            return Err("journal 查询参数无效或超出上限。");
        }
        Ok(())
    }
}

pub fn journal_query_command(query: &JournalQuery) -> Result<String, &'static str> {
    query.validate()?;
    let unit = query
        .unit
        .as_ref()
        .map(|value| format!(" --unit='{value}'"))
        .unwrap_or_default();
    let since = query
        .since
        .as_ref()
        .map(|value| format!(" --since='{value}'"))
        .unwrap_or_default();
    let until = query
        .until
        .as_ref()
        .map(|value| format!(" --until='{value}'"))
        .unwrap_or_default();
    let filter = query.grep.as_ref().map(|value| format!("env LC_ALL=C grep -F -- {} \"$__f\"; __g=$?; if [ $__g -le 1 ]; then __r=0; else __r=$__g; fi", shell_quote(value))).unwrap_or_else(|| "env LC_ALL=C cat \"$__f\"".into());
    Ok(format!(
        "if command -v journalctl >/dev/null 2>&1; then __f=$(env LC_ALL=C mktemp 2>/dev/null) || {{ echo 'temporary file unavailable'; echo rc_query=1; exit 0; }}; env LC_ALL=C journalctl --no-pager -o short-iso -n {}{}{}{} >\"$__f\"; __r=$?; if [ $__r -eq 0 ]; then {}; fi; env LC_ALL=C rm -f \"$__f\" || __r=$?; else echo 'journalctl unavailable'; __r=127; fi; echo rc_query=$__r",
        query.limit, unit, since, until, filter
    ))
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub fn port_listen_command(tcp_only: bool) -> (&'static str, String) {
    let proto = if tcp_only { "t" } else { "tu" };
    let lsof_notice = if tcp_only {
        ""
    } else {
        "if [ $__r -eq 0 ]; then echo '# lsof fallback: TCP only; UDP unavailable'; fi; "
    };
    (
        "rc_query",
        format!(
            "__r=127; if command -v ss >/dev/null 2>&1; then env LC_ALL=C ss -H -l{proto}np; __r=$?; fi; if [ $__r -ne 0 ] && command -v netstat >/dev/null 2>&1; then env LC_ALL=C netstat -l{proto}np 2>/dev/null || env LC_ALL=C netstat -l{proto}n; __r=$?; fi; if [ $__r -ne 0 ] && command -v lsof >/dev/null 2>&1; then env LC_ALL=C lsof -nP -iTCP -sTCP:LISTEN; __r=$?; {lsof_notice}fi; if [ $__r -eq 127 ]; then echo 'ss/netstat/lsof unavailable'; fi; echo rc_query=$__r",
        ),
    )
}

#[derive(Clone)]
pub struct DiagnosticClient {
    open: mpsc::Sender<DiagnosticRequest>,
    disconnect: CancellationToken,
}

impl DiagnosticClient {
    pub(super) fn new(
        open: mpsc::Sender<DiagnosticRequest>,
        disconnect: CancellationToken,
    ) -> Self {
        Self { open, disconnect }
    }

    pub async fn process_list(
        &self,
        query: ProcessListQuery,
    ) -> Result<ProcessListSnapshot, String> {
        ProcessListQuery::new(query.sort_by, query.limit).map_err(str::to_owned)?;
        let (reply, receive) = oneshot::channel();
        tokio::select! {
            biased;
            _ = self.disconnect.cancelled() => Err("SSH 会话已断开。".into()),
            result = self.open.send(DiagnosticRequest::Processes(query, reply)) => {
                result.map_err(|_| "SSH 诊断通道已关闭。".to_owned())?;
                tokio::select! {
                    biased;
                    _ = self.disconnect.cancelled() => Err("SSH 会话已断开。".into()),
                    result = receive => result.map_err(|_| "进程诊断任务已中断。".to_owned())?,
                }
            }
        }
    }

    pub async fn service_status(&self, unit: &str) -> Result<String, String> {
        let command = service_status_command(unit).map_err(str::to_owned)?;
        self.checked_command(command, "rc_systemctl").await
    }

    pub async fn journal_query(&self, query: &JournalQuery) -> Result<String, String> {
        let command = journal_query_command(query).map_err(str::to_owned)?;
        self.checked_command(command, "rc_query").await
    }

    pub async fn port_listen(&self, tcp_only: bool) -> Result<String, String> {
        let (receipt, command) = port_listen_command(tcp_only);
        self.checked_command(command, receipt).await
    }

    pub async fn service_control(
        &self,
        unit: &str,
        action: ServiceAction,
    ) -> Result<String, String> {
        let command = service_control_command(unit, action).map_err(str::to_owned)?;
        self.checked_command(command, "rc_service_control").await
    }

    pub(crate) async fn service_control_with_sudo(
        &self,
        unit: &str,
        action: ServiceAction,
        password: Zeroizing<String>,
    ) -> Result<String, String> {
        validate_service_unit(unit)?;
        validate_sudo_password(&password)?;
        validate_sudo_logging(log::max_level())?;
        let (reply, receive) = oneshot::channel();
        tokio::select! {
            biased;
            _ = self.disconnect.cancelled() => return Err("SSH 会话已断开。".into()),
            result = self.open.send(DiagnosticRequest::SudoService(unit.to_owned(), action, password, reply)) =>
                result.map_err(|_| "SSH 诊断通道已关闭。")?,
        }
        tokio::select! {
            biased;
            _ = self.disconnect.cancelled() => Err("SSH 会话已断开。".into()),
            result = receive => result.map_err(|_| "sudo 服务操作已中断。".to_owned())?,
        }
    }

    async fn checked_command(
        &self,
        command: String,
        receipt: &'static str,
    ) -> Result<String, String> {
        let result = self.command_output(command, None).await?;
        fixed_diagnostic_result(&result.stdout, &result.stderr, receipt, Some(result.exit_code))
    }

    #[cfg(any(all(feature = "desktop", feature = "mcp"), test))]
    pub(crate) async fn approved_shell(
        &self,
        command: String,
        approval: CancellationToken,
    ) -> Result<ShellOutput, String> {
        let result = self.command_output(command, Some(approval)).await?;
        let text = |bytes| sanitize_diagnostic_output(&String::from_utf8_lossy(bytes));
        Ok(ShellOutput {
            stdout: text(&result.stdout),
            stderr: text(&result.stderr),
            exit_code: result.exit_code,
        })
    }

    async fn command_output(
        &self,
        command: String,
        approval: Option<CancellationToken>,
    ) -> Result<CommandOutput, String> {
        let (reply, receive) = oneshot::channel();
        tokio::select! {
            biased;
            _ = self.disconnect.cancelled() => Err("SSH 会话已断开。".into()),
            result = self.open.send(DiagnosticRequest::Command(command, approval, reply)) => {
                result.map_err(|_| "SSH 诊断通道已关闭。".to_owned())?;
                tokio::select! {
                    biased;
                    _ = self.disconnect.cancelled() => Err("SSH 会话已断开。".into()),
                    result = receive => result.map_err(|_| "SSH 诊断任务已中断。".to_owned())?,
                }
            }
        }
    }
}

pub(super) async fn serve(
    ssh: &client::Handle<super::ssh_handler::SshHandler>,
    inbound: &InboundChannels,
    mut requests: mpsc::Receiver<DiagnosticRequest>,
    cancel: &CancellationToken,
) {
    #[cfg(any(all(feature = "desktop", feature = "mcp"), test))]
    let mut streams = tokio::task::JoinSet::new();
    loop {
        #[cfg(any(all(feature = "desktop", feature = "mcp"), test))]
        let request = tokio::select! {
            biased;
            _ = streams.join_next(), if !streams.is_empty() => continue,
            request = requests.recv() => request,
        };
        #[cfg(not(any(all(feature = "desktop", feature = "mcp"), test)))]
        let request = requests.recv().await;
        let Some(request) = request else { break };
        if cancel.is_cancelled() {
            continue;
        }
        match request {
            #[cfg(any(all(feature = "desktop", feature = "mcp"), test))]
            DiagnosticRequest::Stream(request) => {
                if streams.len() >= 8 {
                    request.reject("ssh_channel_busy", "当前 SSH 连接的执行通道已达上限。");
                } else {
                    request.start(ssh, inbound, cancel, &mut streams).await;
                }
            }
            DiagnosticRequest::Processes(query, mut reply) if !reply.is_closed() => {
                let result = execute(ssh, inbound, query, cancel, &mut reply).await;
                let _ = reply.send(result);
            }
            DiagnosticRequest::Command(command, approval, mut reply) if !reply.is_closed() => {
                let result = execute_command(ssh, inbound, &command, approval, cancel, &mut reply).await;
                let _ = reply.send(result);
            }
            DiagnosticRequest::SudoService(unit, action, password, mut reply)
                if !reply.is_closed() =>
            {
                let result =
                    execute_sudo_service(ssh, inbound, &unit, action, password, cancel, &mut reply)
                        .await;
                let _ = reply.send(result);
            }
            _ => {}
        }
    }
}

async fn execute_sudo_service(
    ssh: &client::Handle<super::ssh_handler::SshHandler>,
    inbound: &InboundChannels,
    unit: &str,
    action: ServiceAction,
    password: Zeroizing<String>,
    cancel: &CancellationToken,
    reply: &mut oneshot::Sender<Result<String, String>>,
) -> Result<String, String> {
    let prompt = new_sudo_prompt()?;
    let command = sudo_service_command(unit, action, &prompt);
    let mut channel = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err("SSH 会话已断开。".into()),
        _ = reply.closed() => return Err("sudo 服务操作已取消。".into()),
        result = timeout(OPEN_TIMEOUT, ssh.channel_open_session()) => {
            result.map_err(|_| "打开远程诊断通道超时。")?
                .map_err(|_| "无法打开远程诊断通道。")?
        }
    };
    let result = match inbound.packets(channel.id()) {
        Ok(packets) => tokio::select! {
            biased;
            _ = cancel.cancelled() => Err("SSH 会话已断开。".into()),
            _ = reply.closed() => Err("sudo 服务操作已取消。".into()),
            result = timeout(EXEC_TIMEOUT, run_sudo_service(ssh, &mut channel, &packets, unit, command, prompt.as_bytes(), password)) =>
                result.unwrap_or_else(|_| Err("远端 sudo 服务操作超时。".into())),
        },
        Err(_) => Err("无法初始化远程诊断通道。".into()),
    };
    if result.is_err() {
        let _ = timeout(CLOSE_TIMEOUT, channel.close()).await;
    }
    result
}

async fn run_sudo_service(
    ssh: &client::Handle<super::ssh_handler::SshHandler>,
    channel: &mut SshChannel,
    packets: &InboundPackets,
    unit: &str,
    command: String,
    prompt: &[u8],
    password: Zeroizing<String>,
) -> Result<String, String> {
    channel.exec(true, command).await.map_err(|_| SUDO_FAILED)?;
    let mut password = Some(password);
    let mut output = Zeroizing::new(Vec::with_capacity(MAX_SUDO_STATUS_BYTES));
    let (mut prompt_len, mut accepted, mut eof, mut exit) = (0, false, false, None);
    while let Some(message) = packets.next(channel).await {
        match message {
            ChannelMsg::Success if !accepted => accepted = true,
            ChannelMsg::ExtendedData { data, ext: 1 }
                if accepted
                    && !eof
                    && exit.is_none()
                    && output.is_empty()
                    && password.is_some() =>
            {
                if data.is_empty() || !prompt[prompt_len..].starts_with(&data) {
                    return Err(SUDO_PROMPT_INVALID.into());
                }
                prompt_len += data.len();
                if prompt_len == prompt.len() {
                    let secret = password.take().ok_or(SUDO_PROMPT_INVALID)?;
                    if channel.writable_packet_size().await < secret.len() + 1 {
                        return Err(SUDO_FAILED.into());
                    }
                    validate_sudo_logging(log::max_level())?;
                    // Queue one zeroizing SSH data message. An async copy helper would allocate
                    // its own plaintext buffer between the password and the SSH packet.
                    let mut line = CryptoVec::new_zeroed(secret.len() + 1);
                    let (body, newline) = line.split_at_mut(secret.len());
                    body.copy_from_slice(secret.as_bytes());
                    newline[0] = b'\n';
                    drop(secret);
                    ssh.data(channel.id(), line)
                        .await
                        .map_err(|_| SUDO_FAILED)?;
                    channel.eof().await.map_err(|_| SUDO_FAILED)?;
                }
            }
            ChannelMsg::ExtendedData { .. } => return Err(SUDO_PROMPT_INVALID.into()),
            ChannelMsg::Data { data }
                if accepted
                    && !eof
                    && exit.is_none()
                    && (prompt_len == 0 || password.is_none()) =>
            {
                if output.len().saturating_add(data.len()) > MAX_SUDO_STATUS_BYTES {
                    return Err(SUDO_FAILED.into());
                }
                output.extend_from_slice(&data);
            }
            ChannelMsg::ExitStatus { exit_status } if accepted && exit.is_none() => {
                exit = Some(exit_status);
            }
            ChannelMsg::Eof if !eof => eof = true,
            ChannelMsg::Close => break,
            ChannelMsg::WindowAdjusted { .. } => {}
            _ => return Err(SUDO_FAILED.into()),
        }
    }
    if exit != Some(0)
        || (prompt_len != 0 && prompt_len != prompt.len())
        || !valid_sudo_status(&output, unit)
    {
        return Err(SUDO_FAILED.into());
    }
    Ok("服务操作已完成，远端服务状态已核实。".into())
}

fn valid_sudo_status(output: &[u8], unit: &str) -> bool {
    let Ok(output) = std::str::from_utf8(output) else {
        return false;
    };
    let Some(output) = output.strip_suffix('\n') else {
        return false;
    };
    let (mut id, mut active, mut sub) = (false, false, false);
    for line in output.split('\n') {
        match line.split_once('=') {
            Some(("Id", value)) if !id && value == unit => id = true,
            Some(("ActiveState", value)) if !active && valid_sudo_state(value) => active = true,
            Some(("SubState", value)) if !sub && valid_sudo_state(value) => sub = true,
            _ => return false,
        }
    }
    id && active && sub
}

fn valid_sudo_state(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte == b'-')
}

async fn execute_command(
    ssh: &client::Handle<super::ssh_handler::SshHandler>,
    inbound: &InboundChannels,
    command: &str,
    approval: Option<CancellationToken>,
    cancel: &CancellationToken,
    reply: &mut oneshot::Sender<Result<CommandOutput, String>>,
) -> Result<CommandOutput, String> {
    let shell = approval.is_some();
    if shell && log::max_level() >= log::LevelFilter::Debug {
        return Err("SSH 调试日志已启用，未发送命令。".into());
    }
    if reply.is_closed() || approval.as_ref().is_some_and(CancellationToken::is_cancelled) {
        return Err("诊断审批请求已撤销。".into());
    }
    let mut channel = timeout(OPEN_TIMEOUT, ssh.channel_open_session())
        .await
        .map_err(|_| "打开远程诊断通道超时。")?
        .map_err(|_| "无法打开远程诊断通道。")?;
    let packets = inbound
        .packets(channel.id())
        .map_err(|_| "无法初始化远程诊断通道。")?;
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err("SSH 会话已断开。".to_owned()),
        _ = async {
            match approval.as_ref() {
                Some(approval) => approval.cancelled().await,
                None => std::future::pending().await,
            }
        } => Err("远程操作审批已撤销。".to_owned()),
        _ = reply.closed() => Err("诊断审批请求已撤销。".to_owned()),
        result = timeout(EXEC_TIMEOUT, run_exec_channel(&mut channel, &packets, command, shell)) =>
            result.unwrap_or_else(|_| Err("远程诊断超时。".to_owned())),
    };
    if result.is_err() {
        let _ = timeout(CLOSE_TIMEOUT, channel.close()).await;
    }
    result
}

async fn run_exec_channel(
    channel: &mut SshChannel,
    packets: &InboundPackets,
    command: &str,
    shell: bool,
) -> Result<CommandOutput, String> {
    channel
        .exec(true, command.to_owned())
        .await
        .map_err(|_| "远端拒绝诊断命令。".to_owned())?;
    if shell {
        // Shell execution is non-interactive. Close stdin so reads can observe EOF.
        channel.eof().await.map_err(|_| "无法关闭命令的标准输入。")?;
    }
    let (mut stdout, mut stderr, mut exit_code) = (Vec::new(), Vec::new(), None);
    let mut total_bytes = 0usize;
    while let Some(message) = packets.next(channel).await {
        match message {
            ChannelMsg::Data { data } => {
                append_combined_bounded(&mut stdout, &mut total_bytes, &data)?
            }
            ChannelMsg::ExtendedData { data, ext: 1 } => {
                append_combined_bounded(&mut stderr, &mut total_bytes, &data)?
            }
            ChannelMsg::ExitStatus { exit_status } if exit_code.is_none() => {
                exit_code = Some(exit_status);
            }
            ChannelMsg::ExitStatus { .. } | ChannelMsg::ExitSignal { .. } | ChannelMsg::Failure => {
                return Err("远端 SSH 通道未返回有效的执行状态。".into());
            }
            ChannelMsg::Close => break,
            _ => {}
        }
    }
    Ok(CommandOutput {
        stdout,
        stderr,
        exit_code: exit_code.ok_or("远端 SSH 通道未返回有效的执行状态。")?,
    })
}

fn fixed_diagnostic_result(
    stdout: &[u8],
    stderr: &[u8],
    receipt_name: &str,
    exit_code: Option<u32>,
) -> Result<String, String> {
    let stdout = std::str::from_utf8(stdout).map_err(|_| "远程诊断 stdout 不是有效 UTF-8。")?;
    let stderr = std::str::from_utf8(stderr).map_err(|_| "远程诊断 stderr 不是有效 UTF-8。")?;
    let stdout = stdout
        .strip_suffix('\n')
        .ok_or("远程诊断缺少退出码回执。")?;
    let (text, receipt) = stdout.rsplit_once('\n').unwrap_or(("", stdout));
    let receipt_prefix = format!("{receipt_name}=");
    let receipt = receipt
        .strip_prefix(&receipt_prefix)
        .and_then(|code| code.parse::<u32>().ok())
        .ok_or("远程诊断缺少退出码回执。")?;
    if receipt != 0 || exit_code != Some(0) {
        return Err("远端诊断查询失败或退出码无法核实。".into());
    }
    if receipt_name == "rc_service_control"
        && ["Id=", "ActiveState=", "SubState="].iter().any(|key| {
            !text.lines().any(|line| {
                line.strip_prefix(key)
                    .is_some_and(|value| !value.trim().is_empty())
            })
        })
    {
        return Err("远端未返回完整的服务状态，无法核实服务操作结果。".into());
    }
    let mut result = sanitize_diagnostic_output(text);
    if !stderr.is_empty() {
        result.push_str("\n--- stderr ---\n");
        result.push_str(&sanitize_diagnostic_output(stderr));
    }
    Ok(result)
}

fn sanitize_diagnostic_output(value: &str) -> String {
    value.chars().map(|character| {
        if (character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
            || matches!(character as u32, 0x061c | 0x200e..=0x200f | 0x202a..=0x202e | 0x2066..=0x2069)
        { '�' } else { character }
    }).take(128 * 1024).collect()
}

fn append_combined_bounded(
    output: &mut Vec<u8>,
    total: &mut usize,
    data: &[u8],
) -> Result<(), String> {
    if total.saturating_add(data.len()) > MAX_OUTPUT_BYTES {
        return Err("远程诊断 stdout 与 stderr 合计超过 128 KiB 上限。".into());
    }
    *total += data.len();
    output.extend_from_slice(data);
    Ok(())
}

#[cfg(test)]
mod bounded_diagnostic_tests {
    use super::*;

    #[test]
    fn sudo_password_is_blocked_when_packet_logging_could_be_enabled() {
        use log::LevelFilter;
        for level in [LevelFilter::Debug, LevelFilter::Trace] {
            assert!(validate_sudo_logging(level).is_err());
        }
        for level in [
            LevelFilter::Off,
            LevelFilter::Error,
            LevelFilter::Warn,
            LevelFilter::Info,
        ] {
            assert!(validate_sudo_logging(level).is_ok());
        }
    }

    #[test]
    fn sudo_password_validation_uses_utf8_bytes_and_preserves_spaces() {
        for password in [" ", "  synthetic  ", "界"] {
            assert!(validate_sudo_password(password).is_ok());
        }
        assert!(validate_sudo_password(&"界".repeat(170)).is_ok());
        for invalid in ["", "x\ny", "x\ry", "x\0y", &"界".repeat(171)] {
            assert!(validate_sudo_password(invalid).is_err());
        }
    }

    #[test]
    fn sudo_status_requires_exact_unit_and_one_of_each_field() {
        let unit = "sample.service";
        assert!(valid_sudo_status(
            b"SubState=dead\nId=sample.service\nActiveState=inactive\n",
            unit
        ));
        for invalid in [
            &b"Id=other.service\nActiveState=active\nSubState=running\n"[..],
            b"Id=sample.service\nActiveState=active\nSubState=running\nId=sample.service\n",
            b"Id=sample.service\nActiveState=active\nSubState=running\nsecret echo\n",
            b"Id=sample.service\nActiveState=active\n",
        ] {
            assert!(!valid_sudo_status(invalid, unit));
        }
    }

    #[test]
    fn combined_output_budget_counts_both_streams() {
        let mut output = Vec::new();
        let mut total = 0;
        append_combined_bounded(&mut output, &mut total, &vec![b'a'; MAX_OUTPUT_BYTES / 2])
            .unwrap();
        append_combined_bounded(&mut output, &mut total, &vec![b'b'; MAX_OUTPUT_BYTES / 2])
            .unwrap();
        assert_eq!(total, MAX_OUTPUT_BYTES);
        assert!(append_combined_bounded(&mut output, &mut total, b"x").is_err());
    }

    #[test]
    fn fixed_diagnostic_preserves_more_than_sixteen_journal_lines() {
        let text = (0..200)
            .map(|index| format!("row-{index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let response = fixed_diagnostic_result(
            format!("{text}\nrc_query=0\n").as_bytes(),
            b"warning: fixture",
            "rc_query",
            Some(0),
        )
        .unwrap();
        assert_eq!(
            response
                .split("\n--- stderr ---\n")
                .next()
                .unwrap()
                .lines()
                .count(),
            200
        );
    }

    #[test]
    fn fixed_diagnostic_rejects_missing_or_failed_receipts() {
        for (stdout, status) in [
            (&b"row\n"[..], Some(0)),
            (&b"row\nrc_query=0\nmore output\n"[..], Some(0)),
            (&b"row\nrc_query=0\nrc_query=invalid\n"[..], Some(0)),
            (&b"row\nrc_query=0"[..], Some(0)),
            (&b"row\nrc_query=0\n"[..], None),
            (&b"row\nrc_query=0\n"[..], Some(1)),
        ] {
            assert!(fixed_diagnostic_result(stdout, b"", "rc_query", status).is_err());
        }
        assert!(
            fixed_diagnostic_result(b"unavailable\nrc_query=127\n", b"", "rc_query", Some(0))
                .is_err()
        );
    }

    #[test]
    fn service_control_needs_a_status_snapshot_after_successful_exit() {
        let snapshot =
            b"Id=sample.service\nActiveState=inactive\nSubState=dead\nrc_service_control=0\n";
        assert!(fixed_diagnostic_result(snapshot, b"", "rc_service_control", Some(0)).is_ok());
        assert!(
            fixed_diagnostic_result(
                b"Id=sample.service\nrc_service_control=0\n",
                b"ActiveState=inactive\nSubState=dead\n",
                "rc_service_control",
                Some(0),
            )
            .is_err()
        );
    }

    #[test]
    fn stderr_is_labeled_and_cannot_supply_fixed_command_receipt() {
        let output = fixed_diagnostic_result(
            b"journal row\nrc_query=0\n",
            b"warning: harmless\nrc_query=99\n",
            "rc_query",
            Some(0),
        )
        .unwrap();
        assert!(output.starts_with("journal row"));
        assert!(output.contains("--- stderr ---\nwarning: harmless\nrc_query=99"));
        assert!(
            fixed_diagnostic_result(b"journal row\n", b"rc_query=0\n", "rc_query", Some(0))
                .is_err()
        );
    }
}

async fn execute(
    ssh: &client::Handle<super::ssh_handler::SshHandler>,
    inbound: &InboundChannels,
    query: ProcessListQuery,
    cancel: &CancellationToken,
    reply: &mut oneshot::Sender<Result<ProcessListSnapshot, String>>,
) -> Result<ProcessListSnapshot, String> {
    let mut channel = timeout(OPEN_TIMEOUT, ssh.channel_open_session())
        .await
        .map_err(|_| "打开进程诊断通道超时。")?
        .map_err(|_| "无法打开进程诊断通道。")?;
    let packets = inbound
        .packets(channel.id())
        .map_err(|_| "无法初始化进程诊断通道。")?;
    let command = process_command(query);
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err("SSH 会话已断开。".to_owned()),
        _ = reply.closed() => Err("进程诊断请求已取消。".to_owned()),
        result = timeout(EXEC_TIMEOUT, run_command(&mut channel, &packets, &command, query)) => {
            result.unwrap_or_else(|_| Err("进程诊断超时。".to_owned()))
        }
    };
    if result.is_err() {
        let _ = timeout(CLOSE_TIMEOUT, channel.close()).await;
    }
    result
}

async fn run_command(
    channel: &mut SshChannel,
    packets: &InboundPackets,
    command: &str,
    query: ProcessListQuery,
) -> Result<ProcessListSnapshot, String> {
    channel
        .exec(true, command.to_owned())
        .await
        .map_err(|_| "远端拒绝进程诊断命令。".to_owned())?;
    let mut output = Vec::new();
    let mut stderr = Vec::new();
    let mut total_bytes = 0usize;
    let mut exit_code = None;
    while let Some(message) = packets.next(channel).await {
        match message {
            ChannelMsg::Data { data } => {
                append_combined_bounded(&mut output, &mut total_bytes, &data)?
            }
            ChannelMsg::ExtendedData { data, ext: 1 } => {
                append_combined_bounded(&mut stderr, &mut total_bytes, &data)?
            }
            ChannelMsg::ExitStatus { exit_status } if exit_code.is_none() => {
                exit_code = Some(exit_status);
            }
            ChannelMsg::ExitStatus { .. } | ChannelMsg::ExitSignal { .. } | ChannelMsg::Failure => {
                return Err("远端 SSH 通道未返回有效的执行状态。".into());
            }
            ChannelMsg::Close => break,
            ChannelMsg::Eof => {}
            _ => {}
        }
    }
    let text = String::from_utf8(output).map_err(|_| "进程诊断输出不是有效 UTF-8。".to_owned())?;
    let stderr = String::from_utf8_lossy(&stderr);
    parse_output(&text, &stderr, query, exit_code)
}

fn parse_output(
    output: &str,
    stderr: &str,
    query: ProcessListQuery,
    exit_code: Option<u32>,
) -> Result<ProcessListSnapshot, String> {
    let rc = output
        .lines()
        .last()
        .and_then(|line| line.strip_prefix("rc_chain="))
        .and_then(|code| code.parse::<u32>().ok())
        .ok_or("进程诊断缺少 rc_chain 回执。")?;
    let degraded = output
        .lines()
        .find(|line| line.starts_with("# busybox ps"))
        .map(|line| line.trim_start_matches("# ").to_owned());
    let rows = output
        .lines()
        .filter(|line| {
            !line.is_empty()
                && !line.starts_with('#')
                && !line.starts_with("rc_")
                && !line.starts_with("PID ")
                && !line.starts_with("process_list:")
        })
        .map(parse_row)
        .collect::<Result<Vec<_>, _>>()?;
    if rc != 0 {
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            format!("远端无法执行进程诊断命令（rc_chain={rc}）。")
        } else {
            format!("远端无法执行进程诊断命令（rc_chain={rc}）：{detail}")
        });
    }
    match exit_code {
        Some(0) => {}
        Some(code) => return Err(format!("SSH 进程诊断命令退出码为 {code}。")),
        None => return Err("SSH 进程诊断缺少退出码回执。".into()),
    }
    if rows.is_empty() {
        return Err("进程诊断返回空结果，未确认远端进程列表。".into());
    }
    Ok(ProcessListSnapshot {
        sort_by: query.sort_by,
        limit: query.limit,
        rows,
        degraded,
    })
}

fn parse_row(line: &str) -> Result<ProcessRow, String> {
    let fields = line.split_whitespace().collect::<Vec<_>>();
    if fields.len() < 6 {
        return Err("进程诊断返回的列数不足，未共享结果。".into());
    }
    let parse_u32 = |value: &str, label: &str| {
        value
            .parse::<u32>()
            .map_err(|_| format!("进程诊断的 {label} 列无效。"))
    };
    let parse_rss = |value: &str| {
        value
            .parse::<u64>()
            .map_err(|_| "进程诊断的 RSS 列无效。".to_owned())
    };
    let (cpu_percent, mem_percent, rss_index, stat_index, elapsed_index, command_index) =
        if fields.len() >= 9 {
            (
                Some(fields[3].to_owned()),
                Some(fields[4].to_owned()),
                5,
                6,
                7,
                8,
            )
        } else {
            (None, None, 3, 4, 4, 5)
        };
    Ok(ProcessRow {
        pid: parse_u32(fields[0], "PID")?,
        ppid: parse_u32(fields[1], "PPID")?,
        user: safe_field(fields[2], 128),
        cpu_percent,
        mem_percent,
        rss_kb: parse_rss(fields[rss_index])?,
        stat: safe_field(fields[stat_index], 32),
        elapsed: if elapsed_index == stat_index {
            String::new()
        } else {
            safe_field(fields[elapsed_index], 64)
        },
        command: safe_field(&fields[command_index..].join(" "), 256),
    })
}

fn safe_field(value: &str, max_chars: usize) -> String {
    value
        .chars()
        .filter(|character| {
            !character.is_control()
                && !matches!(
                    *character as u32,
                    0x061c | 0x200e..=0x200f | 0x202a..=0x202e | 0x2066..=0x2069
                )
        })
        .take(max_chars)
        .collect()
}

fn process_command(query: ProcessListQuery) -> String {
    let sort_column = match query.sort_by {
        ProcessSort::Cpu => 4,
        ProcessSort::Mem => 5,
    };
    let limit = query.limit;
    format!(
        "__t=$(env LC_ALL=C mktemp 2>/dev/null) || {{ echo 'process_list: mktemp unavailable'; echo rc_chain=1; exit 0; }}; \
         __o=$(env LC_ALL=C mktemp 2>/dev/null) || {{ env LC_ALL=C rm -f \"$__t\" 2>/dev/null; echo 'process_list: mktemp unavailable'; echo rc_chain=1; exit 0; }}; \
         __rc_chain=1; __rc_sort=999; __rc_ps=125; \
         env LC_ALL=C ps -eo pid,ppid,user,%cpu,%mem,rss,stat,etime,comm --no-headers >\"$__t\" 2>/dev/null; __rc_ps=$?; \
         if [ $__rc_ps -eq 0 ] && env LC_ALL=C grep -q . \"$__t\"; then \
           env LC_ALL=C sort -k{sort_column} -nr <\"$__t\" >\"$__o\"; __rc_sort=$?; \
         else \
           env LC_ALL=C ps -eo pid,ppid,user,%cpu,%mem,rss,stat,etime,comm >\"$__t\" 2>/dev/null; __rc_ps=$?; \
           if [ $__rc_ps -eq 0 ] && env LC_ALL=C grep -q . \"$__t\"; then \
             env LC_ALL=C sort -k{sort_column} -nr <\"$__t\" >\"$__o\"; __rc_sort=$?; \
           else \
             env LC_ALL=C ps -eo pid,ppid,user,rss,stat,comm >\"$__t\" 2>/dev/null; __rc_ps=$?; \
             if [ $__rc_ps -eq 0 ] && env LC_ALL=C grep -q . \"$__t\"; then \
               echo '# busybox ps 无 %cpu/%mem 列：sortBy 已按 RSS(kB) 降序替代'; \
               env LC_ALL=C sort -k4 -nr <\"$__t\" >\"$__o\"; __rc_sort=$?; \
             else echo 'process_list: 所有 ps 形态均失败（procps 与 busybox 列集都不可用）'; fi; \
           fi; \
         fi; \
         if [ $__rc_sort -eq 0 ]; then env LC_ALL=C head -{limit} \"$__o\"; __rc_chain=$?; elif [ $__rc_sort -eq 999 ]; then __rc_chain=$__rc_ps; else __rc_chain=$__rc_sort; fi; \
         env LC_ALL=C rm -f \"$__t\" \"$__o\" 2>/dev/null; __rc_cleanup=$?; \
         if [ $__rc_chain -eq 0 ] && [ $__rc_cleanup -ne 0 ]; then __rc_chain=$__rc_cleanup; fi; \
         echo rc_ps=$__rc_ps; echo rc_sort=$__rc_sort; echo rc_cleanup=$__rc_cleanup; echo rc_chain=$__rc_chain"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_status_command_accepts_only_a_bounded_unit_name() {
        assert_eq!(
            service_status_command("sshd.service").unwrap(),
            "env LC_ALL=C systemctl show --no-pager --property=Id,LoadState,ActiveState,SubState,UnitFileState -- sshd.service; __r=$?; echo rc_systemctl=$__r"
        );
        let too_long = "x".repeat(129);
        for invalid in ["", "a; id", "a$(id)", "x\nwhoami", too_long.as_str()] {
            assert!(service_status_command(invalid).is_err());
        }
    }

    #[test]
    fn service_control_command_is_limited_to_valid_actions_and_unit() {
        for action in [
            ServiceAction::Start,
            ServiceAction::Stop,
            ServiceAction::Restart,
            ServiceAction::Reload,
        ] {
            let command = service_control_command("sshd.service", action).unwrap();
            assert!(command.contains(&format!(
                "systemctl --no-ask-password {} -- sshd.service",
                action.as_str()
            )));
            assert!(command.contains(
                "systemctl show --no-pager --property=Id,ActiveState,SubState -- sshd.service"
            ));
            assert!(command.ends_with("echo rc_service_control=$__r"));
        }
        for unit in [
            "sshd",
            "sshd.socket",
            "sshd*.service",
            "-x.service",
            ".service",
            "one.service two.service",
            "sshd.service; id",
        ] {
            assert!(service_control_command(unit, ServiceAction::Restart).is_err());
        }
    }

    #[test]
    fn diagnostic_output_replaces_bidi_and_hidden_controls() {
        assert_eq!(
            sanitize_diagnostic_output("active\u{202e}evil\u{0001}\nnext"),
            "active�evil�\nnext"
        );
    }

    #[test]
    fn journal_and_port_commands_have_fixed_flags_and_bounded_inputs() {
        let query = JournalQuery {
            unit: Some("sshd.service".into()),
            since: Some("-1h".into()),
            until: Some("now".into()),
            grep: Some("can't start".into()),
            limit: 40,
        };
        let command = journal_query_command(&query).unwrap();
        assert!(command.contains(
            "journalctl --no-pager -o short-iso -n 40 --unit='sshd.service' --since='-1h' --until='now'"
        ));
        assert!(command.contains("grep -F -- 'can'\\''t start'"));
        assert!(command.ends_with("echo rc_query=$__r"));
        for invalid in ["-1h; id", "$(id)", "x\nwhoami"] {
            assert!(
                journal_query_command(&JournalQuery {
                    unit: None,
                    since: Some(invalid.into()),
                    until: None,
                    grep: None,
                    limit: 10
                })
                .is_err()
            );
        }
        assert!(
            journal_query_command(&JournalQuery {
                unit: None,
                since: None,
                until: None,
                grep: None,
                limit: 201
            })
            .is_err()
        );
        let (_, tcp) = port_listen_command(true);
        assert!(
            tcp.contains("ss -H -ltnp")
                && tcp.contains("netstat -ltnp")
                && tcp.contains("lsof -nP -iTCP")
        );
        let (_, all) = port_listen_command(false);
        assert!(all.contains("ss -H -ltunp"));
        assert!(all.contains("lsof -nP -iTCP -sTCP:LISTEN"));
        assert!(all.contains("TCP only; UDP unavailable"));
        assert!(!all.contains("-iUDP"));
        assert!(tcp.ends_with("echo rc_query=$__r"));
    }

    #[test]
    fn parses_procps_rows_and_rejects_missing_receipt() {
        let query = ProcessListQuery::new(ProcessSort::Cpu, 20).unwrap();
        let output = "1 0 r\u{202e}oot 12.0 3.0 4096 S 00:01 fixture-process\nrc_ps=0\nrc_sort=0\nrc_cleanup=0\nrc_chain=0\n";
        let snapshot = parse_output(output, "", query, Some(0)).unwrap();
        assert_eq!(snapshot.sort_by, ProcessSort::Cpu);
        assert_eq!(snapshot.rows[0].pid, 1);
        assert_eq!(snapshot.rows[0].user, "root");
        assert!(
            parse_output(
                "1 0 root 12.0 3.0 4096 S 00:01 fixture-process\n",
                "",
                query,
                Some(0)
            )
            .is_err()
        );
        assert!(
            parse_output(
                "1 0 root 12.0 3.0 4096 S 00:01 fixture-process\nrc_chain=0\n",
                "",
                query,
                None
            )
            .is_err()
        );
        assert!(
            parse_output(
                "1 0 root 12.0 3.0 4096 S 00:01 fixture-process\nrc_chain=0\n",
                "",
                query,
                Some(1)
            )
            .is_err()
        );
    }

    #[test]
    fn parses_busybox_rows_and_command_keeps_rc_out_of_pipeline() {
        let query = ProcessListQuery::new(ProcessSort::Mem, 20).unwrap();
        let output = "# busybox ps 无 %cpu/%mem 列：sortBy 已按 RSS(kB) 降序替代\n1 0 root 4096 S fixture-process\nrc_chain=0\n";
        let snapshot = parse_output(output, "", query, Some(0)).unwrap();
        assert_eq!(snapshot.rows[0].rss_kb, 4096);
        let command = process_command(query);
        assert!(!command.contains("sort -k5 -nr <\"$__t\" |"));
        assert!(command.contains("rc_chain=$__rc_chain"));
    }

    #[test]
    fn rejects_failed_command_with_explicit_error() {
        let query = ProcessListQuery::new(ProcessSort::Mem, 20).unwrap();
        let error = parse_output(
            "process_list: 所有 ps 形态均失败（procps 与 busybox 列集都不可用）\nrc_chain=1\n",
            "",
            query,
            Some(1),
        )
        .unwrap_err();
        assert!(error.contains("rc_chain=1"));
    }
}
