use gpui_kit::component::dialog::{Dialog, DialogEntrance};
use gpui_kit::component::label::Label;
use gpui_kit::{Div, ParentElement, Pixels, SharedString, Styled, div, px};

use crate::theme::{MONO_FONT, WorkspaceTheme};

pub fn workbench_dialog(dialog: Dialog, width: Pixels, theme: WorkspaceTheme) -> Dialog {
    dialog
        .centered()
        .width(width)
        .bg(theme.panel)
        .border_color(theme.border)
        .rounded(px(12.))
        .px(px(16.))
        .pt(px(12.))
        .pb_0()
        .entrance(DialogEntrance::FadeSlide)
        .overlay_closable(false)
}

pub fn dialog_body(theme: WorkspaceTheme) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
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
        .justify_end()
        .gap_2()
        .border_t_1()
        .border_color(theme.border)
        .py_3()
}

pub fn dialog_path(path: impl Into<SharedString>, theme: WorkspaceTheme) -> Div {
    div()
        .min_w_0()
        .rounded(px(6.))
        .bg(theme.panel_alt)
        .px_3()
        .py_2()
        .font_family(MONO_FONT)
        .text_size(px(12.))
        .child(Label::new(path))
}
