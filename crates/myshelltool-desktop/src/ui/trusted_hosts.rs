use super::{
    Workbench,
    controls::{
        DIALOG_ACTION_HEIGHT, DIALOG_WIDTH, TEXT_SMALL, dialog_footer, dialog_header, dialog_size,
        icon_button, primary, secondary,
    },
};
use gpui_kit::assets::IconName;
use gpui_kit::base::{Dialog, DialogBackdrop, DialogPopup};
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::{
    AnyElement, Context, FocusHandle, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use myshelltool_desktop::auth::TrustedHost;
use myshelltool_desktop::theme::{MONO_FONT, WorkspaceTheme};

pub(super) struct TrustedHostsView {
    visible: bool,
    hosts: Vec<TrustedHost>,
    pending: Option<TrustedHost>,
    error: Option<String>,
    modal_focus: FocusHandle,
    cancel_focus: FocusHandle,
}

impl TrustedHostsView {
    pub(super) fn is_open(&self) -> bool {
        self.visible
    }

    pub(super) fn new(cx: &Context<Workbench>) -> Self {
        Self {
            visible: false,
            hosts: Vec::new(),
            pending: None,
            error: None,
            modal_focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
        }
    }
}

impl Workbench {
    pub(super) fn open_trusted_hosts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.trusted_hosts.visible = true;
        self.trusted_hosts.pending = None;
        self.refresh_trusted_hosts();
        self.trusted_hosts.cancel_focus.focus(window, cx);
        cx.notify();
    }

    fn refresh_trusted_hosts(&mut self) {
        match self
            .identity_store
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|store| store.trusted_hosts())
        {
            Ok(hosts) => {
                self.trusted_hosts.hosts = hosts;
                self.trusted_hosts.error = None;
            }
            Err(error) => {
                self.trusted_hosts.hosts.clear();
                self.trusted_hosts.error = Some(error);
            }
        }
    }

    fn close_trusted_hosts(&mut self, cx: &mut Context<Self>) {
        if self.trusted_hosts.pending.take().is_none() {
            self.trusted_hosts.visible = false;
        }
        cx.notify();
    }

    fn forget_trusted_host(&mut self, cx: &mut Context<Self>) {
        let Some(host) = self.trusted_hosts.pending.take() else {
            return;
        };
        let result = self
            .identity_store
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|store| store.forget_host(&host.endpoint, &host.key.fingerprint));
        self.refresh_trusted_hosts();
        if result.is_ok() {
            #[cfg(feature = "mcp")]
            {
                self.desktop
                    .mcp_host_generation
                    .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                self.revoke_mcp_session(cx);
            }
        }
        if let Err(error) = result {
            self.trusted_hosts.error = Some(error);
        }
        cx.notify();
    }

    pub(super) fn render_trusted_hosts(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let view = &self.trusted_hosts;
        if !view.visible {
            return None;
        }
        let theme = WorkspaceTheme::read(cx);
        let entity = cx.weak_entity();
        let size = dialog_size(window.viewport_size(), DIALOG_WIDTH);
        let close_label = if view.pending.is_some() {
            "取消撤销信任"
        } else {
            "关闭已知主机"
        };
        let content = if let Some(host) = &view.pending {
            div()
                .child(format!(
                    "撤销 {} 的本机信任记录后，下次连接需重新核对指纹。已开启的会话不会断开。",
                    host.endpoint
                ))
                .into_any_element()
        } else if view.hosts.is_empty() {
            div()
                .text_color(theme.muted)
                .child("暂无保存的主机指纹")
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .children(view.hosts.iter().cloned().enumerate().map(|(index, host)| {
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .py_2()
                        .border_b_1()
                        .border_color(theme.border_soft)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .gap_1()
                                .font_family(MONO_FONT)
                                .child(host.endpoint.clone())
                                .child(
                                    div()
                                        .text_size(px(TEXT_SMALL))
                                        .text_color(theme.muted)
                                        .child(host.key.fingerprint.clone()),
                                ),
                        )
                        .child(
                            secondary(("trust-remove", index), cx)
                                .label("撤销信任")
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.trusted_hosts.pending = Some(host.clone());
                                    view.trusted_hosts.cancel_focus.focus(window, cx);
                                    cx.notify();
                                })),
                        )
                }))
                .into_any_element()
        };
        Some(
            Dialog::new(cx)
                .open(true)
                .focus_handle(view.modal_focus.clone())
                .accessibility_label("已知主机")
                .close_on_backdrop_press(false)
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, _, cx| {
                    let _ = entity.update(cx, |view, cx| view.close_trusted_hosts(cx));
                    true
                })
                .backdrop(DialogBackdrop::new().absolute().inset_0().bg(theme.scrim))
                .popup(
                    DialogPopup::new()
                        .w(size.width)
                        .max_w_full()
                        .max_h(size.height)
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .rounded(px(12.))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.panel)
                        .shadow_lg()
                        .child(
                            dialog_header("已知主机", theme).child(
                                icon_button("dismiss-trusted-hosts", IconName::X, close_label, cx)
                                    .size(px(24.))
                                    .on_click(
                                        cx.listener(|view, _, _, cx| view.close_trusted_hosts(cx)),
                                    ),
                            ),
                        )
                        .child(
                            div()
                                .id("trusted-host-list")
                                .min_h_0()
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .p_4()
                                .child(content)
                                .children(
                                    view.error
                                        .clone()
                                        .map(|error| div().text_color(theme.danger).child(error)),
                                ),
                        )
                        .child(
                            dialog_footer(theme)
                                .child(
                                    secondary("close-trusted-hosts", cx)
                                        .h(px(DIALOG_ACTION_HEIGHT))
                                        .px_4()
                                        .label(if view.pending.is_some() {
                                            "取消"
                                        } else {
                                            "关闭"
                                        })
                                        .track_focus(&view.cancel_focus)
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.close_trusted_hosts(cx)
                                        })),
                                )
                                .children(view.pending.as_ref().map(|_| {
                                    primary("confirm-forget-host")
                                        .danger()
                                        .h(px(DIALOG_ACTION_HEIGHT))
                                        .px_4()
                                        .label("撤销信任")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.forget_trusted_host(cx)
                                        }))
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}
