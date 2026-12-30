use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde_json::{Map, Value};
use tokio::sync::oneshot;

use super::{McpScopeAsset, McpScopeState, McpScopeStore, scope, transfers};
use crate::transport::{JournalQuery, ProcessListQuery, ProcessSort, ServiceAction};

const APPROVAL_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_COMMAND_BYTES: usize = 4096;
const MAX_INTENT_BYTES: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    ListAssets,
    SelectAsset,
    ListSessions,
    #[serde(rename = "resource_monitor_snapshot", alias = "monitor_snapshot")]
    MonitorSnapshot,
    SystemStatus,
    DiskUsage,
    ProcessList,
    ServiceStatus,
    JournalQuery,
    PortListen,
    ServiceControl,
    SshExec,
    TunnelList,
    SftpList,
    FileSearch,
    #[serde(rename = "sftp_read_file", alias = "sftp_read")]
    SftpRead,
    SftpRecycle,
    SftpUpload,
    SftpDownload,
    SessionsResource,
    ScopeResource,
    HostKeyResource,
    DiagnosePrompt,
    SecurityPrompt,
    DiskPrompt,
}

impl Operation {
    pub(super) const ALL: [Self; 17] = [
        Self::ListAssets,
        Self::SelectAsset,
        Self::ListSessions,
        Self::MonitorSnapshot,
        Self::SystemStatus,
        Self::DiskUsage,
        Self::ProcessList,
        Self::ServiceStatus,
        Self::JournalQuery,
        Self::PortListen,
        Self::ServiceControl,
        Self::SshExec,
        Self::TunnelList,
        Self::SftpList,
        Self::FileSearch,
        Self::SftpRead,
        Self::SftpRecycle,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::ListAssets => "list_assets",
            Self::SelectAsset => "select_asset",
            Self::ListSessions => "list_sessions",
            Self::MonitorSnapshot => "resource_monitor_snapshot",
            Self::SystemStatus => "system_status",
            Self::DiskUsage => "disk_usage",
            Self::ProcessList => "process_list",
            Self::ServiceStatus => "service_status",
            Self::JournalQuery => "journal_query",
            Self::PortListen => "port_listen",
            Self::ServiceControl => "service_control",
            Self::SshExec => "ssh_exec",
            Self::TunnelList => "tunnel_list",
            Self::SftpList => "sftp_list",
            Self::FileSearch => "file_search",
            Self::SftpRead => "sftp_read_file",
            Self::SftpRecycle => "sftp_recycle",
            Self::SftpUpload => "sftp_upload",
            Self::SftpDownload => "sftp_download",
            Self::SessionsResource => "sessions",
            Self::ScopeResource => "mcp-scope",
            Self::HostKeyResource => "known-hosts",
            Self::DiagnosePrompt => "diagnose_server",
            Self::SecurityPrompt => "audit_security",
            Self::DiskPrompt => "cleanup_disk",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ListAssets => "列出已授权的资产及连接状态",
            Self::SelectAsset => "核对已授权的资产标识",
            Self::ListSessions => "查看当前已连接的会话摘要",
            Self::MonitorSnapshot => "读取当前会话最近一次资源采样",
            Self::SystemStatus => "读取当前会话已采集的 CPU、内存和速率",
            Self::DiskUsage => "读取用户已采集的当前目录容量",
            Self::ProcessList => "读取当前会话远端进程列表",
            Self::ServiceStatus => "读取指定服务的只读状态",
            Self::JournalQuery => "查询当前会话的 systemd 日志",
            Self::PortListen => "查询当前会话的监听端口",
            Self::ServiceControl => "执行明确批准的服务操作并核对结果",
            Self::SshExec => "在已授权的 SSH 资产上执行 Shell 命令并返回退出码、stdout 和 stderr",
            Self::TunnelList => "查看当前会话隧道的类型、监听端口和状态",
            Self::SftpList => "列出当前远程目录已加载的文件名和大小",
            Self::FileSearch => "在已选目录快照中按名称、大小和时间筛选",
            Self::SftpRead => "共享已选定的远程普通文本预览",
            Self::SftpRecycle => "将快照中已选定的单项移入同目录回收项，目录会连同整个子树移动",
            Self::SftpUpload => "上传本机已选定的单个文本文件",
            Self::SftpDownload => "下载远端已选定的单个文本文件",
            Self::SessionsResource => "共享当前已连接的会话元数据",
            Self::ScopeResource => "查看当前面板设置的只读授权范围",
            Self::HostKeyResource => "查看此会话已校验的服务器公钥指纹",
            Self::DiagnosePrompt => "取得此会话的只读健康排查提示",
            Self::SecurityPrompt => "取得此会话的连接安全设置核对提示",
            Self::DiskPrompt => "取得此会话的只读磁盘容量排查提示",
        }
    }

    pub(super) fn schema(self) -> Value {
        use serde_json::json;
        let asset = json!({"type":"string","description":"list_assets 返回的本次范围内资产 ID"});
        match self {
            Self::SelectAsset
            | Self::MonitorSnapshot
            | Self::SystemStatus
            | Self::DiskUsage
            | Self::ProcessList
            | Self::ServiceStatus => {
                if self == Self::ServiceStatus {
                    return json!({"type":"object","properties":{"asset_id":asset,"service":{"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z0-9_.:@-]+$"}},"required":["asset_id","service"],"additionalProperties":false});
                }
                if self == Self::ProcessList {
                    return json!({"type":"object","properties":{
                        "asset_id":asset,
                        "sortBy":{"type":"string","enum":["cpu","mem"]},
                        "limit":{"type":"integer","minimum":1,"maximum":200}
                    },"required":["asset_id"],"additionalProperties":false});
                }
                json!({"type":"object","properties":{"asset_id":asset},"required":["asset_id"],"additionalProperties":false})
            }
            Self::JournalQuery => json!({"type":"object","properties":{
                "asset_id":asset,"unit":{"type":"string","maxLength":128,"pattern":"^[A-Za-z0-9_.:@-]+$"},
                "since":{"type":"string","maxLength":64},"until":{"type":"string","maxLength":64},
                "grep":{"type":"string","minLength":1,"maxLength":256},"limit":{"type":"integer","minimum":1,"maximum":200}
            },"required":["asset_id"],"additionalProperties":false}),
            Self::PortListen => {
                json!({"type":"object","properties":{"asset_id":asset,"tcpOnly":{"type":"boolean"}},"required":["asset_id"],"additionalProperties":false})
            }
            Self::ServiceControl => {
                json!({"type":"object","properties":{"asset_id":asset,"service":{"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z0-9_.:@][A-Za-z0-9_.:@-]*[.]service$"},"action":{"type":"string","enum":["start","stop","restart","reload"]}},"required":["asset_id","service","action"],"additionalProperties":false})
            }
            Self::SshExec => json!({"type":"object","properties":{
                "asset_id":asset,
                "sudo":{"type":"boolean","description":"请求按本机资产策略提权。command 只写程序和简单参数，无需 sudo 前缀。禁止传入密码。"},
                "command":{"type":"string","minLength":1,"maxLength":MAX_COMMAND_BYTES,"description":"待审批的原始 Shell 命令，最多 4096 个 UTF-8 字节"},
                "intent":{"type":"string","minLength":1,"maxLength":MAX_INTENT_BYTES,"description":"说明本次执行的目的，供本机用户审阅"}
            },"required":["asset_id","command","intent"],"additionalProperties":false}),
            Self::SftpList => json!({"type":"object","properties":{
                "asset_id":asset,"path":{"type":"string","description":"已由用户选定的目录规范路径。省略或传入 . 时，仅在已选目录为已核实的默认目录时有效。最多返回 128 项，略去敏感及非普通条目"}
            },"required":["asset_id"],"additionalProperties":false}),
            Self::FileSearch => super::file_search::schema(asset),
            Self::SftpRead => json!({"type":"object","properties":{
                "asset_id":asset,"path":{"type":"string","description":"已由用户选定的文件规范路径"},
                "offset":{"type":"integer","minimum":0,"description":"初次传 0。续读使用上一页返回的 UTF-8 字节偏移，限同一 MCP 会话和同一预览，每页均重新批准。"},"maxBytes":{"type":"integer","minimum":1,"maximum":4194304}
            },"required":["asset_id","path"],"additionalProperties":false}),
            Self::SftpRecycle => json!({"type":"object","properties":{
                "asset_id":asset,"path":{"type":"string","description":"sftp_list 返回的精确文件或目录路径"},
                "snapshot_generation":{"type":"integer","minimum":0,"description":"sftp_list 返回的当前目录快照代数"}
            },"required":["asset_id","path","snapshot_generation"],"additionalProperties":false}),
            Self::SftpUpload | Self::SftpDownload => json!({"type":"object","properties":{
                "asset_id":asset,"local_path":{"type":"string"},"remote_path":{"type":"string"},
                "intent":{"type":"string","maxLength":512},
                "transfer_id":{"type":"string","pattern":"^[0-9a-f]{32}$","description":"可选且不可重复。调用者生成编号后可查询或取消此请求"}
            },"required":["asset_id","local_path","remote_path","intent"],"additionalProperties":false}),
            _ => json!({"type":"object","properties":{},"additionalProperties":false}),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalPrompt {
    pub id: u64,
    pub operation: Operation,
    pub asset_id: Option<String>,
    pub path: Option<String>,
    pub offset: usize,
    pub max_bytes: usize,
    pub preview_revision: Option<u128>,
    pub snapshot_generation: Option<u64>,
    pub transfer: Option<transfers::Request>,
    pub search: Option<super::FileSearch>,
    pub process: Option<ProcessListQuery>,
    pub service: Option<String>,
    pub journal: Option<JournalQuery>,
    pub tcp_only: Option<bool>,
    pub service_action: Option<ServiceAction>,
    pub shell: Option<ShellCommand>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ShellCommand {
    pub(crate) command: String,
    pub(crate) intent: String,
    pub(crate) sudo: bool,
}

impl std::fmt::Debug for ShellCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellCommand").finish_non_exhaustive()
    }
}

impl ShellCommand {
    pub(crate) fn parse(args: &mut Map<String, Value>) -> Result<Self, &'static str> {
        let command = take_shell_text(args, "command", MAX_COMMAND_BYTES)
            .ok_or("command 必须是 1 到 4096 个 UTF-8 字节的可审阅命令。")?;
        let intent = take_shell_text(args, "intent", MAX_INTENT_BYTES)
            .ok_or("请提供可审阅的 intent，最多 512 个 UTF-8 字节。")?;
        if myshelltool_core::dangerous_commands::detect_mcp_catastrophic_command(&command).is_some()
        {
            return Err("命令命中 myshelltool 的毁灭性操作拦截规则，未执行。");
        }
        let sudo = match args.remove("sudo") {
            None => false,
            Some(Value::Bool(value)) => value,
            _ => return Err("sudo 必须是布尔值。"),
        };
        // A standalone sudo invocation uses the same policy as the structured flag.
        let words = command.split_ascii_whitespace().collect::<Vec<_>>();
        let prefixed = matches!(words.first(), Some(&"sudo" | &"/usr/bin/sudo"));
        let sudo = sudo || prefixed;
        if sudo {
            let args = &words[usize::from(prefixed)..];
            if command.contains(['\n', '\r'])
                || args.is_empty()
                || args[0].starts_with('-')
                || args.iter().any(|word| {
                    !word
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"/._-:@+".contains(&b))
                })
            {
                return Err(
                    "托管 sudo 仅支持单个程序及简单参数，请省略 sudo 选项和 Shell 表达式。",
                );
            }
        }
        Ok(Self {
            command,
            intent,
            sudo,
        })
    }

    pub(crate) fn program(&self) -> Vec<&str> {
        let mut words = self.command.split_ascii_whitespace();
        if matches!(words.clone().next(), Some("sudo" | "/usr/bin/sudo")) {
            words.next();
        }
        words.collect()
    }

    pub(crate) fn service(&self) -> Option<(ServiceAction, &str)> {
        let words = self.program();
        let ["systemctl" | "/usr/bin/systemctl", action, unit] = words.as_slice() else {
            return None;
        };
        let action = match *action {
            "start" => ServiceAction::Start,
            "stop" => ServiceAction::Stop,
            "restart" => ServiceAction::Restart,
            "reload" => ServiceAction::Reload,
            _ => return None,
        };
        crate::transport::service_control_command(unit, action).ok()?;
        Some((action, *unit))
    }
}

