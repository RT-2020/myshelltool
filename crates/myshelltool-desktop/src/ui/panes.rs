use gpui_kit::{
    AnyElement, Context, DispatchPhase, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Orientation, ParentElement, Pixels,
    Point, Role, Size, StatefulInteractiveElement, Styled, Window, canvas, div, px,
};
use myshelltool_desktop::theme::WorkspaceTheme;
use serde::{Deserialize, Serialize};

use super::{
    Workbench,
    controls::{RAIL_WIDTH, ROW_HEIGHT, SIDEBAR_WIDTH, STATUS_HEIGHT, SUMMARY_WIDTH, TITLE_HEIGHT},
};

const GUTTER: f32 = 7.;
const CENTER_MIN: f32 = 300.;
const ROW_MIN: f32 = 120.;
const TUNNELS_HEIGHT: f32 = 220.;
const SIDEBAR_MIN: f32 = 180.;
const SUMMARY_MIN: f32 = 220.;
const SIDEBAR_MAX: f32 = 480.;
const SUMMARY_MAX: f32 = 520.;
pub(super) const COMPACT_CHROME_WIDTH: f32 = 1280.;
const SUMMARY_FOLD_WIDTH: f32 = 1024.;
const SIDEBAR_RAIL_WIDTH: f32 = 860.;
pub(super) const MIN_WORKBENCH_WIDTH: f32 = 800.;
const DEFAULT_RATIO: u16 = 5500;
const MIN_RATIO: u16 = 1800;
const MAX_RATIO: u16 = 8500;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct PaneSizes {
    #[serde(skip_serializing_if = "Option::is_none")]
    sidebar_width: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary_width: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    terminal_ratio: Option<u16>,
}

impl PaneSizes {
    pub(super) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    fn sidebar_width(self) -> f32 {
        self.sidebar_width
            .map_or(SIDEBAR_WIDTH, f32::from)
            .clamp(SIDEBAR_MIN, SIDEBAR_MAX)
    }

    fn summary_width(self) -> f32 {
        self.summary_width
            .map_or(SUMMARY_WIDTH, f32::from)
            .clamp(SUMMARY_MIN, SUMMARY_MAX)
    }

    fn terminal_ratio(self) -> f32 {
        f32::from(
            self.terminal_ratio
                .unwrap_or(DEFAULT_RATIO)
                .clamp(MIN_RATIO, MAX_RATIO),
        ) / 10_000.
    }

