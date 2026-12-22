use gpui_kit::assets::IconName;
use gpui_kit::component::menu::ContextMenuExt;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    Context, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement, Render,
    Role, StatefulInteractiveElement, Styled, Window, div, px,
};
use myshelltool_desktop::theme::{MONO_FONT, UI_FONT, WorkspaceTheme};

use super::controls::*;
use super::{Session, SessionState, Workbench, panes::Divider, tab_drag::SessionTabDrag};

impl SessionState {
    pub(super) fn color(&self, theme: WorkspaceTheme) -> Hsla {
        match self {
            Self::Connecting
            | Self::AwaitingHostKey(_)
            | Self::AwaitingKeyboard(_)
            | Self::ReconnectWaiting(_) => theme.warn,
            Self::Connected => theme.success,
            Self::Closed => theme.muted,
            Self::Failed(_) => theme.danger,
        }
    }
}

impl Render for Workbench {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self
            .sessions
            .iter()
            .find(|session| Some(session.id) == self.active_id);
        let theme = WorkspaceTheme::read(cx);
        let panes = self.pane_geometry(window);
        let host_key_prompt = active.and_then(|session| match &session.state {
            SessionState::AwaitingHostKey(key) => Some(self.host_prompt(session, key, window, cx)),
            SessionState::AwaitingKeyboard(prompt) => {
                Some(self.keyboard_prompt(session, prompt, window, cx))
            }
            _ => None,
        });
        #[cfg(windows)]
        let captured_drag = Some(self.observe_captured_window_drag(cx).into_any_element());
        #[cfg(not(windows))]
        let captured_drag = None::<gpui_kit::AnyElement>;
        div()
            .id("workbench")
            .relative()
            .track_focus(&self.workbench_focus)
            .key_context("Workbench")
            .on_action(cx.listener(Self::focus_connection_search))
            .on_action(cx.listener(Self::next_session_shortcut))
            .on_action(cx.listener(Self::previous_session_shortcut))
            .on_action(cx.listener(Self::close_session_shortcut))
            .on_action(cx.listener(Self::connect_selected_shortcut))
            .on_action(cx.listener(Self::new_window_shortcut))
            .on_action(cx.listener(Self::move_window_shortcut))
            .on_action(cx.listener(Self::shift_session_left_shortcut))
            .on_action(cx.listener(Self::shift_session_right_shortcut))
            .capture_key_down(cx.listener(Self::tab_drag_key_down))
            .capture_key_down(cx.listener(Self::palette_key_down))
            .capture_key_down(cx.listener(Self::pane_drag_key))
            .capture_any_mouse_up(cx.listener(Self::clear_ended_tab_drag))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::release_tab_outside))
            .on_drag_move(cx.listener(Self::track_external_file_drag))
            .on_file_drop_exit(cx.listener(Self::clear_external_file_drag))
            .on_drop(cx.listener(Self::accept_external_files))
            .size_full()
            .flex()
            .flex_col()
            .font_family(UI_FONT)
            .text_size(px(TEXT_BODY))
            .bg(theme.background)
            .text_color(theme.text)
            .children(captured_drag)
            .child(self.observe_pane_drag(cx))
            .child(self.titlebar(window, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(self.sidebar(px(panes.sidebar), window, cx))
                    .when(!self.is_sidebar_collapsed(window), |area| {
                        area.child(self.pane_divider(Divider::Sidebar, &panes, cx))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .overflow_hidden()
                            .child(self.tabs(active, window, cx))
                            .child(self.terminal_panel(active, cx))
                            .when(self.files_visible(active), |center| {
                                center.child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .flex_col()
                                        .child(self.pane_divider(Divider::Terminal, &panes, cx))
                                        .child(
                                            div()
                                                .h(px(panes.files))
                                                .overflow_hidden()
                                                .child(self.files_panel(active, theme, cx)),
                                        ),
                                )
                            })
                            .children(
                                active
                                    .filter(|session| session.tunnels_open)
                                    .and_then(|session| session.tunnels.clone())
                                    .map(|panel| {
                                        div()
                                            .h(px(panes.tunnels))
                                            .flex_shrink_0()
                                            .overflow_hidden()
                                            .border_t_1()
                                            .border_color(theme.border)
                                            .child(panel)
                                    }),
                            ),
                    )
                    .when(!self.is_summary_collapsed(window), |area| {
                        area.child(self.pane_divider(Divider::Summary, &panes, cx))
                            .child(self.summary(active, px(panes.summary), cx))
                    }),
            )
            .child(self.statusbar(active, window, cx))
            .children(
                host_key_prompt
                    .or_else(|| self.render_asset_editor(window, cx))
                    .or_else(|| self.render_asset_import(window, cx))
                    .or_else(|| self.render_trusted_hosts(window, cx))
                    .or_else(|| self.render_settings(window, cx)),
            )
    }
}

impl Workbench {
    pub(super) fn files_visible(&self, active: Option<&Session>) -> bool {
        active.map_or(self.idle_files_open, |session| session.files_open)
    }

