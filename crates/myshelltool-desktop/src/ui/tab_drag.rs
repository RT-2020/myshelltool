use std::{cell::Cell, rc::Rc};

use gpui_kit::component::button::Button;
use gpui_kit::{
    AnyWindowHandle, AppContext, Bounds, Context, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, MouseUpEvent, ParentElement, Pixels, Point, Render, Styled, Window, div, px,
};
use myshelltool_core::ConnectionAssetStore;
use myshelltool_desktop::theme::WorkspaceTheme;

#[cfg(windows)]
use super::window_drag::{Capture, DropSurface};
use super::{
    SessionState, Workbench,
    asset_tree::{self, GroupPlacement},
    controls::{RADIUS, TEXT_SMALL},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct SessionTabDrag {
    origin: AnyWindowHandle,
    session: usize,
}

pub(super) struct PendingTabDrag {
    tab: SessionTabDrag,
    released_left: bool,
    #[cfg(windows)]
    native: Option<Capture>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum SidebarDragSource {
    Asset(String),
    Group(String),
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct SidebarDrag {
    origin: AnyWindowHandle,
    source: SidebarDragSource,
}

impl SidebarDrag {
    pub(super) fn can_drop_on(&self, group: &str, window: &Window) -> bool {
        self.origin == window.window_handle()
            && match &self.source {
                SidebarDragSource::Asset(_) => true,
                SidebarDragSource::Group(source) => asset_tree::can_reorder_group(source, group),
            }
    }
}

pub(super) struct PendingSidebarDrag {
    drag: SidebarDrag,
    snapshot: ConnectionAssetStore,
    released_left: Option<Point<Pixels>>,
    #[cfg(windows)]
    native: Option<Capture>,
}

#[cfg(windows)]
#[derive(Clone, Copy)]
pub(super) struct SessionStrip {
    pub(super) bounds: gpui_kit::Bounds<gpui_kit::Pixels>,
    pub(super) viewport: gpui_kit::Size<gpui_kit::Pixels>,
    pub(super) scale: f32,
}

struct TabPreview {
    label: String,
    handoff_hint: &'static str,
}

impl Render for TabPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        div()
            .flex()
            .flex_col()
            .px_2()
            .py_1()
            .rounded(px(RADIUS))
            .border_1()
            .border_color(theme.accent)
            .bg(theme.panel)
            .text_color(theme.text)
            .text_size(px(TEXT_SMALL))
            .child(self.label.clone())
            .child(div().text_color(theme.muted).child(self.handoff_hint))
    }
}

pub(super) fn reorder_to<T>(tabs: &mut Vec<T>, from: usize, to: usize) -> bool {
    if from == to || from >= tabs.len() || to >= tabs.len() {
        return false;
    }
    let tab = tabs.remove(from);
    tabs.insert(to, tab);
    true
}

impl Workbench {
    pub(super) fn draggable_tab(
        &self,
        button: Button,
        id: usize,
        label: String,
        window: &Window,
        cx: &Context<Self>,
    ) -> Button {
        let theme = WorkspaceTheme::read(cx);
        let mut button =
            button.drag_over::<SessionTabDrag>(move |style, _, _, _| style.bg(theme.accent_soft));
        let on_drop = cx.listener(move |view, drag: &SessionTabDrag, window, cx| {
            if view.claim_tab_drag(*drag, window, cx) {
                view.place_tab(drag.session, id, cx);
            }
        });
        button = button.on_drop(on_drop);
        let drag = SessionTabDrag {
            origin: window.window_handle(),
            session: id,
        };
        let view = cx.weak_entity();
        let handoff_hint = if cfg!(windows) {
            "拖到另一原生窗口的会话栏或使用右侧移窗按钮"
        } else if self.is_main {
            "拖到右侧移出按钮可新开窗口"
        } else {
            "拖到右侧移回按钮可回到主窗口"
        };
        button
            .interactivity()
            .on_drag(drag, move |drag, _, window, cx| {
                let _ = view.update(cx, |view, cx| {
                    if !view.shortcuts_blocked(window, cx)
                        && view.sessions.iter().any(|session| {
                            session.id == drag.session
                                && matches!(
                                    session.state,
                                    SessionState::Connected
                                        | SessionState::Closed
                                        | SessionState::Failed(_)
                                )
                        })
                    {
                        view.tab_drag = Some(PendingTabDrag {
                            tab: *drag,
                            released_left: false,
                            #[cfg(windows)]
                            native: Capture::begin(window),
                        });
                    }
                });
                cx.new(|_| TabPreview {
                    label: label.clone(),
                    handoff_hint,
                })
            });
        button
    }

    pub(super) fn drop_tab_to_window(
        &mut self,
        drag: &SessionTabDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.claim_tab_drag(*drag, window, cx) {
            self.handoff_session(drag.session, window, cx);
        }
    }

    fn claim_tab_drag(
        &mut self,
        drag: SessionTabDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.tab_drag
            .take()
            .is_some_and(|pending| pending.tab == drag && pending.released_left)
            && drag.origin == window.window_handle()
            && window.is_window_active()
            && !self.shortcuts_blocked(window, cx)
    }

    pub(super) fn tab_drag_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key == "escape" && self.cancel_tab_drag(window, cx) {
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    pub(super) fn cancel_tab_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let had_tab = self.tab_drag.take().is_some();
        let had_sidebar_drag = self.sidebar_drag.take().is_some();
        (had_tab || had_sidebar_drag) && cx.stop_active_drag(window)
    }

    pub(super) fn clear_ended_tab_drag(
        &mut self,
        event: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tab_drag.is_none() && self.sidebar_drag.is_none() {
            return;
        }
        if let Some(pending) = &mut self.tab_drag {
            pending.released_left = event.button == MouseButton::Left;
        }
        if let Some(pending) = &mut self.sidebar_drag {
            pending.released_left = (event.button == MouseButton::Left).then_some(event.position);
        }
        let view = cx.weak_entity();
        cx.defer(move |cx| {
            if !cx.has_active_drag() {
                let _ = view.update(cx, |view, _| {
                    view.tab_drag = None;
                    view.sidebar_drag = None;
                });
            }
        });
    }

    pub(super) fn release_tab_outside(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(windows)]
        if cx.has_active_drag() {
            self.handle_captured_release(event, window, cx);
        }
        #[cfg(not(windows))]
        let _ = (event, window, cx);
        self.tab_drag = None;
        self.sidebar_drag = None;
    }

    pub(super) fn draggable_sidebar_row(
        &self,
        mut button: Button,
        source: SidebarDragSource,
        name: String,
        window: &Window,
        cx: &Context<Self>,
    ) -> Button {
        let owner = cx.weak_entity();
        let drag = SidebarDrag {
            origin: window.window_handle(),
            source,
        };
        button
            .interactivity()
            .on_drag(drag, move |drag, _, window, cx| {
                let hint = match &drag.source {
                    SidebarDragSource::Group(_) => "拖到同级分组的上半部或下半部",
                    SidebarDragSource::Asset(_) if cfg!(windows) => {
                        "拖到分组移动，或拖到 Windows 桌面开窗"
                    }
                    SidebarDragSource::Asset(_) => "拖到分组移动",
                };
                let _ = owner.update(cx, |view, cx| {
                    if view.shortcuts_blocked(window, cx) || view.asset_book.load_error().is_some()
                    {
                        return;
                    }
                    let store = view.asset_book.entries();
                    let exists = match &drag.source {
                        SidebarDragSource::Asset(id) => {
                            asset_tree::unique_asset_index(store, id)
                                .is_some_and(|index| !view.jump_only(&store.assets[index]))
                        }
                        SidebarDragSource::Group(path) => {
                            path != crate::assets::UNGROUPED
                                && asset_tree::tree(store, "", false, view.asset_book.jump_settings().ok()).find(path).is_some()
                        }
                    };
                    if exists {
                        view.sidebar_drag = Some(PendingSidebarDrag {
                            drag: drag.clone(),
                            snapshot: store.clone(),
                            released_left: None,
                            #[cfg(windows)]
                            native: matches!(drag.source, SidebarDragSource::Asset(_))
                                .then(|| Capture::begin(window))
                                .flatten(),
                        });
                    }
                });
                cx.new(|_| TabPreview {
                    label: name.clone(),
                    handoff_hint: hint,
                })
            });
        button
    }

    pub(super) fn sidebar_group_drop(
        &mut self,
        drag: &SidebarDrag,
        target: &str,
        bounds: &Rc<Cell<Option<Bounds<Pixels>>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.sidebar_drag.take() else {
            return;
        };
        let Some(position) = pending.released_left else {
            return;
        };
        let Some(bounds) = bounds.get() else { return };
        if pending.drag != *drag
            || !drag.can_drop_on(target, window)
            || !window.is_window_active()
            || self.shortcuts_blocked(window, cx)
            || !bounds.contains(&position)
        {
            return;
        }
        let placement = if position.y < bounds.center().y {
            GroupPlacement::Before
        } else {
            GroupPlacement::After
        };
        let result = self.asset_book.change_with_jump_settings(|store, settings| {
            if *store != pending.snapshot {
                return Err("拖拽期间资产或分组已更新，请核对后重试。".into());
            }
            match &drag.source {
                SidebarDragSource::Group(source) => {
                    asset_tree::reorder_groups(store, source, target, placement)
                }
                SidebarDragSource::Asset(id) => {
                    let hidden = asset_tree::unique_asset_index(store, id)
                        .is_none_or(|index| crate::jump_settings::jump_only(&store.assets[index], Some(settings)));
                    if hidden || asset_tree::tree(store, "", false, Some(settings)).find(target).is_none() {
                        return Err("目标分组已不存在，请核对后重试。".into());
                    }
                    asset_tree::move_asset_group(store, id, None, target)
                }
            }
        });
        self.finish_sidebar_group_change(result, cx);
    }

    pub(super) fn move_sidebar_group(
        &mut self,
        source: &str,
        placement: GroupPlacement,
        snapshot: &ConnectionAssetStore,
        cx: &mut Context<Self>,
    ) {
        let result = self.asset_book.change_with_jump_settings(|store, settings| {
            if store != snapshot {
                return Err("菜单打开后资产或分组已更新，请核对后重试。".into());
            }
            let tree = asset_tree::tree(store, "", false, Some(settings));
            let Some(parent) = tree.find(asset_tree::group_parent(source)) else {
                return Ok(());
            };
            let siblings = parent
                .ordered_children()
                .filter(|group| group.path != crate::assets::UNGROUPED)
                .map(|group| group.path.as_str())
                .collect::<Vec<_>>();
            let Some(index) = siblings.iter().position(|path| *path == source) else {
                return Ok(());
            };
            let peer = match placement {
                GroupPlacement::Before => index.checked_sub(1),
                GroupPlacement::After => index.checked_add(1),
            }
            .and_then(|index| siblings.get(index))
            .map(|path| (*path).to_owned());
            peer.map_or(Ok(()), |target| {
                asset_tree::reorder_groups(store, source, &target, placement)
            })
        });
        self.finish_sidebar_group_change(result, cx);
    }

    fn finish_sidebar_group_change(&mut self, result: Result<(), String>, cx: &mut Context<Self>) {
        match result {
            Ok(()) => {
                self.window_notice = None;
                self.publish_assets_changed(cx);
            }
            Err(_) => self.window_notice = Some("分组更改未保存，请核对连接资产后重试。"),
        }
        cx.notify();
    }

    #[cfg(windows)]
    pub(super) fn record_session_strip(&self) -> impl IntoElement + use<> {
        let strip = self.tab_strip.clone();
        gpui_kit::canvas(
            move |bounds, window, _| {
                strip.set(Some(SessionStrip {
                    bounds: bounds.intersect(&window.content_mask().bounds),
                    viewport: window.viewport_size(),
                    scale: window.scale_factor(),
                }))
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    }

    #[cfg(windows)]
    pub(super) fn observe_captured_window_drag(
        &self,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        use gpui_kit::{DispatchPhase, MouseDownEvent, MouseMoveEvent};
        let owner = cx.weak_entity();
        // Verify Windows capture on movement even after the pointer has left our client.
        gpui_kit::canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let move_owner = owner.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture || !cx.has_active_drag() {
                        return;
                    }
                    let _ = move_owner.update(cx, |view, _| {
                        if let Some(pending) = &mut view.tab_drag
                            && pending.native.is_some_and(|proof| {
                                event.pressed_button != Some(MouseButton::Left)
                                    || !proof.still_captured(window)
                            })
                        {
                            pending.native = None;
                        }
                        if view.sidebar_drag.as_ref().is_some_and(|pending| {
                            pending.native.is_some_and(|capture| {
                                event.pressed_button != Some(MouseButton::Left)
                                    || !capture.still_captured(window)
                            })
                        }) {
                            view.sidebar_drag = None;
                        }
                    });
                });
                window.on_mouse_event(move |_: &MouseDownEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = owner.update(cx, |view, cx| view.cancel_tab_drag(window, cx));
                    }
                });
            },
        )
        .absolute()
        .inset_0()
    }

    #[cfg(windows)]
    fn handle_captured_release(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let origin = window.window_handle();
        if let Some(pending) = self.sidebar_drag.take() {
            if event.button == MouseButton::Left
                && window.is_window_active()
                && origin == pending.drag.origin
                && !self.shortcuts_blocked(window, cx)
                && let SidebarDragSource::Asset(asset) = pending.drag.source
                && let Some(release) = pending
                    .native
                    .and_then(|capture| capture.release(window, event.position))
                && release.surface == DropSurface::Desktop
                && release.still_matches()
                && self.asset_book.refresh().is_ok()
                && self.asset_book.entries() == &pending.snapshot
            {
                self.open_asset_workspace(&asset, cx);
            }
            return;
        }
        if event.button != MouseButton::Left || !window.is_window_active() {
            return;
        }
        let Some(release) = self
            .tab_drag
            .as_ref()
            .filter(|pending| pending.tab.origin == origin)
            .and_then(|pending| pending.native)
            .and_then(|capture| capture.release(window, event.position))
        else {
            return;
        };
        if self.shortcuts_blocked(window, cx) {
            return;
        }
        let Some(pending) = self.tab_drag.take() else {
            return;
        };
        if !self.sessions.iter().any(|session| {
            session.id == pending.tab.session
                && matches!(session.state, SessionState::Connected)
                && session
                    .transport
                    .as_ref()
                    .is_some_and(|transport| transport.is_active())
        }) {
            return;
        }
        match release.surface {
            DropSurface::Desktop if release.still_matches() => {
                self.detach_session_to_new_window(pending.tab.session, window, cx);
            }
            DropSurface::Workbench(_) => {
                self.direct_tab_handoff(pending.tab.session, origin, release, cx);
            }
            _ => {}
        }
    }

    pub(super) fn place_tab(&mut self, moving: usize, target: usize, cx: &mut Context<Self>) {
        let Some(from) = self
            .sessions
            .iter()
            .position(|session| session.id == moving)
        else {
            return;
        };
        let Some(to) = self
            .sessions
            .iter()
            .position(|session| session.id == target)
        else {
            return;
        };
        if reorder_to(&mut self.sessions, from, to) {
            self.window_notice = None;
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::reorder_to;

    #[test]
    fn reordering_moves_the_original_resource_and_invalid_destinations_change_nothing() {
        let mut tabs = vec![Box::new(1), Box::new(2), Box::new(3)];
        let first = std::ptr::from_ref(tabs[0].as_ref());
        assert!(reorder_to(&mut tabs, 0, 2));
        assert_eq!(std::ptr::from_ref(tabs[2].as_ref()), first);
        assert!(reorder_to(&mut tabs, 2, 1));
        assert_eq!(std::ptr::from_ref(tabs[1].as_ref()), first);
        assert!(!reorder_to(&mut tabs, 1, 1));
        assert!(!reorder_to(&mut tabs, 1, 3));
        assert_eq!(std::ptr::from_ref(tabs[1].as_ref()), first);
    }
}
