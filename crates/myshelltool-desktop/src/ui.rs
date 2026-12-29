#[cfg(feature = "update")]
mod about;
mod asset_editor;
mod asset_import;
mod asset_tree;
mod chrome;
mod close;
mod connection;
mod controls;
mod editor_context;
mod file_drop;
mod gateway;
mod identity;
mod jump;
mod jump_batch;
mod jump_center;
#[cfg(feature = "mcp")]
mod mcp_access;
mod palette;
mod panes;
mod reconnect;
mod recovery;
#[cfg(all(feature = "gateway", windows))]
mod relay_discovery;
mod services;
mod sessions;
mod settings;
mod shortcuts;
mod sidebar;
mod tab_drag;
mod tab_menu;
mod transfer_queue;
mod trusted_hosts;
#[cfg(windows)]
mod window_drag;
mod window_state;
mod windows;
mod workspace;

use std::{rc::Rc, time::Duration};

use gpui_kit::component::ThemeMode;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    AppContext, Context, Entity, FocusHandle, Focusable, Global, Image, ImageFormat, Subscription,
    Task, Window,
};
use myshelltool_desktop::auth::IdentityStore;
use myshelltool_desktop::editor::EditorWorkspace;
use myshelltool_desktop::file_panel::DownloadNotice;
use myshelltool_desktop::theme::WorkspaceTheme;
use myshelltool_desktop::transport::fixture::Fixture;

use crate::assets::AssetBook;
use crate::preferences::{AppearancePreference, Preferences};
use asset_tree::asset_matches;
use connection::{ConnectionForm, SearchMatch, Target};
use sessions::{Session, SessionState};
pub use shortcuts::workbench_shortcuts;
use std::sync::Arc;
use tokio::runtime::Runtime;
pub use windows::Desktop;

const POLL_INTERVAL: Duration = Duration::from_millis(16);
const IDLE_INTERVAL: Duration = Duration::from_millis(150);

gpui_kit::actions!(
    workbench,
    [
        FocusConnectionSearch,
        NextSession,
        PreviousSession,
        CloseSession,
        ConnectSelected,
        OpenWorkbenchWindow,
        MoveSessionWindow,
        ShiftSessionLeft,
        ShiftSessionRight
    ]
);

#[derive(Default)]
struct DesktopUpdates {
    assets_revision: u64,
    preferences_revision: u64,
    preferences: Option<Preferences>,
}

impl Global for DesktopUpdates {}

