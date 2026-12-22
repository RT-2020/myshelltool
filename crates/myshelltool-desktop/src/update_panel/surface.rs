use gpui_kit::component::{Sizable, button::ButtonVariants};
use gpui_kit::{
    Context, InteractiveElement, IntoElement, ParentElement, Render, Role,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px, relative,
};

use crate::{
    theme::{ButtonCursorExt, MONO_FONT, WorkspaceTheme, pointer_button},
    update::{self, APP_VERSION},
};

use super::{Phase, UpdatePanel};

impl Render for UpdatePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let blocked = self.service.is_err() || self.work.is_some() || self.confirmation.is_some();
        let (action, status, failure) = match self.phase {
            Phase::Idle => (
                "检查更新",
                "检查独立原生 Windows x64 安装渠道。".into(),
                false,
            ),
            Phase::Checking => ("检查中…", "正在验证发布清单。".into(), false),
            Phase::Current => ("再次检查", "当前版本与已验证的发布版本一致。".into(), false),
            Phase::Available => (
                "下载新版",
                "已验证新版的发行签名。下载完成后会再确认是否安装。".into(),
                false,
            ),
            Phase::Downloading if self.progress == 100 => (
                "正在核验…",
                "已接收全部字节，正在核对文件摘要和原生安装器身份。".into(),
                false,
            ),
            Phase::Downloading => (
                "正在下载…",
                format!(
                    "已下载 {}%。下载到临时目录，当前程序文件保持原样。",
                    self.progress
                ),
                false,
            ),
            Phase::Ready => (
                "安装已验证更新…",
                "安装包的发布签名、摘要和原生安装身份均已核对。".into(),
                false,
            ),
            Phase::CheckFailed(error) => (
                "重新检查",
                format!("{error} 当前版本不受影响，可稍后重试。"),
                true,
            ),
            Phase::DownloadFailed(error) => (
                "重新下载",
                format!("{error} 当前版本不受影响，可重试下载。"),
                true,
            ),
        };
        let state = self.phase;
        let status = self
            .service
            .as_ref()
            .err()
            .map(ToString::to_string)
            .unwrap_or(status);
        let standalone = self
            .dialog
            .is_some_and(|(owner, _)| owner == window.window_handle());
        div()
            .id("native-about-update")
            .min_w_0()
            .flex()
            .flex_col()
            .gap_3()
            .when(standalone, |panel| {
                panel
                    .max_h((window.viewport_size().height - px(110.)).max(px(220.)))
                    .overflow_y_scroll()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child("myshelltool 原生版")
                                    .child(
                                        div()
                                            .id("build-version")
                                            .role(Role::Label)
                                            .aria_label(format!("原生版本 v{APP_VERSION}"))
                                            .font_family(MONO_FONT)
                                            .text_color(theme.accent)
                                            .child(format!("v{APP_VERSION}")),
                                    ),
                            )
                            .child(
                                pointer_button("update-close")
                                    .small()
                                    .ghost()
                                    .label("关闭")
                                    .on_click(
                                        cx.listener(|panel, _, window, cx| panel.hide(window, cx)),
                                    ),
                            ),
                    )
            })
            .child(
                div()
                    .id("update-check-status")
                    .role(Role::Status)
                    .aria_label(status.clone())
                    .text_size(px(13.))
                    .text_color(if failure { theme.danger } else { theme.muted })
                    .child(status),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        pointer_button("update-primary")
                            .small()
                            .h(px(28.))
                            .primary()
                            .label(action)
                            .disabled_with_cursor(blocked)
                            .on_click(cx.listener(move |panel, _, window, cx| match state {
                                Phase::Available | Phase::DownloadFailed(_) => panel.download(cx),
                                Phase::Ready => panel.request_install(window, cx),
                                Phase::Idle | Phase::Current | Phase::CheckFailed(_) => {
                                    panel.check(cx)
                                }
                                Phase::Checking | Phase::Downloading => {}
                            })),
                    )
                    .children(self.last_checked.map(|checked| {
                        let minutes = checked.elapsed().as_secs() / 60;
                        div()
                            .text_color(theme.muted)
                            .text_size(px(12.))
                            .child(if minutes == 0 {
                                "上次检查：刚刚".into()
                            } else {
                                format!("上次检查：{minutes} 分钟前")
                            })
                    })),
            )
            .when(state == Phase::Downloading, |view| {
                view.child(
                    div().h(px(5.)).rounded_sm().bg(theme.border).child(
                        div()
                            .h_full()
                            .rounded_sm()
                            .bg(theme.accent)
                            .w(relative(f32::from(self.progress) / 100.)),
                    ),
                )
            })
            .children(self.install_notice.as_ref().map(|notice| {
                div()
                    .id("update-install-notice")
                    .role(Role::Status)
                    .text_color(theme.danger)
                    .child(notice.clone())
            }))
            .children(self.release.as_ref().map(|release| {
                notes_block(
                    "update-release-notes",
                    format!(
                        "新版 v{} · {} MiB",
                        release.version(),
                        release.bytes().div_ceil(1024 * 1024)
                    ),
                    Some(release.notes()),
                    "本次发布未附详细更新说明。",
                    standalone,
                    theme,
                )
            }))
            .child(notes_block(
                "update-build-notes",
                format!("本构建更新日志 · v{APP_VERSION}"),
                update::build_notes(),
                "此原生构建未附版本日志。",
                standalone,
                theme,
            ))
    }
}

fn notes_block(
    id: &'static str,
    title: String,
    notes: Option<&str>,
    empty: &'static str,
    standalone: bool,
    theme: WorkspaceTheme,
) -> impl IntoElement {
    let notes = notes
        .map(str::trim)
        .filter(|notes| !notes.is_empty())
        .unwrap_or(empty);
    div()
        .id(id)
        .border_1()
        .border_color(theme.border)
        .rounded_sm()
        .p_2()
        .min_w_0()
        .bg(theme.panel_alt)
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .id("notes-heading")
                .role(Role::Heading)
                .aria_level(3)
                .aria_label(title.clone())
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(theme.text)
                .child(title),
        )
        // Display signed notes as plain text. No URL activation, HTML or remote assets.
        .child(
            div()
                .id("notes-lines")
                .when(standalone, |notes| {
                    notes.max_h(px(220.)).overflow_y_scroll()
                })
                .text_size(px(13.))
                .whitespace_normal()
                .text_color(theme.text)
                .child(notes.to_owned()),
        )
}