fn take_shell_text(args: &mut Map<String, Value>, key: &str, max_bytes: usize) -> Option<String> {
    let Value::String(value) = args.remove(key)? else {
        return None;
    };
    if value.trim().is_empty()
        || value.len() > max_bytes
        || value
            .chars()
            .any(|ch| !matches!(ch, '\n' | '\t') && super::unsafe_display_char(ch))
    {
        return None;
    }
    Some(value)
}

type Decision = Result<Value, &'static str>;

pub(super) struct Approved {
    pub(super) value: Value,
    stamp: ScopeStamp,
    route: AgentRoute,
}

#[derive(Clone, Default)]
enum AgentRoute {
    #[default]
    Gui,
    List,
    Asset(String),
}

type AgentSources = Vec<(String, Option<McpScopeAsset>)>;

impl AgentRoute {
    fn check(&self, state: &State, revision: u64, policy: &McpScopeState) -> bool {
        if matches!(self, Self::Gui) {
            return false;
        }
        let Some((bound, sources)) = &state.agents else {
            return false;
        };
        if revision != *bound
            || matches!(policy, McpScopeState::Invalid)
            || matches!(policy, McpScopeState::Configured(scope) if scope.deny_all)
        {
            return false;
        }
        match self {
            Self::List => scope::allows_list(policy, sources),
            Self::Asset(id) => sources.iter().any(|source| {
                source.0 == *id && scope::allows(policy, Some(source), Some(id), false)
            }),
            _ => false,
        }
    }
}

