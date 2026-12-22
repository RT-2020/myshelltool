use std::{cell::Cell, rc::Rc};

use alacritty_terminal::index::Direction;
use gpui_kit::component::{
    Icon, IconName, Sizable, WindowExt,
    button::{Button, ButtonCustomVariant, ButtonVariants},
    input::{Input, InputState},
};
use gpui_kit::{
    App, Context, Entity, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Pixels, StatefulInteractiveElement, Styled, Window, div, px,
};

use super::{input::paste_preview, model::SearchOptions, view::TerminalView};
use crate::theme::{WorkspaceTheme, pointer_button};

#[derive(Clone, Copy)]
pub(super) enum SearchToggle {
    Case,
    Word,
    Regex,
}

pub(super) fn search_overlay(
    input: &Entity<InputState>,
    options: SearchOptions,
    (status, invalid): (String, bool),
    width: Pixels,
    theme: WorkspaceTheme,
    cx: &mut Context<TerminalView>,
) -> impl IntoElement {
    div()
        .absolute()
        .top(px(8.))
        .left(px(8.))
        .right(px(8.))
        .flex()
        .justify_end()
        .child(
            div()
                .id("terminal-search")
                .w_full()
                .max_w(width)
                .flex()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(4.))
                .px(px(8.))
                .py(px(4.))
                .rounded_sm()
                .shadow_md()
                .bg(theme.panel_alt)
                .border_1()
                .border_color(theme.border)
                .text_color(theme.text)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex_1()
                        .min_w(px(82.))
                        .child(Input::new(input).small().h(px(26.)).text_size(px(12.))),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_end()
                        .gap(px(4.))
                        .child(search_toggle(
                            SearchToggle::Case,
                            options.case_sensitive,
                            theme,
                            cx,
                        ))
                        .child(search_toggle(
                            SearchToggle::Word,
                            options.whole_word,
                            theme,
                            cx,
                        ))
                        .child(search_toggle(SearchToggle::Regex, options.regex, theme, cx))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(if invalid { theme.danger } else { theme.muted })
                                .child(status),
                        ),
                )
                .child(
                    search_button(
                        "terminal-find-previous",
                        IconName::ChevronUp,
                        "上一个匹配 (Shift+Enter)",
                        theme,
                        cx,
                    )
                    .on_click(cx.listener(|view, _, _, cx| view.find(Direction::Left, cx))),
                )
                .child(
                    search_button(
                        "terminal-find-next",
                        IconName::ChevronDown,
                        "下一个匹配 (Enter)",
                        theme,
                        cx,
                    )
                    .on_click(cx.listener(|view, _, _, cx| view.find(Direction::Right, cx))),
                )
                .child(
                    search_button(
                        "terminal-find-close",
                        IconName::Close,
                        "关闭搜索 (Esc)",
                        theme,
                        cx,
                    )
                    .on_click(cx.listener(|view, _, window, cx| view.close_search(window, cx))),
                ),
        )
}

fn search_toggle(
    toggle: SearchToggle,
    enabled: bool,
    theme: WorkspaceTheme,
    cx: &mut Context<TerminalView>,
) -> Button {
    let (id, text, name) = match toggle {
        SearchToggle::Case => ("terminal-find-case", "Aa", "区分大小写"),
        SearchToggle::Word => ("terminal-find-word", "全字", "全字匹配"),
        SearchToggle::Regex => ("terminal-find-regex", ".*", "正则表达式"),
    };
    let label = format!("{name}（{}）", if enabled { "已开启" } else { "已关闭" });
    let (background, foreground, border) = if enabled {
        (
            theme.panel_alt.blend(theme.accent.opacity(0.18)),
            theme.accent,
            theme.accent,
        )
    } else {
        (theme.control, theme.muted, theme.border)
    };
    pointer_button(id)
        .label(text)
        .tooltip(label.clone())
        .accessibility_label(label)
        .small()
        .min_w(px(26.))
        .h(px(26.))
        .px(px(4.))
        .custom(
            ButtonCustomVariant::new(cx)
                .color(border)
                .foreground(foreground)
                .hover_foreground(theme.text)
                .hover(theme.hover)
                .active(theme.active),
        )
        .outline()
        .bg(background)
        .border_color(border)
        .on_click(cx.listener(move |view, _, window, cx| view.toggle_search(toggle, window, cx)))
}