    fn reset(&mut self, region: Divider) {
        match region {
            Divider::Sidebar => self.sidebar_width = None,
            Divider::Summary => self.summary_width = None,
            Divider::Terminal => self.terminal_ratio = None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Divider {
    Sidebar,
    Summary,
    Terminal,
}

impl Divider {
    fn id(self) -> &'static str {
        match self {
            Self::Sidebar => "asset-pane-divider",
            Self::Summary => "summary-pane-divider",
            Self::Terminal => "terminal-pane-divider",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Sidebar => "调整连接资产栏宽度",
            Self::Summary => "调整会话摘要栏宽度",
            Self::Terminal => "调整终端和文件面板高度",
        }
    }

    fn coordinate(self, point: Point<Pixels>) -> f32 {
        match self {
            Self::Sidebar | Self::Summary => point.x.as_f32(),
            Self::Terminal => point.y.as_f32(),
        }
    }

    fn direction(self) -> f32 {
        if self == Self::Summary { -1. } else { 1. }
    }
}

pub(super) struct PaneGeometry {
    pub(super) sidebar: f32,
    pub(super) summary: f32,
    pub(super) files: f32,
    pub(super) tunnels: f32,
    rows: f32,
    sidebar_budget: f32,
    summary_budget: f32,
}

impl PaneGeometry {
    fn resolve(
        prefs: PaneSizes,
        size: Size<Pixels>,
        sidebar_open: bool,
        summary_open: bool,
        tunnels_open: bool,
    ) -> Self {
        let width = size.width.as_f32().max(0.);
        let gutters = (u8::from(sidebar_open) + u8::from(summary_open)) as f32 * GUTTER;
        let rail = if sidebar_open {
            0.
        } else {
            RAIL_WIDTH.min(width)
        };
        let usable = (width - gutters - rail).max(0.);
        let budget = (usable - CENTER_MIN.min(usable)).max(0.);
        let left_min = if sidebar_open { SIDEBAR_MIN } else { 0. };
        let right_min = if summary_open { SUMMARY_MIN } else { 0. };
        let left_wanted = if sidebar_open {
            prefs.sidebar_width()
        } else {
            0.
        };
        let right_wanted = if summary_open {
            prefs.summary_width()
        } else {
            0.
        };
        let (left, right) = if budget < left_min + right_min {
            let share = budget / (left_min + right_min);
            (left_min * share, right_min * share)
        } else {
            let extra = (left_wanted - left_min) + (right_wanted - right_min);
            let share = if extra > 0. {
                ((budget - left_min - right_min) / extra).clamp(0., 1.)
            } else {
                0.
            };
            (
                (left_min + (left_wanted - left_min) * share).floor(),
                (right_min + (right_wanted - right_min) * share).floor(),
            )
        };
        let content_height =
            (size.height.as_f32() - TITLE_HEIGHT - STATUS_HEIGHT - ROW_HEIGHT - GUTTER).max(0.);
        let tunnels = if tunnels_open {
            TUNNELS_HEIGHT.min((content_height - ROW_MIN).max(0.))
        } else {
            0.
        };
        let rows = content_height - tunnels;
        let min_row = ROW_MIN.min(rows / 2.);
        let terminal = (rows * prefs.terminal_ratio())
            .round()
            .clamp(min_row, rows - min_row);
        Self {
            sidebar: if sidebar_open { left } else { rail },
            summary: right,
            files: rows - terminal,
            tunnels,
            rows,
            sidebar_budget: (budget - right).min(SIDEBAR_MAX),
            summary_budget: (budget - left).min(SUMMARY_MAX),
        }
    }

    fn visible_value(&self, divider: Divider) -> f32 {
        match divider {
            Divider::Sidebar => self.sidebar,
            Divider::Summary => self.summary,
            Divider::Terminal => self.rows - self.files,
        }
    }

    fn set(&self, prefs: &mut PaneSizes, divider: Divider, requested: f32) {
        match divider {
            Divider::Sidebar if self.sidebar_budget >= SIDEBAR_MIN => {
                let value = requested.round().clamp(SIDEBAR_MIN, self.sidebar_budget);
                if (value - self.sidebar).abs() >= 1. {
                    prefs.sidebar_width = Some(value as u16);
                }
            }
            Divider::Summary if self.summary_budget >= SUMMARY_MIN => {
                let value = requested.round().clamp(SUMMARY_MIN, self.summary_budget);
                if (value - self.summary).abs() >= 1. {
                    prefs.summary_width = Some(value as u16);
                }
            }
            Divider::Terminal if self.rows >= 2. * ROW_MIN => {
                let min = ROW_MIN / self.rows;
                let ratio = ((requested / self.rows).clamp(min, 1. - min) * 10_000.)
                    .round()
                    .clamp(f32::from(MIN_RATIO), f32::from(MAX_RATIO));
                if ((ratio * self.rows / 10_000.).round() - self.visible_value(divider)).abs() >= 1.
                {
                    prefs.terminal_ratio = Some(ratio as u16);
                }
            }
            _ => {}
        }
    }
}

pub(super) struct PaneControls {
    pub(super) sizes: PaneSizes,
    pub(super) expanded_below_breakpoint: PaneExpansionOverrides,
    sidebar: FocusHandle,
    summary: FocusHandle,
    terminal: FocusHandle,
    drag: Option<Drag>,
}

#[derive(Clone, Copy, Default)]
pub(super) struct PaneExpansionOverrides {
    pub(super) sidebar: bool,
    summary: bool,
}

#[derive(Clone, Copy)]
struct Drag {
    region: Divider,
    origin: f32,
    initial: f32,
    previous: PaneSizes,
    viewport: Size<Pixels>,
    scale: f32,
    session: Option<usize>,
}

impl PaneControls {
    pub(super) fn new(sizes: PaneSizes, cx: &Context<Workbench>) -> Self {
        Self {
            sizes,
            expanded_below_breakpoint: PaneExpansionOverrides::default(),
            sidebar: cx.focus_handle(),
            summary: cx.focus_handle(),
            terminal: cx.focus_handle(),
            drag: None,
        }
    }

    pub(super) fn persisted_sizes(&self) -> PaneSizes {
        self.drag.map_or(self.sizes, |drag| drag.previous)
    }

    pub(super) fn focus(&self, divider: Divider) -> &FocusHandle {
        match divider {
            Divider::Sidebar => &self.sidebar,
            Divider::Summary => &self.summary,
            Divider::Terminal => &self.terminal,
        }
    }
}

impl Workbench {
    pub(super) fn is_sidebar_collapsed(&self, window: &Window) -> bool {
        self.sidebar_collapsed == Some(true)
            || (window.viewport_size().width < px(SIDEBAR_RAIL_WIDTH)
                && !self.panes.expanded_below_breakpoint.sidebar)
    }

    pub(super) fn is_summary_collapsed(&self, window: &Window) -> bool {
        self.summary_collapsed == Some(true)
            || (window.viewport_size().width < px(SUMMARY_FOLD_WIDTH)
                && !self.panes.expanded_below_breakpoint.summary)
    }

    pub(super) fn change_sidebar_preference(&mut self, collapsed: bool, window: &Window) {
        self.sidebar_collapsed = Some(collapsed);
        self.panes.expanded_below_breakpoint.sidebar =
            !collapsed && window.viewport_size().width < px(SIDEBAR_RAIL_WIDTH);
    }

    pub(super) fn change_summary_preference(&mut self, collapsed: bool, window: &Window) {
        self.summary_collapsed = Some(collapsed);
        self.panes.expanded_below_breakpoint.summary =
            !collapsed && window.viewport_size().width < px(SUMMARY_FOLD_WIDTH);
    }

    pub(super) fn update_pane_breakpoints(&mut self, window: &Window) {
        let width = window.viewport_size().width;
        // An expansion inside a narrow range applies only until the window leaves it.
        if width >= px(SIDEBAR_RAIL_WIDTH) {
            self.panes.expanded_below_breakpoint.sidebar = false;
        }
        if width >= px(SUMMARY_FOLD_WIDTH) {
            self.panes.expanded_below_breakpoint.summary = false;
        }
    }

    pub(super) fn pane_geometry(&self, window: &Window) -> PaneGeometry {
        self.resolve_pane_geometry(self.panes.sizes, window)
    }

    fn resolve_pane_geometry(&self, prefs: PaneSizes, window: &Window) -> PaneGeometry {
        PaneGeometry::resolve(
            prefs,
            window.viewport_size(),
            !self.is_sidebar_collapsed(window),
            !self.is_summary_collapsed(window),
            self.sessions.iter().any(|session| {
                Some(session.id) == self.active_id
                    && session.tunnels_open
                    && session.tunnels.is_some()
            }),
        )
    }

    fn divider_visible(&self, divider: Divider, window: &Window) -> bool {
        match divider {
            Divider::Sidebar => !self.is_sidebar_collapsed(window),
            Divider::Summary => !self.is_summary_collapsed(window),
            Divider::Terminal => self.files_visible(
                self.sessions
                    .iter()
                    .find(|session| Some(session.id) == self.active_id),
            ),
        }
    }

    fn can_resize_panes(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        window.is_window_active()
            && self.palette.is_none()
            && !cx.has_active_drag()
            && !self.shortcuts_blocked(window, cx)
    }

    pub(super) fn pane_divider(
        &self,
        divider: Divider,
        geometry: &PaneGeometry,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = WorkspaceTheme::read(cx);
        let horizontal = divider == Divider::Terminal;
        let value = if horizontal && geometry.rows > 0. {
            format!(
                "终端占 {:.0}%",
                geometry.visible_value(divider) / geometry.rows * 100.
            )
        } else {
            format!("{:.0} 逻辑像素", geometry.visible_value(divider))
        };
        let focus = self.panes.focus(divider);
        let active = self.panes.drag.is_some_and(|drag| drag.region == divider);
        let handle = div()
            .id(divider.id())
            .role(Role::Splitter)
            .aria_label(divider.label())
            .aria_value(value)
            .aria_description("方向键调整，Shift 加快；Enter、Home 或双击恢复默认")
            .aria_orientation(if horizontal {
                Orientation::Horizontal
            } else {
                Orientation::Vertical
            })
            .track_focus(focus)
            .tab_index(0)
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .bg(if active {
                theme.accent_soft
            } else {
                theme.panel
            })
            .hover(|style| style.bg(theme.accent_soft))
            .focus(|style| style.bg(theme.accent_soft))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event, window, cx| {
                    view.start_pane_drag(divider, event, window, cx);
                }),
            )
            .on_key_down(cx.listener(move |view, event, window, cx| {
                view.pane_key(divider, event, window, cx);
            }));
        if horizontal {
            handle
                .w_full()
                .h(px(GUTTER))
                .cursor_row_resize()
                .child(div().w_full().h(px(1.)).bg(theme.border))
                .into_any_element()
        } else {
            handle
                .h_full()
                .w(px(GUTTER))
                .cursor_col_resize()
                .child(div().h_full().w(px(1.)).bg(theme.border))
                .into_any_element()
        }
    }

