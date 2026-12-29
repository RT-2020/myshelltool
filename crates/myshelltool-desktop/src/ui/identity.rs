use gpui_kit::assets::IconName;
use gpui_kit::base::{AlertDialog, AlertDialogBackdrop, AlertDialogPopup};
use gpui_kit::component::{
    button::ButtonVariants,
    input::{Input, InputContentType, InputState},
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Role, StatefulInteractiveElement, Styled,
    Window, div, px,
};
use myshelltool_desktop::auth::{HostKeyDecision, KeyboardChallenge};
use myshelltool_desktop::theme::{MONO_FONT, WorkspaceTheme};
use myshelltool_desktop::transport::HostKey;

use super::{Session, Workbench, controls::*};

pub(super) struct KeyboardPromptView {
    challenge: KeyboardChallenge,
    fields: Vec<Entity<InputState>>,
    modal_focus: FocusHandle,
    submit_focus: FocusHandle,
}

impl KeyboardPromptView {
    pub(super) fn new(
        challenge: KeyboardChallenge,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) -> Self {
        let fields = challenge
            .prompts
            .iter()
            .map(|prompt| cx.new(|cx| InputState::new(window, cx).masked(!prompt.echo)))
            .collect();
        Self {
            challenge,
            fields,
            modal_focus: cx.focus_handle(),
            submit_focus: cx.focus_handle(),
        }
    }

    pub(super) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.fields
            .first()
            .map_or_else(|| self.modal_focus.clone(), |field| field.focus_handle(cx))
            .focus(window, cx);
    }

    pub(super) fn take_answers(&self, window: &mut Window, cx: &mut App) -> Vec<String> {
        let responses = self
            .fields
            .iter()
            .map(|field| field.read(cx).text().to_string())
            .collect();
        self.clear(window, cx);
        responses
    }

    pub(super) fn clear(&self, window: &mut Window, cx: &mut App) {
        for field in &self.fields {
            field.update(cx, |input, cx| input.set_value("", window, cx));
        }
    }
}

