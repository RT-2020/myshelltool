mod input_notice;

use gpui_kit::{AppContext, ClipboardItem, Context, Entity, Focusable, Subscription, Window};
use input_notice::InputNotice;
use myshelltool_desktop::auth::{AcceptedHostKey, AuthMethod, HostKeyDecision};
use myshelltool_desktop::file_panel::FilePanel;
use myshelltool_desktop::resource_monitor::{MonitorEvent, ResourceMonitor};
use myshelltool_desktop::terminal::osc::OscMetadata;
use myshelltool_desktop::terminal::{TerminalEvent, TerminalView};
use myshelltool_desktop::transport::fixture;
use myshelltool_desktop::transport::{
    self, ConnectOptions, HostKey, InputError, TerminalSize, TransportEvent, TransportHandle,
};
use myshelltool_desktop::tunnel_panel::TunnelPanel;
use std::{rc::Rc, time::Instant};
use tokio::sync::mpsc::error::TryRecvError;

use super::{
    Target, Workbench,
    identity::KeyboardPromptView,
    reconnect::{self, ReconnectIdentity, ReconnectPlan, RetryWindow},
};

const EVENTS_PER_FRAME: usize = 16;

fn spawn_manual(
    runtime: &tokio::runtime::Handle,
    options: ConnectOptions,
    authentication: Option<myshelltool_desktop::auth::Authentication>,
    identities: Option<myshelltool_desktop::auth::IdentityStore>,
    jumps: Vec<transport::JumpHost>,
) -> TransportHandle {
    match (authentication, identities) {
        (Some(authentication), Some(identities)) if !jumps.is_empty() => {
            transport::spawn_with_jump_chain(runtime, options, authentication, identities, jumps)
        }
        (Some(authentication), identities) => {
            transport::spawn_authenticated(runtime, options, authentication, identities)
        }
        (None, _) => transport::spawn(runtime, options),
    }
}

pub(super) enum SessionState {
    Connecting,
    AwaitingHostKey(HostKey),
    AwaitingKeyboard(KeyboardPromptView),
    ReconnectWaiting(ReconnectPlan),
    Connected,
    Closed,
    Failed(String),
}

#[derive(Default)]
pub(super) enum HostTrust {
    #[default]
    Unavailable,
    Once,
    Remembered,
}

impl HostTrust {
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Unavailable => "已核对指纹，无法确认存档状态",
            Self::Once => "仅信任本次连接",
            Self::Remembered => "指纹已保存",
        }
    }
}

impl SessionState {
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Connecting => "连接中",
            Self::AwaitingHostKey(_) => "待核对指纹",
            Self::AwaitingKeyboard(_) => "等待认证输入",
            Self::ReconnectWaiting(_) => "准备重新连接",
            Self::Connected => "已连接",
            Self::Closed => "已断开",
            Self::Failed(_) => "连接失败",
        }
    }
}

pub(super) struct Session {
    pub(super) id: usize,
    pub(super) target: Target,
    pub(super) asset_id: Option<String>,
    #[cfg(feature = "mcp")]
    pub(super) mcp_identity: Option<super::mcp_access::SavedMcpIdentity>,
    pub(super) jump_host: Option<String>,
    jump_targets: Vec<Target>,
    pub(super) auto_reconnect: bool,
    pub(super) reconnect_identity: Option<ReconnectIdentity>,
    pub(super) reconnect_evidence: Option<transport::ReconnectEvidence>,
    pub(super) retry_window: RetryWindow,
    reconnect_views: Option<ReconnectViews>,
    pub(super) terminal: Entity<TerminalView>,
    pub(super) files: Entity<FilePanel>,
    pub(super) files_open: bool,
    pub(super) files_attached: bool,
    osc: OscMetadata,
    pub(super) osc_title: Option<String>,
    pub(super) monitor: Entity<ResourceMonitor>,
    pub(super) tunnels: Option<Entity<TunnelPanel>>,
    pub(super) tunnels_open: bool,
    pub(super) transport: Option<TransportHandle>,
    pub(super) host_trust: HostTrust,
    pub(super) state: SessionState,
    input_notice: InputNotice,
    pub(super) _terminal_events: Subscription,
    pub(super) _monitor_events: Subscription,
    _file_events: Subscription,
    _fixture: Option<Rc<fixture::Fixture>>,
}

struct ReconnectViews {
    host_key: AcceptedHostKey,
    files: bool,
    monitor: bool,
}

impl Session {
    pub(super) fn discard_reconnect_views(&mut self) {
        self.reconnect_views = None;
    }

    fn remember_reconnect_views(&mut self, key: Option<AcceptedHostKey>, cx: &gpui_kit::App) {
        if !matches!(self.state, SessionState::Connected) {
            return;
        }
        let files = self.files_open;
        let monitor = self.monitor.read(cx).is_sampling();
        self.reconnect_views = key
            .filter(|_| files || monitor)
            .map(|host_key| ReconnectViews {
                host_key,
                files,
                monitor,
            });
    }

