use std::{
    collections::VecDeque,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use myshelltool_core::write_atomic;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::auth::{read_bounded, verify_directory, verify_entry};

use super::Operation;

const MAX_AUDIT: usize = 1000;
const MAX_BYTES: u64 = 2 * 1024 * 1024;
const RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;
const FILE: &str = "audit.json";
pub(crate) const SUDO_CONFIRMED: &str = "sudo:confirmed";
pub(crate) const SUDO_UNCONFIRMED: &str = "sudo:unconfirmed";
pub(crate) const COMMAND_UNCONFIRMED: &str = "command:unconfirmed";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum McpAuditOutcome {
    Unauthorized,
    Refused,
    StatusRead,
    ApprovedRead,
    ApprovedTransfer,
    TransferCompleted,
    TransferCancelled,
    TransferUnconfirmed,
    TransferFailed,
    EditorSaved,
    EditorNotConfirmed,
    ApprovedServiceMutation,
    ApprovedRemoteCommand,
}

impl McpAuditOutcome {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unauthorized => "拒绝未认证请求",
            Self::Refused => "拒绝请求",
            Self::StatusRead => "查看本机服务状态",
            Self::ApprovedRead => "已批准本机只读数据共享",
            Self::ApprovedTransfer => "已批准单项文件传输",
            Self::TransferCompleted => "文件传输已核实完成",
            Self::TransferCancelled => "已取消文件传输",
            Self::TransferUnconfirmed => "文件传输结果待核对",
            Self::TransferFailed => "文件传输未完成",
            Self::EditorSaved => "已核对用户保存编辑器建议",
            Self::EditorNotConfirmed => "未确认保存编辑器建议",
            Self::ApprovedServiceMutation => "已批准服务操作请求",
            Self::ApprovedRemoteCommand => "已批准远程命令请求",
        }
    }

    /// Formats the persisted outcome together with its operation so write and
    /// recycle records are never presented as read-only requests.
    pub fn label_for(self, operation: Option<Operation>) -> &'static str {
        match (self, operation) {
            (Self::Refused, Some(Operation::ServiceControl)) => "拒绝服务操作请求",
            (Self::Refused, Some(Operation::SshExec)) => "拒绝远程命令请求",
            (Self::Refused, Some(Operation::SftpRecycle)) => "拒绝文件回收请求",
            (Self::Refused, Some(Operation::SftpUpload | Operation::SftpDownload)) => {
                "拒绝文件传输请求"
            }
            (Self::Refused, Some(_)) => "拒绝只读请求",
            (Self::Refused, None) => "拒绝请求",
            (Self::ApprovedRead, Some(Operation::SftpRecycle)) => "已批准文件回收请求",
            _ => self.label(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct McpAuditRecord {
    pub timestamp_ms: u64,
    pub outcome: McpAuditOutcome,
    pub operation: Option<Operation>,
    #[serde(default)]
    pub parameter_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<McpAuditExecution>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct McpAuditExecution {
    pub intent: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
}

impl McpAuditExecution {
    pub(super) fn new(intent: &str, command: &str) -> Self {
        Self {
            intent: audit_text(intent),
            command: audit_text(command),
            exit_code: None,
        }
    }
}

fn audit_text(value: &str) -> String {
    use myshelltool_core::redact::{redact_command, redact_output};
    let lower = value.to_ascii_lowercase();
    const HIDDEN: &str = "含敏感信息，已隐藏";
    // Withhold credential-bearing text whose value may span shell tokens or lines.
    if ["private key", "authorization:", "bearer ", "cookie", "password", "passwd",
        "token", "secret", "credential", "api_key", "api-key", "apikey", "ghp_", "gho_",
        "github_pat_", "sshpass", "identified", "口令", "密码", "令牌", "私钥"]
        .iter()
        .any(|marker| lower.contains(marker))
        || value.split_whitespace().any(|word| {
            word.contains("://") && word.split_once("://").is_some_and(|(_, rest)| {
                rest.split('/').next().is_some_and(|authority| authority.contains('@'))
            })
        })
    {
        return HIDDEN.into();
    }
    if redact_command(value) != value
        || redact_output(value) != value.strip_suffix('\n').unwrap_or(value)
    {
        // Do not leave fragments of a partially recognized credential in the record.
        return HIDDEN.into();
    }
    value.into()
}

#[cfg(test)]
#[test]
fn execution_audit_keeps_readable_text_and_withholds_credential_values() {
    let ordinary = McpAuditExecution::new("检查服务", "systemctl status demo.service");
    assert_eq!(ordinary.intent, "检查服务");
    assert_eq!(ordinary.command, "systemctl status demo.service");
    let multiline = "printf '%s\\n' 'line 1'\nprintf '%s\\n' 'line 2'\n\n";
    assert_eq!(McpAuditExecution::new("检查输出", multiline).command, multiline);
    for credential in [
        r#"curl -H "Authorization: Bearer SYNTHETIC_VALUE" https://example.invalid"#,
        r#"curl -H 'Cookie: session=SYNTHETIC_VALUE' https://example.invalid"#,
        r#"curl -u 'staff:SYNTHETIC_VALUE' https://example.invalid"#,
        "curl https://fixture:SYNTHETIC_VALUE@example.invalid",
        "sshpass -p SYNTHETIC_VALUE ssh fixture.invalid",
        "tool --password=SYNTHETIC_VALUE",
    ] {
        let execution = McpAuditExecution::new("核对本次操作", credential);
        assert!(!execution.command.contains("SYNTHETIC_VALUE"));
    }
}

impl McpAuditRecord {
    pub fn outcome_label(&self) -> &'static str {
        if let Some(note) = self
            .parameter_summary
            .as_deref()
            .and_then(|text| text.strip_prefix("agent:"))
        {
            return match note.rsplit(':').next() {
                Some("auto_approved") => "按策略自动允许",
                Some("approved") => "用户已确认",
                Some("completed" | "done" | "success") => "已完成",
                Some("unconfirmed") => "结果待核对",
                Some("cancelled") => "已取消",
                Some("refused" | "denied") => "已拒绝",
                Some("failed" | "not_completed") => "未完成",
                _ => "后台任务记录",
            };
        }
        if self.outcome == McpAuditOutcome::ApprovedRemoteCommand
            && self.operation == Some(Operation::SshExec)
            && self.parameter_summary.as_deref() == Some(COMMAND_UNCONFIRMED)
        {
            return "已批准远程命令，结果待核对";
        }
        if self.outcome == McpAuditOutcome::ApprovedServiceMutation
            && self.operation == Some(Operation::ServiceControl)
        {
            match self.parameter_summary.as_deref() {
                Some(SUDO_CONFIRMED) => return "已核实 sudo 服务操作",
                Some(SUDO_UNCONFIRMED) => return "已批准 sudo 服务操作，结果待核对",
                _ => {}
            }
        }
        self.outcome.label_for(self.operation)
    }
}

struct State {
    saved: VecDeque<McpAuditRecord>,
    saved_bytes: Option<Vec<u8>>,
    last_unauthorized: Option<McpAuditRecord>,
    issue: Option<&'static str>,
}

pub(super) struct Audit {
    path: Option<PathBuf>,
    state: Mutex<State>,
    stop: CancellationToken,
}

impl Audit {
    pub(super) fn new(directory: &Path, stop: CancellationToken) -> Self {
        let path = directory.join(FILE);
        let read = read_bounded(&path, MAX_BYTES)
            .and_then(|bytes| decode(bytes.as_deref()).map(|entries| (entries, bytes)));
        let (saved, saved_bytes, issue) = match read {
            Ok((entries, bytes)) => (entries, bytes, None),
            Err(_) => (
                VecDeque::new(),
                None,
                Some("审计历史不可读，原始文件已保留。"),
            ),
        };
        Self {
            path: Some(path),
            stop,
            state: Mutex::new(State {
                saved,
                saved_bytes,
                last_unauthorized: None,
                issue,
            }),
        }
    }

    #[cfg(all(windows, debug_assertions, feature = "mcp-native-acceptance"))]
    pub(super) fn in_memory(stop: CancellationToken) -> Self {
        Self {
            path: None,
            stop,
            state: Mutex::new(State {
                saved: VecDeque::new(),
                saved_bytes: None,
                last_unauthorized: None,
                issue: None,
            }),
        }
    }

    pub(super) fn record(&self, outcome: McpAuditOutcome) {
        let _ = self.record_operation(outcome, None);
    }

    pub(super) fn record_operation(
        &self,
        outcome: McpAuditOutcome,
        operation: Option<Operation>,
    ) -> bool {
        self.record_operation_with_summary(outcome, operation, None, None)
    }

    pub(super) fn record_operation_with_summary(
        &self,
        outcome: McpAuditOutcome,
        operation: Option<Operation>,
        parameter_summary: Option<String>,
        execution: Option<McpAuditExecution>,
    ) -> bool {
        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|time| u64::try_from(time.as_millis()).ok())
            .unwrap_or_default();
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if self.stop.is_cancelled() {
            return false;
        }
        let event = McpAuditRecord {
            timestamp_ms,
            outcome,
            operation,
            parameter_summary,
            execution,
        };
        if outcome == McpAuditOutcome::Unauthorized {
            // Unauthenticated clients cannot churn disk writes or displace
            // persisted approvals.
            state.last_unauthorized = Some(event);
            return true;
        }
        if state.issue.is_some() {
            return false;
        }
        let mut next = state.saved.clone();
        next.retain(|entry| {
            timestamp_ms
                .checked_sub(entry.timestamp_ms)
                .is_none_or(|age| age <= RETENTION_MS)
        });
        next.push_back(event);
        while next.len() > MAX_AUDIT {
            next.pop_front();
        }
        if let Some(path) = &self.path {
            let result = bounded_history(&mut next).map_err(|_| ()).and_then(|bytes| {
                verify_entry(path, false).map_err(|_| ())?;
                write_atomic(path, &bytes).map_err(|_| ())?;
                Ok(bytes)
            });
            let Ok(bytes) = result else {
                state.issue = Some("无法保存 MCP 审计，已停止共享业务数据。");
                return false;
            };
            state.saved_bytes = Some(bytes);
        }
        state.saved = next;
        true
    }

    pub(super) fn entries(&self) -> Vec<McpAuditRecord> {
        self.state
            .lock()
            .map(|state| entries(&state))
            .unwrap_or_default()
    }

    pub(super) fn clear_confirmed(&self, reviewed: &[McpAuditRecord]) -> Result<(), String> {
        let mut state = self.state.lock().map_err(|_| "原生 MCP 审计不可用。")?;
        if self.stop.is_cancelled() || state.issue.is_some() || entries(&state) != reviewed {
            return Err("审计状态已变化或不可用。历史未清理，请重新核对。".into());
        }
        if let Some(path) = &self.path {
            let raw = read_bounded(path, MAX_BYTES).map_err(|_| "无法核对原审计文件。")?;
            if raw != state.saved_bytes {
                return Err("磁盘审计内容已变化，原文件已保留。".into());
            }
            if raw.is_some() {
                write_atomic(path, b"[]").map_err(|_| "无法清理审计，原文件已保留。")?;
                state.saved_bytes = Some(b"[]".to_vec());
            }
        }
        state.saved.clear();
        state.last_unauthorized = None;
        Ok(())
    }

    pub(super) fn issue(&self) -> Option<&'static str> {
        self.state.lock().ok().and_then(|state| state.issue)
    }

    pub(super) fn finish(&self) {
        drop(self.state.lock());
    }
}

