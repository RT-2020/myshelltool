use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Selectable, Sizable,
    button::ButtonVariants,
    input::{Copy, Cut, Input, InputState, Paste},
    label::Label,
};
use gpui_kit::{
    Context, Div, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, Render, Role,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use crate::{
    dialog_style::dialog_footer,
    theme::{ButtonCursorExt, MONO_FONT, WorkspaceTheme, pointer_button},
};

use super::{GatewayPanel, Mode, Review, Save, service::PROFILE_DIRECTORY};

impl Render for GatewayPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let disabled = self.busy || self.confirming;
        let (_, title, symbol) = self.mode.navigation_item();
        let exporting = self.mode == Mode::Export;
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .border_t_1()
            .border_color(theme.border)
            .child(
                div().flex().flex_1().min_h_0().overflow_hidden()
                    .child(self.navigation(theme, disabled, cx))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .child(
                                div().id("gateway-scroll")
                                    .role(Role::Region)
                                    .aria_label(title)
                                    .track_scroll(&self.scroll)
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .px_6()
                                    .py_5()
                                    .child(
                                        div().flex().flex_col().gap_3()
                                            .child(
                                                row().font_weight(FontWeight::SEMIBOLD)
                                                    .child(Icon::new(symbol).size(px(16.)).text_color(theme.muted))
                                                    .child(if exporting { "部署准备" } else { title }),
                                            )
                                            .child(div().text_sm().text_color(theme.muted).child("所有操作均离线，不启动网关或转发。"))
                                            .when(exporting && self.review.is_none(), |pane| pane.child(export_steps(theme)))
                                            .child(match self.review.as_deref() {
                                                Some(review) => self.render_review(review, theme, disabled, cx),
                                                None => self.render_inputs(theme, disabled),
                                            })
                                            .child(
                                                div().text_sm().text_color(theme.muted)
                                                    .child(format!("本机运行配置使用原生数据目录中的 {PROFILE_DIRECTORY} 子目录。已有配置会保留。")),
                                            ),
                                    ),
                            )
                            .when(self.busy, |pane| {
                                pane.child(div().id("gateway-busy").role(Role::Status).aria_label("正在进行本机离线处理").flex_none().mx_6().mb_3().text_sm().text_color(theme.info).child("正在进行本机离线处理…"))
                            })
                            .children(self.notice.as_ref().map(|(notice, error)| {
                                div()
                                    .id("gateway-notice")
                                    .role(Role::Status)
                                    .aria_label(notice.clone())
                                    .flex_none()
                                    .mx_6()
                                    .mb_3()
                                    .rounded_md()
                                    .bg(theme.panel_alt)
                                    .p(px(8.))
                                    .text_sm()
                                    .text_color(if *error { theme.danger } else { theme.success })
                                    .child(notice.clone())
                            })),
                    ),
            )
            .child(
                dialog_footer(theme).px_4().justify_between()
                    .child(self.actions(disabled, cx))
                    .child(pointer_button("gateway-close")
                        .h(px(32.)).outline().label("关闭")
                        .accessibility_label("关闭网关向导")
                        .disabled_with_cursor(disabled)
                        .on_click(cx.listener(|panel, _, window, cx| panel.close_or_edit(true, window, cx)))),
            )
    }
}

