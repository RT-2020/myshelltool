use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::Input;
use gpui_kit::component::{Icon, Sizable};
use gpui_kit::{
    App, Div, ElementId, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement, Pixels,
    Size, Styled, div, px,
};
use myshelltool_desktop::theme::{WorkspaceTheme, pointer_button};

pub const TITLE_HEIGHT: f32 = 38.;
pub const STATUS_HEIGHT: f32 = 28.;
pub const ROW_HEIGHT: f32 = 32.;
pub const CONTROL_HEIGHT: f32 = 30.;
pub const ICON_BUTTON_SIZE: f32 = 28.;
pub const SIDEBAR_WIDTH: f32 = 260.;
pub const RAIL_WIDTH: f32 = 44.;
pub const SUMMARY_WIDTH: f32 = 280.;
pub const TEXT_CHROME: f32 = 11.5;
pub const TEXT_SMALL: f32 = 12.;
pub const TEXT_BODY: f32 = 13.5;
pub const RADIUS: f32 = 6.;
pub const DIALOG_WIDTH: f32 = 600.;
pub const IMPORT_DIALOG_WIDTH: f32 = 640.;
pub const DIALOG_ACTION_HEIGHT: f32 = 32.;

pub fn dialog_size(viewport: Size<Pixels>, width: f32) -> Size<Pixels> {
    Size {
        width: (viewport.width - px(32.)).min(px(width)).max(px(0.)),
        height: (viewport.height - px(80.)).max(px(0.)),
    }
}

pub fn dialog_header(title: &'static str, theme: WorkspaceTheme) -> Div {
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .px_5()
        .py_3()
        .border_b_1()
        .border_color(theme.border)
        .child(
            div()
                .text_size(px(16.))
                .text_color(theme.text)
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
}

pub fn dialog_footer(theme: WorkspaceTheme) -> Div {
    div()
        .flex()
        .flex_shrink_0()
        .flex_wrap()
        .items_center()
        .justify_end()
        .bg(theme.panel_alt)
        .gap_2()
        .px_5()
        .py_3()
        .border_t_1()
        .border_color(theme.border)
}

pub fn icon(name: IconName, size: f32, tint: Hsla) -> Icon {
    Icon::new(name).size(px(size)).text_color(tint)
}

pub fn dot(color: Hsla) -> impl IntoElement {
    div().size(px(8.)).flex_shrink_0().rounded_full().bg(color)
}

pub fn quiet(id: impl Into<ElementId>, text: Hsla, cx: &App) -> Button {
    let theme = WorkspaceTheme::read(cx);
    let variant = theme.button_style(cx).foreground(text);
    let variant = if text == theme.muted {
        variant.hover_foreground(theme.text)
    } else if text == theme.danger {
        variant.hover(theme.danger_soft)
    } else {
        variant
    };
    pointer_button(id)
        .small()
        .rounded(px(RADIUS))
        .custom(variant)
}

pub fn primary(id: impl Into<ElementId>) -> Button {
    pointer_button(id)
        .small()
        .h(px(CONTROL_HEIGHT))
        .rounded(px(RADIUS))
        .primary()
}

pub fn secondary(id: impl Into<ElementId>, cx: &App) -> Button {
    let theme = WorkspaceTheme::read(cx);
    quiet(id, theme.text, cx)
        .h(px(CONTROL_HEIGHT))
        .border_1()
        .border_color(theme.border)
}

pub fn icon_button(
    id: impl Into<ElementId>,
    name: IconName,
    label: &'static str,
    cx: &App,
) -> Button {
    let theme = WorkspaceTheme::read(cx);
    quiet(id, theme.muted, cx)
        .size(px(ICON_BUTTON_SIZE))
        .compact()
        .icon(Icon::new(name).size(px(15.)))
        .accessibility_label(label)
        .tooltip(label)
}

pub fn panel_toggle_button(
    id: impl Into<ElementId>,
    name: IconName,
    label: &'static str,
    open: bool,
    cx: &App,
) -> Button {
    let theme = WorkspaceTheme::read(cx);
    let button = icon_button(id, name, label, cx);
    if open {
        button.bg(theme.accent_soft).custom(
            theme
                .button_style(cx)
                .foreground(theme.accent)
                .hover(theme.accent_focus)
                .active(theme.accent.opacity(0.36)),
        )
    } else {
        button
    }
}

pub fn field(
    input: Input,
    theme: WorkspaceTheme,
    background: Hsla,
    border: Hsla,
) -> impl IntoElement {
    div()
        .w_full()
        .h(px(CONTROL_HEIGHT))
        .flex()
        .items_center()
        .rounded(px(RADIUS))
        .border_1()
        .border_color(border)
        .bg(background)
        .hover(move |style| style.border_color(theme.border_strong))
        .child(
            input
                .appearance(false)
                .focus_bordered(true)
                .text_size(px(TEXT_SMALL))
                .w_full(),
        )
}