fn bounded_history(next: &mut VecDeque<McpAuditRecord>) -> serde_json::Result<Vec<u8>> {
    let bytes = serde_json::to_vec(next)?;
    let mut length = bytes.len() as u64;
    if length <= MAX_BYTES {
        return Ok(bytes);
    }
    while length > MAX_BYTES {
        let Some(oldest) = next.pop_front() else { break };
        length = length.saturating_sub(serde_json::to_vec(&oldest)?.len() as u64 + 1);
    }
    serde_json::to_vec(next)
}

fn entries(state: &State) -> Vec<McpAuditRecord> {
    let mut entries: Vec<_> = state
        .saved
        .iter()
        .cloned()
        .chain(state.last_unauthorized.clone())
        .collect();
    entries.sort_by_key(|event| std::cmp::Reverse(event.timestamp_ms));
    entries
}

fn decode(bytes: Option<&[u8]>) -> Result<VecDeque<McpAuditRecord>, String> {
    let Some(bytes) = bytes else {
        return Ok(VecDeque::new());
    };
    let result = serde_json::from_slice::<VecDeque<McpAuditRecord>>(bytes)
        .map_err(|_| "原生 MCP 审计损坏。")?;
    if result.len() > MAX_AUDIT
        || result
            .iter()
            .any(|event| event.outcome == McpAuditOutcome::Unauthorized)
    {
        return Err("原生 MCP 审计损坏。".into());
    }
    Ok(result)
}