    fn matches_saved_identity(&self, assets: &myshelltool_core::ConnectionAssetStore) -> bool {
        let Some(id) = &self.asset_id else {
            return true;
        };
        let mut items = assets.assets.iter().filter(|asset| &asset.id == id);
        let Some(asset) = items.next().filter(|_| items.next().is_none()) else {
            return false;
        };
        if Target::from_asset(asset) != self.target || asset.jump_host != self.jump_host {
            return false;
        }
        let jumps = match asset
            .jump_host
            .as_deref()
            .filter(|jump| !jump.trim().is_empty())
        {
            Some(jump) => match super::jump::ordered_assets(&assets.assets, jump, &self.target) {
                Ok(jumps) => jumps,
                Err(_) => return false,
            },
            None => Vec::new(),
        };
        jumps
            .iter()
            .map(|hop| Target::from_asset(hop))
            .eq(self.jump_targets.iter().cloned())
    }
    pub(super) fn can_retry(&self) -> bool {
        self.transport.is_none()
            && matches!(
                self.state,
                SessionState::Closed | SessionState::Failed(_) | SessionState::ReconnectWaiting(_)
            )
    }

    pub(super) fn input_error(&self) -> Option<&'static str> {
        self.input_notice.message()
    }
}

impl Workbench {
    pub(super) fn invalidate_changed_reconnect_views(&mut self) {
        for session in &mut self.sessions {
            if session.reconnect_views.is_some()
                && !session.matches_saved_identity(self.asset_book.entries())
            {
                session.discard_reconnect_views();
            }
        }
    }

    pub(super) fn fixture_target(&self) -> Option<Target> {
        self.fixture.as_ref().map(|server| Target {
            host: fixture::HOST.into(),
            port: server.port(),
            username: fixture::USERNAME.into(),
        })
    }