impl GatewayPanel {
    fn actions(&self, disabled: bool, cx: &mut Context<Self>) -> Div {
        let controls = match self.review.as_deref() {
            None => row().child(
                pointer_button("gateway-preview")
                    .h(px(32.))
                    .primary()
                    .label("离线预检")
                    .disabled_with_cursor(disabled)
                    .on_click(cx.listener(|panel, _, window, cx| panel.prepare(window, cx))),
            ),
            Some(review) => {
                let main_action = if self.saved.main {
                    "已完成写入"
                } else {
                    match review {
                        Review::Export(_) => "确认导出加密包",
                        Review::Secret(_) => "确认保存口令配置",
                        Review::Import(_) => "确认导入独立配置",
                    }
                };
                row()
                    .child(
                        pointer_button("gateway-write")
                            .h(px(32.))
                            .primary()
                            .label(main_action)
                            .disabled_with_cursor(disabled || self.saved.main)
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.save(Save::Main, window, cx)
                            })),
                    )
                    .when(self.mode == Mode::Export && self.saved.main, |controls| {
                        controls.child(
                            pointer_button("gateway-write-mount-public")
                                .h(px(32.))
                                .outline()
                                .label(if self.saved.public_key {
                                    "挂载公钥已保存"
                                } else {
                                    "保存挂载公钥文件"
                                })
                                .disabled_with_cursor(disabled || self.saved.public_key)
                                .on_click(cx.listener(|panel, _, window, cx| {
                                    panel.save(Save::PublicKey, window, cx)
                                })),
                        )
                    })
                    .child(
                        pointer_button("gateway-edit-review")
                            .h(px(32.))
                            .ghost()
                            .label("返回填写")
                            .disabled_with_cursor(disabled)
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.close_or_edit(false, window, cx)
                            })),
                    )
            }
        };
        controls.child(
            pointer_button("gateway-status")
                .h(px(32.))
                .outline()
                .label("查看本机运行状态")
                .disabled_with_cursor(disabled)
                .on_click(cx.listener(|panel, _, window, cx| panel.read_status(window, cx))),
        )
    }

    fn navigation(
        &self,
        theme: WorkspaceTheme,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id("gateway-navigation")
            .role(Role::Navigation)
            .aria_label("网关配置方式")
            .flex()
            .flex_col()
            .w(px(172.))
            .flex_shrink_0()
            .gap(px(2.))
            .px_2()
            .py_3()
            .border_r_1()
            .border_color(theme.border_soft)
            .bg(theme.chrome)
            .children([Mode::Export, Mode::Secret, Mode::Import].map(|mode| {
                let (id, label, icon) = mode.navigation_item();
                let selected = self.mode == mode;
                let color = if selected { theme.accent } else { theme.muted };
                div()
                    .relative()
                    .flex_shrink_0()
                    .child(
                        pointer_button(id)
                            .small()
                            .h(px(30.))
                            .w_full()
                            .rounded(px(6.))
                            .custom(
                                theme
                                    .button_style(cx)
                                    .foreground(color)
                                    .hover_foreground(theme.text),
                            )
                            .accessibility_label(label)
                            .aria_selected(selected)
                            .selected(selected)
                            .when(selected, |button| button.bg(theme.accent_soft))
                            .disabled_with_cursor(disabled || self.review.is_some())
                            .child(
                                row()
                                    .w_full()
                                    .child(Icon::new(icon).size(px(14.)).text_color(color))
                                    .child(label),
                            )
                            .on_click(cx.listener(move |panel, _, window, cx| {
                                panel.select(mode, window, cx)
                            })),
                    )
                    .when(selected, |row| {
                        row.child(
                            div()
                                .absolute()
                                .left(px(-8.))
                                .top(px(6.))
                                .bottom(px(6.))
                                .w(px(3.))
                                .rounded_full()
                                .bg(theme.accent),
                        )
                    })
            }))
    }

    fn render_inputs(&self, theme: WorkspaceTheme, disabled: bool) -> Div {
        let is_import = self.mode == Mode::Import;
        let is_export = self.mode == Mode::Export;
        let intro = match self.mode {
            Mode::Export => "使用从可信渠道取得的 relay 主机公钥，生成新的加密网关引导包。",
            Mode::Secret => {
                "使用与 relay 一致的强口令，派生网关身份。可单独保存本机运行配置或添加跳板资产。"
            }
            Mode::Import => "检查现有引导包中的主机身份和目标范围，再导入到独立目录。",
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().text_sm().text_color(theme.muted).child(intro))
            .when(!is_import, |body| {
                body.child(field(
                    "relay 主机名或 IPv4 地址",
                    &self.host,
                    theme,
                    disabled,
                ))
                .child(
                    row()
                        .child(field("relay SSH 端口", &self.relay_port, theme, disabled))
                        .child(field("网关挂载端口", &self.mount_port, theme, disabled)),
                )
                .child(field(
                    "允许的目标（IP 或 CIDR 加端口，以逗号分隔）",
                    &self.targets,
                    theme,
                    disabled,
                ))
            })
            .when(is_export, |body| {
                body.child(field("relay 主机公钥", &self.relay_key, theme, disabled))
            })
            .when(is_export || is_import, |body| {
                body.child(field(
                    if is_export {
                        "新加密包文件的绝对路径"
                    } else {
                        "现有加密包文件的绝对路径"
                    },
                    &self.path,
                    theme,
                    disabled,
                ))
            })
            .child(
                row()
                    .child(secret_field("口令", &self.password, theme, disabled))
                    .when(!is_import, |body| {
                        body.child(secret_field("确认口令", &self.repeat, theme, disabled))
                    }),
            )
    }

    fn render_review(
        &self,
        review: &Review,
        theme: WorkspaceTheme,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let info = review.overview();
        let can_save_jump =
            !matches!(review, Review::Import(_)) && (self.mode != Mode::Export || self.saved.main);
        let origin = match review {
            Review::Export(_) => "来源为手工输入的 relay 公钥，以及本次新生成的网关身份。",
            Review::Secret(_) => {
                "来源为本次手工输入的口令。请从独立可信渠道核对 relay 和网关身份。"
            }
            Review::Import(_) => {
                "来源为本次输入口令解密的文件。请从独立可信渠道核对文件及两端身份。"
            }
        };
        div()
            .flex().flex_col().gap(px(10.))
            .child(div().font_weight(FontWeight::SEMIBOLD).child("核对网关参数"))
            .child(div().text_sm().text_color(theme.muted).child(origin))
            .child(
                div().flex().flex_col().gap(px(6.)).rounded_md().bg(theme.panel_alt).p(px(10.))
                    .child(review_item("gateway-relay-identity", "relay 主机身份", &info.relay, &info.relay_key, theme))
                    .child(review_item("gateway-server-identity", "网关主机身份", &info.gateway, &info.gateway_key, theme))
                    .child(Label::new(format!("挂载账号 {} · relay 监听地址 {}", info.relay_username, info.bind)).text_sm())
                    .child(Label::new("允许转发的 IP 网段与端口").text_sm().text_color(theme.muted))
                    .children(info.targets.iter().enumerate().map(|(index, rule)| {
                        Label::new(rule.clone()).id(("gateway-target", index)).text_sm()
                    })),
            )
            .when_some(
                match review { Review::Export(export) => Some(export), _ => None },
                |body, export| {
                    body.child(div().text_sm().child(format!("加密包保存位置 {}", export.output.display())))
                        .child(div().text_sm().child(format!("挂载公钥保存位置 {}", export.public_output.display())))
                        .child(div().text_sm().text_color(theme.muted).child("引导包不含客户端私钥。请在关闭向导前保存需要的跳板资产和挂载公钥。"))
                },
            )
            .when_some(
                match review { Review::Import(import) => Some(import), _ => None },
                |body, import| body.child(div().text_sm().child(format!("预检来源 {}", import.source.display()))),
            )
            .child(div().text_sm().text_color(theme.warn).child("若之后手动启动网关，请先核对 relay 的监听地址与网络访问限制。"))
            .when(can_save_jump, |body| {
                body.child(
                    div().border_t_1().border_color(theme.border).pt(px(10.)).flex().flex_col().gap(px(8.))
                        .child(div().font_weight(FontWeight::SEMIBOLD).child("在当前原生工作区使用跳板"))
                        .child(div().text_sm().text_color(theme.muted).child("核对网关地址与指纹后，单独保存信任和资产。网关资产仅用于配置为跳板的目标。"))
                        .child(
                            row()
                                .child(
                                    pointer_button("gateway-trust").small().outline()
                                        .label(if self.saved.trust { "已保存本机信任" } else { "确认并保存本机信任" })
                                        .disabled_with_cursor(disabled || self.saved.trust)
                                        .on_click(cx.listener(|panel, _, window, cx| panel.save(Save::Trust, window, cx))),
                                )
                                .child(
                                    pointer_button("gateway-create-asset").small().outline()
                                        .label(if self.saved.asset { "跳板资产已添加" } else { "确认添加跳板资产" })
                                        .disabled_with_cursor(disabled || !self.saved.trust || self.saved.asset)
                                        .on_click(cx.listener(|panel, _, window, cx| panel.save(Save::Asset, window, cx))),
                                )
                                .when(self.saved.trust, |row| row.child(
                                    pointer_button("gateway-forget").small().ghost().label("撤销本机信任")
                                        .disabled_with_cursor(disabled)
                                        .on_click(cx.listener(|panel, _, window, cx| panel.confirm_forget(window, cx))),
                                )),
                        ),
                )
            })
    }
}