fn search_button(
    id: &'static str,
    icon: IconName,
    label: &'static str,
    theme: WorkspaceTheme,
    cx: &App,
) -> Button {
    pointer_button(id)
        .icon(Icon::new(icon).with_size(px(14.)))
        .tooltip(label)
        .accessibility_label(label)
        .small()
        .w(px(26.))
        .h(px(26.))
        .px_0()
        .bg(theme.control)
        .custom(
            ButtonCustomVariant::new(cx)
                .color(theme.border)
                .foreground(theme.muted)
                .hover_foreground(theme.text)
                .hover(theme.hover)
                .active(theme.active),
        )
        .outline()
        .border_color(theme.border)
}

pub(super) fn open_paste_confirmation(
    text: String,
    window: &mut Window,
    cx: &mut Context<TerminalView>,
) {
    // Keep the exact snapshot bound to this terminal and present a display-only preview.
    let preview = gpui_kit::SharedString::from(paste_preview(&text));
    let text: Rc<str> = text.into();
    let view = cx.weak_entity();
    let cancel_focus = cx.focus_handle();
    let approve_focus = cx.focus_handle();
    let first_render = Cell::new(true);
    window.open_alert_dialog(cx, move |alert, window, cx| {
        let theme = WorkspaceTheme::read(cx);
        if first_render.replace(false) {
            cancel_focus.focus(window, cx);
        }

        let cancel_view = view.clone();
        let approve_view = view.clone();
        let key_view = view.clone();
        let close_view = view.clone();
        let approved_text = text.clone();
        let key_text = text.clone();
        let key_focus = approve_focus.clone();
        let footer = div()
            .flex()
            .justify_end()
            .gap(px(8.))
            .pt(px(12.))
            .border_t_1()
            .border_color(theme.border)
            .child(
                pointer_button("terminal-paste-cancel")
                    .label("取消")
                    .track_focus(&cancel_focus)
                    .h(px(32.))
                    .px(px(16.))
                    .outline()
                    .on_click(move |_, window, cx| {
                        let _ = cancel_view.update(cx, |view, cx| view.finish_paste(None, cx));
                        window.close_dialog(cx);
                    }),
            )
            .child(
                pointer_button("terminal-paste-confirm")
                    .label("仍然粘贴")
                    .track_focus(&approve_focus)
                    .h(px(32.))
                    .px(px(16.))
                    .custom(
                        ButtonCustomVariant::new(cx)
                            .color(theme.danger)
                            .foreground(theme.accent_on)
                            .hover(danger_shade(theme.danger, 0.10))
                            .active(danger_shade(theme.danger, 0.18)),
                    )
                    .bg(theme.danger)
                    .on_click(move |_, window, cx| {
                        let _ = approve_view
                            .update(cx, |view, cx| view.finish_paste(Some(&approved_text), cx));
                        window.close_dialog(cx);
                    }),
            );

        alert
            .centered()
            .width(px(560.))
            .rounded_lg()
            .border_color(theme.border.blend(theme.danger.opacity(0.5)))
            .icon(
                Icon::new(IconName::TriangleAlert)
                    .with_size(px(22.))
                    .text_color(theme.danger),
            )
            .title("确认粘贴到当前终端")
            .description("粘贴内容包含危险命令、换行或制表符，可能触发远程操作。")
            .child(
                div()
                    .id("terminal-paste-preview")
                    .max_h(px(240.))
                    .overflow_scroll()
                    .p(px(12.))
                    .rounded_sm()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.panel_alt)
                    .text_color(theme.text)
                    .text_size(px(14.))
                    .font_family(crate::theme::MONO_FONT)
                    .whitespace_normal()
                    .child(preview.clone()),
            )
            .footer(footer)
            .on_ok(move |_, window, cx| {
                // The dialog also handles Enter on its shell. Only the focused
                // approval control can accept there; other focus targets cancel.
                let text = key_focus.is_focused(window).then_some(key_text.as_ref());
                let _ = key_view.update(cx, |view, cx| view.finish_paste(text, cx));
                true
            })
            .on_close(move |_, _, cx| {
                let _ = close_view.update(cx, |view, cx| view.finish_paste(None, cx));
            })
    });
}

fn danger_shade(color: Hsla, opacity: f32) -> Hsla {
    color.blend(gpui_kit::black().opacity(opacity))
}