    #[cfg(any(debug_assertions, test))]
    pub(super) fn start_fixture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.test_profile {
            return;
        }
        if self.fixture.is_none() {
            match fixture::start(self.runtime.handle()) {
                Ok(fixture) => self.fixture = Some(Rc::new(fixture)),
                Err(_) => {
                    self.form_error = Some("无法启动回环测试服务。");
                    cx.notify();
                    return;
                }
            }
        }
        if let Some(target) = self.fixture_target() {
            self.fill_target(&target, window, cx);
        }
    }

    pub(super) fn fill_target(
        &mut self,
        target: &Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.fill_target_with_mode(target, true, window, cx);
    }

    pub(super) fn fill_target_with_mode(
        &mut self,
        target: &Target,
        expand_form: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_manual_retry(window, cx);
        self.form.fill(target, window, cx);
        self.selected_target = Some(target.clone());
        if expand_form {
            if self.is_sidebar_collapsed(window) {
                self.change_sidebar_preference(false, window);
            }
            self.form_expanded = true;
        }
        self.form_error = None;
        cx.notify();
    }

    pub(super) fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = self.open_session(window, cx) {
            self.form_error = Some(error);
            cx.notify();
        }
    }

    pub(super) fn cancel_manual_retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.retry_tab.take() {
            if let Some(tab) = self
                .sessions
                .iter_mut()
                .find(|tab| tab.id == id && tab.can_retry())
            {
                tab.discard_reconnect_views();
            }
            self.form.clear_secrets(window, cx);
            self.form
                .private_key
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.form.asset = None;
            self.form.method = AuthMethod::Password;
            self.form_error = None;
            self.form_expanded = false;
            cx.notify();
        }
    }

    pub(super) fn request_manual_retry(
        &mut self,
        id: usize,
        edit_authentication: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_id != Some(id) || self.shortcuts_blocked(window, cx) {
            return;
        }
        let Some(tab) = self
            .sessions
            .iter()
            .find(|tab| tab.id == id && tab.can_retry())
        else {
            return;
        };
        if !tab.files.read(cx).can_detach_for_handoff() {
            self.window_notice = Some("请等待原会话的文件操作结束后重试。");
            cx.notify();
            return;
        }
        let target = tab.target.clone();
        let asset_id = tab.asset_id.clone();
        let jump = tab.jump_host.clone();
        let fixture = tab._fixture.is_some() && self.fixture_target().as_ref() == Some(&target);
        let store = match self.asset_book.reload() {
            Ok(store) => store,
            Err(_) => {
                if let Some(tab) = self.sessions.iter_mut().find(|tab| tab.id == id) {
                    tab.discard_reconnect_views();
                }
                self.window_notice = Some("无法核对原会话的连接资产，未发起重连。");
                cx.notify();
                return;
            }
        };
        let asset = match asset_id.as_ref() {
            Some(asset_id) => {
                let mut matches = store
                    .assets
                    .into_iter()
                    .filter(|asset| &asset.id == asset_id);
                match (matches.next(), matches.next()) {
                    (Some(asset), None)
                        if Target::from_asset(&asset) == target && asset.jump_host == jump =>
                    {
                        Some(asset)
                    }
                    _ => {
                        if let Some(tab) = self.sessions.iter_mut().find(|tab| tab.id == id) {
                            tab.discard_reconnect_views();
                        }
                        self.window_notice =
                            Some("原会话的资产、用户或跳板已变化。请核对后新建会话。");
                        cx.notify();
                        return;
                    }
                }
            }
            None => None,
        };
        if !fixture && !self.allow_remote {
            self.window_notice = Some("隔离环境只允许重新连接原窗口的合成回环服务。");
            cx.notify();
            return;
        }
        if let Some(tab) = self.sessions.iter_mut().find(|tab| tab.id == id)
            && matches!(tab.state, SessionState::ReconnectWaiting(_))
        {
            // The transport and file/monitor workers are already detached. Only replace
            // the retry timer, retaining the read-only state of the unexpected loss.
            tab.retry_window = RetryWindow::default();
            tab.reconnect_evidence = None;
            tab.state = SessionState::Closed;
        }
        self.fill_target(&target, window, cx);
        let saved = asset.is_some();
        if let Some(asset) = asset {
            self.form.configure_asset(asset, window, cx);
        }
        self.retry_tab = Some(id);
        self.window_notice = None;
        if !edit_authentication
            && (fixture || saved && self.form.authentication(&target, cx).is_ok())
        {
            self.connect(window, cx);
        } else {
            match self.form.method {
                AuthMethod::Password => self.form.password.focus_handle(cx),
                AuthMethod::PrivateKey => self.form.private_key.focus_handle(cx),
                AuthMethod::Agent | AuthMethod::KeyboardInteractive => {
                    self.form.host.focus_handle(cx)
                }
            }
            .focus(window, cx);
        }
    }

    pub(super) fn open_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if self.closing_drafts || self.closing_prompt.is_some() {
            return Err("正在处理关闭窗口，请先完成确认。");
        }
        let target = self.form.target(cx)?;
        let retry = self.retry_tab;
        let existing_store = self
            .asset_book
            .reload()
            .map_err(|_| "无法读取当前资产，请刷新资产后再连接。")?;
        let selected_asset = self.form.matching_asset(&target);
        if existing_store
            .assets
            .iter()
            .any(|asset| super::gateway::is_gateway_target(asset, &target))
            || selected_asset.is_some_and(super::gateway::is_gateway_asset)
        {
            return Err("网关资产只能作为跳板使用，不能直接打开终端。");
        }
        if let Some(bound) = &self.asset_window_id
            && !selected_asset.is_some_and(|asset| &asset.id == bound)
        {
            return Err("请在此工作区连接关联资产，或从主工作台打开其他连接。");
        }
        if let Some(selected) = selected_asset {
            let mut matches = existing_store
                .assets
                .iter()
                .filter(|asset| asset.id == selected.id);
            if matches.next() != Some(selected) || matches.next().is_some() {
                return Err("已选资产在另一个窗口被更改，请重新选择资产。");
            }
        }
        if self
            .form
            .asset
            .as_ref()
            .is_some_and(|asset| asset.jump_host.is_some())
            && selected_asset.is_none()
        {
            return Err("手输地址与已选跳板资产不一致，请重新选择资产。");
        }
        let asset_id = selected_asset.map(|asset| asset.id.clone());
        #[cfg(feature = "mcp")]
        let mcp_identity = selected_asset
            .and_then(|asset| super::mcp_access::SavedMcpIdentity::capture(&existing_store, asset));
        let jump_host = selected_asset.and_then(|asset| asset.jump_host.clone());
        let retry_index = if let Some(id) = retry {
            let index = self
                .sessions
                .iter()
                .position(|tab| tab.id == id && self.active_id == Some(id) && tab.can_retry())
                .ok_or("待重试的标签已变化。请取消重试后重新选择标签。")?;
            let tab = &self.sessions[index];
            if tab.target != target || tab.asset_id != asset_id || tab.jump_host != jump_host {
                return Err("重试只能使用原标签的主机、SSH 用户与资产。请取消后新建其他连接。");
            }
            if !tab.files.read(cx).can_detach_for_handoff() {
                return Err("请等待原会话的文件操作结束后重试。");
            }
            Some(index)
        } else {
            None
        };
        let jumps = match selected_asset {
            Some(asset) => super::jump::configured_route(&existing_store.assets, asset, &target)
                .map_err(|_| "无法解析跳板链。请检查跳板资产、地址和保存的凭据。")?,
            None => Vec::new(),
        };
        let jump_targets: Vec<_> = jumps
            .iter()
            .map(|hop| Target {
                host: hop.host.clone(),
                port: hop.port,
                username: hop.username.clone(),
            })
            .collect();
        if retry_index.is_some_and(|index| self.sessions[index].jump_targets != jump_targets) {
            return Err("重试只能使用原标签的跳板链。请取消后新建其他连接。");
        }
        let fixture = self
            .fixture
            .as_ref()
            .filter(|_| self.fixture_target().as_ref() == Some(&target))
            .cloned();
        let authentication = if fixture.is_some() {
            None
        } else if !self.allow_remote {
            return Err("本次隔离测试只能连接本窗口启动的回环服务。");
        } else {
            Some(self.form.authentication(&target, cx)?)
        };
        let identity_store = authentication
            .as_ref()
            .map(|_| {
                self.identity_store
                    .as_ref()
                    .cloned()
                    .map_err(|_| "原生 SSH 认证目录无法安全访问。")
            })
            .transpose()?;
        let reconnect_identity = selected_asset.and_then(|asset| {
            ReconnectIdentity::from_connection(asset, authentication.as_ref()?, &jumps)
        });
        let settings = selected_asset
            .map(transport::NetworkSettings::from_asset)
            .unwrap_or_default();
        if let Some(index) = retry_index {
            let tab = &mut self.sessions[index];
            let (columns, rows) = tab.terminal.read(cx).dimensions();
            let options = ConnectOptions {
                host: target.host.clone(),
                port: target.port,
                username: target.username.clone(),
                password: None,
                size: TerminalSize { columns, rows },
                settings,
            };
            tab.transport = Some(spawn_manual(
                self.runtime.handle(),
                options,
                authentication,
                identity_store,
                jumps,
            ));
            tab.state = SessionState::Connecting;
            tab.host_trust = HostTrust::default();
            tab.retry_window = RetryWindow::default();
            tab.reconnect_evidence = None;
            tab.auto_reconnect &= reconnect_identity.is_some();
            tab.reconnect_identity = reconnect_identity;
            #[cfg(feature = "mcp")]
            {
                tab.mcp_identity = mcp_identity;
            }
            tab.osc = OscMetadata::default();
            tab.osc_title = None;
            tab.input_notice = InputNotice::default();
            self.cancel_manual_retry(window, cx);
            self.selected_target = Some(target.clone());
            self.recent.retain(|recent| recent != &target);
            self.recent.insert(0, target);
            self.workbench_focus.focus(window, cx);
            cx.notify();
            return Ok(());
        }
        self.form.clear_secrets(window, cx);
        self.form_error = None;
        self.form_expanded = false;
        self.selected_target = Some(target.clone());
        self.recent.retain(|recent| recent != &target);
        self.recent.insert(0, target.clone());

        let id = self.desktop.allocate_session();
        self.opened_once = true;
        let terminal = cx.new(|cx| {
            let mut terminal = TerminalView::new(cx);
            terminal.set_preferences(self.preferences.terminal(), cx);
            terminal
        });
        let profile_directory = self
            .asset_book
            .data_directory()
            .ok()
            .map(std::path::Path::to_path_buf);
        let files = cx.new(|cx| {
            let mut panel = FilePanel::new(self.runtime.handle().clone(), window, cx);
            panel.set_editor_context(profile_directory, None);
            panel.set_editor_workspace(self.editor.clone());
            panel.set_transfer_concurrency(self.preferences.transfer_limit, window, cx);
            panel
        });
        let monitor = cx.new(|_| {
            let mut monitor = ResourceMonitor::new(self.runtime.handle().clone());
            monitor.set_session_label(id.to_string());
            monitor
        });
        let (columns, rows) = terminal.read(cx).dimensions();
        let options = ConnectOptions {
            host: target.host.clone(),
            port: target.port,
            username: target.username.clone(),
            password: None,
            size: TerminalSize { columns, rows },
            settings,
        };
        let transport = spawn_manual(
            self.runtime.handle(),
            options,
            authentication,
            identity_store,
            jumps,
        );
        let terminal_events = cx.subscribe(&terminal, move |view, _, event, cx| {
            view.forward_terminal_event(id, event, cx);
        });
        let monitor_events = cx.subscribe_in(
            &monitor,
            window,
            move |view, _, event: &MonitorEvent, window, cx| match event {
                MonitorEvent::Start => view.start_monitor(id, window, cx),
            },
        );
        let file_events = self.observe_session_files(&files, &monitor, cx);
        self.sessions.push(Session {
            id,
            target,
            asset_id,
            #[cfg(feature = "mcp")]
            mcp_identity,
            jump_host,
            jump_targets,
            auto_reconnect: self.preferences.auto_reconnect && reconnect_identity.is_some(),
            reconnect_identity,
            reconnect_evidence: None,
            retry_window: RetryWindow::default(),
            reconnect_views: None,
            terminal,
            files,
            files_open: true,
            files_attached: false,
            osc: OscMetadata::default(),
            osc_title: None,
            monitor,
            tunnels: None,
            tunnels_open: false,
            transport: Some(transport),
            host_trust: HostTrust::default(),
            state: SessionState::Connecting,
            input_notice: InputNotice::default(),
            _terminal_events: terminal_events,
            _monitor_events: monitor_events,
            _file_events: file_events,
            _fixture: fixture,
        });
        self.activate(id, window, cx);
        Ok(())
    }

    pub(super) fn adopt_handoff(
        &mut self,
        mut session: Session,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = session.id;
        session.monitor.update(cx, ResourceMonitor::stop);
        session.discard_reconnect_views();
        session.files_attached = false;
        session.files_open = false;
        session.tunnels = None;
        session.tunnels_open = false;
        let profile = self
            .asset_book
            .data_directory()
            .ok()
            .map(std::path::Path::to_path_buf);
        session.files = session.files.update(cx, |old, cx| {
            old.detach(cx);
            cx.new(|cx| {
                let mut panel = FilePanel::new(self.runtime.handle().clone(), window, cx);
                panel.set_editor_context(profile, None);
                panel.set_editor_workspace(self.editor.clone());
                panel.set_transfer_concurrency(self.preferences.transfer_limit, window, cx);
                panel.inherit_transfer_records(old);
                panel
            })
        });
        session._terminal_events = cx.subscribe(&session.terminal, move |view, _, event, cx| {
            view.forward_terminal_event(id, event, cx)
        });
        session
            .terminal
            .update(cx, |terminal, cx| terminal.finish_handoff(window, cx));
        session._monitor_events = cx.subscribe_in(
            &session.monitor,
            window,
            move |view, _, event: &MonitorEvent, window, cx| match event {
                MonitorEvent::Start => view.start_monitor(id, window, cx),
            },
        );
        session._file_events = self.observe_session_files(&session.files, &session.monitor, cx);
        self.opened_once = true;
        self.selected_target = Some(session.target.clone());
        self.recent.retain(|target| target != &session.target);
        self.recent.insert(0, session.target.clone());
        self.sessions.push(session);
        self.activate(id, window, cx);
    }

    pub(super) fn activate(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.sessions.iter().position(|session| session.id == id) else {
            return;
        };
        if self.active_id != Some(id) {
            self.cancel_manual_retry(window, cx);
            #[cfg(feature = "mcp")]
            self.revoke_editor_suggestion(cx);
            if let Some(previous) = self
                .sessions
                .iter()
                .find(|tab| Some(tab.id) == self.active_id)
            {
                previous
                    .terminal
                    .update(cx, |terminal, _| terminal.invalidate_web_links());
            }
            self.cancel_pane_drag(cx);
            self.cancel_tab_drag(window, cx);
            self.invalidate_file_drop();
            self.stop_active_monitor(cx);
        }
        let session = &self.sessions[index];
        self.active_id = Some(id);
        match session.state {
            SessionState::Connected => session
                .terminal
                .update(cx, |terminal, cx| terminal.focus(window, cx)),
            SessionState::AwaitingHostKey(_) => self.reject_host_key_focus.focus(window, cx),
            SessionState::AwaitingKeyboard(ref prompt) => prompt.focus(window, cx),
            _ => {}
        }
        #[cfg(feature = "mcp")]
        self.revoke_inactive_mcp_session(cx);
        self.update_editor_context(cx);
        cx.notify();
    }

    pub(super) fn close_tab(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.sessions.iter().position(|session| session.id == id) {
            self.cancel_tab_drag(window, cx);
            if self.retry_tab == Some(id) {
                self.cancel_manual_retry(window, cx);
            }
            self.sessions.remove(index);
            if self.active_id == Some(id) {
                #[cfg(feature = "mcp")]
                self.revoke_editor_suggestion(cx);
                self.invalidate_file_drop();
                self.active_id = None;
                if let Some(next) = self.sessions.get(index).or_else(|| self.sessions.last()) {
                    self.activate(next.id, window, cx);
                } else {
                    self.workbench_focus.focus(window, cx);
                }
            }
            #[cfg(feature = "mcp")]
            self.revoke_inactive_mcp_session(cx);
            self.update_editor_context(cx);
            cx.notify();
        }
    }

    pub(super) fn disconnect(&mut self, id: usize, cx: &mut Context<Self>) {
        if self.active_id == Some(id) {
            #[cfg(feature = "mcp")]
            self.revoke_editor_suggestion(cx);
            self.invalidate_file_drop();
        }
        if let Some(session) = self.sessions.iter_mut().find(|session| session.id == id) {
            session
                .terminal
                .update(cx, |terminal, _| terminal.invalidate_web_links());
            session.transport = None;
            session.reconnect_evidence = None;
            session.discard_reconnect_views();
            session.retry_window = RetryWindow::default();
            session.files.update(cx, FilePanel::detach);
            session.files_open = false;
            session.files_attached = false;
            session.tunnels_open = false;
            session.tunnels = None;
            session
                .monitor
                .update(cx, |monitor, cx| monitor.set_connected(false, cx));
            session.state = SessionState::Closed;
            session.input_notice = InputNotice::default();
            #[cfg(feature = "mcp")]
            self.revoke_inactive_mcp_session(cx);
            self.update_editor_context(cx);
            cx.notify();
        }
    }

    pub(super) fn toggle_tunnels(
        &mut self,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self
            .sessions
            .iter_mut()
            .find(|session| session.id == id && matches!(session.state, SessionState::Connected))
        else {
            return;
        };
        let Some(transport) = &session.transport else {
            return;
        };
        session.tunnels_open = !session.tunnels_open;
        if session.tunnels_open {
            session.files_open = false;
            if session.tunnels.is_none() {
                let client = transport.tunnel_client();
                let provider = super::jump::remote_forward_provider(
                    session.asset_id.as_deref(),
                    session.target.clone(),
                    transport.accepted_host_key(),
                    self.identity_store.as_ref().ok().cloned(),
                    self.asset_book.data_directory().ok(),
                );
                let template_context = session.asset_id.clone().and_then(|asset_id| {
                    let directory = self.asset_book.data_directory().ok()?.to_path_buf();
                    let store =
                        myshelltool_desktop::tunnel_config::TunnelTemplateStore::new(directory);
                    let templates = store.for_asset(&asset_id);
                    let binding = myshelltool_desktop::tunnel_config::TunnelBinding {
                        asset_id: asset_id.clone(),
                        host: session.target.host.clone(),
                        port: session.target.port,
                        username: session.target.username.clone(),
                        jump_host: session.jump_host.clone(),
                    };
                    Some((store, asset_id, binding, templates))
                });
                session.tunnels = Some(cx.new(|cx| {
                    let mut panel =
                        TunnelPanel::new(self.runtime.handle().clone(), client, window, cx);
                    panel.set_remote_config(provider);
                    if let Some((store, asset_id, binding, templates)) = template_context {
                        panel.set_template_context(store, Some(asset_id), Some(binding), templates);
                    }
                    panel
                }));
            }
        }
        cx.notify();
    }

    pub(super) fn start_monitor(&mut self, id: usize, window: &Window, cx: &mut Context<Self>) {
        if self.is_summary_collapsed(window) || self.active_id != Some(id) {
            return;
        }
        if let Some(session) = self
            .sessions
            .iter()
            .find(|session| session.id == id && matches!(session.state, SessionState::Connected))
            && let Some(transport) = &session.transport
        {
            let client = transport.monitor_client();
            let directory = session
                .files
                .read(cx)
                .loaded_remote_directory()
                .map(str::to_owned);
            session.monitor.update(cx, |monitor, cx| {
                monitor.set_directory(directory, cx);
                monitor.start(client, cx);
            });
        }
    }

    fn observe_session_files(
        &self,
        files: &Entity<FilePanel>,
        monitor: &Entity<ResourceMonitor>,
        cx: &mut Context<Self>,
    ) -> Subscription {
        let monitor = monitor.downgrade();
        let last_notice = std::cell::Cell::new(files.read(cx).latest_download_notice());
        cx.observe(files, move |view, files, cx| {
            let directory = files.read(cx).loaded_remote_directory().map(str::to_owned);
            let _ = monitor.update(cx, |monitor, cx| monitor.set_directory(directory, cx));
            let panel = files.read(cx);
            if let Some(id) = view
                .sessions
                .iter()
                .find(|session| session.files == files)
                .map(|session| session.id)
            {
                for notice in panel.read_download_notices_after(last_notice.get()) {
                    last_notice.set(notice.sequence);
                    view.note_download_completion(id, notice);
                }
            }
            cx.notify();
        })
    }

    pub(super) fn stop_active_monitor(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self
            .sessions
            .iter_mut()
            .find(|session| Some(session.id) == self.active_id)
        {
            if let Some(views) = &mut session.reconnect_views {
                views.monitor = false;
            }
            session.monitor.update(cx, ResourceMonitor::stop);
        }
    }

    pub(super) fn set_summary_collapsed(
        &mut self,
        collapsed: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.change_summary_preference(collapsed, window);
        if collapsed {
            self.stop_active_monitor(cx);
        }
        self.persist_window_layout(window, true, cx);
        cx.notify();
    }

    pub(super) fn toggle_files(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.iter_mut().find(|session| session.id == id) else {
            return;
        };
        let Some(transport) = &session.transport else {
            return;
        };
        if !matches!(session.state, SessionState::Connected) {
            return;
        }
        session.files_open = !session.files_open;
        if session.files_open {
            session.tunnels_open = false;
        }
        if session.files_open && !session.files_attached {
            let files = transport.file_client();
            let profile_directory = self
                .asset_book
                .data_directory()
                .ok()
                .map(std::path::Path::to_path_buf);
            let key = transport.accepted_host_key();
            let identity = key
                .as_ref()
                .map(|key| format!("{}\n{}", session.target.title(), key.fingerprint));
            session.files.update(cx, |panel, cx| {
                panel.attach(files, window, cx);
                panel.set_editor_context(profile_directory, identity);
                if let Some(key) = key {
                    panel.set_transfer_remote_identity(
                        &session.target.host,
                        session.target.port,
                        &key.fingerprint,
                    );
                }
            });
            session.files_attached = true;
        }
        cx.notify();
    }

    pub(super) fn answer_host_key(
        &mut self,
        id: usize,
        decision: HostKeyDecision,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.sessions.iter_mut().find(|session| session.id == id) else {
            return;
        };
        let SessionState::AwaitingHostKey(key) = &session.state else {
            return;
        };
        if key.previous_fingerprint.is_some() && decision != HostKeyDecision::Reject {
            return;
        }
        if decision == HostKeyDecision::Remember && !key.can_remember {
            return;
        }
        let delivered = session
            .transport
            .as_mut()
            .is_some_and(|transport| transport.answer_host_key_decision(decision));
        session.state = if decision == HostKeyDecision::Reject {
            session.transport = None;
            session.discard_reconnect_views();
            SessionState::Closed
        } else if delivered {
            SessionState::Connecting
        } else {
            session.transport = None;
            session.discard_reconnect_views();
            SessionState::Failed("主机指纹确认已失效，请重新连接。".into())
        };
        cx.notify();
    }

    pub(super) fn answer_keyboard(
        &mut self,
        id: usize,
        accept: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.sessions.iter_mut().find(|session| session.id == id) else {
            return;
        };
        let SessionState::AwaitingKeyboard(prompt) = &session.state else {
            return;
        };
        let responses = accept.then(|| prompt.take_answers(window, cx));
        if !accept {
            prompt.clear(window, cx);
        }
        let delivered = session
            .transport
            .as_mut()
            .is_some_and(|transport| transport.answer_keyboard_interactive(responses));
        session.state = if !accept {
            session.transport = None;
            session.discard_reconnect_views();
            SessionState::Closed
        } else if delivered {
            SessionState::Connecting
        } else {
            session.transport = None;
            session.discard_reconnect_views();
            SessionState::Failed("认证输入已失效，请重新连接。".into())
        };
        cx.notify();
    }

    fn forward_terminal_event(&mut self, id: usize, event: &TerminalEvent, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.iter_mut().find(|session| session.id == id) else {
            return;
        };
        match event {
            TerminalEvent::FontZoom(delta) => {
                if self.active_id == Some(id) {
                    self.zoom_terminal_font(*delta, cx);
                }
            }
            TerminalEvent::CopyHost => {
                if self.active_id == Some(id) {
                    self.copy_session_address(id, cx);
                }
            }
            TerminalEvent::Input(bytes) => {
                let result = match (&session.state, &session.transport) {
                    (SessionState::Connected, Some(transport)) => transport.try_send_input(bytes),
                    _ => Err(InputError::Closed),
                };
                if session.input_notice.record(result) {
                    cx.notify();
                }
            }
            TerminalEvent::ProtocolReport(bytes) => {
                // Protocol traffic shares the transport, but does not count as a
                // later user input or create a warning about dropped user text.
                if let (SessionState::Connected, Some(transport)) =
                    (&session.state, &session.transport)
                {
                    let _ = transport.try_send_input(bytes);
                }
            }
            TerminalEvent::Resize { columns, rows } => {
                if let Some(transport) = &session.transport {
                    transport.resize(TerminalSize {
                        columns: *columns,
                        rows: *rows,
                    });
                }
                cx.notify();
            }
        }
    }

    pub(super) fn copy_session_address(&mut self, id: usize, cx: &mut Context<Self>) {
        if let Some(session) = self.sessions.iter().find(|session| session.id == id) {
            let address = format!("{}@{}", session.target.username, session.target.host);
            cx.write_to_clipboard(ClipboardItem::new_string(address));
            self.window_notice = Some("已复制主机地址。");
            cx.notify();
        }
    }

    pub(super) fn poll_events(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let mut state_changed = false;
        let mut active_transport = false;
        let may_follow = self.file_drop.is_none() && !self.shortcuts_blocked(window, cx);
        let editor_profile = self
            .asset_book
            .data_directory()
            .ok()
            .map(std::path::Path::to_path_buf);
        let may_retry = !self.closing_drafts && self.closing_prompt.is_none();
        let window_active = window.is_window_active();
        let restore_monitor = window_active && !self.is_summary_collapsed(window);
        let now = Instant::now();
        #[cfg(feature = "mcp")]
        let mut active_connection_lost = false;
        for session in &mut self.sessions {
            let was_connected = matches!(session.state, SessionState::Connected);
            state_changed |= session
                .input_notice
                .tick(now, window_active && self.active_id == Some(session.id));
            if let SessionState::ReconnectWaiting(plan) = &session.state {
                active_transport = true;
                if may_retry && std::time::Instant::now() >= plan.deadline {
                    if let Err(error) = reconnect::retry(
                        session,
                        &self.asset_book,
                        self.identity_store.as_ref().map_err(String::as_str),
                        self.runtime.handle(),
                        cx,
                    ) {
                        session.files_open = false;
                        session.reconnect_evidence = None;
                        session.discard_reconnect_views();
                        session.state = SessionState::Failed(error);
                    }
                    state_changed = true;
                }
            }
            let mut output = Vec::new();
            let mut osc_start = 0;
            let mut focus_terminal = false;
            for _ in 0..EVENTS_PER_FRAME {
                let Some(transport) = &mut session.transport else {
                    break;
                };
                match transport.try_next_event() {
                    Ok(TransportEvent::Output(bytes)) => output.extend(bytes),
                    Ok(TransportEvent::HostKey(key)) => {
                        if session.retry_window.handshake_key.is_some() {
                            session.transport = None;
                            session.retry_window.handshake_key = None;
                            session.discard_reconnect_views();
                            session.state = SessionState::Failed(
                                "重连需要重新核对主机指纹，请手动连接。".into(),
                            );
                            state_changed = true;
                            break;
                        }
                        session.state = SessionState::AwaitingHostKey(key);
                        if self.active_id == Some(session.id) {
                            self.reject_host_key_focus.focus(window, cx);
                        }
                        state_changed = true;
                    }
                    Ok(TransportEvent::KeyboardInteractive(challenge)) => {
                        let prompt = KeyboardPromptView::new(challenge, window, cx);
                        if self.active_id == Some(session.id) {
                            prompt.focus(window, cx);
                        }
                        session.state = SessionState::AwaitingKeyboard(prompt);
                        state_changed = true;
                    }
                    Ok(TransportEvent::Connected) => {
                        // PTY or shell banners received before the successful
                        // connection event may render, but cannot drive metadata.
                        osc_start = output.len();
                        session.osc = OscMetadata::default();
                        session.osc_title = None;
                        session.state = SessionState::Connected;
                        session.host_trust = if session._fixture.is_some() {
                            HostTrust::Once
                        } else if let Some(key) = transport.accepted_host_key()
                            && let Ok(identity) = self.identity_store.as_ref()
                            && let Ok(hosts) = identity.trusted_hosts()
                        {
                            if hosts.iter().any(|entry| {
                                entry
                                    .endpoint
                                    .eq_ignore_ascii_case(&session.target.endpoint())
                                    && entry.key == key
                            }) {
                                HostTrust::Remembered
                            } else {
                                HostTrust::Once
                            }
                        } else {
                            HostTrust::Unavailable
                        };
                        session.retry_window.connected(std::time::Instant::now());
                        session.reconnect_evidence = transport.reconnect_evidence();
                        session
                            .monitor
                            .update(cx, |monitor, cx| monitor.set_connected(true, cx));
                        let files = transport.file_client();
                        let key = transport.accepted_host_key();
                        let resume_monitor = restore_monitor
                            && self.active_id == Some(session.id)
                            && session
                                .reconnect_views
                                .as_ref()
                                .is_some_and(|views| views.monitor);
                        let monitor_client = resume_monitor.then(|| transport.monitor_client());
                        // Evaluate only previously captured, read-only UI intent. The SSH and
                        // SFTP connections are already authenticated through their normal path.
                        let views = session.reconnect_views.take().filter(|views| {
                            key.as_ref() == Some(&views.host_key)
                                && self
                                    .asset_book
                                    .reload()
                                    .is_ok_and(|store| session.matches_saved_identity(&store))
                        });
                        let identity = key
                            .as_ref()
                            .map(|key| format!("{}\n{}", session.target.title(), key.fingerprint));
                        let profile = editor_profile.clone();
                        session.files.update(cx, |panel, cx| {
                            panel.attach(files, window, cx);
                            panel.set_editor_context(profile, identity);
                            if let Some(key) = key {
                                panel.set_transfer_remote_identity(
                                    &session.target.host,
                                    session.target.port,
                                    &key.fingerprint,
                                );
                            }
                        });
                        session.files_attached = true;
                        if let Some(views) = views {
                            session.files_open |= views.files;
                            if let Some(client) = monitor_client {
                                session
                                    .monitor
                                    .update(cx, |monitor, cx| monitor.start(client, cx));
                            }
                        }
                        state_changed = true;
                        focus_terminal = self.active_id == Some(session.id);
                    }
                    Ok(TransportEvent::Error(error)) => {
                        session.transport = None;
                        session.files.update(cx, FilePanel::detach);
                        session.files_open = false;
                        session.reconnect_evidence = None;
                        session.discard_reconnect_views();
                        session.retry_window.handshake_key = None;
                        session.files_attached = false;
                        session.tunnels_open = false;
                        session.tunnels = None;
                        session
                            .monitor
                            .update(cx, |monitor, cx| monitor.set_connected(false, cx));
                        session.state = SessionState::Failed(error);
                        state_changed = true;
                    }
                    Ok(TransportEvent::TransportLost) => {
                        let key = transport.accepted_host_key();
                        session.remember_reconnect_views(key.clone(), cx);
                        session.transport = None;
                        session.files.update(cx, FilePanel::detach);
                        session.files_open = false;
                        session.files_attached = false;
                        session.tunnels_open = false;
                        session.tunnels = None;
                        session
                            .monitor
                            .update(cx, |monitor, cx| monitor.set_connected(false, cx));
                        if !reconnect::schedule(session, key) {
                            session.reconnect_evidence = None;
                            session.state = SessionState::Failed("SSH 网络连接中断。".into());
                        }
                        state_changed = true;
                    }
                    Ok(TransportEvent::NetworkUnreachable) => {
                        let key = session.retry_window.handshake_key.take();
                        session.transport = None;
                        if !reconnect::schedule(session, key) {
                            session.files_open = false;
                            session.reconnect_evidence = None;
                            session.discard_reconnect_views();
                            session.state =
                                SessionState::Failed("无法建立到主机的 TCP 连接。".into());
                        }
                        state_changed = true;
                    }
                    Ok(TransportEvent::Closed) | Err(TryRecvError::Disconnected) => {
                        session.transport = None;
                        session.discard_reconnect_views();
                        session.files.update(cx, FilePanel::detach);
                        session.files_open = false;
                        session.files_attached = false;
                        session.tunnels_open = false;
                        session.tunnels = None;
                        session
                            .monitor
                            .update(cx, |monitor, cx| monitor.set_connected(false, cx));
                        session.state = SessionState::Closed;
                        state_changed = true;
                    }
                    Err(TryRecvError::Empty) => break,
                }
            }
            if was_connected && !matches!(session.state, SessionState::Connected) {
                session
                    .terminal
                    .update(cx, |terminal, _| terminal.invalidate_web_links());
                #[cfg(feature = "mcp")]
                {
                    active_connection_lost |= self.active_id == Some(session.id);
                }
            }
            active_transport |= session.transport.is_some();
            if !output.is_empty() {
                if matches!(session.state, SessionState::Connected) {
                    let update = session.osc.feed(&output[osc_start..], &session.target.host);
                    if let Some(title) = update
                        .title
                        .filter(|title| session.osc_title.as_ref() != Some(title))
                    {
                        session.osc_title = Some(title);
                        state_changed = true;
                    }
                    if let Some(directory) = update.directory {
                        session
                            .files
                            .update(cx, |panel, _| panel.report_terminal_directory(directory));
                    }
                }
                session
                    .terminal
                    .update(cx, |terminal, cx| terminal.write(&output, cx));
            }
            if may_follow
                && self.active_id == Some(session.id)
                && session.files_open
                && matches!(session.state, SessionState::Connected)
            {
                session
                    .files
                    .update(cx, |panel, cx| panel.follow_terminal_directory(window, cx));
            } else if session.files.read(cx).terminal_follow_in_flight() {
                session.files.update(cx, FilePanel::pause_terminal_follow);
            }
            if focus_terminal && matches!(session.state, SessionState::Connected) {
                session
                    .terminal
                    .update(cx, |terminal, cx| terminal.focus(window, cx));
            }
        }
        #[cfg(feature = "mcp")]
        if active_connection_lost {
            self.revoke_editor_suggestion(cx);
        }
        #[cfg(feature = "mcp")]
        self.revoke_inactive_mcp_session(cx);
        if state_changed {
            self.update_editor_context(cx);
            cx.notify();
        }
        active_transport
    }
}