struct Pending {
    prompt: ApprovalPrompt,
    route: AgentRoute,
    claimed: bool,
    cancellation: tokio_util::sync::CancellationToken,
    remote_approval: Option<RemoteApproval>,
    respond: oneshot::Sender<Decision>,
}

/// Request-local evidence that the GUI claimed a remote action. It is
/// shared with the MCP handler so a timeout or revocation can still be audited.
#[derive(Clone, Default)]
pub(super) struct RemoteApproval(Arc<AtomicBool>);

#[derive(Default)]
struct State {
    #[cfg(feature = "desktop")]
    bridge: Option<super::agent::Bridge>,
    next_id: u64,
    epoch: u64,
    pending: Option<Pending>,
    agents: Option<(u64, AgentSources)>,
    require_grant: bool,
    source_ready: bool,
    pages: super::pages::Leases,
    source: Option<(String, Option<McpScopeAsset>)>,
    authorized: Option<(u64, bool, bool)>,
}

impl State {
    fn session_grant(&self, revision: u64) -> Option<&(String, Option<McpScopeAsset>)> {
        let asset = self.source.as_ref()?.1.as_ref()?;
        let (bound, sources) = self.agents.as_ref()?;
        if *bound != revision {
            return None;
        }
        sources.iter().find(|(_, candidate)| {
            candidate
                .as_ref()
                .is_some_and(|saved| saved.same_asset(asset))
        })
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct ScopeStamp(pub(super) u64, u64);

type ScopeBinding = (McpScopeStore, Arc<dyn Fn() + Send + Sync>);

#[derive(Clone, Default)]
pub struct ApprovalChannel(
    Arc<Mutex<State>>,
    Arc<transfers::Jobs>,
    Arc<super::editor_write::Broker>,
    Arc<Mutex<Option<ScopeBinding>>>,
);

impl ApprovalChannel {
    #[cfg(feature = "desktop")]
    pub(crate) fn set_bridge(&self, bridge: super::agent::Bridge) {
        if let Ok(mut state) = self.0.lock() {
            state.bridge = Some(bridge);
        }
    }

    #[cfg(feature = "desktop")]
    pub(super) fn bridge(&self) -> Option<super::agent::Bridge> {
        self.0.lock().ok()?.bridge.clone()
    }

    #[cfg(feature = "desktop")]
    pub(super) fn agent_revision(&self, id: &str, local: bool) -> Option<u64> {
        self.with_policy(|revision, policy, state| {
            if (!local || scope::local_files_allowed(policy))
                && AgentRoute::Asset(id.to_owned()).check(state, revision, policy)
            {
                Ok(revision)
            } else {
                Err(scope::DENIED)
            }
        })
        .ok()
    }

    pub fn with_scope(store: McpScopeStore) -> Self {
        let channel = Self::default();
        let _ = channel.bind_scope(store);
        channel
    }

    pub(super) fn bind_scope(&self, store: McpScopeStore) -> Result<(), &'static str> {
        let mut binding = self.3.lock().map_err(|_| scope::DENIED)?;
        if let Some((current, _)) = binding.as_ref() {
            return current
                .same_profile(&store)
                .then_some(())
                .ok_or(scope::DENIED);
        }
        let state = Arc::downgrade(&self.0);
        let transfers = Arc::downgrade(&self.1);
        let suggestions = Arc::downgrade(&self.2);
        let revoke: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let (Some(state), Some(transfers), Some(suggestions)) =
                (state.upgrade(), transfers.upgrade(), suggestions.upgrade())
                && let Ok(mut state) = state.lock()
            {
                invalidate(&mut state, &transfers, &suggestions);
            }
        });
        store.register(Arc::downgrade(&revoke));
        *binding = Some((store, revoke));
        Ok(())
    }

    pub(super) fn scope_store(&self) -> Option<McpScopeStore> {
        self.3.lock().ok()?.as_ref().map(|(store, _)| store.clone())
    }

    #[cfg(any(feature = "desktop", test))]
    pub(crate) fn set_agents(
        &self,
        revision: u64,
        sources: Vec<(String, McpScopeAsset)>,
        allow_empty_list: bool,
    ) {
        if let Ok(mut state) = self.0.lock() {
            if sources.is_empty()
                && match &state.agents {
                    None => !allow_empty_list,
                    Some((bound, current)) => {
                        allow_empty_list && *bound == revision && current.is_empty()
                    }
                }
            {
                return;
            }
            let same = state.agents.as_ref().is_some_and(|(bound, previous)| {
                *bound == revision
                    && previous.len() == sources.len()
                    && previous.iter().all(|(id, old)| {
                        sources.iter().any(|(new_id, candidate)| {
                            id == new_id
                                && old.as_ref().is_some_and(|old| old.same_asset(candidate))
                        })
                    })
            });
            if !same {
                invalidate(&mut state, &self.1, &self.2);
            }
            state.agents = (allow_empty_list || !sources.is_empty()).then(|| {
                (
                    revision,
                    sources
                        .into_iter()
                        .map(|(id, asset)| (id, Some(asset)))
                        .collect(),
                )
            });
        }
    }

    #[cfg(any(feature = "desktop", test))]
    pub(crate) fn agent_allowed(&self, requested: Option<&str>) -> bool {
        self.with_policy(|revision, policy, state| {
            let route = requested.map_or(AgentRoute::List, |id| AgentRoute::Asset(id.to_owned()));
            Ok(route.check(state, revision, policy))
        })
        .unwrap_or(false)
    }

    pub fn set_scope_source(&self, session: Option<&str>, asset: Option<McpScopeAsset>) {
        if let Ok(mut guard) = self.0.lock() {
            invalidate(&mut guard, &self.1, &self.2);
            guard.source_ready = session.is_some();
            guard.source = session.map(|id| (id.to_owned(), asset));
        }
    }

    pub fn scope_allows(&self, requested: Option<&str>, local_files: bool) -> bool {
        self.with_policy(|revision, policy, state| {
            self.authorize(state, revision, policy, requested, local_files)
                .map(|_| ())
        })
        .is_ok()
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn scope_preview_allows(&self, requested: Option<&str>, local_files: bool) -> bool {
        let snapshot = self.scope_store().map(|store| store.current());
        let policy = snapshot
            .as_ref()
            .map_or(&McpScopeState::Missing, |s| &s.state);
        self.0.lock().is_ok_and(|state| {
            state.source_ready
                && snapshot.as_ref().is_none_or(|s| {
                    s.all_assets != Some(false) || state.session_grant(s.revision()).is_some()
                })
                && scope::matches_session(policy, state.source.as_ref(), requested)
                && policy.permits_preview(
                    state.source.as_ref().and_then(|(_, asset)| asset.as_ref()),
                    local_files,
                )
        })
    }

    pub(super) fn refresh_scope(&self) {
        let _ = self.with_policy(|revision, policy, state| {
            self.check_source(state, revision, policy);
            Ok(())
        });
    }

    pub(super) fn ingress_stamp(&self) -> Option<ScopeStamp> {
        // Capture the in-process version at ingress. Every business handler
        // then refreshes the disk before allowing work against this stamp.
        let store = self.3.lock().ok()?.as_ref().map(|(store, _)| store.clone());
        let revision = store.as_ref().map_or(0, |store| store.current().revision());
        let state = self.0.lock().ok()?;
        Some(ScopeStamp(revision, state.epoch))
    }

    fn with_policy<T>(
        &self,
        apply: impl FnOnce(u64, &McpScopeState, &mut State) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let store = self
            .3
            .lock()
            .map_err(|_| scope::DENIED)?
            .as_ref()
            .map(|(store, _)| store.clone());
        let locked = |revision, policy: &McpScopeState, mode| {
            let mut state = self.0.lock().map_err(|_| "本机审批渠道不可用。")?;
            state.require_grant = mode == Some(false);
            apply(revision, policy, &mut state)
        };
        if let Some(store) = store {
            store.checked(locked)
        } else {
            locked(0, &McpScopeState::Missing, None)
        }
    }

    fn check_source(
        &self,
        state: &mut State,
        revision: u64,
        policy: &McpScopeState,
    ) -> (bool, bool) {
        let read = state.source_ready
            && (!state.require_grant
                || state
                    .session_grant(revision)
                    .is_some_and(|source| scope::allows(policy, Some(source), None, false)))
            && scope::allows(policy, state.source.as_ref(), None, false);
        let local = read && scope::local_files_allowed(policy);
        if let Some((previous_revision, previous_read, previous_local)) = state.authorized
            && (previous_revision != revision || previous_read != read || previous_local != local)
        {
            invalidate(state, &self.1, &self.2);
        }
        state.authorized = Some((revision, read, local));
        (read, local)
    }

    fn authorize(
        &self,
        state: &mut State,
        revision: u64,
        policy: &McpScopeState,
        requested: Option<&str>,
        local_files: bool,
    ) -> Result<ScopeStamp, &'static str> {
        let (read, local) = self.check_source(state, revision, policy);
        if !read
            || (local_files && !local)
            || requested.is_some_and(|id| {
                state
                    .source
                    .as_ref()
                    .is_some_and(|(current, _)| id != current)
            })
            || !scope::matches_session(policy, state.source.as_ref(), requested)
        {
            return Err(scope::DENIED);
        }
        Ok(ScopeStamp(revision, state.epoch))
    }

    pub(super) fn scoped<T>(
        &self,
        requested: Option<&str>,
        local_files: bool,
        expected: Option<ScopeStamp>,
        run: impl FnOnce(ScopeStamp) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        self.with_policy(|revision, policy, state| {
            let current = self.authorize(state, revision, policy, requested, local_files)?;
            if expected.is_some_and(|expected| current != expected) {
                return Err(scope::DENIED);
            }
            run(current)
        })
    }

    pub(super) fn job_guard(
        &self,
        asset: String,
        local_files: bool,
        scope: ScopeStamp,
    ) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let state = Arc::downgrade(&self.0);
        let transfers = Arc::downgrade(&self.1);
        let suggestions = Arc::downgrade(&self.2);
        let binding = Arc::downgrade(&self.3);
        Arc::new(move || {
            let (Some(state), Some(transfers), Some(suggestions), Some(binding)) = (
                state.upgrade(),
                transfers.upgrade(),
                suggestions.upgrade(),
                binding.upgrade(),
            ) else {
                return false;
            };
            Self(state, transfers, suggestions, binding)
                .scoped(Some(&asset), local_files, Some(scope), |_| Ok(()))
                .is_ok()
        })
    }

    #[cfg(test)]
    pub fn arm_transfer(
        &self,
        operation: Operation,
        asset: String,
        local: String,
        remote: String,
        deadline: std::time::Instant,
    ) -> bool {
        let Some(stamp) = self.scope_stamp(&asset) else {
            return false;
        };
        self.arm_reviewed_transfer(operation, asset, local, remote, deadline, stamp)
    }

    #[cfg(any(feature = "desktop", test))]
    pub fn arm_reviewed_transfer(
        &self,
        operation: Operation,
        asset: String,
        local: String,
        remote: String,
        deadline: std::time::Instant,
        stamp: ScopeStamp,
    ) -> bool {
        self.scoped(Some(&asset.clone()), true, Some(stamp), |_| {
            Ok(self.1.arm(operation, asset, local, remote, deadline))
        })
        .unwrap_or(false)
    }

    #[cfg(test)]
    pub fn arm_editor_suggestion(&self, asset: String, path: String) -> Option<u128> {
        self.arm_reviewed_editor_suggestion(asset, path, None)
    }

    #[cfg(any(feature = "desktop", test))]
    pub(crate) fn arm_reviewed_editor_suggestion(
        &self,
        asset: String,
        path: String,
        stamp: Option<ScopeStamp>,
    ) -> Option<u128> {
        self.scoped(Some(&asset.clone()), false, stamp, |_| {
            self.2.arm(asset, path).ok_or(scope::DENIED)
        })
        .ok()
    }

    #[cfg(any(feature = "desktop", test))]
    pub fn scope_stamp(&self, asset: &str) -> Option<ScopeStamp> {
        self.scoped(Some(asset), false, None, Ok).ok()
    }

    pub fn set_source_ready(&self, ready: bool) {
        if let Ok(mut guard) = self.0.lock() {
            invalidate(&mut guard, &self.1, &self.2);
            guard.source_ready = ready;
            guard.source = None;
        }
    }

    pub fn pending(&self) -> Option<ApprovalPrompt> {
        let guard = self.0.lock().ok()?;
        let pending = guard.pending.as_ref()?;
        (!pending.claimed && !pending.respond.is_closed()).then(|| pending.prompt.clone())
    }

    #[cfg(any(feature = "desktop", test))]
    pub(crate) fn claim_diagnostic(
        &self,
        id: u64,
        using_sudo: bool,
    ) -> Option<tokio_util::sync::CancellationToken> {
        self.with_policy(|revision, policy, state| {
            let (gui_allowed, _) = self.check_source(state, revision, policy);
            let Some(request) = state.pending.as_ref().filter(|item| item.prompt.id == id) else {
                return Ok(None);
            };
            let valid = match &request.route {
                AgentRoute::Gui => gui_allowed,
                route => route.check(state, revision, policy),
            };
            if !valid {
                // A revoked source may still have a live response channel.
                // Cancel the pending request instead of waiting for a timeout.
                invalidate(state, &self.1, &self.2);
                return Ok(None);
            }
            Ok(state.pending.as_mut().and_then(|pending| {
                if pending.claimed
                    || pending.respond.is_closed()
                    || pending.cancellation.is_cancelled()
                {
                    return None;
                }
                if using_sudo
                    && pending.prompt.operation != Operation::ServiceControl
                    && !pending
                        .prompt
                        .shell
                        .as_ref()
                        .is_some_and(|shell| shell.sudo)
                {
                    return None;
                }
                if using_sudo || pending.prompt.operation == Operation::SshExec {
                    pending
                        .remote_approval
                        .as_ref()?
                        .0
                        .store(true, Ordering::Release);
                }
                pending.claimed = true;
                Some(pending.cancellation.clone())
            }))
        })
        .ok()
        .flatten()
    }

    pub(super) fn remote_was_claimed(&self, approval: &RemoteApproval) -> bool {
        // Call after the reply future resolves or is dropped. Acquiring the
        // same mutex waits for any claim already checking whether it is live.
        let _state = self.0.lock();
        approval.0.load(Ordering::Acquire)
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.0.lock() {
            invalidate(&mut guard, &self.1, &self.2);
        }
    }

    pub(crate) fn transfer_jobs(&self) -> &transfers::Jobs {
        &self.1
    }

    pub(crate) fn editor_writes(&self) -> &Arc<super::editor_write::Broker> {
        &self.2
    }

    pub(super) fn finalize(&self, decision: Approved, audit: impl FnOnce() -> bool) -> Decision {
        self.with_policy(|revision, policy, state| {
            let stamp = if matches!(decision.route, AgentRoute::Gui) {
                self.authorize(state, revision, policy, None, false)?
            } else if decision.route.check(state, revision, policy) {
                ScopeStamp(revision, state.epoch)
            } else {
                return Err(scope::DENIED);
            };
            if stamp != decision.stamp {
                return Err("本机共享范围已撤销。");
            }
            if !audit() {
                return Err("审计不可用，未共享数据。");
            }
            Ok(decision.value)
        })
    }

    pub(super) fn finalize_text_page(
        &self,
        decision: Approved,
        session: super::pages::SessionKey,
        offset: usize,
        limit: usize,
        audit: impl FnOnce() -> bool,
    ) -> Decision {
        self.with_policy(|revision, policy, state| {
            if self.authorize(state, revision, policy, None, false)? != decision.stamp {
                return Err("本机共享范围已撤销。");
            }
            let page =
                serde_json::from_value(decision.value).map_err(|_| "无法核实本次文本页面。")?;
            let text =
                state
                    .pages
                    .finish(session, offset, limit, page, std::time::Instant::now())?;
            if !audit() {
                state.pages.clear();
                return Err("审计不可用，未共享数据。");
            }
            Ok(Value::String(text))
        })
    }

    pub fn respond(&self, id: u64, decision: Decision) -> bool {
        self.with_policy(|revision, policy, guard| {
            self.check_source(guard, revision, policy);
            if guard
                .pending
                .as_ref()
                .is_none_or(|pending| pending.prompt.id != id)
            {
                return Ok(false);
            }
            Ok(guard
                .pending
                .take()
                .is_some_and(|pending| pending.respond.send(decision).is_ok()))
        })
        .unwrap_or(false)
    }

    #[cfg(test)]
    pub(super) async fn request(
        &self,
        operation: Operation,
        args: Option<Map<String, Value>>,
    ) -> Result<Approved, &'static str> {
        self.request_scoped(operation, args, None).await
    }

    pub(super) async fn request_scoped(
        &self,
        operation: Operation,
        args: Option<Map<String, Value>>,
        expected: Option<ScopeStamp>,
    ) -> Result<Approved, &'static str> {
        self.request_tracked(operation, args, expected, None).await
    }

    pub(super) async fn request_tracked(
        &self,
        operation: Operation,
        args: Option<Map<String, Value>>,
        expected: Option<ScopeStamp>,
        remote_approval: Option<&RemoteApproval>,
    ) -> Result<Approved, &'static str> {
        let mut prompt = ApprovalPrompt::parse(operation, args.unwrap_or_default())?;
        self.request_parsed(&mut prompt, None, expected, remote_approval)
            .await
    }

    pub(super) async fn request_parsed(
        &self,
        prompt: &mut ApprovalPrompt,
        page_session: Option<super::pages::SessionKey>,
        expected: Option<ScopeStamp>,
        remote_approval: Option<&RemoteApproval>,
    ) -> Result<Approved, &'static str> {
        let (respond, reply) = oneshot::channel();
        let cancellation = tokio_util::sync::CancellationToken::new();
        let _cancel_on_drop = cancellation.clone().drop_guard();
        let (stamp, route) = self.with_policy(|revision, policy, guard| {
            self.check_source(guard, revision, policy);
            let route = match &guard.agents {
                Some(_) if prompt.operation == Operation::ListAssets => AgentRoute::List,
                Some((_, sources))
                    if sources
                        .iter()
                        .any(|(id, _)| prompt.asset_id.as_ref() == Some(id)) =>
                {
                    if !matches!(
                        prompt.operation,
                        Operation::SelectAsset
                            | Operation::SshExec
                            | Operation::ServiceStatus
                            | Operation::ServiceControl
                            | Operation::ProcessList
                            | Operation::PortListen
                            | Operation::JournalQuery
                    ) {
                        return Err("该工具需要当前 GUI 会话的授权。");
                    }
                    AgentRoute::Asset(prompt.asset_id.clone().ok_or(scope::DENIED)?)
                }
                _ => AgentRoute::Gui,
            };
            let stamp = if !matches!(route, AgentRoute::Gui) {
                if !route.check(guard, revision, policy) {
                    return Err(scope::DENIED);
                }
                ScopeStamp(revision, guard.epoch)
            } else {
                if !guard.source_ready {
                    return Err("本机未选择可共享的 SSH 会话。");
                }
                if prompt.operation == Operation::SshExec
                    && !guard.source.as_ref().is_some_and(|(current, asset)| {
                        asset.is_some() && prompt.asset_id.as_deref() == Some(current.as_str())
                    })
                {
                    return Err("执行命令需要面板当前已连接的已保存资产。");
                }
                if prompt.operation == Operation::ServiceControl
                    && guard.source.as_ref().is_some_and(|(current, _)| {
                        prompt.asset_id.as_deref() != Some(current.as_str())
                    })
                {
                    return Err("资产标识与当前批准范围不符。");
                }
                let local_files = matches!(
                    prompt.operation,
                    Operation::SftpUpload | Operation::SftpDownload
                );
                self.authorize(
                    guard,
                    revision,
                    policy,
                    prompt.asset_id.as_deref(),
                    local_files,
                )?
            };
            if expected.is_some_and(|expected| expected != stamp) {
                return Err(scope::DENIED);
            }
            if prompt.operation == Operation::SftpRead
                && !page_session.is_some_and(|session| {
                    guard
                        .pages
                        .permits(session, prompt.offset, std::time::Instant::now())
                })
            {
                return Err("该会话没有有效的文本续读。请从偏移 0 重新核对。");
            }
            if prompt.operation == Operation::SftpRead && prompt.offset > 0 {
                prompt.preview_revision =
                    page_session.and_then(|session| guard.pages.expected_revision(session));
                if prompt.preview_revision.is_none() {
                    return Err("无法核实该续读的文本版本。");
                }
            }
            if guard
                .pending
                .as_ref()
                .is_some_and(|pending| !pending.respond.is_closed())
            {
                return Err("本机已有一个待处理的 MCP 审批。");
            }
            guard.next_id = guard
                .next_id
                .checked_add(1)
                .ok_or("请重启本机 MCP 服务。")?;
            prompt.id = guard.next_id;
            guard.pending = Some(Pending {
                prompt: prompt.clone(),
                route: route.clone(),
                claimed: false,
                cancellation,
                remote_approval: remote_approval.cloned(),
                respond,
            });
            Ok((stamp, route))
        })?;
        let value = tokio::time::timeout(APPROVAL_TIMEOUT, reply)
            .await
            .map_err(|_| "未在规定时间内取得本机审批。")?
            .map_err(|_| "本机审批已取消。")??;
        Ok(Approved {
            value,
            stamp,
            route,
        })
    }
}