    fn start_pane_drag(
        &mut self,
        region: Divider,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_resize_panes(window, cx) || !self.divider_visible(region, window) {
            return;
        }
        self.cancel_pane_drag(cx);
        self.panes.focus(region).focus(window, cx);
        if event.click_count == 2 {
            self.panes.sizes.reset(region);
            self.persist_window_layout(window, true, cx);
        } else {
            let geometry = self.pane_geometry(window);
            self.panes.drag = Some(Drag {
                region,
                origin: region.coordinate(event.position),
                initial: geometry.visible_value(region),
                previous: self.panes.sizes,
                viewport: window.viewport_size(),
                scale: window.scale_factor(),
                session: self.active_id,
            });
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn pane_key(
        &mut self,
        region: Divider,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_resize_panes(window, cx) || !self.divider_visible(region, window) {
            return;
        }
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        let step = if modifiers.shift { 32. } else { 8. };
        let geometry = self.pane_geometry(window);
        let delta = match (region, key) {
            (_, "enter" | "home") => {
                self.panes.sizes.reset(region);
                0.
            }
            (Divider::Terminal, "up") => -geometry.rows * if modifiers.shift { 0.08 } else { 0.02 },
            (Divider::Terminal, "down") => {
                geometry.rows * if modifiers.shift { 0.08 } else { 0.02 }
            }
            (Divider::Sidebar | Divider::Summary, "left") => -step,
            (Divider::Sidebar | Divider::Summary, "right") => step,
            _ => return,
        };
        if delta != 0. {
            geometry.set(
                &mut self.panes.sizes,
                region,
                geometry.visible_value(region) + delta * region.direction(),
            );
        }
        self.persist_window_layout(window, true, cx);
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn cancel_pane_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(drag) = self.panes.drag.take() {
            self.panes.sizes = drag.previous;
            cx.notify();
        }
    }

    pub(super) fn pane_drag_key(
        &mut self,
        event: &KeyDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key == "escape" && self.panes.drag.is_some() {
            self.cancel_pane_drag(cx);
            cx.stop_propagation();
        }
    }

    fn move_pane_drag(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(drag) = self.panes.drag else {
            return false;
        };
        if !self.can_resize_panes(window, cx)
            || !self.divider_visible(drag.region, window)
            || drag.viewport != window.viewport_size()
            || drag.scale != window.scale_factor()
            || drag.session != self.active_id
        {
            self.cancel_pane_drag(cx);
            return false;
        }
        let delta = drag.region.coordinate(position) - drag.origin;
        let before = self.panes.sizes;
        if delta.abs() < 1. {
            self.panes.sizes = drag.previous;
        } else {
            // Resolve against the start preferences so repeated mouse moves use the
            // same budget and do not alter the opposite pane's stored width.
            let geometry = self.resolve_pane_geometry(drag.previous, window);
            let mut updated = drag.previous;
            geometry.set(
                &mut updated,
                drag.region,
                drag.initial + delta * drag.region.direction(),
            );
            self.panes.sizes = updated;
        }
        if self.panes.sizes != before {
            cx.notify();
        }
        true
    }

    // GPUI already captures the native pointer on a Windows mouse press. Capture
    // phase handlers continue servicing the divider outside its narrow hitbox.
    pub(super) fn observe_pane_drag(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let owner = cx.weak_entity();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let on_move = owner.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let _ = on_move.update(cx, |view, cx| {
                        if event.pressed_button != Some(MouseButton::Left) {
                            view.cancel_pane_drag(cx);
                        } else if view.move_pane_drag(event.position, window, cx) {
                            cx.stop_propagation();
                        }
                    });
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                        return;
                    }
                    let _ = owner.update(cx, |view, cx| {
                        if view.move_pane_drag(event.position, window, cx) {
                            let drag = view.panes.drag.take().expect("active pane drag");
                            if view.panes.sizes != drag.previous {
                                view.persist_window_layout(window, true, cx);
                            }
                            cx.notify();
                            cx.stop_propagation();
                        }
                    });
                });
            },
        )
        .absolute()
        .inset_0()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::size;

    #[test]
    fn a_small_client_clips_preferences_without_overwriting_them() {
        let mut prefs = PaneSizes {
            sidebar_width: Some(480),
            summary_width: Some(520),
            terminal_ratio: Some(8500),
        };
        let saved = prefs;
        let clipped = PaneGeometry::resolve(prefs, size(px(800.), px(600.)), true, true, false);
        assert!(clipped.sidebar + clipped.summary + 2. * GUTTER + CENTER_MIN <= 800.);
        assert_eq!(clipped.files, ROW_MIN);
        clipped.set(&mut prefs, Divider::Terminal, 2000.);
        assert_eq!(prefs, saved);
        let expanded = PaneGeometry::resolve(prefs, size(px(1500.), px(1300.)), true, true, false);
        assert_eq!(expanded.sidebar, 480.);
        assert_eq!(expanded.summary, 520.);
        assert_eq!(
            expanded.visible_value(Divider::Terminal),
            (expanded.rows * 0.85).round()
        );
    }

    #[test]
    fn old_and_oversized_pane_records_use_safe_sizes() {
        let old: super::super::window_state::WindowLayout =
            serde_json::from_str(r#"{"sidebar_collapsed":true,"summary_collapsed":false}"#)
                .unwrap();
        assert!(old.panes.is_default());
        assert_eq!(old.sidebar_collapsed, Some(true));
        assert!(!serde_json::to_string(&old).unwrap().contains("panes"));
        let prefs: PaneSizes = serde_json::from_str(
            r#"{"sidebar_width":65535,"summary_width":0,"terminal_ratio":40000}"#,
        )
        .unwrap();
        let initial = PaneGeometry::resolve(prefs, size(px(1800.), px(1400.)), true, true, false);
        assert_eq!(initial.sidebar, SIDEBAR_MAX);
        assert_eq!(initial.summary, SUMMARY_MIN);
        assert_eq!(prefs.terminal_ratio(), 0.85);
    }
}
