use gpui_kit::assets::IconName;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    Context, FontWeight, InteractiveElement, IntoElement, ParentElement, Pixels, Role,
    StatefulInteractiveElement, Styled, Window, WindowControlArea, div, img, px,
};
use myshelltool_desktop::theme::{MONO_FONT, WorkspaceTheme};

use super::controls::*;
use super::panes::{COMPACT_CHROME_WIDTH, MIN_WORKBENCH_WIDTH};
use super::{AppearancePreference, Session, SessionState, Workbench};

impl Workbench {
    pub(super) fn titlebar(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let (theme_icon, theme_label) = match self.appearance {
            AppearancePreference::System => (IconName::Monitor, "主题跟随系统，点击切换浅色"),
            AppearancePreference::Light => (IconName::Sun, "浅色主题，点击切换深色"),
            AppearancePreference::Dark => (IconName::Moon, "深色主题，点击切换系统主题"),
        };
        let summary_collapsed = self.is_summary_collapsed(window);
        let width = window.viewport_size().width;
        let compact = width < px(COMPACT_CHROME_WIDTH);
        let below_minimum = width < px(MIN_WORKBENCH_WIDTH);
        let mut actions = vec![
            icon_button("toggle-appearance", theme_icon, theme_label, cx)
                .on_click(cx.listener(|view, _, window, cx| view.cycle_theme(window, cx)))
                .into_any_element(),
            icon_button("native-settings", IconName::Settings, "设置", cx)
                .on_click(cx.listener(|view, _, window, cx| view.open_settings(window, cx)))
                .into_any_element(),
        ];
        actions.extend(self.service_buttons(cx));
        actions.extend([
            icon_button(
                "toggle-session-summary",
                IconName::PanelRight,
                if summary_collapsed {
                    "展开会话摘要"
                } else {
                    "收起会话摘要"
                },
                cx,
            )
            .on_click(cx.listener(move |view, _, window, cx| {
                view.set_summary_collapsed(!summary_collapsed, window, cx);
            }))
            .into_any_element(),
            icon_button("native-window-list", IconName::List, "原生窗口列表", cx)
                .on_click(cx.listener(|view, _, window, cx| view.open_window_list(window, cx)))
                .into_any_element(),
        ]);
        if self.allow_remote {
            actions.push(
                icon_button("trusted-hosts", IconName::ShieldCheck, "已知主机", cx)
                    .on_click(
                        cx.listener(|view, _, window, cx| view.open_trusted_hosts(window, cx)),
                    )
                    .into_any_element(),
            );
        }

        let action_gap = px(if compact { 2. } else { 4. });
        let action_padding = px(8.);
        let window_control_width = px(40.);
        let actions_width = px(ICON_BUTTON_SIZE) * actions.len() as f32
            + action_gap * (actions.len() - 1) as f32
            + action_padding
            + px(1.);
        let right_width = actions_width + window_control_width * 3.;
        let search_open = self.title_search_open(window, cx);
        let preferred_search_width = px(match (compact, search_open) {
            (true, false) => 280.,
            (true, true) | (false, false) => 320.,
            (false, true) => 480.,
        });
        // Reserve the right group's footprint on both sides of the search to
        // keep it centered on the workbench. Only undersized windows can fall
        // back to asymmetric flanks to retain a usable input and window controls.
        let centered_search_width = width - (right_width + action_padding) * 2.;
        let search_width = preferred_search_width.min(centered_search_width.max(px(104.)));
        let show_search_shortcut = search_width >= px(240.);
        // Only non-interactive titlebar slots carry WindowControlArea::Drag so
        // Windows WM_NCHITTEST keeps all buttons and the search box clickable.
        let drag_spacer = |id: &'static str| {
            div()
                .id(id)
                .flex_1()
                .min_w_0()
                .h_full()
                .window_control_area(WindowControlArea::Drag)
        };
        let danger_bg = cx.theme().danger;
        let danger_fg = cx.theme().danger_foreground;
        let window_control = |id: &'static str,
                              label: &'static str,
                              control_icon: IconName,
                              area: WindowControlArea,
                              close: bool| {
            let hover_bg = if close { danger_bg } else { theme.button_hover };
            let active_bg = if close {
                danger_bg
            } else {
                theme.button_active
            };
            let hover_fg = if close { danger_fg } else { theme.text };
            div()
                .id(id)
                .w(window_control_width)
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .role(Role::Button)
                .aria_label(label)
                .text_color(theme.muted)
                .hover(move |style| style.bg(hover_bg).text_color(hover_fg))
                .active(move |style| style.bg(active_bg).text_color(hover_fg))
                .window_control_area(area)
                .child(Icon::new(control_icon).small())
        };
        div()
            .id("title-bar")
            .flex_shrink_0()
            .w_full()
            .h(px(TITLE_HEIGHT))
            .flex()
            .items_center()
            .bg(theme.chrome)
            .border_b_1()
            .border_color(theme.border)
            .text_color(theme.muted)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .items_center()
                    .child(
                        div()
                            .id("title-bar-brand")
                            .pl(px(12.))
                            .pr_2()
                            .h_full()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .window_control_area(WindowControlArea::Drag)
                            .text_color(theme.text)
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(img(self.brand.clone()).size(px(20.)).flex_shrink_0())
                            .when(!below_minimum, |brand| brand.child("myshelltool")),
                    )
                    .child(drag_spacer("title-bar-drag-left")),
            )
            .child(
                div()
                    .w(search_width)
                    .flex_shrink_0()
                    .child(self.render_title_search(window, show_search_shortcut, cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w(right_width)
                    .h_full()
                    .items_center()
                    .child(drag_spacer("title-bar-drag-right"))
                    .child(
                        div()
                            .id("title-bar-actions")
                            .pr(action_padding)
                            .h_full()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(action_gap)
                            .children(actions),
                    )
                    .child(div().w(px(1.)).h(px(16.)).flex_shrink_0().bg(theme.border))
                    .child(
                        div()
                            .id("window-controls")
                            .flex()
                            .items_center()
                            .flex_shrink_0()
                            .h_full()
                            .child(window_control(
                                "window-minimize",
                                "最小化",
                                IconName::WindowMinimize,
                                WindowControlArea::Min,
                                false,
                            ))
                            .child(window_control(
                                "window-maximize",
                                if window.is_maximized() {
                                    "还原"
                                } else {
                                    "最大化"
                                },
                                if window.is_maximized() {
                                    IconName::WindowRestore
                                } else {
                                    IconName::WindowMaximize
                                },
                                WindowControlArea::Max,
                                false,
                            ))
                            .child(window_control(
                                "window-close",
                                "关闭",
                                IconName::WindowClose,
                                WindowControlArea::Close,
                                true,
                            )),
                    ),
            )
    }

    pub(super) fn summary(
        &self,
        active: Option<&Session>,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        div()
            .id("session-summary")
            .w(width)
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .overflow_x_hidden()
            .bg(theme.panel)
            .child(
                div()
                    .h(px(ROW_HEIGHT))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .border_b_1()
                    .border_color(theme.border_soft)
                    .text_size(px(TEXT_CHROME))
                    .text_color(theme.muted)
                    .child("会话摘要")
                    .child(
                        icon_button(
                            "collapse-session-summary",
                            IconName::PanelRightClose,
                            "收起会话摘要",
                            cx,
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.set_summary_collapsed(true, window, cx);
                        })),
                    ),
            )
            .child(if let Some(session) = active {
                let id = session.id;
                let (columns, rows) = session.terminal.read(cx).dimensions();
                let verified = matches!(session.state, SessionState::Connected);
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .pb_2()
                            .flex()
                            .min_w_0()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(session.target.endpoint()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .text_color(theme.muted)
                                    .text_size(px(TEXT_CHROME))
                                    .child(dot(session.state.color(theme)))
                                    .child(session.state.label()),
                            ),
                    )
                    .child(summary_row("主机", session.target.host.clone(), theme))
                    .child(summary_row("用户", session.target.username.clone(), theme))
                    .child(summary_row("端口", session.target.port.to_string(), theme))
                    .when(verified, |rows_view| {
                        rows_view
                            .child(summary_row("PTY", format!("{columns} × {rows}"), theme))
                            .child(summary_row(
                                "主机密钥",
                                session.host_trust.label().into(),
                                theme,
                            ))
                    })
                    .when(session.transport.is_some(), |summary| {
                        summary.child(
                            div().mt_2().flex().justify_end().child(
                                secondary("summary-disconnect", cx)
                                    .label("断开连接")
                                    .icon(icon(IconName::Unplug, 13., theme.muted))
                                    .on_click(
                                        cx.listener(move |view, _, _, cx| view.disconnect(id, cx)),
                                    ),
                            ),
                        )
                    })
                    .when(
                        verified || session.monitor.read(cx).has_history(),
                        |summary| summary.child(session.monitor.clone()),
                    )
                    .when(session.reconnect_identity.is_some(), |summary| {
                        summary.child(
                            quiet("auto-reconnect", theme.muted, cx)
                                .label(if session.auto_reconnect {
                                    "自动重连已开启"
                                } else {
                                    "开启自动重连"
                                })
                                .toggled(session.auto_reconnect)
                                .on_click(
                                    cx.listener(move |view, _, _, cx| {
                                        view.toggle_reconnect(id, cx)
                                    }),
                                ),
                        )
                    })
                    .into_any_element()
            } else {
                div()
                    .m_3()
                    .p_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded(px(RADIUS))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.panel_alt)
                    .text_color(theme.muted)
                    .text_size(px(TEXT_SMALL))
                    .child(icon(IconName::Server, 14., theme.muted))
                    .child("尚未选择会话")
                    .into_any_element()
            })
    }

    pub(super) fn statusbar(
        &self,
        active: Option<&Session>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let label = if let Some(notice) = self.window_notice {
            notice.to_owned()
        } else if let Some(session) = active {
            format!("{} · {}", session.state.label(), session.target.title())
        } else {
            "就绪 · 在侧栏快速连接".to_owned()
        };
        let width = window.viewport_size().width.as_f32();
        let label_width = if width < COMPACT_CHROME_WIDTH {
            (width * 0.4).min(480.)
        } else {
            480.
        };
        div()
            .flex()
            .h(px(STATUS_HEIGHT))
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .px_3()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.chrome)
            .text_color(theme.muted)
            .text_size(px(TEXT_CHROME))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .child(div().max_w(px(label_width)).truncate().child(label)),
            )
            .children(self.transfer_queue_button(cx))
            .children(self.download_completion_notice(cx))
            .when(self.test_profile, |status| {
                status.child(status_pill("隔离测试", theme.info, theme))
            })
            .children(active.map(|session| {
                let (columns, rows) = session.terminal.read(cx).dimensions();
                status_pill(
                    format!("PTY {columns} × {rows}"),
                    session.state.color(theme),
                    theme,
                )
            }))
            .children(
                active
                    .filter(|session| {
                        session.transport.is_some()
                            || matches!(session.state, SessionState::ReconnectWaiting(_))
                    })
                    .map(|session| {
                        let id = session.id;
                        quiet("disconnect", theme.muted, cx)
                            .h(px(22.))
                            .label(
                                if matches!(session.state, SessionState::ReconnectWaiting(_)) {
                                    "取消重连"
                                } else {
                                    "断开连接"
                                },
                            )
                            .icon(icon(IconName::Unplug, 12., theme.muted))
                            .on_click(cx.listener(move |view, _, _, cx| view.disconnect(id, cx)))
                    }),
            )
            .children(self.mcp_status_button(cx))
    }
}

fn summary_row(label: &'static str, value: String, theme: WorkspaceTheme) -> impl IntoElement {
    div()
        .min_h(px(27.))
        .flex()
        .items_center()
        .gap_2()
        .border_b_1()
        .border_color(theme.border_soft)
        .text_size(px(TEXT_SMALL))
        .child(
            div()
                .w(px(62.))
                .flex_shrink_0()
                .text_color(theme.muted)
                .child(label),
        )
        .child(
            div()
                .min_w_0()
                .flex_1()
                .text_right()
                .font_family(MONO_FONT)
                .child(value),
        )
}

fn status_pill(
    label: impl Into<gpui_kit::SharedString>,
    color: gpui_kit::Hsla,
    theme: WorkspaceTheme,
) -> impl IntoElement {
    div()
        .h(px(19.))
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap_1()
        .px_2()
        .rounded(px(4.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.panel_alt)
        .child(div().size(px(5.)).rounded_full().bg(color))
        .child(label.into())
}
