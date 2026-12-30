use std::{
    cell::Cell,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, AppContext, ClipboardItem, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, PromptButton, PromptLevel, Render, Role, StatefulInteractiveElement, Styled,
    Subscription, Task, Window,
    assets::IconName,
    component::{
        Sizable, WindowExt,
        button::ButtonVariants,
        dialog::DialogId,
        input::{InputEvent, InputState},
    },
    div,
    prelude::FluentBuilder,
    px,
};
use tokio::runtime::Handle;

#[cfg(all(windows, debug_assertions, feature = "mcp-native-acceptance"))]
mod acceptance;
mod agent_access;
mod agent_tasks;
pub use agent_access::AgentTarget;
mod audit_table;
mod file_transfer;
mod policy_settings;
mod scope_settings;
mod service_sudo;
pub use scope_settings::McpPolicyCatalog;

use crate::{
    auth::AcceptedHostKey,
    dialog_style::{dialog_body, workbench_dialog},
    files::{DirectoryListing, FileClient, MonitorSample, mcp_transfer as scoped_transfer},
    mcp::{self, ApprovalChannel, ApprovalPrompt, McpAuditRecord, McpInstance, Operation},
    theme::{
        ButtonCursorExt, MONO_FONT, WorkspaceTheme, pointer_button, settings_card, settings_heading,
    },
    transport::DiagnosticClient,
};

type Snapshot<T> = Rc<dyn Fn(&App) -> Option<T>>;
type TransferPair =
    Rc<dyn Fn(scoped_transfer::Direction, &App) -> Option<(scoped_transfer::Pair, FileClient)>>;
type QueueTransfer =
    Rc<dyn Fn(Arc<scoped_transfer::Plan>, Arc<mcp::transfers::Job>, &mut Window, &mut App) -> bool>;
type RecycleRemote =
    Rc<dyn Fn(&str, &str, u64, &App) -> Option<(FileClient, crate::files::EntryKind)>>;
type RegisterRemoteRecycle =
    Rc<dyn Fn(Arc<crate::files::RemoteRecycle>, &mut Window, &mut App) -> bool>;

pub struct McpSessionAccess {
    pub scope_asset: Option<mcp::McpScopeAsset>,
    pub label: String,
    pub asset: Snapshot<McpAssetMetadata>,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub is_current: Rc<dyn Fn(&App) -> bool>,
    pub verify_current: Rc<dyn Fn(&App) -> bool>,
    pub monitor: Snapshot<(MonitorSample, Option<u64>)>,
    pub diagnostic: Snapshot<DiagnosticClient>,
    pub host_key: Snapshot<McpHostKey>,
    pub tunnels: Snapshot<Vec<McpTunnel>>,
    pub disk_source: Snapshot<(FileClient, String, u64)>,
    pub directory: Snapshot<McpDirectoryPreview>,
    pub file: Snapshot<Rc<mcp::TextPreview>>,
    pub transfer_pair: TransferPair,
    pub queue_transfer: QueueTransfer,
    pub recycle_remote: RecycleRemote,
    pub register_remote_recycle: RegisterRemoteRecycle,
}

pub struct McpAssetMetadata {
    pub name: String,
    pub group: String,
    pub tags: Vec<String>,
}

pub struct McpHostKey {
    pub key: AcceptedHostKey,
    pub remembered: Option<bool>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpTunnel {
    pub id: usize,
    pub kind: &'static str,
    pub bind_addr: std::net::Ipv4Addr,
    pub local_port: u16,
    pub active: bool,
    pub error: Option<&'static str>,
}

pub struct McpDirectoryPreview {
    pub listing: DirectoryListing,
    pub is_default: bool,
    pub generation: u64,
}

struct Scope {
    source: McpSessionAccess,
    id: String,
    selected: bool,
    directory: Option<(String, u64)>,
    disk: Option<(String, u64, mcp::DiskCapacity)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpAvailability {
    Available,
    Starting,
    Checking,
    Unavailable,
}

pub struct McpPanel {
    agent_ui: agent_tasks::AgentUi,
    runtime: Handle,
    directory: PathBuf,
    dialog: Option<DialogId>,
    embedded: bool,
    quick_review: Option<u64>,
    targets: Vec<AgentTarget>,
    authorized: Vec<agent_access::Binding>,
    instance: Option<McpInstance>,
    recent: Vec<McpAuditRecord>,
    pending: Option<Task<()>>,
    refresh: Option<Task<()>>,
    error: Option<String>,
    approvals: ApprovalChannel,
    policy: scope_settings::PolicyEditor,
    mode_settings: policy_settings::ModeSettings,
    request: Option<ApprovalPrompt>,
    sudo: Option<service_sudo::SudoDraft>,
    sudo_dispatch: Option<(u64, tokio_util::sync::CancellationToken)>,
    sudo_notice: Option<&'static str>,
    file_revision: Option<u128>,
    scope: Option<Scope>,
    health: Option<bool>,
    probe: Option<Task<()>>,
    audit_search: Entity<InputState>,
    audit_view: audit_table::AuditViewState,
    _audit_filter: Subscription,
    _file_access_focus: Subscription,
    disk_task: Option<Task<()>>,
    file_access: bool,
    transfer_plan: Option<(Arc<scoped_transfer::Plan>, Instant)>,
    transfer_preparation: Option<Task<()>>,
    active_transfer: Option<(scoped_transfer::Pair, Arc<mcp::transfers::Job>)>,
    #[cfg(all(windows, debug_assertions, feature = "mcp-native-acceptance"))]
    acceptance: Option<acceptance::State>,
}

impl McpPanel {
    pub fn new(
        runtime: Handle,
        directory: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let history = runtime.spawn(mcp::audit_history(directory.clone()));
        cx.spawn(async move |view, cx| {
            let result = history.await.ok();
            let _ = view.update(cx, |view, cx| {
                if view.instance.is_none() && view.pending.is_none() {
                    match result {
                        Some(Ok(entries)) => view.recent = entries,
                        Some(Err(error)) => view.error = Some(error),
                        None => view.error = Some("无法读取审计历史。".into()),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
        let audit_search =
            cx.new(|cx| InputState::new(window, cx).placeholder("搜索意图、命令或结果"));
        let audit_filter = cx.subscribe(&audit_search, |view, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                view.audit_view.reset_page();
                cx.notify();
            }
        });
        let file_access_focus = cx.observe_window_activation(window, |panel, window, cx| {
            if !window.is_window_active() {
                panel.cancel_sudo_draft(cx);
                panel.revoke_file_access(cx);
            }
        });
        let policy = scope_settings::PolicyEditor::new(&directory, &runtime, window, cx);
        let mode_settings = policy_settings::ModeSettings::new(&directory, &runtime, cx);
        let approvals = ApprovalChannel::with_scope(policy.store.clone());
        let agent_ui = agent_tasks::AgentUi::new(directory.clone(), &approvals, window, cx);
        Self {
            agent_ui,
            runtime,
            directory,
            dialog: None,
            embedded: false,
            quick_review: None,
            targets: vec![],
            authorized: vec![],
            instance: None,
            recent: Vec::new(),
            pending: None,
            refresh: None,
            error: None,
            approvals,
            policy,
            mode_settings,
            request: None,
            sudo: None,
            sudo_dispatch: None,
            sudo_notice: None,
            file_revision: None,
            scope: None,
            health: None,
            probe: None,
            audit_search,
            audit_view: audit_table::AuditViewState::default(),
            _audit_filter: audit_filter,
            _file_access_focus: file_access_focus,
            disk_task: None,
            file_access: false,
            transfer_plan: None,
            transfer_preparation: None,
            active_transfer: None,
            #[cfg(all(windows, debug_assertions, feature = "mcp-native-acceptance"))]
            acceptance: None,
        }
    }

    pub fn is_embedded(&self) -> bool {
        self.embedded
    }

    pub fn is_presented(&self) -> bool {
        self.embedded || self.dialog.is_some()
    }

    pub fn show_embedded(&mut self, cx: &mut Context<Self>) {
        if !self.is_presented() {
            self.embedded = true;
            cx.notify();
        }
    }

    pub fn hide_embedded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.embedded {
            return;
        }
        self.embedded = false;
        self.agent_ui.reject();
        self.dismiss_approval_panel(cx);
        self.close_policy_dialog(window, cx);
        self.close_mode_settings(cx);
        if let Some(request) = self.approvals.pending() {
            let _ = self
                .approvals
                .respond(request.id, Err("已离开 MCP 设置，本次审批已取消。"));
        }
        self.request = None;
        self.file_revision = None;
        cx.notify();
    }

    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_presented() {
            return;
        }
        let panel = cx.entity();
        let id = Rc::new(Cell::new(None));
        let shown = id.clone();
        let dialog = window.open_dialog(cx, move |dialog, _, cx| {
            let state = panel.read(cx);
            // A closing dialog can still be in the render tree during its exit animation.
            let visible = !state.embedded
                && state
                    .dialog
                    .is_none_or(|active| Some(active) == shown.get());
            let confirmation = panel.clone();
            let closing = panel.clone();
            let shown = shown.clone();
            let header_panel = panel.clone();
            let theme = WorkspaceTheme::read(cx);
            workbench_dialog(dialog, px(720.), theme)
                .h(px(780.))
                .title(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(
                            if state.quick_review.is_some() {
                                "MCP 操作确认"
                            } else {
                                "MCP 本机服务"
                            },
                        ))
                        .when(visible, |header| {
                            header.child(
                                pointer_button("mcp-close-panel")
                                    .w(px(24.))
                                    .h(px(24.))
                                    .compact()
                                    .ghost()
                                    .icon(IconName::X)
                                    .accessibility_label("关闭 MCP 面板")
                                    .tooltip("关闭 MCP 面板")
                                    .on_click(move |_, window, cx| {
                                        header_panel
                                            .update(cx, |panel, cx| panel.hide_dialog(window, cx));
                                    }),
                            )
                        }),
                )
                .close_button(false)
                .overlay_closable(state.quick_review.is_none())
                .on_ok(move |_, _, cx| !confirmation.read(cx).has_local_sudo_draft())
                .on_close(move |_, _, cx| {
                    closing.update(cx, |panel, cx| {
                        if panel.dialog == shown.get() {
                            panel.dialog = None;
                            panel.refuse_quick_review();
                            panel.dismiss_approval_panel(cx);
                            panel.close_mode_settings(cx);
                        }
                    });
                })
                .children(visible.then(|| dialog_body(theme).child(panel.clone())))
        });
        id.set(Some(dialog));
        self.dialog = Some(dialog);
    }

    fn refuse_quick_review(&mut self) {
        self.agent_ui.reject();
        if let Some(id) = self.quick_review.take() {
            let _ = self.approvals.respond(id, Err("本次操作已取消。"));
            self.request = None;
            self.clear_sudo();
        }
    }

    fn hide_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.dialog.take() {
            self.refuse_quick_review();
            self.dismiss_approval_panel(cx);
            self.close_policy_dialog(window, cx);
            self.close_mode_settings(cx);
            window.close_dialog_by_id(dialog, cx);
        }
    }