impl Workbench {
    pub(super) fn keyboard_prompt(
        &self,
        session: &Session,
        prompt: &KeyboardPromptView,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = session.id;
        let theme = WorkspaceTheme::read(cx);
        let cancel = cx.weak_entity();
        let submit = cancel.clone();
        let submit_focus = prompt.submit_focus.clone();
        let size = dialog_size(window.viewport_size(), DIALOG_WIDTH);
        AlertDialog::new(cx)
            .open(true)
            .focus_handle(prompt.modal_focus.clone())
            .accessibility_label("SSH 交互认证")
            .on_cancel(move |_, window, cx| {
                let _ = cancel.update(cx, |view, cx| view.answer_keyboard(id, false, window, cx));
                true
            })
            .on_ok(move |_, window, cx| {
                if !submit_focus.is_focused(window) {
                    return false;
                }
                let _ = submit.update(cx, |view, cx| view.answer_keyboard(id, true, window, cx));
                true
            })
            .backdrop(
                AlertDialogBackdrop::new()
                    .absolute()
                    .inset_0()
                    .bg(theme.scrim),
            )
            .popup(
                AlertDialogPopup::new()
                    .w(size.width)
                    .max_w_full()
                    .h(size.height.min(px(390.)))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.panel)
                    .shadow_lg()
                    .child(
                        dialog_header("SSH 交互认证", theme).child(
                            icon_button("dismiss-keyboard-auth", IconName::X, "关闭交互认证", cx)
                                .size(px(24.))
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.answer_keyboard(id, false, window, cx)
                                })),
                        ),
                    )
                    .child(
                        div()
                            .id("ssh-keyboard-fields")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .p_4()
                            .child(
                                div()
                                    .text_size(px(TEXT_SMALL))
                                    .text_color(theme.muted)
                                    .child(format!(
                                        "{} 的服务器需要键盘交互认证，请根据提示输入。",
                                        session.target.title()
                                    )),
                            )
                            .when(!prompt.challenge.name.is_empty(), |body| {
                                body.child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(prompt.challenge.name.clone()),
                                )
                            })
                            .when(!prompt.challenge.instructions.is_empty(), |body| {
                                body.child(
                                    div()
                                        .text_size(px(TEXT_SMALL))
                                        .text_color(theme.muted)
                                        .child(prompt.challenge.instructions.clone()),
                                )
                            })
                            .children(
                                prompt
                                    .challenge
                                    .prompts
                                    .iter()
                                    .zip(&prompt.fields)
                                    .enumerate()
                                    .map(|(index, (prompt, input))| {
                                        let label = format!("认证输入 {}", index + 1);
                                        let input = Input::new(input).aria_label(label.clone());
                                        let input = if prompt.echo {
                                            input
                                        } else {
                                            input.content_type(InputContentType::Password)
                                        };
                                        div()
                                            .flex()
                                            .flex_col()
                                            .flex_shrink_0()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_size(px(TEXT_SMALL))
                                                    .text_color(theme.muted)
                                                    .child(if prompt.text.is_empty() {
                                                        label
                                                    } else {
                                                        prompt.text.clone()
                                                    }),
                                            )
                                            .child(field(input, theme, theme.control, theme.border))
                                    }),
                            ),
                    )
                    .child(
                        dialog_footer(theme)
                            .child(
                                secondary("cancel-keyboard-auth", cx)
                                    .h(px(DIALOG_ACTION_HEIGHT))
                                    .px_4()
                                    .label("取消连接")
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.answer_keyboard(id, false, window, cx)
                                    })),
                            )
                            .child(
                                primary("send-keyboard-auth")
                                    .h(px(DIALOG_ACTION_HEIGHT))
                                    .px_4()
                                    .label("提交认证")
                                    .track_focus(&prompt.submit_focus)
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.answer_keyboard(id, true, window, cx)
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn host_prompt(
        &self,
        session: &Session,
        key: &HostKey,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = session.id;
        let theme = WorkspaceTheme::read(cx);
        let weak = cx.weak_entity();
        let keyboard_view = weak.clone();
        let accept_focus = self.accept_host_key_focus.clone();
        let remember_focus = self.remember_host_key_focus.clone();
        let changed = key.previous_fingerprint.is_some();
        let size = dialog_size(window.viewport_size(), DIALOG_WIDTH);
        let expected = self
            .fixture
            .as_ref()
            .filter(|_| self.fixture_target().as_ref() == Some(&session.target))
            .map(|fixture| fixture.fingerprint().to_owned());
        AlertDialog::new(cx)
            .open(true)
            .focus_handle(self.host_key_focus.clone())
            .accessibility_label("主机密钥验证")
            .on_cancel(move |_, _, cx| {
                let _ = weak.update(cx, |view, cx| {
                    view.answer_host_key(id, HostKeyDecision::Reject, cx)
                });
                true
            })
            .on_ok(move |_, window, cx| {
                let decision = if changed {
                    HostKeyDecision::Reject
                } else if remember_focus.is_focused(window) {
                    HostKeyDecision::Remember
                } else if accept_focus.is_focused(window) {
                    HostKeyDecision::TrustOnce
                } else {
                    HostKeyDecision::Reject
                };
                let _ = keyboard_view.update(cx, |view, cx| {
                    view.answer_host_key(id, decision, cx);
                });
                true
            })
            .backdrop(
                AlertDialogBackdrop::new()
                    .absolute()
                    .inset_0()
                    .bg(theme.scrim),
            )
            .popup(
                AlertDialogPopup::new()
                    .w(size.width)
                    .max_w_full()
                    .h(size.height.min(px(420.)))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.panel)
                    .shadow_lg()
                    .text_color(theme.text)
                    .text_size(px(TEXT_BODY))
                    .child(
                        dialog_header("主机密钥验证", theme)
                            .child(
                                quiet("dismiss-host-key", theme.danger, cx)
                                    .tab_stop(false)
                                    .h(px(24.))
                                    .px_2()
                                    .border_1()
                                    .border_color(theme.danger)
                                    .label("拒绝并关闭")
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.answer_host_key(id, HostKeyDecision::Reject, cx)
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("host-key-details")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .p_4()
                            .child(if changed {
                                let warning = "保存的主机指纹与当前指纹不同，连接已阻止。请通过可信渠道核实。";
                                div()
                                    .id("host-key-changed")
                                    .role(Role::Alert)
                                    .aria_label(warning)
                                    .rounded(px(RADIUS))
                                    .border_1()
                                    .border_color(theme.danger.opacity(0.5))
                                    .bg(theme.danger_soft)
                                    .text_color(theme.danger)
                                    .text_size(px(TEXT_SMALL))
                                    .font_weight(FontWeight::MEDIUM)
                                    .px_3()
                                    .py_2()
                                    .child(warning)
                                    .into_any_element()
                            } else {
                                div()
                                    .text_color(theme.muted)
                                    .text_size(px(TEXT_SMALL))
                                    .child("请通过可信渠道逐字核对指纹，再决定是否信任。")
                                    .into_any_element()
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(prompt_field("主机", session.target.endpoint(), theme))
                                    .child(prompt_field("密钥类型", key.algorithm.clone(), theme))
                                    .child(prompt_field("主机指纹", key.fingerprint.clone(), theme))
                                    .children(key.previous_fingerprint.clone().map(|fingerprint| {
                                        prompt_field("已保存指纹", fingerprint, theme)
                                    }))
                                    .children(expected.map(|fingerprint| {
                                        prompt_field("回环服务指纹", fingerprint, theme)
                                    })),
                            )
                            .child(div().text_size(px(TEXT_SMALL)).text_color(theme.muted).child(if changed {
                                "核实后可在已知主机管理中撤销旧记录，再发起新连接。"
                            } else if key.can_remember {
                                "可以只信任本次连接，或由原生客户端记住该主机指纹。"
                            } else {
                                "信任仅对本次连接生效。"
                            })),
                    )
                    .child(
                        dialog_footer(theme)
                            .flex_wrap()
                            .child(
                                primary("reject-host-key")
                                    .danger()
                                    .h(px(DIALOG_ACTION_HEIGHT))
                                    .px_4()
                                    .label("拒绝连接")
                                    .track_focus(&self.reject_host_key_focus)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.answer_host_key(id, HostKeyDecision::Reject, cx)
                                    })),
                            )
                            .when(!changed, |footer| {
                                footer.child(
                                    primary("trust-host-key")
                                        .h(px(DIALOG_ACTION_HEIGHT))
                                        .px_4()
                                        .label("信任本次连接")
                                        .track_focus(&self.accept_host_key_focus)
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.answer_host_key(id, HostKeyDecision::TrustOnce, cx)
                                        })),
                                )
                            })
                            .when(!changed && key.can_remember, |footer| {
                                footer.child(
                                    secondary("remember-host-key", cx)
                                        .h(px(DIALOG_ACTION_HEIGHT))
                                        .px_4()
                                        .label("信任并记住")
                                        .track_focus(&self.remember_host_key_focus)
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.answer_host_key(id, HostKeyDecision::Remember, cx)
                                        })),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }
}

fn prompt_field(label: &'static str, text: String, theme: WorkspaceTheme) -> impl IntoElement {
    div()
        .flex()
        .items_start()
        .gap_2()
        .text_size(px(TEXT_SMALL))
        .child(
            div()
                .w(px(92.))
                .font_weight(FontWeight::MEDIUM)
                .flex_shrink_0()
                .text_color(theme.muted)
                .child(label),
        )
        .child(
            div()
                .min_w_0()
                .flex_1()
                .rounded(px(RADIUS))
                .bg(theme.panel_alt)
                .px_2()
                .py_1()
                .font_family(MONO_FONT)
                .child(text),
        )
}