pub struct Workbench {
    form: ConnectionForm,
    retry_tab: Option<usize>,
    form_error: Option<&'static str>,
    recent: Vec<Target>,
    asset_book: AssetBook,
    assets_revision: u64,
    identity_store: Result<IdentityStore, String>,
    asset_editor: asset_editor::AssetEditor,
    suspended_asset_editor: Option<asset_editor::AssetEditor>,
    jump_center: jump_center::JumpCenter,
    #[cfg(all(feature = "gateway", windows))]
    relay_discovery: relay_discovery::Discovery,
    asset_import: asset_import::AssetImport,
    trusted_hosts: trusted_hosts::TrustedHostsView,
    editor: Entity<EditorWorkspace>,
    closing_prompt: Option<Task<()>>,
    closing_drafts: bool,
    #[cfg(feature = "sync")]
    sync_panel: Option<Entity<myshelltool_desktop::sync_panel::SyncPanel>>,
    #[cfg(feature = "sync")]
    sync_events: Option<Subscription>,
    #[cfg(feature = "mcp")]
    mcp_panel: Option<Entity<myshelltool_desktop::mcp_panel::McpPanel>>,
    #[cfg(feature = "mcp")]
    mcp_observer: Option<Subscription>,
    #[cfg(feature = "mcp")]
    mcp_session: Option<usize>,
    #[cfg(feature = "mcp")]
    observed_trust_generation: u64,
    #[cfg(feature = "mcp")]
    mcp_asset_proof: Option<mcp_access::McpAssetProof>,
    #[cfg(feature = "mcp")]
    mcp_scope_watch: Option<Task<()>>,
    #[cfg(all(feature = "gateway", windows))]
    gateway_panel: Option<Entity<myshelltool_desktop::gateway_panel::GatewayPanel>>,
    #[cfg(all(feature = "gateway", windows))]
    gateway_events: Option<Subscription>,
    selected_target: Option<Target>,
    hovered_asset_id: Option<String>,
    asset_filter: Entity<InputState>,
    asset_history_scroll: gpui_kit::ScrollHandle,
    asset_favorites_only: bool,
    collapsed_asset_groups: std::collections::BTreeSet<String>,
    quick_connect: Entity<InputState>,
    workbench_focus: FocusHandle,
    palette: Option<palette::PaletteOverlay>,
    title_search: palette::TitleSearch,
    tab_drag: Option<tab_drag::PendingTabDrag>,
    sidebar_drag: Option<tab_drag::PendingSidebarDrag>,
    #[cfg(windows)]
    tab_strip: Rc<std::cell::Cell<Option<tab_drag::SessionStrip>>>,
    sidebar_collapsed: Option<bool>,
    summary_collapsed: Option<bool>,
    idle_files_open: bool,
    panes: panes::PaneControls,
    form_expanded: bool,
    appearance: AppearancePreference,
    preferences: Preferences,
    preferences_revision: u64,
    preferences_error: Option<String>,
    settings: settings::SettingsView,
    brand: Arc<Image>,
    host_key_focus: FocusHandle,
    reject_host_key_focus: FocusHandle,
    accept_host_key_focus: FocusHandle,
    remember_host_key_focus: FocusHandle,
    sessions: Vec<Session>,
    download_notices: std::collections::VecDeque<(usize, DownloadNotice)>,
    file_drop: Option<file_drop::FileDropCapture>,
    active_id: Option<usize>,
    opened_once: bool,
    desktop: Rc<Desktop>,
    is_main: bool,
    asset_window_id: Option<String>,
    saved_window_layout: Option<window_state::WindowLayout>,
    window_state_error: Option<String>,
    window_layout_task: Option<Task<()>>,
    handoff: Option<Task<()>>,
    window_notice: Option<&'static str>,
    restore_plan: Result<recovery::RestorePlan, String>,
    test_profile: bool,
    allow_remote: bool,
    fixture: Option<Rc<Fixture>>,
    _poll: Task<()>,
    _chrome_events: Vec<Subscription>,
    runtime: Rc<Runtime>,
}