impl Mode {
    fn navigation_item(self) -> (&'static str, &'static str, IconName) {
        match self {
            Self::Export => ("gateway-mode-export", "导出加密包", IconName::Archive),
            Self::Secret => ("gateway-mode-secret", "口令配置", IconName::KeyRound),
            Self::Import => ("gateway-mode-import", "导入加密包", IconName::PackageOpen),
        }
    }
}

fn export_steps(theme: WorkspaceTheme) -> impl IntoElement {
    let steps = [
        (
            "核对 relay 指纹",
            "从可信渠道取得 relay 公钥并核对主机指纹。",
        ),
        ("准备加密包", "填写目标范围，完成离线预检和审阅后导出。"),
        ("导入并复核", "在网关主机导入加密包并复核身份，再按需使用。"),
    ];
    div()
        .id("gateway-export-steps")
        .role(Role::List)
        .aria_label("部署准备步骤")
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .border_1()
        .border_color(theme.border)
        .rounded(px(9.))
        .bg(theme.panel_alt)
        .children(
            steps
                .into_iter()
                .enumerate()
                .map(|(index, (title, detail))| {
                    let step = index + 1;
                    div()
                        .id(("gateway-export-step", step))
                        .role(Role::ListItem)
                        .aria_label(format!("第 {step} 步，{title}。{detail}"))
                        .flex()
                        .items_start()
                        .gap_2()
                        .text_sm()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .flex_none()
                                .size(px(18.))
                                .rounded_full()
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.hover)
                                .font_family(MONO_FONT)
                                .text_xs()
                                .text_color(theme.muted)
                                .child(step.to_string()),
                        )
                        .child(
                            row()
                                .min_w_0()
                                .gap_1()
                                .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                                .child(div().child(detail)),
                        )
                }),
        )
}

