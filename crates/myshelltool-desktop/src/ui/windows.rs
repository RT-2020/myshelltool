use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use gpui_kit::component::TitleBar;
use gpui_kit::{
    AnyWindowHandle, App, AppContext, Bounds, Context, Entity, Pixels, Size, Task, TitlebarOptions,
    WeakEntity, Window, WindowBounds, WindowOptions, point, px, size,
};
use myshelltool_desktop::editor::{EditorTarget, EditorWorkspace};
use tokio::runtime::Runtime;

use super::{
    DesktopUpdates, Session, SessionState, Workbench,
    panes::MIN_WORKBENCH_WIDTH,
    window_state::{Placement, WindowLayout, WindowState},
};
use crate::assets::AssetBook;

pub struct Desktop {
    pub(super) runtime: Rc<Runtime>,
    pub(super) profile: Option<String>,
    pub(super) allow_remote: bool,
    #[cfg(feature = "mcp")]
    pub(super) mcp_asset_generation: std::sync::Arc<std::sync::atomic::AtomicU64>,
    #[cfg(feature = "mcp")]
    pub(super) mcp_host_generation: std::sync::Arc<std::sync::atomic::AtomicU64>,
    next_session: Cell<usize>,
    main: RefCell<Option<WindowPeer>>,
    windows: RefCell<Vec<WindowPeer>>,
    asset_windows: RefCell<BTreeMap<String, WindowPeer>>,
    opening_assets: RefCell<BTreeSet<String>>,
    #[cfg(feature = "update")]
    pub(super) update_panel:
        RefCell<Option<Entity<myshelltool_desktop::update_panel::UpdatePanel>>>,
    #[cfg(feature = "update")]
    pub(super) update_events: RefCell<Option<gpui_kit::Subscription>>,
    #[cfg(feature = "update")]
    pub(super) upgrading: Cell<bool>,
}

#[derive(Clone)]
struct WindowPeer {
    handle: AnyWindowHandle,
    view: WeakEntity<Workbench>,
    editor: WeakEntity<EditorWorkspace>,
    asset_id: Option<String>,
    is_main: bool,
    #[cfg(windows)]
    native: Option<super::window_drag::NativeWindow>,
}

fn transfer_handoff<C, T, S>(
    target: Option<T>,
    context: &mut C,
    take: impl FnOnce(&mut C) -> Option<S>,
    adopt: impl FnOnce(T, S, &mut C),
) -> bool {
    let Some(target) = target else { return false };
    let Some(session) = take(context) else {
        return false;
    };
    adopt(target, session, context);
    true
}

fn startup_geometry(work_area: Option<Bounds<Pixels>>) -> (Bounds<Pixels>, Size<Pixels>) {
    let preferred = size(px(1152.), px(736.));
    let minimum = size(px(MIN_WORKBENCH_WIDTH), px(600.));
    let bounds = match work_area {
        Some(area) => Bounds::centered_at(area.center(), preferred.min(&area.size)),
        None => Bounds::new(point(px(0.), px(0.)), preferred),
    };
    (bounds, minimum.min(&bounds.size))
}

impl Desktop {
    pub fn new(runtime: Runtime, profile: Option<String>, allow_remote: bool) -> Rc<Self> {
        Rc::new(Self {
            runtime: Rc::new(runtime),
            profile,
            allow_remote,
            #[cfg(feature = "mcp")]
            mcp_asset_generation: Default::default(),
            #[cfg(feature = "mcp")]
            mcp_host_generation: Default::default(),
            next_session: Cell::new(0),
            main: RefCell::new(None),
            windows: RefCell::new(Vec::new()),
            asset_windows: RefCell::new(BTreeMap::new()),
            opening_assets: RefCell::new(BTreeSet::new()),
            #[cfg(feature = "update")]
            update_panel: RefCell::new(None),
            #[cfg(feature = "update")]
            update_events: RefCell::new(None),
            #[cfg(feature = "update")]
            upgrading: Cell::new(false),
        })
    }