    pub fn set_session(&mut self, access: Option<McpSessionAccess>, cx: &mut Context<Self>) {
        self.clear_sudo();
        self.revoke_file_access(cx);
        self.request = None;
        self.disk_task = None;
        self.scope = access.map(|source| Scope {
            source,
            id: format!("{:032x}", rand::random::<u128>()),
            selected: false,
            directory: None,
            disk: None,
        });
        self.approvals.set_scope_source(
            self.scope.as_ref().map(|scope| scope.id.as_str()),
            self.scope
                .as_ref()
                .and_then(|scope| scope.source.scope_asset.clone()),
        );
        cx.notify();
    }

    pub fn has_session_scope(&self) -> bool {
        self.scope.is_some()
    }

    pub fn availability(&self) -> McpAvailability {
        match (&self.instance, self.health) {
            (Some(_), Some(true)) => McpAvailability::Available,
            (Some(_), None) => McpAvailability::Checking,
            (Some(_), Some(false)) => McpAvailability::Unavailable,
            (None, _) if self.pending.is_some() => McpAvailability::Starting,
            (None, _) => McpAvailability::Unavailable,
        }
    }

    pub fn start_auto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start(false, window, cx);
    }

    pub fn stop_for_shutdown(&mut self, cx: &mut Context<Self>) {
        self.agent_ui.reject();
        self.pending = None;
        self.refresh = None;
        self.probe = None;
        self.approvals.clear();
        self.clear_sudo();
        self.revoke_file_access(cx);
        self.request = None;
        if let Some(scope) = &mut self.scope {
            scope.selected = false;
            scope.directory = None;
            scope.disk = None;
        }
        self.disk_task = None;
        self.health = None;
        if let Some(instance) = self.instance.take() {
            if tokio::runtime::Handle::try_current().is_err() {
                let _ = self.runtime.block_on(async {
                    let _ = tokio::time::timeout(Duration::from_secs(2), instance.stop()).await;
                });
            } else {
                drop(instance);
            }
        }
        cx.notify();
    }

    pub fn editor_scope(&self, client: FileClient) -> Option<crate::editor::McpEditorScope> {
        let scope = self.scope.as_ref()?;
        if !self.approvals.scope_allows(None, false) {
            return None;
        }
        let panel_current = scope.source.verify_current.clone();
        Some(crate::editor::McpEditorScope::new(
            self.approvals.clone(),
            scope.id.clone(),
            client,
            panel_current,
        ))
    }