pub async fn history(profile: PathBuf) -> Result<Vec<McpAuditRecord>, String> {
    tokio::task::spawn_blocking(move || {
        let directory = profile.join("mcp-secrets");
        verify_directory(&directory)?;
        let bytes = read_bounded(&directory.join(FILE), MAX_BYTES)?;
        let entries = decode(bytes.as_deref())?;
        Ok(entries.into_iter().rev().collect())
    })
    .await
    .map_err(|_| "读取 MCP 审计历史已中断。")?
}

/// Exports only already-redacted fixed-schema records to a user-selected new
/// file. Existing local files are never replaced.
pub async fn export(path: PathBuf, records: Vec<McpAuditRecord>) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        let parent = path.parent().ok_or("审计导出路径无效。")?;
        if !path.is_absolute()
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            return Err("请选择新的 JSON 审计文件。".into());
        }
        verify_directory(parent)?;
        let bytes = serde_json::to_vec_pretty(&records).map_err(|_| "无法编码审计记录。")?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|_| "无法建立审计导出文件，已有文件未修改。")?;
        let written = file.write_all(&bytes).and_then(|_| file.sync_all());
        drop(file);
        if written.is_err() {
            let _ = fs::remove_file(path);
            return Err("写入审计导出文件失败。".into());
        }
        Ok(())
    })
    .await
    .map_err(|_| "审计导出中断。")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_label_for_distinguishes_mutations_and_reads() {
        assert_eq!(
            McpAuditOutcome::Refused.label_for(Some(Operation::ServiceControl)),
            "拒绝服务操作请求"
        );
        assert_eq!(
            McpAuditOutcome::Refused.label_for(Some(Operation::SftpRecycle)),
            "拒绝文件回收请求"
        );
        assert_eq!(
            McpAuditOutcome::ApprovedRead.label_for(Some(Operation::SftpRecycle)),
            "已批准文件回收请求"
        );
        assert_eq!(
            McpAuditOutcome::Refused.label_for(Some(Operation::SftpUpload)),
            "拒绝文件传输请求"
        );
        assert_eq!(
            McpAuditOutcome::Refused.label_for(Some(Operation::ProcessList)),
            "拒绝只读请求"
        );
        assert_eq!(McpAuditOutcome::Refused.label_for(None), "拒绝请求");
    }
}