    pub(super) fn allocate_session(&self) -> usize {
        let id = self.next_session.get();
        self.next_session.set(id + 1);
        id
    }

    #[cfg(feature = "mcp")]
    pub(super) fn mcp_path_available(&self, path: &str, cx: &App) -> bool {
        self.windows.borrow().iter().all(|peer| {
            peer.editor
                .upgrade()
                .is_none_or(|editor| !editor.read(cx).mcp_path_open(path, cx))
        })
    }

    pub(super) fn other_window_has_copy_target(
        &self,
        source: AnyWindowHandle,
        target: &EditorTarget,
        cx: &App,
    ) -> bool {
        let windows = self.windows.borrow();
        windows
            .iter()
            .filter(|peer| peer.handle != source)
            .any(|peer| {
                peer.editor
                    .upgrade()
                    .is_some_and(|editor| editor.read(cx).copy_target_is_open(target, cx))
            })
    }

    #[cfg(feature = "sync")]
    pub(super) fn blocks_automatic_sync(&self, owner: AnyWindowHandle, cx: &App) -> bool {
        #[cfg(feature = "update")]
        if self.upgrading.get() {
            return true;
        }
        if self
            .main
            .borrow()
            .as_ref()
            .is_none_or(|main| main.handle != owner)
            || !cx.windows().contains(&owner)
        {
            return true;
        }
        let mut owner_registered = false;
        for peer in self.windows.borrow().iter() {
            let Some(view) = peer.view.upgrade() else {
                continue;
            };
            let view = view.read(cx);
            if view.closing_prompt.is_some()
                || view.closing_drafts
                || view.asset_import.is_open()
                || view.asset_editor.is_open()
            {
                return true;
            }
            if peer.handle == owner {
                owner_registered = peer.is_main && !view.test_profile;
            } else if view
                .sync_panel
                .as_ref()
                .is_some_and(|panel| panel.read(cx).blocks_automatic_sync())
            {
                return true;
            }
        }
        !owner_registered
    }

    pub fn open(
        self: &Rc<Self>,
        is_main: bool,
        cx: &mut App,
    ) -> Task<gpui_kit::Result<(AnyWindowHandle, Entity<Workbench>)>> {
        self.open_workbench(is_main, None, cx)
    }

    pub fn open_startup(
        self: &Rc<Self>,
        cx: &mut App,
    ) -> Task<gpui_kit::Result<(AnyWindowHandle, Entity<Workbench>)>> {
        let opening = self.open(true, cx);
        cx.spawn(async move |cx| {
            let (window, workbench) = opening.await?;
            cx.update(|cx| {
                workbench.update(cx, |view, cx| {
                    if view.preferences_error.is_none()
                        && view.preferences.restore_asset_windows_on_start
                    {
                        view.restore_asset_workspaces(cx);
                    }
                })
            });
            Ok((window, workbench))
        })
    }

