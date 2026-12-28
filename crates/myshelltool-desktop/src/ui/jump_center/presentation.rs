use gpui_kit::assets::IconName;
use gpui_kit::component::label::Label;
use gpui_kit::{Div, FontWeight, InteractiveElement, ParentElement, Styled, div, px};
use myshelltool_core::ConnectionAsset;
use myshelltool_desktop::theme::{MONO_FONT, WorkspaceTheme};

use crate::ui::{
    Target,
    controls::{TEXT_BODY, TEXT_SMALL, dot, icon},
};

#[track_caller]
pub(in crate::ui) fn label(
    text: impl Into<gpui_kit::SharedString>,
    theme: WorkspaceTheme,
) -> Label {
    Label::new(text)
        .text_size(px(TEXT_SMALL))
        .text_color(theme.text)
}

#[track_caller]
pub(in crate::ui) fn endpoint(text: String, theme: WorkspaceTheme) -> Label {
    label(text, theme).font_family(MONO_FONT)
}

#[track_caller]
pub(in crate::ui) fn status(
    text: impl Into<gpui_kit::SharedString>,
    emphasized: bool,
    theme: WorkspaceTheme,
) -> Div {
    let surface = if emphasized {
        theme.accent_soft
    } else {
        theme.panel_alt
    };
    div()
        .flex_shrink_0()
        .rounded(px(4.))
        .bg(surface)
        .px_2()
        .py_0p5()
        .child(label(text, theme))
}

#[track_caller]
pub(in crate::ui) fn warning(text: String, theme: WorkspaceTheme) -> Div {
    div()
        .min_w_0()
        .flex()
        .items_start()
        .gap_2()
        .rounded(px(6.))
        .bg(theme.warn_soft)
        .px_3()
        .py_2()
        .child(
            div()
                .flex_shrink_0()
                .pt_0p5()
                .child(icon(IconName::TriangleAlert, 14., theme.warn)),
        )
        .child(div().min_w_0().child(label(text, theme)))
}

pub(in crate::ui) fn empty(
    title: &'static str,
    hint: &'static str,
    symbol: IconName,
    theme: WorkspaceTheme,
) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap_2()
        .rounded(px(8.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.panel_alt)
        .px_4()
        .py_6()
        .child(icon(symbol, 24., theme.muted))
        .child(
            Label::new(title)
                .text_size(px(TEXT_BODY))
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(
            Label::new(hint)
                .text_size(px(TEXT_SMALL))
                .text_color(theme.muted),
        )
}

/// Steps follow the same order used to open the connection.
pub(in crate::ui) fn route_track(
    target: &ConnectionAsset,
    hops: &[&ConnectionAsset],
    theme: WorkspaceTheme,
) -> Div {
    let count = hops.len() + 2;
    let mut track = div()
        .w_full()
        .flex()
        .flex_col()
        .gap_1()
        .child(label("连接顺序", theme).font_weight(FontWeight::SEMIBOLD));
    let steps = std::iter::once(("本机".to_owned(), None))
        .chain(
            hops.iter()
                .map(|asset| (asset.name.clone(), Some(Target::from_asset(asset).title()))),
        )
        .chain(std::iter::once((
            "目标主机".to_owned(),
            Some(Target::from_asset(target).title()),
        )));
    for (index, (name, address)) in steps.enumerate() {
        track = track.child(
            div()
                .id(("connection-route-step", index))
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .relative()
                        .flex_shrink_0()
                        .w(px(14.))
                        .h_full()
                        .min_h(px(26.))
                        .children((index > 0).then(|| {
                            div()
                                .absolute()
                                .left(px(6.))
                                .top(px(-2.))
                                .h(px(11.))
                                .w(px(1.))
                                .bg(theme.border_strong)
                        }))
                        .children((index + 1 < count).then(|| {
                            div()
                                .absolute()
                                .left(px(6.))
                                .top(px(15.))
                                .bottom(px(-2.))
                                .w(px(1.))
                                .bg(theme.border_strong)
                        }))
                        .child(div().absolute().left(px(2.)).top(px(9.)).child(dot(
                            if index == 0 || index + 1 == count {
                                theme.accent
                            } else {
                                theme.muted
                            },
                        ))),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_x_2()
                        .gap_y_0p5()
                        .py_0p5()
                        .child(label(name, theme))
                        .children(address.map(|address| endpoint(address, theme))),
                ),
        );
    }
    track
}