    fn files_panel(
        &self,
        active: Option<&Session>,
        theme: WorkspaceTheme,
        cx: &Context<Self>,
    ) -> gpui_kit::AnyElement {
        // The status bar can reopen transfer history for a disconnected tab.
        if let Some(session) = active.filter(|session| {
            session.files_attached || session.files.read(cx).transfer_overview().total() > 0
        }) {
            return session.files.clone().into_any_element();
        }
        let message = if active.is_some() {
            "SSH 连接成功后加载远程文件"
        } else {
            "连接 SSH 后浏览远程文件"
        };
        div()
            .id("files-waiting-for-ssh")
            .role(Role::Status)
            .aria_label(message)
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .px_3()
            .text_size(px(TEXT_SMALL))
            .text_color(theme.muted)
            .bg(theme.panel)
            .child(message)
            .into_any_element()
    }

    fn tabs(
        &self,
        active: Option<&Session>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let connected = active.filter(|session| matches!(session.state, SessionState::Connected));
        #[cfg(windows)]
        let tab_strip = Some(self.record_session_strip().into_any_element());
        #[cfg(not(windows))]
        let tab_strip = None::<gpui_kit::AnyElement>;
        div()
            .h(px(ROW_HEIGHT))
            .flex_shrink_0()
            .w_full()
            .flex()
            .items_center()
            .bg(theme.chrome)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .h_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .px_1()
                    .border_r_1()
                    .border_color(theme.border_soft)
                    .child(
                        icon_button("new-session", IconName::Plus, "打开新会话", cx).on_click(
                            cx.listener(|view, _, window, cx| {
                                view.show_connection_form(window, cx)
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .id("session-tabs")
                    .relative()
                    .h_full()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_x_scroll()
                    .children(tab_strip)
                    .children(self.sessions.iter().map(|session| {
                        let id = session.id;
                        let owner = cx.weak_entity();
                        let active = self.active_id == Some(id);
                        let endpoint = session.target.endpoint();
                        let identity_label = if self
                            .sessions
                            .iter()
                            .any(|other| other.id != id && other.target == session.target)
                        {
                            format!("{} · {endpoint}", id + 1)
                        } else {
                            endpoint
                        };
                        let label = session
                            .osc_title
                            .as_ref()
                            .filter(|_| matches!(session.state, SessionState::Connected))
                            .map_or_else(
                                || identity_label.clone(),
                                |title| format!("{title} · {identity_label}"),
                            );
                        let description =
                            format!("{} · {}", session.target.title(), session.state.label());
                        div()
                            .id(("tab-context", id))
                            .relative()
                            .flex()
                            .h_full()
                            .flex_shrink_0()
                            .items_center()
                            .border_r_1()
                            .border_color(theme.border_soft)
                            .bg(if active { theme.panel } else { theme.chrome })
                            .when(active, |tab| {
                                tab.child(
                                    div()
                                        .absolute()
                                        .bottom_0()
                                        .left_0()
                                        .right_0()
                                        .h(px(2.))
                                        .bg(theme.accent),
                                )
                            })
                            .child(
                                self.draggable_tab(
                                    quiet(
                                        ("tab", id),
                                        if active { theme.text } else { theme.muted },
                                        cx,
                                    )
                                    .h_full()
                                    .justify_start()
                                    .truncate()
                                    .max_w(px(205.))
                                    .text_size(px(TEXT_SMALL))
                                    .child(
                                        div()
                                            .flex()
                                            .min_w_0()
                                            .items_center()
                                            .gap_2()
                                            .child(dot(session.state.color(theme)))
                                            .child(div().min_w_0().truncate().child(label.clone())),
                                    )
                                    .tooltip(description)
                                    .accessibility_label(format!(
                                        "{label} · {}",
                                        session.state.label()
                                    ))
                                    .on_click(cx.listener(
                                        move |view, _, window, cx| view.activate(id, window, cx),
                                    )),
                                    id,
                                    label.clone(),
                                    window,
                                    cx,
                                ),
                            )
                            .child(
                                icon_button(("close-tab", id), IconName::X, "关闭会话标签", cx)
                                    .size(px(22.))
                                    .mr_1()
                                    .accessibility_label(format!("关闭 {label}"))
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.close_tab(id, window, cx)
                                    })),
                            )
                            .context_menu(move |menu, _, cx| {
                                super::tab_menu::fill(menu, owner.clone(), id, cx)
                            })
                    })),
            )
            .children((active.is_none() || connected.is_some()).then(|| {
                let id = connected.map(|session| session.id);
                let files_visible = self.files_visible(active);
                panel_toggle_button(
                    "toggle-file-panel",
                    IconName::Folder,
                    if files_visible {
                        "收起文件面板"
                    } else {
                        "打开文件面板"
                    },
                    files_visible,
                    cx,
                )
                .on_click(cx.listener(move |view, _, window, cx| {
                    if let Some(id) = id {
                        view.toggle_files(id, window, cx);
                    } else if view.active_id.is_none() {
                        view.idle_files_open = !view.idle_files_open;
                        cx.notify();
                    }
                }))
            }))
            .children(connected.map(|session| {
                let id = session.id;
                panel_toggle_button(
                    "toggle-tunnel-panel",
                    IconName::Network,
                    if session.tunnels_open {
                        "收起隧道面板"
                    } else {
                        "打开隧道面板"
                    },
                    session.tunnels_open,
                    cx,
                )
                .on_click(
                    cx.listener(move |view, _, window, cx| view.toggle_tunnels(id, window, cx)),
                )
            }))
            .children(self.active_id.map(|id| {
                div()
                    .id("session-window-drop-target")
                    .drag_over::<SessionTabDrag>(move |style, _, _, _| style.bg(theme.accent_soft))
                    .on_drop(cx.listener(Self::drop_tab_to_window))
                    .child(
                        icon_button(
                            "move-active-session",
                            IconName::SquareArrowOutUpRight,
                            if self.is_main {
                                "将会话移到新窗口"
                            } else {
                                "将会话移回主窗口"
                            },
                            cx,
                        )
                        .on_click(cx.listener(
                            move |view, _, window, cx| view.handoff_session(id, window, cx),
                        )),
                    )
            }))
    }