    fn open_workbench(
        self: &Rc<Self>,
        is_main: bool,
        asset_id: Option<String>,
        cx: &mut App,
    ) -> Task<gpui_kit::Result<(AnyWindowHandle, Entity<Workbench>)>> {
        if cx.try_global::<DesktopUpdates>().is_none() {
            cx.set_global(DesktopUpdates::default());
        }
        let title = match (self.profile.is_some(), is_main, asset_id.is_some()) {
            (true, _, _) => "myshelltool · 隔离测试",
            (false, true, _) => "myshelltool · 原生 SSH 终端",
            (false, false, true) => "myshelltool · 资产工作区",
            (false, false, false) => "myshelltool · 会话窗口",
        };
        let directory = AssetBook::profile_directory(self.profile.as_deref());
        let saved = directory
            .as_deref()
            .map_err(Clone::clone)
            .and_then(WindowState::load);
        let state_error = saved.as_ref().err().cloned();
        let layout = saved
            .ok()
            .and_then(|state| state.layout(is_main, asset_id.as_deref()).cloned());
        let placement = layout.as_ref().and_then(|layout| layout.placement.as_ref());
        let restored_display = placement.and_then(|placement| {
            cx.displays().into_iter().find(|display| {
                display
                    .uuid()
                    .is_ok_and(|id| id.to_string() == placement.display)
            })
        });
        let display = restored_display
            .clone()
            .or_else(|| cx.active_display())
            .or_else(|| cx.primary_display());
        let display_id = display.as_ref().map(|display| display.id());
        let (bounds, minimum) =
            startup_geometry(display.as_ref().map(|display| display.visible_bounds()));
        let bounds = if let (Some(display), Some(placement)) = (restored_display, placement) {
            placement.fit(display.visible_bounds(), minimum)
        } else {
            bounds
        };
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(minimum),
            display_id,
            titlebar: Some(TitlebarOptions {
                title: Some(title.into()),
                ..TitleBar::title_bar_options()
            }),
            ..TitleBar::window_options()
        };
        let desktop = self.clone();
        gpui_kit::open_window(options, cx, move |window, cx| {
            let view = cx.new(|cx| {
                Workbench::new(
                    desktop.clone(),
                    is_main,
                    asset_id.clone(),
                    layout,
                    state_error,
                    window,
                    cx,
                )
            });
            let peer = WindowPeer {
                handle: window.window_handle(),
                view: view.downgrade(),
                editor: view.read(cx).editor.downgrade(),
                asset_id: asset_id.clone(),
                is_main,
                #[cfg(windows)]
                native: super::window_drag::NativeWindow::from_window(window),
            };
            desktop
                .windows
                .borrow_mut()
                .retain(|peer| peer.view.upgrade().is_some());
            desktop.windows.borrow_mut().push(peer.clone());
            if is_main {
                *desktop.main.borrow_mut() = Some(peer.clone());
            }
            if let Some(id) = asset_id {
                desktop.asset_windows.borrow_mut().insert(id, peer);
            }
            view
        })
    }

    fn open_asset(self: &Rc<Self>, id: &str, source: WeakEntity<Workbench>, cx: &mut App) {
        let existing = self.asset_windows.borrow().get(id).cloned();
        if let Some(existing) = existing
            && existing.view.upgrade().is_some()
            && existing
                .handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            return;
        }
        if !self.opening_assets.borrow_mut().insert(id.to_owned()) {
            return;
        }
        let id = id.to_owned();
        let task = self.open_workbench(false, Some(id.clone()), cx);
        let desktop = self.clone();
        cx.spawn(async move |cx| {
            let opened = task.await;
            desktop.opening_assets.borrow_mut().remove(&id);
            match opened {
                Ok((handle, view)) => {
                    let _ = handle.update(cx, |_, window, cx| {
                        view.update(cx, |view, cx| {
                            if let Some(asset) = view
                                .asset_book
                                .entries()
                                .assets
                                .iter()
                                .find(|asset| asset.id == id)
                                .cloned()
                            {
                                view.prepare_asset_workspace(asset, window, cx);
                                view.persist_window_layout(window, true, cx);
                            } else {
                                view.window_notice = Some("资产已从原生列表移除，未连接主机。");
                                cx.notify();
                            }
                        });
                    });
                }
                Err(_) => {
                    let _ = source.update(cx, |view, cx| {
                        view.window_notice = Some("无法打开资产工作区。");
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    pub(super) fn close_member(
        &self,
        is_main: bool,
        id: Option<&str>,
        handle: AnyWindowHandle,
    ) -> bool {
        self.windows
            .borrow_mut()
            .retain(|peer| peer.handle != handle);
        if is_main {
            let mut main = self.main.borrow_mut();
            if main.as_ref().is_some_and(|peer| peer.handle == handle) {
                *main = None;
            }
        }
        if let Some(id) = id {
            let mut windows = self.asset_windows.borrow_mut();
            if windows.get(id).is_some_and(|peer| peer.handle == handle) {
                windows.remove(id);
            }
        }
        // Closing an individual asset window removes it only while a main window owns
        // the roster. Closing the rest of an application after the main preserves it.
        is_main || self.main.borrow().is_none()
    }

    #[cfg(feature = "update")]
    pub(super) fn idle_for_upgrade(&self, requesting_window: AnyWindowHandle, cx: &App) -> bool {
        let active = cx.windows();
        let peers = self.windows.borrow();
        active.contains(&requesting_window)
            && active.iter().all(|handle| {
                peers
                    .iter()
                    .find(|peer| peer.handle == *handle)
                    .and_then(|peer| peer.view.upgrade())
                    .is_some_and(|view| {
                        view.read(cx)
                            .idle_for_upgrade(*handle == requesting_window, cx)
                    })
            })
            && self.opening_assets.borrow().is_empty()
    }
}

impl Workbench {
    pub(super) fn open_window_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use super::controls::{quiet, secondary};
        use gpui_kit::{
            InteractiveElement, ParentElement, StatefulInteractiveElement, Styled,
            component::WindowExt, div,
        };
        use myshelltool_desktop::theme::WorkspaceTheme;
        let active = cx.windows();
        let origin = window.window_handle();
        let owner = cx.weak_entity();
        let entries = self
            .desktop
            .windows
            .borrow()
            .iter()
            .filter(|peer| active.contains(&peer.handle))
            .map(|peer| {
                let label = peer
                    .asset_id
                    .as_ref()
                    .map(|id| {
                        self.asset_book
                            .entries()
                            .assets
                            .iter()
                            .find(|asset| &asset.id == id)
                            .map_or_else(
                                || "已移除的资产工作区".to_owned(),
                                |asset| asset.name.clone(),
                            )
                    })
                    .unwrap_or_else(|| {
                        if peer.is_main {
                            "主工作台".into()
                        } else {
                            "会话窗口".into()
                        }
                    });
                (peer.handle, label)
            })
            .collect::<Vec<_>>();
        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = WorkspaceTheme::read(cx);
            let owner = owner.clone();
            myshelltool_desktop::dialog_style::workbench_dialog(dialog, px(460.), theme)
                .title("原生窗口列表")
                .child(
                    div()
                        .id("native-window-list")
                        .flex()
                        .flex_col()
                        .gap_2()
                        .max_h(px(300.))
                        .overflow_y_scroll()
                        .children(entries.iter().enumerate().map(|(index, (handle, label))| {
                            let handle = *handle;
                            quiet(("focus-workbench-window", index), theme.text, cx)
                                .label(if handle == origin {
                                    format!("{label} · 当前窗口")
                                } else {
                                    label.clone()
                                })
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    if handle != origin {
                                        let _ = handle
                                            .update(cx, |_, window, _| window.activate_window());
                                    }
                                })
                        })),
                )
                .child(
                    secondary("restore-asset-windows", cx)
                        .label("恢复上次打开的资产工作区")
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let _ = owner.update(cx, |view, cx| view.restore_asset_workspaces(cx));
                        }),
                )
        });
    }

    pub(super) fn open_asset_workspace(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self
            .asset_book
            .entries()
            .assets
            .iter()
            .any(|asset| asset.id == id)
        {
            return;
        }
        self.desktop.open_asset(id, cx.weak_entity(), cx);
    }

    pub(super) fn restore_asset_workspaces(&mut self, cx: &mut Context<Self>) {
        const MAX_RESTORED_WINDOWS: usize = 16;
        let result = self.asset_book.refresh().and_then(|_| {
            self.asset_book
                .data_directory()
                .map_err(str::to_owned)
                .and_then(WindowState::load)
        });
        match result {
            Ok(state) => {
                let ids = state
                    .open_assets()
                    .filter(|id| {
                        self.asset_book
                            .entries()
                            .assets
                            .iter()
                            .filter(|asset| &asset.id == id)
                            .take(2)
                            .count()
                            == 1
                    })
                    .map(str::to_owned)
                    .take(MAX_RESTORED_WINDOWS + 1)
                    .collect::<Vec<_>>();
                if ids.len() > MAX_RESTORED_WINDOWS {
                    self.window_notice =
                        Some("待恢复的资产工作区超过 16 个，未打开窗口。请逐个打开所需资产。");
                    cx.notify();
                    return;
                }
                self.window_notice = Some(if ids.is_empty() {
                    "没有可恢复的资产工作区。"
                } else {
                    "正在恢复资产工作区。需要连接时请手动发起。"
                });
                for id in ids {
                    self.open_asset_workspace(&id, cx);
                }
            }
            Err(_) => self.window_notice = Some("无法读取资产工作区记录，原文件已保留。"),
        }
        cx.notify();
    }

    pub(super) fn prepare_asset_workspace(
        &mut self,
        asset: myshelltool_core::ConnectionAsset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refresh_asset_workbench_title(window, cx);
        let sidebar = self.sidebar_collapsed;
        let sidebar_expanded = self.panes.expanded_below_breakpoint.sidebar;
        self.fill_target(&super::Target::from_asset(&asset), window, cx);
        if self.saved_window_layout.is_some() {
            self.sidebar_collapsed = sidebar;
            self.panes.expanded_below_breakpoint.sidebar = sidebar_expanded;
        }
        self.form.configure_asset(asset, window, cx);
        cx.notify();
    }

    pub(super) fn refresh_asset_workbench_title(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.invalidate_changed_reconnect_views();
        let Some(id) = &self.asset_window_id else {
            return;
        };
        let (label, missing, identity_changed) = {
            let mut matches = self
                .asset_book
                .entries()
                .assets
                .iter()
                .filter(|asset| &asset.id == id);
            let asset = matches.next().filter(|_| matches.next().is_none());
            let identity_changed = self
                .form
                .asset
                .as_ref()
                .filter(|before| &before.id == id)
                .is_some_and(|before| {
                    asset.is_none_or(|asset| bound_asset_identity_changed(before, asset))
                });
            let label = asset.map_or("已移除的资产工作区", |asset| &asset.name);
            (label.to_owned(), asset.is_none(), identity_changed)
        };
        let test = if self.test_profile {
            " · 隔离测试"
        } else {
            ""
        };
        window.set_window_title(&format!("{label} · myshelltool{test}"));
        if identity_changed || missing {
            self.revoke_editor_copy(cx);
            self.cancel_manual_retry(window, cx);
            self.form.clear_secrets(window, cx);
        }
        if missing {
            self.window_notice =
                Some("关联资产已移除。当前会话及文件仍保留，请在结束工作后关闭窗口。");
            cx.notify();
        } else if identity_changed {
            self.window_notice =
                Some("关联资产的登录身份已变化。当前会话和编辑仍保留，重新连接前请核对资产。");
            cx.notify();
        }
    }

    pub(super) fn persist_window_layout(
        &mut self,
        window: &Window,
        keep: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.is_main && self.asset_window_id.is_none() {
            return;
        }
        let layout = self.current_window_layout(window, cx);
        match self.store_window_layout(layout, keep) {
            Ok(()) => self.window_state_error = None,
            Err(error) => self.window_state_error = Some(error),
        }
        cx.notify();
    }

    fn current_window_layout(&self, window: &Window, cx: &Context<Self>) -> WindowLayout {
        WindowLayout {
            sidebar_collapsed: self.sidebar_collapsed,
            summary_collapsed: self.summary_collapsed,
            panes: self.panes.persisted_sizes(),
            collapsed_asset_groups: self.collapsed_asset_groups.clone(),
            placement: Placement::capture(window, cx).or_else(|| {
                self.saved_window_layout
                    .as_ref()
                    .and_then(|layout| layout.placement.clone())
            }),
        }
    }

    fn store_window_layout(&mut self, layout: WindowLayout, keep: bool) -> Result<(), String> {
        WindowState::persist(
            self.asset_book.data_directory()?,
            self.is_main,
            self.asset_window_id.as_deref(),
            layout.clone(),
            keep,
        )?;
        self.saved_window_layout = Some(layout);
        Ok(())
    }

    pub(super) fn reset_window_layout(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.cancel_pane_drag(cx);
        let mut layout = self.current_window_layout(window, cx);
        layout.sidebar_collapsed = None;
        layout.summary_collapsed = None;
        layout.panes = Default::default();
        if self.is_main || self.asset_window_id.is_some() {
            self.store_window_layout(layout, true)?;
        }
        self.window_layout_task = None;
        self.sidebar_collapsed = None;
        self.summary_collapsed = None;
        self.panes.expanded_below_breakpoint = Default::default();
        self.panes.sizes = Default::default();
        self.window_state_error = None;
        if self.is_summary_collapsed(window) {
            self.stop_active_monitor(cx);
        }
        cx.notify();
        Ok(())
    }

    pub(super) fn schedule_window_layout_save(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_main && self.asset_window_id.is_none() {
            return;
        }
        if self.asset_window_id.as_ref().is_some_and(|id| {
            !self
                .asset_book
                .entries()
                .assets
                .iter()
                .any(|asset| &asset.id == id)
        }) {
            return;
        }
        self.window_layout_task = Some(cx.spawn_in(window, async move |view, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(300))
                .await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.window_layout_task = None;
                view.persist_window_layout(window, true, cx);
            });
        }));
    }

    pub(super) fn open_additional_window(&mut self, cx: &mut Context<Self>) {
        gpui_kit::TaskExt::detach_and_log_err(self.desktop.open(false, cx), cx);
    }

    pub(super) fn handoff_session(
        &mut self,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handoff_session_to(id, false, window, cx);
    }

    #[cfg(windows)]
    pub(super) fn detach_session_to_new_window(
        &mut self,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handoff_session_to(id, true, window, cx);
    }

    fn handoff_session_to(
        &mut self,
        id: usize,
        new_window: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.handoff.is_some() {
            return;
        }
        if !self.session_can_move(id, cx) {
            self.window_notice = Some("当前会话正在认证、传输或编辑文件，请先结束活动后移动。");
            cx.notify();
            return;
        }
        self.window_notice = None;
        let open = if new_window {
            Some(self.desktop.open(false, cx))
        } else if self.is_main
            || self
                .desktop
                .main
                .borrow()
                .as_ref()
                .is_none_or(|peer| peer.view.upgrade().is_none())
        {
            Some(self.desktop.open(!self.is_main, cx))
        } else {
            None
        };
        let origin = window.window_handle();
        let opened_for_handoff = open.is_some();
        let main = self.desktop.main.borrow().clone();
        let desktop = self.desktop.clone();
        self.handoff = Some(cx.spawn_in(window, async move |source, cx| {
            let peer = if let Some(open) = open {
                open.await.ok().and_then(|(handle, _)| {
                    desktop
                        .windows
                        .borrow()
                        .iter()
                        .find(|peer| peer.handle == handle)
                        .cloned()
                })
            } else {
                main
            };
            let Some(peer) = peer else {
                let _ = source.update(cx, |view, cx| {
                    view.handoff = None;
                    view.window_notice = Some("无法打开目标窗口，会话仍在当前窗口。");
                    cx.notify();
                });
                return;
            };
            let moved = peer
                .handle
                .update(cx, |_, window, cx| {
                    // Target is validated before taking ownership; no asynchronous step can
                    // close it between removal from the source and adoption here.
                    if peer.handle == origin {
                        return false;
                    }
                    let moved = transfer_handoff(
                        peer.view.upgrade(),
                        cx,
                        |cx| {
                            source
                                .update(cx, |view, cx| view.take_handoff(id, cx))
                                .ok()
                                .flatten()
                        },
                        |target, session, cx| {
                            target.update(cx, |view, cx| view.adopt_handoff(session, window, cx))
                        },
                    );
                    if moved {
                        window.activate_window();
                    } else if opened_for_handoff
                        && peer
                            .view
                            .upgrade()
                            .is_some_and(|target| target.read(cx).session_window_is_empty())
                    {
                        window.remove_window();
                    }
                    moved
                })
                .unwrap_or(false);
            let _ = source.update(cx, |view, cx| {
                view.handoff = None;
                if !moved {
                    view.window_notice = Some("会话未移动，请确认目标窗口与会话状态后重试。");
                }
                cx.notify();
            });
        }));
    }

    #[cfg(windows)]
    pub(super) fn direct_tab_handoff(
        &mut self,
        id: usize,
        origin: AnyWindowHandle,
        release: super::window_drag::Release,
        cx: &mut Context<Self>,
    ) {
        use super::window_drag::DropSurface;
        let DropSurface::Workbench(hit) = release.surface else {
            return;
        };
        if self.handoff.is_some() || !self.session_can_move(id, cx) {
            return;
        }
        let member = self
            .desktop
            .windows
            .borrow()
            .iter()
            .find(|peer| {
                peer.handle != origin && peer.native == Some(hit) && peer.view.upgrade().is_some()
            })
            .cloned();
        let Some(member) = member else { return };
        let desktop = self.desktop.clone();
        let source = cx.weak_entity();
        cx.defer(move |cx| {
            if !release.still_matches() {
                return;
            }
            let registered = |handle, view: &WeakEntity<Workbench>| {
                desktop
                    .windows
                    .borrow()
                    .iter()
                    .any(|peer| peer.handle == handle && peer.view == *view)
            };
            if !registered(origin, &source) || !registered(member.handle, &member.view) {
                return;
            }
            let _ = member.handle.update(cx, |_, window, cx| {
                let Some(receiver) = member.view.upgrade() else {
                    return;
                };
                let target_accepts = receiver.update(cx, |view, cx| {
                    let Some(strip) = view.tab_strip.get() else {
                        return false;
                    };
                    strip.viewport == window.viewport_size()
                        && strip.scale == window.scale_factor()
                        && release.inside_session_strip(window, strip.bounds)
                        && view.direct_receiver_ready(&desktop, id, window, cx)
                });
                if !target_accepts {
                    return;
                }
                let Some(session) = source
                    .update(cx, |view, cx| {
                        if Rc::ptr_eq(&view.desktop, &desktop) && view.handoff.is_none() {
                            view.take_handoff(id, cx)
                        } else {
                            None
                        }
                    })
                    .ok()
                    .flatten()
                else {
                    return;
                };
                receiver.update(cx, |view, cx| view.adopt_handoff(session, window, cx));
                window.activate_window();
            });
        });
    }

    #[cfg(windows)]
    pub(super) fn direct_receiver_ready(
        &self,
        desktop: &Rc<Desktop>,
        session: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        Rc::ptr_eq(&self.desktop, desktop)
            && !self.shortcuts_blocked(window, cx)
            && self.handoff.is_none()
            && self.palette.is_none()
            && !self.editor.read(cx).has_unsaved(cx)
            && !self.editor.read(cx).has_pending_operations(cx)
            && !self.sessions.iter().any(|existing| existing.id == session)
    }

    fn session_window_is_empty(&self) -> bool {
        !self.opened_once && self.sessions.is_empty()
    }

    fn session_can_move(&self, id: usize, cx: &App) -> bool {
        self.retry_tab != Some(id)
            && !self.editor.read(cx).has_unsaved(cx)
            && self.sessions.iter().any(|session| {
                session.id == id
                    && matches!(
                        session.state,
                        SessionState::Connected | SessionState::Closed | SessionState::Failed(_)
                    )
                    && session
                        .tunnels
                        .as_ref()
                        .is_none_or(|panel| panel.read(cx).can_detach_for_handoff())
                    && session.files.read(cx).can_detach_for_handoff()
                    && session.terminal.read(cx).can_detach_for_handoff()
            })
    }

    fn take_handoff(&mut self, id: usize, cx: &mut Context<Self>) -> Option<Session> {
        if !self.session_can_move(id, cx) {
            return None;
        }
        let index = self.sessions.iter().position(|session| session.id == id)?;
        let session = self.sessions.remove(index);
        session
            .terminal
            .update(cx, |terminal, _| terminal.invalidate_web_links());
        if self.active_id == Some(id) {
            #[cfg(feature = "mcp")]
            self.revoke_editor_suggestion(cx);
            self.invalidate_file_drop();
            self.active_id = self
                .sessions
                .get(index)
                .or_else(|| self.sessions.last())
                .map(|session| session.id);
        }
        #[cfg(feature = "mcp")]
        self.revoke_inactive_mcp_session(cx);
        self.update_editor_context(cx);
        cx.notify();
        Some(session)
    }
}