fn row() -> Div {
    div().flex().flex_wrap().items_center().gap(px(8.))
}

fn field(
    label: &'static str,
    input: &Entity<InputState>,
    theme: WorkspaceTheme,
    disabled: bool,
) -> Div {
    div()
        .flex_1()
        .min_w(px(145.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(div().text_sm().text_color(theme.muted).child(label))
        .child(
            Input::new(input)
                .aria_label(label)
                .small()
                .disabled(disabled),
        )
}

fn secret_field(
    label: &'static str,
    input: &Entity<InputState>,
    theme: WorkspaceTheme,
    disabled: bool,
) -> Div {
    field(label, input, theme, disabled)
        .capture_action(|_: &Copy, _, cx| cx.stop_propagation())
        .capture_action(|_: &Cut, _, cx| cx.stop_propagation())
        .capture_action(|_: &Paste, _, cx| cx.stop_propagation())
}

fn review_item(
    id: &'static str,
    label: &'static str,
    endpoint: &str,
    identity: &crate::auth::AcceptedHostKey,
    theme: WorkspaceTheme,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap(px(3.))
        .child(Label::new(label).text_sm().text_color(theme.muted))
        .child(Label::new(endpoint.to_owned()).text_sm())
        .child(Label::new(format!("{} {}", identity.algorithm, identity.fingerprint)).text_sm())
}