    fn terminal_panel(&self, active: Option<&Session>, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let content = match active.map(|session| (&session.state, &session.terminal)) {
            Some((
                SessionState::Connecting
                | SessionState::AwaitingHostKey(_)
                | SessionState::AwaitingKeyboard(_),
                _,
            )) => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme.terminal_fg)
                .child("正在建立 SSH 连接…")
                .into_any_element(),
            Some((_, terminal)) => terminal.clone().into_any_element(),
            None => self.terminal_empty(theme, cx).into_any_element(),
        };
        let message = active.and_then(|session| match &session.state {
            SessionState::Failed(error) => Some(error.as_str()),
            _ => session.input_error(),
        });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .bg(theme.terminal_bg)
            .children(message.map(|message| {
                div()
                    .id("terminal-status-notice")
                    .role(Role::Status)
                    .aria_label(message.to_owned())
                    .flex()
                    .gap_2()
                    .items_center()
                    .px_3()
                    .py_2()
                    .bg(theme.danger_soft)
                    .border_b_1()
                    .border_color(theme.danger)
                    .text_color(theme.text)
                    .child(icon(IconName::TriangleAlert, 15., theme.danger))
                    .child(message.to_owned())
            }))
            .children(active.filter(|session| session.can_retry()).map(|session| {
                let id = session.id;
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .bg(theme.panel)
                    .child(
                        secondary("retry-current-session", cx)
                            .label(if matches!(session.state, SessionState::Failed(_)) {
                                "重试"
                            } else {
                                "重新连接"
                            })
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.request_manual_retry(id, false, window, cx)
                            })),
                    )
                    .when(self.allow_remote, |row| {
                        row.child(
                            quiet("retry-edit-authentication", theme.muted, cx)
                                .label("更改认证方式")
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.request_manual_retry(id, true, window, cx)
                                })),
                        )
                    })
                    .child(
                        quiet("dismiss-failed-session", theme.muted, cx)
                            .label("关闭当前标签")
                            .on_click(cx.listener(move |view, _, window, cx| {
                                if view
                                    .sessions
                                    .iter()
                                    .any(|tab| tab.id == id && tab.can_retry())
                                {
                                    view.request_close_current_tab(id, window, cx);
                                }
                            })),
                    )
            }))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .child(content),
            )
    }

    fn terminal_empty(&self, theme: WorkspaceTheme, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .p_4()
            .text_color(theme.terminal_fg)
            .when(!self.opened_once, |empty| {
                empty.child(icon(IconName::SquareTerminal, 42., theme.terminal_muted))
            })
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(px(14.))
                    .child(if !self.opened_once {
                        "暂无活跃会话"
                    } else {
                        "会话已全部关闭"
                    }),
            )
            .child(
                div()
                    .max_w(px(340.))
                    .text_center()
                    .text_size(px(TEXT_SMALL))
                    .text_color(theme.terminal_muted)
                    .child("从左侧选择连接，或在底部输入 ssh user@host 快速打开会话。"),
            )
            .child(
                quiet("open-empty-connection", theme.terminal_fg, cx)
                    .h(px(CONTROL_HEIGHT))
                    .label("新增连接")
                    .border_1()
                    .border_color(theme.terminal_border)
                    .on_click(
                        cx.listener(|view, _, window, cx| view.show_connection_form(window, cx)),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .bottom_3()
                    .right_4()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_color(theme.terminal_muted)
                    .font_family(MONO_FONT)
                    .text_size(px(11.))
                    .child("ready")
                    .child(div().h(px(15.)).w(px(7.)).bg(theme.terminal_muted)),
            )
    }
}
