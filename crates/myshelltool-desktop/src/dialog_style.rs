use gpui_kit::component::dialog::{Dialog, DialogEntrance};
use gpui_kit::component::label::Label;
use gpui_kit::{
    Div, FontWeight, IntoElement, ParentElement, Pixels, SharedString, Styled, div, px,
};

use crate::theme::{MONO_FONT, WorkspaceTheme};

pub fn workbench_dialog(dialog: Dialog, width: Pixels, theme: WorkspaceTheme) -> Dialog {
    dialog
        .centered()
        .width(width)
        // GPUI caps the outer height to the viewport and scrolls the body.
        .h(px(380.))
        .bg(theme.panel)
        .border_color(theme.border)
        .rounded(px(12.))
        .px_5()
        .pt_4()
        .pb_0()
        .entrance(DialogEntrance::None)
        .overlay_closable(false)
}

pub fn dialog_body(theme: WorkspaceTheme) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .min_h_0()
        .text_size(px(13.))
        .text_color(theme.text)
        .gap_3()
        .border_t_1()
        .border_color(theme.border)
        .pt_4()
        .pb_4()
}

pub fn dialog_footer(theme: WorkspaceTheme) -> Div {
    div()
        .flex()
        .flex_wrap()
        .flex_none()
        .items_center()
        .justify_end()
        .gap_2()
        .border_t_1()
        .border_color(theme.border)
        .py_4()
}

pub fn dialog_path(path: impl Into<SharedString>, theme: WorkspaceTheme) -> Div {
    div()
        .min_w_0()
        .rounded(px(6.))
        .border_1()
        .border_color(theme.border_soft)
        .text_color(theme.text)
        .bg(theme.panel_alt)
        .px_3()
        .py_2()
        .font_family(MONO_FONT)
        .text_size(px(12.))
        .child(Label::new(path))
}

/// Keep labels adjacent to their controls even when a form wraps to one column.
pub fn labeled_field(label: &'static str, control: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .flex_shrink_0()
        .gap_1()
        .child(
            div()
                .text_size(px(12.))
                .line_height(px(18.))
                .font_weight(FontWeight::MEDIUM)
                .child(label),
        )
        .child(control)
}

pub fn section_heading(title: &'static str, theme: WorkspaceTheme) -> Div {
    div()
        .flex()
        .items_center()
        .gap_3()
        .flex_shrink_0()
        .child(
            div()
                .text_size(px(13.))
                .text_color(theme.text)
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(div().flex_1().h(px(1.)).bg(theme.border))
}