    fn start(&mut self, rotate: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.instance.is_some() || self.pending.is_some() {
            return;
        }
        let directory = self.directory.clone();
        let approvals = self.approvals.clone();
        #[cfg(all(windows, debug_assertions, feature = "mcp-native-acceptance"))]
        let acceptance = self.acceptance.is_some();
        let mut work = self.runtime.spawn(async move {
            #[cfg(all(windows, debug_assertions, feature = "mcp-native-acceptance"))]
            if acceptance {
                return mcp::start_fixture_service(&directory, approvals).await;
            }
            mcp::start_with_approval(directory, rotate, Some(approvals)).await
        });
        self.error = None;
        self.pending = Some(cx.spawn_in(window, async move |this, cx| {
            let result = (&mut work).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.pending = None;
                match result {
                    Ok(Ok(instance)) => {
                        view.instance = Some(instance);
                        view.recent = view
                            .instance
                            .as_ref()
                            .map_or_else(Vec::new, McpInstance::audit);
                        view.check_health(window, cx);
                        view.poll(window, cx);
                    }
                    Ok(Err(error)) => view.error = Some(error),
                    Err(_) => view.error = Some("MCP 启动任务未完成。".into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.agent_ui.reject();
        let Some(instance) = self.instance.take() else {
            return;
        };
        self.approvals.clear();
        self.clear_sudo();
        self.revoke_file_access(cx);
        self.request = None;
        if let Some(scope) = &mut self.scope {
            scope.selected = false;
            scope.directory = None;
            scope.disk = None;
        }
        self.disk_task = None;
        self.health = None;
        self.probe = None;
        self.refresh = None;
        let work = self.runtime.spawn(instance.stop());
        self.pending = Some(cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |view, cx| {
                view.pending = None;
                if let Ok(records) = result {
                    view.recent = records;
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(600))
                    .await;
                let next = this.update_in(cx, |view, window, cx| {
                    view.recheck_file_transfer(cx);
                    if view.agent_ui.refresh() {
                        cx.notify();
                    }
                    let Some(instance) = view.instance.as_ref() else {
                        return false;
                    };
                    if !instance.is_running() {
                        view.instance = None;
                        view.approvals.clear();
                        view.clear_sudo();
                        view.request = None;
                        view.error = Some("MCP 服务已停止。".into());
                        view.health = None;
                        cx.notify();
                        return false;
                    }
                    let records = instance.audit();
                    let issue = instance.audit_issue().map(str::to_owned);
                    let mut request = view.approvals.pending();
                    if let Some(prompt) = &request
                        && view.auto_answer(prompt, window, cx)
                    {
                        request = None;
                    }
                    if view
                        .quick_review
                        .is_some_and(|id| request.as_ref().is_none_or(|prompt| prompt.id != id))
                        && view.sudo_dispatch.is_none()
                    {
                        view.quick_review = None;
                        if let Some(dialog) = view.dialog.take() {
                            window.close_dialog_by_id(dialog, cx);
                        }
                    }
                    if let Some(prompt) = &request
                        && !view.is_presented()
                    {
                        view.quick_review = Some(prompt.id);
                        view.show(window, cx);
                    }
                    if let Some(id) = view.sudo.as_ref().map(|draft| draft.id)
                        && request.as_ref().is_none_or(|prompt| {
                            prompt.id != id
                                || !view.can_enter_sudo(prompt)
                                || !prompt
                                    .asset_id
                                    .as_deref()
                                    .is_some_and(|id| view.diagnostic_allowed(id, cx))
                        })
                    {
                        view.clear_sudo();
                        let _ = view.approvals.respond(id, Err("本次 sudo 审批已取消。"));
                        cx.notify();
                    }
                    if view.request != request {
                        view.file_revision = request
                            .as_ref()
                            .filter(|prompt| prompt.operation == Operation::SftpRead)
                            .and(view.scope.as_ref())
                            .and_then(|scope| (scope.source.file)(cx))
                            .map(|preview| preview.revision());
                    }
                    let changed = view.recent != records
                        || view.request != request
                        || issue
                            .as_ref()
                            .is_some_and(|error| Some(error) != view.error.as_ref());
                    view.recent = records;
                    view.request = request;
                    if issue.is_some() {
                        view.error = issue;
                    }
                    if changed {
                        cx.notify();
                    }
                    true
                });
                if !matches!(next, Ok(true)) {
                    break;
                }
            }
        }));
    }

    fn check_health(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(instance) = &self.instance else {
            return;
        };
        if self.probe.is_some() {
            return;
        }
        let request = self.runtime.spawn(instance.health_probe());
        self.probe = Some(cx.spawn_in(window, async move |view, cx| {
            let result = request.await.unwrap_or(false);
            let _ = view.update(cx, |view, cx| {
                view.probe = None;
                if view.instance.is_some() {
                    view.health = Some(result);
                }
                cx.notify();
            });
        }));
    }

    fn export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending.is_some() {
            return;
        }
        let choose = cx.prompt_for_new_path(&self.directory, Some("mcp-audit.json"));
        let records = self.recent.clone();
        let runtime = self.runtime.clone();
        self.pending = Some(cx.spawn_in(window, async move |view, cx| {
            let error = match choose.await {
                Ok(Ok(Some(path))) => runtime
                    .spawn(mcp::export_audit(path, records))
                    .await
                    .unwrap_or_else(|_| Err("审计导出任务已结束。".into()))
                    .err(),
                Ok(Ok(None)) => None,
                _ => Some("无法选择审计导出文件。".to_owned()),
            };
            let _ = view.update(cx, |view, cx| {
                view.pending = None;
                view.error = error;
                cx.notify();
            });
        }));
    }

    fn choose_directory(&mut self, cx: &mut Context<Self>) {
        self.approvals.clear();
        self.clear_sudo();
        self.request = None;
        if let Some(scope) = self.scope.as_mut().filter(|scope| {
            (scope.source.verify_current)(cx) && self.approvals.scope_allows(None, false)
        }) {
            scope.directory =
                (scope.source.directory)(cx).map(|source| (source.listing.path, source.generation));
        }
        cx.notify();
    }

    fn sample_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.disk_task.is_some() {
            return;
        }
        let Some(scope) = self.scope.as_mut().filter(|scope| {
            (scope.source.verify_current)(cx) && self.approvals.scope_allows(None, false)
        }) else {
            return;
        };
        let Some((client, path, generation)) = (scope.source.disk_source)(cx) else {
            return;
        };
        let scope_id = scope.id.clone();
        scope.disk = None;
        self.approvals.clear();
        self.clear_sudo();
        self.request = None;
        let requested = path.clone();
        let work = tokio_util::task::AbortOnDropHandle::new(
            self.runtime
                .spawn(async move { client.sample_mcp_disk_capacity(&requested).await }),
        );
        self.disk_task = Some(cx.spawn_in(window, async move |owner, cx| {
            let result = work.await;
            let _ = owner.update(cx, |panel, cx| {
                panel.disk_task = None;
                let Some(scope) = panel.scope.as_mut().filter(|scope| {
                    scope.id == scope_id
                        && (scope.source.verify_current)(cx)
                        && panel.approvals.scope_allows(None, false)
                }) else {
                    return;
                };
                if !(scope.source.disk_source)(cx)
                    .is_some_and(|(_, current, revision)| current == path && revision == generation)
                {
                    panel.error = Some("原生文件目录已变化，未保留容量样本。".into());
                } else {
                    match result {
                        Ok(Ok(sample)) => {
                            scope.disk = Some((path, generation, sample));
                            panel.error = None;
                        }
                        Ok(Err(error)) => panel.error = Some(error.to_string()),
                        Err(_) => panel.error = Some("容量采集已中断。".into()),
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn clear_audit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(service) = self.instance.as_ref() else {
            return;
        };
        if self.pending.is_some() || self.recent.is_empty() || service.audit_issue().is_some() {
            return;
        }
        let reviewed = self.recent.clone();
        let reviewed_count = reviewed.len();
        let clear = service.clear_audit_confirmed(reviewed);
        let message = format!(
            "清理本机全部 {reviewed_count} 条脱敏审计记录。清理包含搜索未显示的记录，已导出的文件不受影响。"
        );
        let reply = window.prompt(
            PromptLevel::Warning,
            "确认清理本机 MCP 审计？",
            Some(&message),
            &[
                PromptButton::Cancel("取消".into()),
                PromptButton::Other("清理已核对记录".into()),
            ],
            cx,
        );
        let runtime = self.runtime.clone();
        self.pending = Some(cx.spawn_in(window, async move |owner, cx| {
            let result = if matches!(reply.await, Ok(1)) {
                Some(
                    runtime
                        .spawn(clear)
                        .await
                        .unwrap_or_else(|_| Err("清理任务已中断。".into())),
                )
            } else {
                None
            };
            let _ = owner.update(cx, |panel, cx| {
                panel.pending = None;
                if let Some(result) = result {
                    panel.error = result.err();
                    if let Some(service) = &panel.instance {
                        panel.recent = service.audit();
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn answer(&mut self, id: u64, approved: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = self.sudo.as_ref() {
            if draft.id != id || approved {
                return;
            }
            self.clear_sudo();
            cx.notify();
        }
        let Some(prompt) = self.approvals.pending().filter(|prompt| prompt.id == id) else {
            return;
        };
        if matches!(
            prompt.operation,
            Operation::SftpUpload | Operation::SftpDownload
        ) {
            self.answer_file_transfer(prompt, approved, window, cx);
            return;
        }
        if prompt.operation == Operation::SftpRecycle {
            self.answer_recycle(prompt, approved, window, cx);
            return;
        }

        if matches!(
            prompt.operation,
            Operation::ProcessList
                | Operation::ServiceStatus
                | Operation::JournalQuery
                | Operation::PortListen
                | Operation::ServiceControl
                | Operation::SshExec
        ) {
            self.answer_diagnostic(prompt, approved, None, window, cx);
            return;
        }
        let response = if approved {
            self.scope
                .as_ref()
                .filter(|scope| (scope.source.verify_current)(cx))
                .filter(|_| {
                    self.approvals
                        .scope_allows(prompt.asset_id.as_deref(), false)
                })
                .ok_or("没有可共享的活动 SSH 会话。")
                .and_then(|scope| share(scope, &prompt, self.file_revision, cx))
        } else {
            Err("用户拒绝本机数据共享。")
        };
        let selected = prompt.operation == Operation::SelectAsset && response.is_ok();
        if self.approvals.respond(id, response)
            && selected
            && let Some(scope) = &mut self.scope
        {
            scope.selected = true;
        }
        self.request = None;
        cx.notify();
    }

    fn answer_diagnostic(
        &mut self,
        prompt: ApprovalPrompt,
        approved: bool,
        sudo_password: Option<zeroize::Zeroizing<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let using_sudo = sudo_password.is_some();
        let policy = self.sudo_policy(&prompt);
        let prepared = (|| {
            if !approved {
                return Err("用户拒绝本次远程操作。");
            }
            let saved_service = prompt
                .asset_id
                .as_deref()
                .and_then(|id| self.agent_target(id))
                .is_some_and(|(_, policy)| policy == mcp::SudoPolicy::Saved);
            if using_sudo
                && !saved_service
                && (!window.is_window_active() || !self.can_enter_sudo(&prompt))
            {
                return Err("当前请求不具备 sudo 审批条件。");
            }
            if let Some(shell) = &prompt.shell
                && shell.sudo
            {
                match policy {
                    Some(mcp::SudoPolicy::Once | mcp::SudoPolicy::Saved)
                        if using_sudo && shell.service().is_some() => {}
                    Some(mcp::SudoPolicy::Passwordless | mcp::SudoPolicy::Server)
                        if !using_sudo => {}
                    _ => return Err("当前资产不允许此次 sudo 操作。"),
                }
            }
            let id = prompt.asset_id.as_deref().ok_or("缺少资产标识。")?;
            let agent = self.agent_target(id).is_some();
            if !agent
                && prompt.operation == Operation::SshExec
                && self
                    .scope
                    .as_ref()
                    .is_none_or(|scope| scope.source.scope_asset.is_none())
            {
                return Err("执行命令需要已保存资产。");
            }
            Ok((id.to_owned(), self.diagnostic_source(id, cx)?, agent))
        })();
        self.request = None;
        let (scope_id, source, agent) = match prepared {
            Ok(value) => value,
            Err(message) => {
                if using_sudo {
                    self.sudo_notice = Some(message);
                }
                let _ = self.approvals.respond(prompt.id, Err(message));
                cx.notify();
                return;
            }
        };
        let Some(cancellation) = self.approvals.claim_diagnostic(prompt.id, using_sudo) else {
            cx.notify();
            return;
        };
        if using_sudo {
            self.sudo_notice = None;
            self.sudo_dispatch = Some((prompt.id, cancellation.clone()));
        }
        let operation = prompt.operation;
        let service = prompt.service.clone();
        let journal = prompt.journal.clone();
        let tcp_only = prompt.tcp_only;
        let service_action = prompt.service_action;
        let shell = prompt.shell.clone();
        let process = prompt.process.clone();
        let approvals = self.approvals.clone();
        let runtime = self.runtime.clone();
        cx.spawn_in(window, async move |panel, cx| {
            let task_approvals = approvals.clone();
            let task_scope = scope_id.clone();
            let result = runtime
                .spawn(async move {
                    let execute = async {
                        let permitted = || if agent {task_approvals.agent_allowed(Some(&task_scope))} else {task_approvals.scope_allows(Some(&task_scope), false)};
                        if !permitted() { return Err("当前远程操作审批范围已失效。".into()); }
                        let client=source.open(&cancellation).await?;
                        if !permitted() || cancellation.is_cancelled(){return Err("SSH 建连后授权已失效。".into());}
                        if operation==Operation::ProcessList {
                            let result=client.process_list(process.ok_or("进程诊断参数缺失。")?).await?;
                            return serde_json::to_value(result).map_err(|_|"进程诊断结果编码失败。".to_owned());
                        }
                        if operation == Operation::SshExec {
                            let shell = shell.ok_or("command 参数缺失。")?;
                            let command = if shell.sudo {
                                if let Some(password)=sudo_password {
                                    let (action,unit)=shell.service().ok_or("sudo 仅允许指定服务操作。")?;
                                    let status=client.service_control_with_sudo(unit,action,password).await?;
                                    return Ok(serde_json::json!({"exit_code":0,"stdout":status,"stderr":"","verifiedService":true}));
                                }
                                let args=shell.program().join(" ");
                                let flags=match policy{
                                    Some(mcp::SudoPolicy::Passwordless)=>"-k -n",
                                    Some(mcp::SudoPolicy::Server)=>"-n",
                                    _=>return Err("未授权非交互 sudo。".into()),
                                };
                                format!("/usr/bin/sudo {flags} -- {args}")
                            } else {shell.command};
                            let output = client
                                .approved_shell(command, cancellation.clone())
                                .await?;
                            return serde_json::to_value(output)
                                .map_err(|_| "命令结果编码失败。".to_owned());
                        }
                        let result = match operation {
                            Operation::ServiceStatus => {
                                client
                                    .service_status(service.as_deref().ok_or("service 参数缺失。")?)
                                    .await
                            }
                            Operation::JournalQuery => {
                                client
                                    .journal_query(journal.as_ref().ok_or("journal 参数缺失。")?)
                                    .await
                            }
                            Operation::PortListen => {
                                client.port_listen(tcp_only.unwrap_or(false)).await
                            }
                            Operation::ServiceControl => {
                                let service = service.as_deref().ok_or("service 参数缺失。")?;
                                let action = service_action.ok_or("服务操作缺失。")?;
                                match sudo_password {
                                    Some(password) => {
                                        client
                                            .service_control_with_sudo(service, action, password)
                                            .await
                                    }
                                    None => client.service_control(service, action).await,
                                }
                            }
                            _ => return Err("诊断操作类型无效。".into()),
                        }?;
                        Ok(serde_json::json!({"tool":operation.name(),"result":result}))
                    };
                    tokio::select! {
                        biased;
                        _ = cancellation.cancelled() => Err("MCP 请求已取消。".into()),
                        result = execute => result,
                    }
                })
                .await;
            let response = panel
                .update(cx, |panel, cx| {
                    let finishing_sudo = panel
                        .sudo_dispatch
                        .as_ref()
                        .is_some_and(|(id, _)| *id == prompt.id);
                    if finishing_sudo {
                        panel.sudo_dispatch = None;
                    }
                    let valid = panel.diagnostic_allowed(&scope_id,cx)
                        && (!using_sudo || panel.can_enter_sudo(&prompt)
                            || (policy == Some(mcp::SudoPolicy::Saved)
                                && panel.agent_target(&scope_id).is_some_and(|(_, mode)| mode == mcp::SudoPolicy::Saved)));
                    if !valid {
                        if finishing_sudo {
                            panel.sudo_notice = Some(
                                "当前会话或共享范围已变化。远端操作可能已经执行，请查看服务当前状态。",
                            );
                        }
                        return Err("当前会话或共享范围已变化，未返回查询结果。".to_owned());
                    }
                    if finishing_sudo {
                        panel.sudo_notice = match &result {
                            Ok(Ok(_)) => None,
                            Ok(Err(error)) if error == crate::transport::SUDO_LOGGING_UNSAFE => {
                                Some(crate::transport::SUDO_LOGGING_UNSAFE)
                            }
                            _ => Some("未能核实 sudo 服务操作结果。请查看服务当前状态。"),
                        };
                    }
                    match result {
                        Ok(Ok(value)) => Ok(value),
                        Ok(Err(error)) => Err(error),
                        Err(_) => Err("远程诊断查询任务已中断。".to_owned()),
                    }
                })
                .unwrap_or_else(|_| Err("原生 MCP 面板已关闭。".to_owned()));
            let _ = approvals.respond(
                prompt.id,
                response.map_err(|error| {
                    if operation==Operation::ProcessList { classify_process_error(&error) } else if operation == Operation::SshExec {
                        "未能核实远程命令的执行结果。"
                    } else if operation == Operation::ServiceControl {
                        "未能核实服务操作及状态查询结果。请先查看服务当前状态。"
                    } else if error.contains("超过") {
                        "远程诊断输出超过上限，未共享结果。"
                    } else {
                        "远程诊断失败或结果无法核实。"
                    }
                }),
            );
            let _ = panel.update(cx, |_, cx| cx.notify());
        })
        .detach();
        cx.notify();
    }

    fn answer_recycle(
        &mut self,
        prompt: ApprovalPrompt,
        approved: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = (|| {
            if !approved {
                return Err("用户拒绝本次远程回收操作。");
            }
            let scope = self.scope.as_ref().ok_or("请求不属于当前会话范围。")?;
            if !(scope.source.verify_current)(cx) || !self.approvals.scope_allows(None, false) {
                return Err("当前会话或目录许可已失效。");
            }
            if prompt.asset_id.as_deref() != Some(scope.id.as_str()) {
                return Err("资产标识与当前批准范围不符。");
            }
            let path = prompt.path.as_deref().ok_or("缺少回收路径。")?;
            let generation = prompt.snapshot_generation.ok_or("缺少目录快照代数。")?;
            let directory = scope
                .directory
                .as_ref()
                .ok_or("缺少已选目录快照。")?
                .0
                .as_str();
            let (client, kind) = (scope.source.recycle_remote)(directory, path, generation, cx)
                .ok_or("快照条目已变化，请重新加载目录后再试。")?;
            Ok((
                scope.source.register_remote_recycle.clone(),
                client,
                path.to_owned(),
                kind,
                generation,
            ))
        })();
        self.request = None;
        let (register, client, path, kind, generation) = match result {
            Ok(result) => result,
            Err(message) => {
                self.approvals.respond(prompt.id, Err(message));
                cx.notify();
                return;
            }
        };
        let approvals = self.approvals.clone();
        let runtime = self.runtime.clone();
        let restore_client = client.clone();
        let recycle_path = path.clone();
        cx.spawn_in(window, async move |panel, cx| {
            let moved = runtime
                .spawn(async move { client.recycle_entry(&recycle_path, kind).await })
                .await;
            let response = match moved {
                Ok(Ok(receipt)) => {
                    let receipt = Arc::new(receipt);
                    let restore_receipt = receipt.clone();
                    let registered = panel
                        .update_in(cx, |_, window, cx| register(receipt, window, cx))
                        .unwrap_or(false);
                    if registered {
                        mcp::recycle_completion(true, true, &path, kind, generation)
                    } else {
                        match runtime
                            .spawn(
                                async move { restore_client.restore_entry(&restore_receipt).await },
                            )
                            .await
                        {
                            Ok(Ok(())) => {
                                mcp::recycle_completion(false, true, &path, kind, generation)
                            }
                            _ => mcp::recycle_completion(false, false, &path, kind, generation),
                        }
                    }
                }
                Ok(Err(_)) => Err("远程回收未完成，请刷新目录核对原路径及回收项。"),
                Err(_) => Err("远程回收任务已中断，请刷新目录核对结果。"),
            };
            let _ = approvals.respond(prompt.id, response);
            let _ = panel.update(cx, |_, cx| cx.notify());
        })
        .detach();
        cx.notify();
    }

    #[cfg(all(windows, debug_assertions, feature = "mcp-native-acceptance"))]
    fn configuration_is_copyable(&self) -> bool {
        self.acceptance.is_none()
    }

    #[cfg(not(all(windows, debug_assertions, feature = "mcp-native-acceptance")))]
    fn configuration_is_copyable(&self) -> bool {
        true
    }
}

impl Drop for McpPanel {
    fn drop(&mut self) {
        self.approvals.clear();
    }
}

fn share(
    scope: &Scope,
    prompt: &ApprovalPrompt,
    file_revision: Option<u128>,
    cx: &App,
) -> Result<serde_json::Value, &'static str> {
    use serde_json::json;

    let metadata = &scope.source;
    let asset_snapshot = (metadata.asset)(cx);
    // File reads already require a matching snapshot explicitly selected in
    // this GUI session. Quick connections can use the same opaque scope ID
    // exposed by the sessions resource without creating a saved asset.
    let file_snapshot = matches!(
        prompt.operation,
        Operation::SftpList | Operation::SftpRead | Operation::FileSearch
    );
    if let Some(id) = &prompt.asset_id
        && (id != &scope.id || (!file_snapshot && asset_snapshot.is_none()))
    {
        return Err("资产标识与当前批准范围不符。");
    }
    match prompt.operation {
        Operation::ListAssets => {
            let asset = asset_snapshot.as_ref().map(|asset| json!({
                "id": scope.id, "name": safe_label(&asset.name),
                "host": safe_label(&metadata.host), "port": metadata.port,
                "username": safe_label(&metadata.username), "group": safe_label(&asset.group),
                "status": "Connected", "tags": asset.tags.iter().take(64).map(|tag| safe_label(tag)).collect::<Vec<_>>()
            }));
            let groups = asset_snapshot
                .as_ref()
                .map(|asset| safe_label(&asset.group))
                .filter(|group| !group.is_empty())
                .into_iter()
                .collect::<Vec<_>>();
            Ok(
                json!({"source":"local", "count":usize::from(asset.is_some()),
                "assets":asset.into_iter().collect::<Vec<_>>(), "groups":groups,
                "scopeApplied":true, "scopeNote":"仅当前已连接并经用户此次批准的资产。"}),
            )
        }
        Operation::SelectAsset => Ok(json!({"assetId":scope.id,"selected":true})),
        Operation::ListSessions => Ok(json!(format!(
            "当前活动 SSH 会话列表（共 1 个）：\n- session_id: {}",
            scope.id
        ))),
        Operation::SessionsResource => Ok(json!({
            "count":1,"sessions":[{"session_id":scope.id,"host":safe_label(&metadata.host),
                "port":metadata.port,"username":safe_label(&metadata.username)}],
            "note":"仅当前 GUI 连接会话。已授权资产可使用 ssh_exec。"
        })),
        Operation::ScopeResource => Ok(json!({
            "allowedGroups": [], "allowedTags": [], "deniedAssetIds": [],
            "allowLocalFs": false, "denyAll": true, "nativeApprovalRequired": true,
            "nativeScope":"current-connected-session",
            "nativeAssetId":asset_snapshot.as_ref().map(|_| &scope.id),
            "directorySelected":scope.directory.as_ref().is_some_and(|(path, generation)| {
                (scope.source.disk_source)(cx).is_some_and(|(_, current, revision)| current == *path && revision == *generation)
            }),
            "fileSearchAvailable":scope.directory.as_ref().is_some_and(|(path, generation)| {
                (scope.source.directory)(cx).is_some_and(|snapshot| snapshot.listing.path == *path && snapshot.generation == *generation)
            }),
            "fileSearchRecursive":false,
            "fileSelected":(scope.source.file)(cx).is_some(),
            "diskSampleAvailable":scope.disk.as_ref().is_some_and(|(path, generation, _)| {
                (scope.source.disk_source)(cx).is_some_and(|(_, current, revision)| current == *path && revision == *generation)
            }),
            "policyNote":"denyAll 表示不授予旧版的后台或远程执行权限。人工批准的单文件传输使用独立的一次性授权。"
        })),
        Operation::MonitorSnapshot | Operation::SystemStatus => {
            let (sample, sampled_at) =
                (scope.source.monitor)(cx).ok_or("当前会话没有正在采样的资源快照。")?;
            Ok(json!({
                "asset_id":scope.id,"source":"gui-latest-sftp-sample",
                "sampledAtMs":sampled_at,
                "cpuUsage":sample.cpu_usage,"cpuCores":sample.cpu_cores,
                "memTotal":sample.mem_total,"memUsed":sample.mem_used,
                "netRxBytesPerSec":sample.net_rx_bytes_per_sec,"netTxBytesPerSec":sample.net_tx_bytes_per_sec,
                "diskReadBytesPerSec":sample.disk_read_bytes_per_sec,"diskWriteBytesPerSec":sample.disk_write_bytes_per_sec,
                "unavailable":["uptime","loadAverage","topProcesses","serviceStatus"],
            }))
        }
        Operation::DiskUsage => {
            let (path, generation, sample) = scope
                .disk
                .as_ref()
                .ok_or("请在 MCP 面板手动采集当前远端目录容量。")?;
            if !(scope.source.disk_source)(cx)
                .is_some_and(|(_, current, revision)| &current == path && revision == *generation)
            {
                return Err("远端目录已变化，请在面板重新采集容量。");
            }
            Ok(json!({"asset_id":scope.id,
                "source":"gui-sftp-statvfs","capacity":sample,"scope":"selected-directory-filesystem",
                "note":"容量只代表已选目录所在文件系统，不代表其他挂载点或整个服务器。"}))
        }
        Operation::TunnelList => {
            let tunnels = (scope.source.tunnels)(cx).ok_or("当前会话的隧道状态不可用。")?;
            Ok(json!({"count":tunnels.len(),"tunnels":tunnels,
                "source":"current-gui-session","observedAtMs":mcp::observed_now(),
                "note":"只列当前会话在原生客户端中的隧道，目标地址与原始错误已略去。"}))
        }
        Operation::HostKeyResource => {
            let identity =
                (scope.source.host_key)(cx).ok_or("当前 SSH 会话无可核实的握手公钥。")?;
            Ok(
                json!({"hosts":[{"host":safe_label(&metadata.host),"port":metadata.port,
                "key_type":identity.key.algorithm,"fingerprint":identity.key.fingerprint,
                "rememberedAtHandshake":identity.remembered}], "source":"verified-current-ssh-handshake",
                "observedAtMs":mcp::observed_now()}),
            )
        }
        Operation::DiagnosePrompt | Operation::SecurityPrompt | Operation::DiskPrompt => {
            Ok(serde_json::Value::Null)
        }
        Operation::SftpList | Operation::FileSearch => {
            let (selected, generation) = scope
                .directory
                .as_ref()
                .ok_or("请在面板选定要共享的远程目录。")?;
            let source = (scope.source.directory)(cx)
                .filter(|source| {
                    &source.listing.path == selected && source.generation == *generation
                })
                .ok_or("远程目录已变化，请在面板重新选定。")?;
            let matches = match prompt.path.as_deref() {
                None | Some("" | ".") => {
                    prompt.operation == Operation::SftpList && source.is_default
                }
                Some(path) => path == selected,
            };
            if !matches {
                return Err("请求路径与本机已选定的目录不一致。");
            }
            if prompt.operation == Operation::FileSearch {
                return prompt
                    .search
                    .as_ref()
                    .ok_or("文件搜索缺少已审核的过滤条件。")?
                    .filter(
                        &source.listing,
                        mcp::observed_now().map(|millis| millis / 1000),
                    );
            }
            Ok(mcp::listing::snapshot(&source.listing))
        }
        Operation::SftpRead => {
            let file =
                (scope.source.file)(cx).ok_or("请在原生文件面板预览并选定单个可共享文本。")?;
            if Some(file.revision()) != file_revision
                || prompt
                    .preview_revision
                    .is_some_and(|revision| revision != file.revision())
            {
                return Err("已选文本预览发生变化，请重新发起请求。");
            }
            if Some(file.path()) != prompt.path.as_deref() {
                return Err("请求路径与本机已选定的文本预览不一致。");
            }
            file.approved_page(prompt.offset, prompt.max_bytes)
        }
        Operation::SftpUpload | Operation::SftpDownload => Err("文件传输需要单独核对来源和目标。"),
        Operation::ProcessList
        | Operation::ServiceStatus
        | Operation::JournalQuery
        | Operation::PortListen
        | Operation::ServiceControl
        | Operation::SshExec => Err("远程操作需要独立执行流程。"),
        Operation::SftpRecycle => {
            let (selected, generation) = scope
                .directory
                .as_ref()
                .ok_or("请在面板选定要共享的远程目录。")?;
            let source = (scope.source.directory)(cx)
                .filter(|source| {
                    &source.listing.path == selected && source.generation == *generation
                })
                .ok_or("远程目录已变化，请在面板重新选定。")?;
            if prompt.snapshot_generation != Some(*generation)
                || prompt.path.as_deref().is_none_or(|path| {
                    !source
                        .listing
                        .entries
                        .iter()
                        .any(|entry| entry.path == path)
                })
            {
                return Err("请求路径与本机已选定的目录快照不一致。");
            }
            let entry = source
                .listing
                .entries
                .iter()
                .find(|entry| Some(entry.path.as_str()) == prompt.path.as_deref())
                .ok_or("快照条目已不存在。")?;
            if !matches!(
                entry.kind,
                crate::files::EntryKind::File | crate::files::EntryKind::Directory
            ) || !mcp::shareable_path(&entry.path)
            {
                return Err("仅允许快照中的普通文件或目录。");
            }
            Ok(
                json!({"path":entry.path,"kind":if entry.kind == crate::files::EntryKind::Directory {"directory"} else {"file"},"snapshotGeneration":generation}),
            )
        }
    }
}
fn safe_label(value: &str) -> String {
    let printable: String = value
        .chars()
        .filter(|value| !mcp::unsafe_display_char(*value))
        .take(256)
        .collect();
    myshelltool_core::redact::redact_output(&printable)
}

fn classify_process_error(error: &str) -> &'static str {
    if error.contains("超过") {
        "进程诊断输出超过上限，未共享结果。"
    } else if error.contains("无法执行") || error.contains("ps 形态") {
        "远端缺少可用的 ps 进程查询命令，未共享结果。"
    } else if error.contains("列数") || error.contains("列无效") || error.contains("UTF-8") {
        "进程诊断返回格式无法核对，未共享结果。"
    } else if error.contains("超时") {
        "进程诊断超时，未共享结果。"
    } else if error.contains("断开") || error.contains("中断") {
        "SSH 会话已结束，未共享进程诊断结果。"
    } else {
        "进程诊断失败，未共享结果。"
    }
}

impl Render for McpPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let running = self.instance.is_some();
        let pending = self.pending.is_some();
        #[cfg(all(windows, debug_assertions, feature = "mcp-native-acceptance"))]
        let acceptance = self.acceptance_view(cx);
        #[cfg(not(all(windows, debug_assertions, feature = "mcp-native-acceptance")))]
        let acceptance = None::<gpui_kit::AnyElement>;
        let copy_configuration = self.configuration_is_copyable();
        let (status, status_color) = if running {
            ("MCP 服务已启动", theme.success)
        } else {
            ("MCP 服务未启动", theme.muted)
        };
        div()
            .id("native-mcp-panel")
            .w_full()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_3()
            .when(!self.embedded, |panel| {
                panel
                    .role(Role::Region)
                    .aria_label("MCP 面板内容")
                    .max_h((window.viewport_size().height - px(160.)).clamp(px(120.), px(660.)))
                    .pr_1()
                    .overflow_y_scroll()
            })
            .bg(theme.panel)
            .text_color(theme.text)
            .text_size(px(13.))
            // Keep active approval prompts above configuration and audit
            // sections so action buttons remain visible in default-sized windows.
            .children(self.render_agent_review(cx))
            .children(self.request.as_ref().map(|prompt| {
                let id = prompt.id;
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border_strong)
                    .bg(theme.panel_alt)
                    .p_3()
                    .child(
                        div()
                            .id("mcp-approval-operation")
                            .role(Role::Status)
                            .aria_label(prompt.operation.label())
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(prompt.operation.label()),
                    )
                    .children(
                        matches!(prompt.operation, Operation::SftpList | Operation::SftpRead | Operation::FileSearch | Operation::SftpRecycle).then(
                            || {
                                div()
                                    .text_color(theme.muted)
                                    .child(if prompt.operation == Operation::SftpRecycle {
                                        "仅允许当前目录快照中的单项。目录会连同整个子树移入同目录回收项，路径或快照变化会拒绝。"
                                    } else {
                                        "仅发送面板显示的已选来源，路径不匹配会拒绝。"
                                    })
                            },
                        ),
                    )
                    .children(prompt.asset_id.as_deref().and_then(|id|self.agent_target(id)).filter(|_|prompt.shell.is_none() && !self.can_enter_sudo(prompt)).and_then(|_|self.target_label(prompt)))
                    .children(prompt.search.as_ref().map(|search| {
                        let details = format!(
                            "目录 {} · 名称 {} · 大小条件 {} · 修改时间条件 {} · 最多 {} 项",
                            safe_label(prompt.path.as_deref().unwrap_or_default()),
                            search.name.as_deref().map(safe_label).unwrap_or_else(|| "不限".into()),
                            search.min_size_mb.map(|size| size.to_string()).unwrap_or_else(|| "不限".into()),
                            search.mtime_days.map(|days| days.to_string()).unwrap_or_else(|| "不限".into()),
                            search.limit,
                        );
                        div().id("mcp-search-details").role(Role::Status).aria_label(details.clone()).child(details)
                    }))
                    .children(prompt.process.as_ref().map(|query| {
                        let detail = format!(
                            "排序 {} · 最多 {} 个进程 · 仅查询当前会话",
                            match query.sort_by {
                                crate::transport::ProcessSort::Cpu => "CPU 占用",
                                crate::transport::ProcessSort::Mem => "内存占用",
                            },
                            query.limit,
                        );
                        div().id("mcp-process-list-details").role(Role::Status).aria_label(detail.clone()).child(detail)
                    }))
                    .children(prompt.service.as_ref().filter(|_| prompt.operation == Operation::ServiceStatus).map(|service| {
                        let detail = format!("只读查询服务状态 · 服务单元 {} · 不执行启停或重启", safe_label(service));
                        div().id("mcp-service-status-details").role(Role::Status).aria_label(detail.clone()).child(detail)
                    }))
                    .children(prompt.service_action.zip(prompt.service.as_ref()).map(|(action, service)| {
                        let detail = format!("将对服务单元 {} 执行 {}，随后查询活动状态", service, action.as_str());
                        div().id("mcp-service-control-details").role(Role::Status).aria_label(detail.clone()).child(detail)
                    }))
                    .children(prompt.shell.as_ref().zip(self.target_label(prompt)).map(|(shell, target)| {
                        let intent = format!("用途 · {}", shell.intent);
                        div()
                            .id("mcp-ssh-exec-details")
                            .flex().flex_col().gap_2().min_w_0()
                            .child(div().id("mcp-ssh-exec-target").role(Role::Status).aria_label(target.clone()).child(target))
                            .children(shell.sudo.then(||div().font_weight(FontWeight::SEMIBOLD).text_color(theme.danger).child(match self.sudo_policy(prompt){
                                Some(mcp::SudoPolicy::Server)=>"sudo · 仅使用服务器认可的有效授权",
                                Some(mcp::SudoPolicy::Passwordless)=>"sudo · 仅允许免密执行",
                                _=>"sudo · 仅本次服务操作",
                            })))
                            .child(div().id("mcp-ssh-exec-intent").role(Role::Status).aria_label(intent.clone()).child(intent))
                            .child(
                                div().id("mcp-ssh-exec-command").p_2().bg(theme.control).rounded(px(6.)).w_full().max_h(px(132.))
                                    .overflow_x_scroll().overflow_y_scroll()
                                    .role(Role::Status).aria_label(shell.command.clone())
                                    .font_family(MONO_FONT).whitespace_nowrap()
                                    .child(shell.command.clone()),
                            )
                    }))
                    .children(self.render_sudo_review(prompt, cx))
                    .children(prompt.journal.as_ref().map(|query| {
                        let detail = format!("读取 systemd journal · unit {} · since {} · until {} · 固定文本筛选 {} · 最多 {} 行", query.unit.as_deref().unwrap_or("全部"), query.since.as_deref().unwrap_or("默认"), query.until.as_deref().unwrap_or("默认"), query.grep.as_deref().map(safe_label).unwrap_or_else(|| "无".into()), query.limit);
                        div().id("mcp-journal-details").role(Role::Status).aria_label(detail.clone()).child(detail)
                    }))
                    .children(prompt.tcp_only.map(|tcp| {
                        let detail = if tcp { "查询当前会话 TCP 监听端口" } else { "查询当前会话 TCP 和 UDP 监听端口" };
                        div().id("mcp-port-listen-details").role(Role::Status).aria_label(detail).child(detail)
                    }))
                    .children((prompt.operation == Operation::SftpRead).then(|| {
                        let detail = format!("文件 {} · 字节偏移 {} · 本页最多 {} 字节", safe_label(prompt.path.as_deref().unwrap_or_default()), prompt.offset, prompt.max_bytes);
                        div().id("mcp-read-page-details").role(Role::Status).aria_label(detail.clone()).child(detail)
                    }))
                    .children((prompt.operation == Operation::SftpRecycle).then(|| {
                        let detail = format!(
                            "回收路径 {} · 快照代数 {} · 仅限普通文件或目录。目录会连同整个子树移动",
                            safe_label(prompt.path.as_deref().unwrap_or_default()),
                            prompt.snapshot_generation.unwrap_or_default(),
                        );
                        div().id("mcp-recycle-details").role(Role::Status).aria_label(detail.clone()).child(detail)
                    }))
                    .children(self.render_transfer_review(prompt, cx))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                pointer_button("mcp-deny")
                                    .small()
                                    .outline()
                                    .label("拒绝")
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.answer(id, false, window, cx)
                                    })),
                            )
                            .child(
                                self.sudo_confirmation(id, cx).unwrap_or_else(|| pointer_button("mcp-confirm")
                                    .small()
                                    .primary()
                                    .label(if prompt.operation == Operation::SshExec { "批准并执行命令" } else if prompt.transfer.is_some() { "批准本次文件传输" } else { "允许本次共享" })
                                    .disabled_with_cursor(
                                        (prompt.asset_id.as_deref().and_then(|id|self.agent_target(id)).is_none() && self.scope.as_ref().is_none_or(|scope| !(scope.source.is_current)(cx)))
                                            || prompt.shell.as_ref().is_some_and(|shell|shell.sudo && !matches!(self.sudo_policy(prompt),Some(mcp::SudoPolicy::Passwordless|mcp::SudoPolicy::Server)))
                                            || !self.transfer_can_approve(prompt, cx),
                                    )
                                    .on_click(
                                        cx.listener(move |view, _, window, cx| {
                                            view.answer(id, true, window, cx)
                                        }),
                                    )),
                            ),
                    )
            }))
            .children(self.sudo_dispatch.as_ref().map(|_| {
                let status = "正在等待远端 sudo 服务操作及状态查询结果。";
                div().id("mcp-sudo-waiting").role(Role::Status).aria_label(status).text_color(theme.muted).child(status)
            }))
            .children(self.sudo_notice.map(|message| {
                div().id("mcp-sudo-notice").role(Role::Status).aria_label(message).text_color(theme.danger).child(message)
            }))
            .when(self.quick_review.is_none(),|panel|panel.child(settings_card(theme)
                .child(settings_heading("服务状态与接入", IconName::Plug, theme))
                .child(
                    div()
                        .id("mcp-service-state")
                        .role(Role::Status)
                        .aria_label(status)
                        .flex()
                        .items_center()
                        .gap_2()
                        .font_weight(FontWeight::MEDIUM)
                        .child(div().size(px(7.)).rounded_full().bg(status_color))
                        .child(status),
                )
                .child(self.render_mode_settings(cx))
                .child(div().text_color(theme.muted).child("仅监听本机回环。需要确认的请求会直接弹出。"))
                .when(!running, |panel| {
                panel.child(
                    div()
                        .flex()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            pointer_button("mcp-start")
                                .small()
                                .primary()
                                .label("启动 MCP")
                                .disabled_with_cursor(pending)
                                .on_click(
                                    cx.listener(|view, _, window, cx| {
                                        view.start(false, window, cx)
                                    }),
                                ),
                        )
                        .child(
                            pointer_button("mcp-reset")
                                .small()
                                .outline()
                                .label("重置令牌并启动")
                                .disabled_with_cursor(pending)
                                .on_click(
                                    cx.listener(|view, _, window, cx| view.start(true, window, cx)),
                                ),
                        ),
                )
            })
            .children(self.instance.as_ref().map(|instance| {
                let health = match self.health {
                    Some(true) => "回环协议握手正常",
                    Some(false) => "回环协议握手失败",
                    None => "等待回环协议握手",
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().font_family(MONO_FONT).child(instance.endpoint()))
                    .child(
                        div()
                            .id("mcp-transport-health")
                            .role(Role::Status)
                            .aria_label(health)
                            .text_color(theme.muted)
                            .child(health),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                pointer_button("mcp-check-health")
                                    .small()
                                    .outline()
                                    .label("检查连接")
                                    .disabled_with_cursor(self.probe.is_some())
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.check_health(window, cx)
                                    })),
                            )
                            .when(copy_configuration, |row| row.child(
                                pointer_button("mcp-copy")
                                    .small()
                                    .outline()
                                    .label("复制含令牌的连接地址")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        if let Some(instance) = view.instance.as_ref() {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                instance.configuration_uri().to_string(),
                                            ));
                                        }
                                    })),
                            ))
                            .child(
                                pointer_button("mcp-stop")
                                    .small()
                                    .outline()
                                    .label("停止 MCP")
                                    .on_click(
                                        cx.listener(|view, _, window, cx| view.stop(window, cx)),
                                    ),
                            ),
                    )
            }))
                .children(
                self.error
                    .clone()
                    .map(|message| div().text_color(theme.danger).child(message)),
                ),
            )
            .children(self.render_agent_tasks(cx))
            .child(self.render_policy(cx))
            .children(acceptance)
            .children(self.scope.as_ref().map(|scope| {
                let has_directory = (scope.source.directory)(cx).is_some();
                let disk_source = (scope.source.disk_source)(cx);
                let disk_view = scope.disk.as_ref().and_then(|(path, revision, sample)| {
                    disk_source
                        .as_ref()
                        .filter(|(_, current, generation)| {
                            current == path && revision == generation
                        })
                        .map(|_| {
                            format!(
                                "已采集 {} 的容量，当前用户可用 {} 字节",
                                safe_label(path),
                                sample.available_bytes
                            )
                        })
                });
                let file = (scope.source.file)(cx).map(|file| safe_label(file.path()));
                settings_card(theme)
                    .child(settings_heading("当前会话的授权范围", IconName::ShieldCheck, theme))
                    .child(format!(
                        "{}{}",
                        safe_label(&scope.source.label),
                        if scope.selected {
                            "（客户端已选择此资产）"
                        } else {
                            ""
                        }
                    ))
                    .child(div().text_color(theme.muted).child("当前会话的文件传输默认关闭。后台资产的访问和 sudo 权限见下方设置。"))
                    .children(running.then(|| self.render_file_access(cx)))
                    .children(disk_view.map(|label| {
                        div()
                            .id("mcp-disk-sample")
                            .role(Role::Status)
                            .aria_label(label.clone())
                            .child(label)
                    }))
                    .children(
                        scope
                            .directory
                            .as_ref()
                            .map(|(path, _)| div().child(format!("已选目录 {}", safe_label(path)))),
                    )
                    .child(div().child(file.map_or_else(
                        || "没有选定普通文本预览".into(),
                        |path| format!("已选文件 {path}"),
                    )))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                pointer_button("mcp-sample-capacity")
                                    .small()
                                    .outline()
                                    .label("采集当前目录容量")
                                    .disabled_with_cursor(disk_source.is_none() || self.disk_task.is_some())
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.sample_disk(window, cx)
                                    })),
                            )
                            .child(
                                pointer_button("mcp-select-directory")
                                    .small()
                                    .outline()
                                    .label("选定当前远程目录")
                                    .disabled_with_cursor(!has_directory)
                                    .on_click(
                                        cx.listener(|view, _, _, cx| view.choose_directory(cx)),
                                    ),
                            )
                            .child(
                                pointer_button("mcp-revoke-pending")
                                    .small()
                                    .outline()
                                    .label("撤销当前共享范围")
                                    .on_click(
                                        cx.listener(|view, _, _, cx| view.set_session(None, cx)),
                                    ),
                            ),
                    )
            }))
            .child(self.render_audit_card(cx)))
    }
}