fn invalidate(
    state: &mut State,
    transfers: &transfers::Jobs,
    suggestions: &super::editor_write::Broker,
) {
    if let Some(pending) = state.pending.take() {
        pending.cancellation.cancel();
    }
    state.pages.clear();
    state.epoch = state
        .epoch
        .checked_add(1)
        .expect("MCP approval revision overflow");
    state.authorized = None;
    transfers.revoke();
    suggestions.revoke();
}

impl ApprovalPrompt {
    pub(super) fn parse(
        operation: Operation,
        mut args: Map<String, Value>,
    ) -> Result<Self, &'static str> {
        let mut asset_id = None;
        let mut path = None;
        let mut offset = 0;
        let mut max_bytes = 256 * 1024;
        if matches!(
            operation,
            Operation::SelectAsset
                | Operation::MonitorSnapshot
                | Operation::SystemStatus
                | Operation::DiskUsage
                | Operation::ProcessList
                | Operation::ServiceStatus
                | Operation::JournalQuery
                | Operation::PortListen
                | Operation::ServiceControl
                | Operation::SshExec
                | Operation::SftpList
                | Operation::FileSearch
                | Operation::SftpRead
                | Operation::SftpRecycle
                | Operation::SftpUpload
                | Operation::SftpDownload
                | Operation::DiagnosePrompt
                | Operation::SecurityPrompt
                | Operation::DiskPrompt
        ) {
            asset_id = Some(
                args.remove("asset_id")
                    .and_then(|item| {
                        item.as_str()
                            .filter(|id| valid_asset_id(id))
                            .map(str::to_owned)
                    })
                    .ok_or("请使用 list_assets 返回的本次范围内资产标识。")?,
            );
        }
        if matches!(
            operation,
            Operation::SftpList
                | Operation::SftpRead
                | Operation::FileSearch
                | Operation::SftpRecycle
        ) && let Some(raw) = args.remove("path")
        {
            path = Some(
                raw.as_str()
                    .filter(|value| value.len() <= 1024 && !value.chars().any(char::is_control))
                    .ok_or("路径参数不合法。")?
                    .to_owned(),
            );
        }
        if operation == Operation::SftpRead {
            if path
                .as_deref()
                .is_none_or(|path| !super::shareable_path(path))
            {
                return Err("请输入本机用户已选定的非敏感文件规范路径。");
            }
            offset = number(&mut args, "offset")?.unwrap_or(0);
            max_bytes = number(&mut args, "maxBytes")?.unwrap_or(max_bytes);
            if !(1..=4 * 1024 * 1024).contains(&max_bytes) {
                return Err("文件读取字节数超出上限。");
            }
        }
        let search = if operation == Operation::FileSearch {
            if path
                .as_deref()
                .is_none_or(|path| !super::shareable_path(path))
            {
                return Err("文件搜索需要已选的非敏感目录规范路径。");
            }
            Some(super::FileSearch::parse(&mut args)?)
        } else {
            None
        };
        let process = if operation == Operation::ProcessList {
            let sort_by = match args
                .remove("sortBy")
                .and_then(|value| value.as_str().map(str::to_owned))
                .as_deref()
            {
                Some("cpu") => ProcessSort::Cpu,
                Some("mem") | None => ProcessSort::Mem,
                Some(_) => return Err("sortBy 仅支持 cpu / mem。"),
            };
            let limit = args
                .remove("limit")
                .map(|value| {
                    value
                        .as_u64()
                        .and_then(|number| usize::try_from(number).ok())
                        .ok_or("limit 需要 1 到 200 的整数。")
                })
                .transpose()?
                .unwrap_or(20);
            Some(
                ProcessListQuery::new(sort_by, limit)
                    .map_err(|_| "limit 需要 1 到 200 的整数。")?,
            )
        } else {
            None
        };
        let mut service = if operation == Operation::ServiceStatus {
            let value = args
                .remove("service")
                .and_then(|value| value.as_str().map(str::to_owned))
                .ok_or("缺少 service 参数。")?;
            crate::transport::service_status_command(&value)
                .map_err(|_| "service 参数格式无效。")?;
            Some(value)
        } else {
            None
        };
        let journal = if operation == Operation::JournalQuery {
            let unit = args
                .remove("unit")
                .map(|value| {
                    value
                        .as_str()
                        .map(str::to_owned)
                        .ok_or("unit 参数格式无效。")
                })
                .transpose()?;
            let since = args
                .remove("since")
                .map(|value| {
                    value
                        .as_str()
                        .map(str::to_owned)
                        .ok_or("since 参数格式无效。")
                })
                .transpose()?;
            let until = args
                .remove("until")
                .map(|value| {
                    value
                        .as_str()
                        .map(str::to_owned)
                        .ok_or("until 参数格式无效。")
                })
                .transpose()?;
            let grep = args
                .remove("grep")
                .map(|value| {
                    value
                        .as_str()
                        .map(str::to_owned)
                        .ok_or("grep 参数格式无效。")
                })
                .transpose()?;
            let limit = args
                .remove("limit")
                .map(|value| {
                    value
                        .as_u64()
                        .and_then(|number| usize::try_from(number).ok())
                        .ok_or("limit 参数格式无效。")
                })
                .transpose()?
                .unwrap_or(50);
            let query = JournalQuery {
                unit,
                since,
                until,
                grep,
                limit,
            };
            query
                .validate()
                .map_err(|_| "journal 查询参数无效或超出上限。")?;
            Some(query)
        } else {
            None
        };
        let tcp_only = if operation == Operation::PortListen {
            Some(
                args.remove("tcpOnly")
                    .map(|value| value.as_bool().ok_or("tcpOnly 需要布尔值。"))
                    .transpose()?
                    .unwrap_or(false),
            )
        } else {
            None
        };
        let service_action = if operation == Operation::ServiceControl {
            let raw = args
                .remove("action")
                .and_then(|value| value.as_str().map(str::to_owned))
                .ok_or("缺少服务操作。")?;
            Some(match raw.as_str() {
                "start" => ServiceAction::Start,
                "stop" => ServiceAction::Stop,
                "restart" => ServiceAction::Restart,
                "reload" => ServiceAction::Reload,
                _ => return Err("服务操作仅支持 start/stop/restart/reload。"),
            })
        } else {
            None
        };
        if operation == Operation::ServiceControl {
            let value = args
                .remove("service")
                .and_then(|value| value.as_str().map(str::to_owned))
                .ok_or("缺少 service 参数。")?;
            crate::transport::service_control_command(&value, service_action.unwrap())
                .map_err(|_| "service 参数格式无效。")?;
            service = Some(value);
        }
        let transfer = matches!(operation, Operation::SftpUpload | Operation::SftpDownload)
            .then(|| transfers::Request::parse(&mut args))
            .transpose()?;
        let shell = (operation == Operation::SshExec)
            .then(|| ShellCommand::parse(&mut args))
            .transpose()?;
        let snapshot_generation = if operation == Operation::SftpRecycle {
            Some(number(&mut args, "snapshot_generation")?.ok_or("缺少目录快照代数。")? as u64)
        } else {
            None
        };
        if !args.is_empty() {
            return Err("工具参数不匹配。");
        }
        Ok(Self {
            id: 0,
            operation,
            asset_id,
            path,
            offset,
            max_bytes,
            preview_revision: None,
            snapshot_generation,
            transfer,
            search,
            process,
            service,
            journal,
            tcp_only,
            service_action,
            shell,
        })
    }
}