impl Workbench {
    fn new(
        desktop: Rc<Desktop>,
        is_main: bool,
        asset_window_id: Option<String>,
        saved_window_layout: Option<window_state::WindowLayout>,
        window_state_error: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let runtime = desktop.runtime.clone();
        #[cfg(feature = "update")]
        if is_main {
            desktop.about_panel(cx);
        }
        let profile = desktop.profile.as_deref();
        let test_profile = profile.is_some();
        let allow_remote = desktop.allow_remote;
        let form = ConnectionForm::new(window, cx);
        let asset_book = AssetBook::open(profile);
        let restore_plan = asset_book
            .data_directory()
            .map_err(str::to_owned)
            .and_then(recovery::RestorePlan::load);
        let collapsed_asset_groups = saved_window_layout
            .as_ref()
            .map(|layout| layout.collapsed_asset_groups.clone())
            .unwrap_or_default();
        let sidebar_collapsed = saved_window_layout
            .as_ref()
            .map(|layout| layout.sidebar_collapsed)
            .unwrap_or_else(|| {
                is_main
                    .then(|| restore_plan.as_ref().ok()?.sidebar_collapsed)
                    .flatten()
            });
        let summary_collapsed = saved_window_layout
            .as_ref()
            .map(|layout| layout.summary_collapsed)
            .unwrap_or_else(|| {
                is_main
                    .then(|| restore_plan.as_ref().ok()?.summary_collapsed)
                    .flatten()
            });
        let panes = panes::PaneControls::new(
            saved_window_layout
                .as_ref()
                .map_or_else(Default::default, |layout| layout.panes),
            cx,
        );
        let preferences = asset_book
            .data_directory()
            .map_err(str::to_owned)
            .and_then(crate::preferences::load);
        let (preferences, preferences_error) = match preferences {
            Ok(preferences) => (preferences, None),
            Err(error) => (Preferences::default(), Some(error)),
        };
        let updates = cx.global::<DesktopUpdates>();
        let assets_revision = updates.assets_revision;
        let preferences_revision = updates.preferences_revision;
        let appearance = preferences.theme;
        WorkspaceTheme::apply(theme_mode(appearance, window), cx);
        let settings = settings::SettingsView::new(window, cx);
        let identity_store = asset_book
            .data_directory()
            .map_err(str::to_owned)
            .and_then(|directory| IdentityStore::new(directory.to_path_buf()));
        #[cfg(feature = "mcp")]
        let identity_store = identity_store.map(|store| {
            store.with_trust_generation(desktop.mcp_host_generation.clone())
        });
        let editor = cx.new(|_| {
            EditorWorkspace::new(
                runtime.handle().clone(),
                asset_book
                    .data_directory()
                    .ok()
                    .map(std::path::Path::to_path_buf),
            )
        });
        let close_view = cx.weak_entity();
        editor_context::register_copy_target_guard(&editor, &desktop, window.window_handle(), cx);
        window.on_window_should_close(cx, move |window, cx| {
            close_view
                .update(cx, |view, cx| view.confirm_window_close(window, cx))
                .unwrap_or(true)
        });
        let asset_editor = asset_editor::AssetEditor::new(window, cx);
        let asset_import = asset_import::AssetImport::new(window, cx);
        let trusted_hosts = trusted_hosts::TrustedHostsView::new(cx);
        let asset_filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("筛选分组、标签、主机、用户…"));
        let quick_connect =
            cx.new(|cx| InputState::new(window, cx).placeholder("ssh user@host[:port]"));
        let workbench_focus = cx.focus_handle();
        workbench_focus.focus(window, cx);
        let title_search = palette::TitleSearch::new(window, cx);
        let chrome_events = vec![
            cx.subscribe(&asset_filter, |_, _, _: &InputEvent, cx| cx.notify()),
            cx.subscribe_in(&quick_connect, window, |view, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    view.submit_quick_connect(window, cx);
                }
            }),
            cx.observe_window_appearance(window, |view, window, cx| {
                if matches!(view.appearance, AppearancePreference::System) {
                    WorkspaceTheme::apply(window.appearance().into(), cx);
                }
            }),
            cx.observe_window_bounds(window, |view, window, cx| {
                view.cancel_pane_drag(cx);
                view.update_pane_breakpoints(window);
                if view.is_summary_collapsed(window) {
                    view.stop_active_monitor(cx);
                }
                view.schedule_window_layout_save(window, cx);
            }),
            cx.observe_window_activation(window, |view, window, cx| {
                if window.is_window_active() {
                    match view.asset_book.refresh() {
                        Ok(true) => {
                            view.publish_assets_changed(cx);
                            view.refresh_asset_workbench_title(window, cx);
                        }
                        Ok(false) => {}
                        Err(_) => {
                            #[cfg(feature = "mcp")]
                            view.refresh_mcp_asset_context(cx);
                        }
                    }
                    view.refresh_window_preferences(window, cx);
                    cx.notify();
                } else {
                    view.dismiss_title_search(window, cx);
                    view.revoke_editor_copy(cx);
                    view.cancel_pane_drag(cx);
                    view.cancel_tab_drag(window, cx);
                }
            }),
            cx.observe_global_in::<DesktopUpdates>(window, |view, window, cx| {
                let updates = cx.global::<DesktopUpdates>();
                let revision = updates.assets_revision;
                let preferences_revision = updates.preferences_revision;
                if preferences_revision != view.preferences_revision
                    && let Some(preferences) = updates.preferences.clone()
                {
                    view.preferences_revision = preferences_revision;
                    view.apply_live_preferences(preferences, window, cx);
                }
                if revision != view.assets_revision {
                    if view.asset_book.refresh().is_ok() {
                        view.assets_revision = revision;
                        view.refresh_asset_workbench_title(window, cx);
                    }
                    #[cfg(feature = "mcp")]
                    view.refresh_mcp_asset_context(cx);
                }
                cx.notify();
            }),
        ];
        let poll = cx.spawn_in(window, async move |this, cx| {
            let mut delay = IDLE_INTERVAL;
            loop {
                cx.background_executor().timer(delay).await;
                match this.update_in(cx, |view, window, cx| view.poll_events(window, cx)) {
                    Ok(true) => delay = POLL_INTERVAL,
                    Ok(false) => delay = IDLE_INTERVAL,
                    Err(_) => break,
                }
            }
        });
        let view = Self {
            form,
            retry_tab: None,
            form_error: None,
            recent: Vec::new(),
            asset_book,
            assets_revision,
            identity_store,
            asset_editor,
            suspended_asset_editor: None,
            jump_center: jump_center::JumpCenter::new(window, cx),
            #[cfg(all(feature = "gateway", windows))]
            relay_discovery: relay_discovery::Discovery::default(),
            asset_import,
            trusted_hosts,
            editor,
            closing_prompt: None,
            closing_drafts: false,
            #[cfg(feature = "sync")]
            sync_panel: None,
            #[cfg(feature = "sync")]
            sync_events: None,
            #[cfg(feature = "mcp")]
            mcp_panel: None,
            #[cfg(feature = "mcp")]
            mcp_observer: None,
            #[cfg(feature = "mcp")]
            mcp_session: None,
            #[cfg(feature = "mcp")]
            observed_trust_generation: desktop.mcp_host_generation.load(std::sync::atomic::Ordering::Acquire),
            #[cfg(feature = "mcp")]
            mcp_asset_proof: None,
            #[cfg(feature = "mcp")]
            mcp_scope_watch: None,
            #[cfg(all(feature = "gateway", windows))]
            gateway_panel: None,
            #[cfg(all(feature = "gateway", windows))]
            gateway_events: None,
            selected_target: None,
            hovered_asset_id: None,
            asset_filter,
            asset_history_scroll: gpui_kit::ScrollHandle::new(),
            asset_favorites_only: false,
            collapsed_asset_groups,
            quick_connect,
            workbench_focus,
            palette: None,
            title_search,
            tab_drag: None,
            sidebar_drag: None,
            #[cfg(windows)]
            tab_strip: Rc::new(std::cell::Cell::new(None)),
            sidebar_collapsed,
            summary_collapsed,
            idle_files_open: true,
            panes,
            form_expanded: false,
            appearance,
            preferences,
            preferences_revision,
            preferences_error,
            settings,
            brand: Arc::new(Image::from_bytes(
                ImageFormat::Png,
                include_bytes!("../assets/32x32.png").to_vec(),
            )),
            host_key_focus: cx.focus_handle(),
            reject_host_key_focus: cx.focus_handle(),
            accept_host_key_focus: cx.focus_handle(),
            remember_host_key_focus: cx.focus_handle(),
            sessions: Vec::new(),
            download_notices: std::collections::VecDeque::new(),
            file_drop: None,
            active_id: None,
            opened_once: false,
            desktop,
            is_main,
            asset_window_id,
            saved_window_layout,
            window_state_error,
            window_layout_task: None,
            handoff: None,
            window_notice: None,
            restore_plan,
            test_profile,
            allow_remote,
            fixture: None,
            _poll: poll,
            _chrome_events: chrome_events,
            runtime,
        };
        #[cfg(feature = "sync")]
        let view = {
            let mut view = view;
            if services::owns_automatic_sync(is_main, test_profile) {
                view.ensure_sync_panel(window, cx);
            }
            view
        };
        #[cfg(feature = "mcp")]
        let view = {
            let mut view = view;
            if services::owns_automatic_mcp(is_main, test_profile) {
                view.ensure_mcp_running(window, cx);
            }
            view
        };
        view
    }

    fn publish_preferences(
        &mut self,
        preferences: Preferences,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_live_preferences(preferences, window, cx);
        self.broadcast_preferences(cx);
    }

    fn broadcast_preferences(&mut self, cx: &mut Context<Self>) {
        let update = cx.global_mut::<DesktopUpdates>();
        update.preferences_revision = update.preferences_revision.wrapping_add(1);
        update.preferences = Some(self.preferences.clone());
        self.preferences_revision = update.preferences_revision;
    }

    fn refresh_window_preferences(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self
            .asset_book
            .data_directory()
            .map_err(str::to_owned)
            .and_then(crate::preferences::load)
        {
            Ok(preferences) => {
                let changed = preferences != self.preferences;
                self.preferences_error = None;
                if changed {
                    self.publish_preferences(preferences, window, cx);
                }
            }
            Err(error) => self.preferences_error = Some(error),
        }
    }

    fn apply_live_preferences(
        &mut self,
        preferences: Preferences,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.preferences == preferences {
            return;
        }
        let theme_changed = self.appearance != preferences.theme;
        let terminal_changed = self.preferences.terminal() != preferences.terminal();
        let transfer_changed = self.preferences.transfer_limit != preferences.transfer_limit;
        self.appearance = preferences.theme;
        if theme_changed {
            WorkspaceTheme::apply(theme_mode(self.appearance, window), cx);
        }
        for session in &self.sessions {
            if terminal_changed {
                session.terminal.update(cx, |terminal, cx| {
                    terminal.set_preferences(preferences.terminal(), cx)
                });
            }
            if transfer_changed {
                session.files.update(cx, |files, cx| {
                    files.set_transfer_concurrency(preferences.transfer_limit, window, cx)
                });
            }
        }
        self.preferences = preferences;
        cx.notify();
    }

    fn publish_assets_changed(&mut self, cx: &mut Context<Self>) {
        #[cfg(feature = "mcp")]
        {
            self.desktop
                .mcp_asset_generation
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            self.refresh_mcp_asset_context(cx);
        }
        self.publish_jump_view_changed(cx);
    }

    fn publish_jump_view_changed(&mut self, cx: &mut Context<Self>) {
        let update = cx.global_mut::<DesktopUpdates>();
        update.assets_revision = update.assets_revision.wrapping_add(1);
        self.assets_revision = update.assets_revision;
    }

    fn matching_targets(&self, search: &str) -> impl Iterator<Item = &Target> {
        let search = search.trim().to_lowercase();
        self.recent
            .iter()
            .filter(move |target| target.title().to_lowercase().contains(&search))
    }

    fn search_connections(&self, search: &str) -> Vec<SearchMatch> {
        let search = search.trim().to_lowercase();
        let assets = &self.asset_book.entries().assets;
        let mut matches: Vec<_> = assets
            .iter()
            .filter(|asset| asset_matches(asset, &search))
            .map(|asset| {
                let target = Target::from_asset(asset);
                SearchMatch {
                    label: if self.jump_only(asset) {
                        format!("{} · {} · 跳板", asset.name, target.title())
                    } else {
                        format!("{} · {}", asset.name, target.title())
                    },
                    target,
                    asset: Some(asset.id.clone()),
                }
            })
            .collect();
        matches.extend(
            self.matching_targets(&search)
                .filter(|target| {
                    !assets
                        .iter()
                        .any(|asset| Target::from_asset(asset) == **target)
                })
                .map(|target| SearchMatch {
                    label: target.title(),
                    target: target.clone(),
                    asset: None,
                }),
        );
        matches
    }

    fn focus_connection_search(
        &mut self,
        _: &FocusConnectionSearch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_global_search(window, cx);
    }

    fn select_search_result(
        &mut self,
        result: &SearchMatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(asset) = &result.asset {
            if self.asset_book.entries().assets.iter().any(|item| item.id == *asset && self.jump_only(item)) {
                self.open_jump_center(jump_center::Page::Role(asset.clone()), window, cx);
                return;
            }
            self.select_asset(asset, window, cx);
        } else {
            self.select_target(&result.target, window, cx);
        }
    }

    fn jump_only(&self, asset: &myshelltool_core::ConnectionAsset) -> bool {
        crate::jump_settings::jump_only(asset, self.asset_book.jump_settings().ok())
    }

    fn select_asset(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.populate_asset(id, true, window, cx);
    }

    fn select_asset_quiet(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.populate_asset(id, false, window, cx);
    }

    fn populate_asset(
        &mut self,
        id: &str,
        expand_form: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(asset) = self
            .asset_book
            .entries()
            .assets
            .iter()
            .find(|asset| asset.id == id)
            .cloned()
        else {
            return;
        };
        let target = Target::from_asset(&asset);
        let existing = self
            .sessions
            .iter()
            .rev()
            .find(|session| {
                session.asset_id.as_deref() == Some(asset.id.as_str())
                    && session.target == target
                    && session.transport.is_some()
            })
            .map(|session| session.id);
        self.fill_target_with_mode(&target, expand_form, window, cx);
        self.form.configure_asset(asset, window, cx);
        if let Some(existing) = existing {
            self.activate(existing, window, cx);
        } else if expand_form {
            if self.allow_remote
                && self.form.method == myshelltool_desktop::auth::AuthMethod::Password
            {
                self.form.password.focus_handle(cx).focus(window, cx);
            } else {
                self.form.host.focus_handle(cx).focus(window, cx);
            }
        }
        cx.notify();
    }

    fn select_target(&mut self, target: &Target, window: &mut Window, cx: &mut Context<Self>) {
        self.fill_target(target, window, cx);
        if let Some(id) = self
            .sessions
            .iter()
            .rev()
            .find(|session| &session.target == target && session.transport.is_some())
            .map(|session| session.id)
        {
            self.activate(id, window, cx);
        } else if self.allow_remote {
            self.form.password.focus_handle(cx).focus(window, cx);
        } else {
            self.form.host.focus_handle(cx).focus(window, cx);
        }
    }

    fn show_connection_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_manual_retry(window, cx);
        if self.is_sidebar_collapsed(window) {
            self.change_sidebar_preference(false, window);
        }
        self.form_expanded = true;
        self.form.host.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn submit_quick_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.quick_connect.read(cx).value();
        match Target::parse_quick(&input) {
            Ok(target) => {
                self.fill_target(&target, window, cx);
                self.quick_connect
                    .update(cx, |input, cx| input.set_value("", window, cx));
                if self.fixture_target().as_ref() == Some(&target) || !self.allow_remote {
                    self.connect(window, cx);
                } else {
                    self.form.password.focus_handle(cx).focus(window, cx);
                }
            }
            Err(error) => {
                self.form_error = Some(error);
                cx.notify();
            }
        }
    }
}

fn theme_mode(preference: AppearancePreference, window: &Window) -> ThemeMode {
    match preference {
        AppearancePreference::System => window.appearance().into(),
        AppearancePreference::Light => ThemeMode::Light,
        AppearancePreference::Dark => ThemeMode::Dark,
    }
}