fn bound_asset_identity_changed(
    before: &myshelltool_core::ConnectionAsset,
    after: &myshelltool_core::ConnectionAsset,
) -> bool {
    super::Target::from_asset(before) != super::Target::from_asset(after)
        || before.jump_host != after.jump_host
        || before.auth_method != after.auth_method
        || before.credential_id != after.credential_id
        || before.private_key_path != after.private_key_path
        || before.private_key_credential_id != after.private_key_credential_id
        || before.passphrase_credential_id != after.passphrase_credential_id
}

#[cfg(test)]
mod tests {
    use super::{Bounds, point, px, size, startup_geometry, transfer_handoff};

    #[test]
    fn initial_size_and_minimum_fit_the_selected_work_area() {
        let small = Bounds::new(point(px(-720.), px(40.)), size(px(720.), px(530.)));
        assert_eq!(startup_geometry(Some(small)), (small, small.size));
        let normal = Bounds::new(point(px(100.), px(20.)), size(px(1600.), px(900.)));
        let (bounds, minimum) = startup_geometry(Some(normal));
        assert_eq!(bounds.center(), normal.center());
        assert_eq!(bounds.size, size(px(1152.), px(736.)));
        assert_eq!(minimum, size(px(800.), px(600.)));
    }

    #[test]
    fn unavailable_destination_leaves_the_source_resource_intact() {
        let handle = Box::new(42);
        let identity = std::ptr::from_ref(handle.as_ref());
        let mut source = Some(handle);
        assert!(!transfer_handoff(
            None::<()>,
            &mut source,
            Option::take,
            |_, _, _| panic!("destination is unavailable")
        ));
        assert_eq!(std::ptr::from_ref(source.as_deref().unwrap()), identity);
    }

    #[test]
    fn a_session_removed_while_the_destination_opens_is_not_adopted() {
        let mut source: Option<u8> = None;
        assert!(!transfer_handoff(
            Some(()),
            &mut source,
            Option::take,
            |_, _, _| panic!("session is unavailable")
        ));
    }

    #[test]
    fn successful_handoff_transfers_the_original_handle_once() {
        let handle = Box::new(42);
        let identity = std::ptr::from_ref(handle.as_ref());
        let mut source = Some(handle);
        let mut destination = None;
        assert!(transfer_handoff(
            Some(&mut destination),
            &mut source,
            Option::take,
            |dst, value, _| *dst = Some(value)
        ));
        assert!(source.is_none());
        assert_eq!(
            std::ptr::from_ref(destination.as_deref().unwrap()),
            identity
        );
    }
}