pub(super) fn valid_asset_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn number(args: &mut Map<String, Value>, key: &str) -> Result<Option<usize>, &'static str> {
    args.remove(key)
        .map(|value| {
            value
                .as_u64()
                .and_then(|number| usize::try_from(number).ok())
                .ok_or("文件分页参数无效。")
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_blocks_blanket_removal_but_accepts_named_files_and_ordinary_maintenance() {
        let parse = |command: &str| {
            let mut args = serde_json::json!({"command":command,"intent":"synthetic policy test"});
            ShellCommand::parse(args.as_object_mut().unwrap())
        };
        for command in [
            "rm *",
            "rm -f ./*",
            "cd /tmp && /bin/rm -- *",
            "rm prior.txt /*",
            "rm -r /",
            "rm -rf /",
            "sudo wipefs --all /dev/synthetic",
            "redis-cli flushdb",
            "chown -R fixture /usr",
            "zpool destroy synthetic",
        ] {
            assert!(
                parse(command).unwrap_err().contains("毁灭性操作"),
                "{command}"
            );
            let mut elevated =
                serde_json::json!({"command":command,"sudo":true,"intent":"synthetic policy test"});
            assert!(
                ShellCommand::parse(elevated.as_object_mut().unwrap())
                    .unwrap_err()
                    .contains("毁灭性操作"),
                "{command}"
            );
        }
        for command in [
            "rm report.txt",
            "rm *.log",
            "rm 'prefix * suffix'",
            "printf 'rm *'",
            "atrm 42",
            "systemctl reboot",
        ] {
            assert!(parse(command).is_ok(), "{command}");
        }
    }

    #[test]
    fn recycle_requires_exact_snapshot_generation_and_path() {
        let args = serde_json::json!({
            "asset_id": "0123456789abcdef0123456789abcdef",
            "path": "/home/demo/report.txt",
            "snapshot_generation": 7
        })
        .as_object()
        .cloned();
        let prompt = ApprovalPrompt::parse(Operation::SftpRecycle, args.unwrap()).unwrap();
        assert_eq!(prompt.path.as_deref(), Some("/home/demo/report.txt"));
        assert_eq!(prompt.snapshot_generation, Some(7));
        assert!(ApprovalPrompt::parse(
            Operation::SftpRecycle,
            serde_json::json!({"asset_id":"0123456789abcdef0123456789abcdef","path":"/home/demo/report.txt"})
                .as_object()
                .cloned()
                .unwrap()
        )
        .is_err());
    }

    #[tokio::test]
    async fn revocation_after_acceptance_prevents_audit_and_delivery() {
        let channel = ApprovalChannel::default();
        channel.set_source_ready(true);
        let sender = channel.clone();
        let exchange =
            tokio::spawn(async move { sender.request(Operation::ListAssets, None).await });
        let prompt = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(prompt) = channel.pending() {
                    break prompt;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(channel.respond(prompt.id, Ok(Value::Null)));
        let decision = exchange.await.unwrap().unwrap();
        channel.set_source_ready(false);
        assert!(
            channel
                .finalize(decision, || panic!(
                    "revoked data may not be audited as delivered"
                ))
                .is_err()
        );
    }

    #[tokio::test]
    async fn sudo_claim_remains_auditable_after_request_revocation() {
        let channel = ApprovalChannel::default();
        let asset = "1234567890abcdef1234567890abcdef";
        channel.set_scope_source(Some(asset), None);
        let approval = RemoteApproval::default();
        let request = tokio::spawn({
            let channel = channel.clone();
            let approval = approval.clone();
            async move {
                let args = serde_json::json!({
                    "asset_id": asset,
                    "service": "sample.service",
                    "action": "restart",
                });
                channel
                    .request_tracked(
                        Operation::ServiceControl,
                        args.as_object().cloned(),
                        None,
                        Some(&approval),
                    )
                    .await
            }
        });
        let prompt = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(prompt) = channel.pending() {
                    break prompt;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(channel.claim_diagnostic(prompt.id + 1, true).is_none());
        assert!(!channel.remote_was_claimed(&approval));
        let cancellation = channel.claim_diagnostic(prompt.id, true).unwrap();
        channel.clear();
        assert!(request.await.unwrap().is_err());
        assert!(cancellation.is_cancelled());
        assert!(channel.remote_was_claimed(&approval));
    }

    #[tokio::test]
    async fn service_control_rejects_a_stale_asset_id_even_with_no_saved_scope_policy() {
        let channel = ApprovalChannel::default();
        let previously_active = "1234567890abcdef1234567890abcdef";
        channel.set_scope_source(Some("abcdef1234567890abcdef1234567890"), None);
        let args = serde_json::json!({
            "asset_id": previously_active,
            "service": "sample.service",
            "action": "restart",
        });
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            channel.request(Operation::ServiceControl, args.as_object().cloned()),
        )
        .await
        .expect("a stale service mutation should fail before showing an approval");
        assert_eq!(result.err(), Some("资产标识与当前批准范围不符。"));
        assert!(channel.pending().is_none());
    }

    #[test]
    fn process_list_accepts_only_fixed_sort_and_bounded_limit() {
        let asset_id = "0123456789abcdef0123456789abcdef";
        let parse = |sort, limit| {
            ApprovalPrompt::parse(
                Operation::ProcessList,
                serde_json::json!({"asset_id":asset_id,"sortBy":sort,"limit":limit})
                    .as_object()
                    .cloned()
                    .unwrap(),
            )
        };
        let prompt = parse("cpu", 20).unwrap();
        assert_eq!(prompt.process.unwrap().sort_by, ProcessSort::Cpu);
        assert!(parse("command", 20).is_err());
        assert!(parse("mem", 201).is_err());
        assert!(parse("mem", -1).is_err());
    }

    #[test]
    fn service_status_approval_accepts_only_bounded_unit_identifiers() {
        let asset_id = "0123456789abcdef0123456789abcdef";
        let parse = |service: &str| {
            ApprovalPrompt::parse(
                Operation::ServiceStatus,
                serde_json::json!({"asset_id":asset_id,"service":service})
                    .as_object()
                    .cloned()
                    .unwrap(),
            )
        };
        assert_eq!(
            parse("sshd.service").unwrap().service.as_deref(),
            Some("sshd.service")
        );
        for invalid in ["x; id", "$(id)", "a\nwhoami", ""] {
            assert!(parse(invalid).is_err());
        }
        assert!(parse(&"x".repeat(129)).is_err());
    }

    #[test]
    fn journal_and_port_queries_reject_unbounded_or_injected_arguments() {
        let asset_id = "0123456789abcdef0123456789abcdef";
        let journal = |value: serde_json::Value| {
            ApprovalPrompt::parse(Operation::JournalQuery, value.as_object().cloned().unwrap())
        };
        let valid = journal(
            serde_json::json!({"asset_id":asset_id,"unit":"sshd.service","since":"-1h","limit":20}),
        )
        .unwrap();
        assert_eq!(valid.journal.unwrap().limit, 20);
        for args in [
            serde_json::json!({"asset_id":asset_id,"since":"-1h; id"}),
            serde_json::json!({"asset_id":asset_id,"limit":201}),
            serde_json::json!({"asset_id":asset_id,"unit":"x$(id)"}),
        ] {
            assert!(journal(args).is_err());
        }
        let port = ApprovalPrompt::parse(
            Operation::PortListen,
            serde_json::json!({"asset_id":asset_id,"tcpOnly":true})
                .as_object()
                .cloned()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(port.tcp_only, Some(true));
        assert!(
            ApprovalPrompt::parse(
                Operation::PortListen,
                serde_json::json!({"asset_id":asset_id,"tcpOnly":"yes"})
                    .as_object()
                    .cloned()
                    .unwrap()
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod managed_command_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn managed_sudo_is_single_command_only_and_does_not_accept_secrets() {
        let parse = |command: &str, sudo: Value| {
            let args = json!({"command":command,"intent":"synthetic review","asset_id":"a".repeat(32),"sudo":sudo});
            ApprovalPrompt::parse(Operation::SshExec, args.as_object().unwrap().clone())
        };
        let prompt = parse("sudo systemctl restart sample.service", json!(false)).unwrap();
        let shell = prompt.shell.unwrap();
        assert!(shell.sudo);
        assert_eq!(
            shell.service(),
            Some((ServiceAction::Restart, "sample.service"))
        );
        assert!(parse("whoami", json!(true)).unwrap().shell.unwrap().sudo);
        for command in [
            "sudo",
            "sudo -S whoami",
            "whoami; uptime",
            "whoami\nuname",
            "rm -rf /",
            "whoami | cat",
            "$(whoami)",
        ] {
            assert!(parse(command, json!(true)).is_err());
        }
        assert!(parse("whoami", json!("true")).is_err());
        let args = json!({"command":"whoami","intent":"synthetic","asset_id":"a".repeat(32),"sudo":true,"sudo_password":"invalid"});
        assert!(
            ApprovalPrompt::parse(Operation::SshExec, args.as_object().unwrap().clone()).is_err()
        );
    }
}
