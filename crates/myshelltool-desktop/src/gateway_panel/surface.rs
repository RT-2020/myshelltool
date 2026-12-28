use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Selectable, Sizable,
    button::ButtonVariants,
    input::{Copy, Cut, Input, InputState},
    label::Label,
};
use gpui_kit::{
    ClipboardItem, Context, Div, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, Role, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};

use crate::{
    dialog_style::dialog_footer,
    theme::{ButtonCursorExt, WorkspaceTheme, pointer_button},
};

use super::{GatewayPanel, Mode, Review, Save, service::READ_RELAY_KEY};

impl Render for GatewayPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let disabled = self.busy || self.confirming;
        let (_, title, symbol) = self.mode.navigation_item();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .border_t_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(self.navigation(theme, disabled, cx))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .child(
                                div()
                                    .id("gateway-scroll")
                                    .role(Role::Region)
                                    .aria_label(title)
                                    .track_scroll(&self.scroll)
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .px_6()
                                    .py_5()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_3()
                                            .child(
                                                row()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(
                                                        Icon::new(symbol)
                                                            .size(px(16.))
                                                            .text_color(theme.muted),
                                                    )
                                                    .child(match self.mode {
                                                        Mode::Export => {
                                                            "运维电脑 · 制作跳板机加密包"
                                                        }
                                                        Mode::Import => "客户跳板机 · 接收配置",
                                                        Mode::Secret => "手动配置 · 两端分别填写",
                                                    }),
                                            )
                                            .child(match self.review.as_deref() {
                                                Some(review) => {
                                                    self.render_review(review, theme, disabled, cx)
                                                }
                                                None => self.render_inputs(theme, disabled, cx),
                                            })
                                            .child(div().text_sm().text_color(theme.muted).child(
                                                "向导只做离线配置，不连接服务器或启动转发。",
                                            )),
                                    ),
                            )
                            .when(self.busy, |pane| {
                                pane.child(
                                    div()
                                        .id("gateway-busy")
                                        .role(Role::Status)
                                        .aria_label("正在进行本机离线处理")
                                        .flex_none()
                                        .mx_6()
                                        .mb_3()
                                        .text_sm()
                                        .text_color(theme.info)
                                        .child("正在进行本机离线处理…"),
                                )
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
                dialog_footer(theme)
                    .px_4()
                    .justify_between()
                    .child(self.actions(disabled, cx))
                    .child(
                        pointer_button("gateway-close")
                            .h(px(32.))
                            .outline()
                            .label("关闭")
                            .accessibility_label("关闭网关向导")
                            .disabled_with_cursor(disabled)
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.close_or_edit(true, window, cx)
                            })),
                    ),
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
                let (label, action) = match review {
                    Review::Export(_) if !self.saved.main => ("确认导出加密包", Some(Save::Main)),
                    Review::Export(export)
                        if export.public_output.is_some() && !self.saved.public_key =>
                    {
                        ("保存挂载公钥文件", Some(Save::PublicKey))
                    }
                    Review::Export(_) if !self.saved.trust => {
                        ("确认并保存本机信任", Some(Save::Trust))
                    }
                    Review::Export(_) if !self.saved.asset && self.use_relay_secret => {
                        ("确认添加或沿用跳板资产", Some(Save::Asset))
                    }
                    Review::Export(_) if !self.saved.asset => {
                        ("确认添加跳板资产", Some(Save::Asset))
                    }
                    Review::Secret(_) if !self.saved.main => ("确认保存口令配置", Some(Save::Main)),
                    Review::Import(_) if !self.saved.main => ("确认导入独立配置", Some(Save::Main)),
                    _ => ("已完成写入", None),
                };
                row()
                    .child(
                        pointer_button("gateway-write")
                            .h(px(32.))
                            .primary()
                            .label(label)
                            .disabled_with_cursor(disabled || action.is_none())
                            .on_click(cx.listener(move |panel, _, window, cx| {
                                if let Some(action) = action {
                                    panel.save(action, window, cx);
                                }
                            })),
                    )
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
        controls
            .when(self.can_start, |controls| {
                controls.child(
                    pointer_button("gateway-start-command")
                        .h(px(32.))
                        .outline()
                        .label("复制启动命令")
                        .disabled_with_cursor(disabled)
                        .on_click(cx.listener(|panel, _, _, cx| panel.copy_start(cx))),
                )
            })
            .child(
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
            .children([Mode::Export, Mode::Import, Mode::Secret].map(|mode| {
                let (id, label, icon) = mode.navigation_item();
                let selected = self.mode == mode;
                let color = if selected { theme.accent } else { theme.muted };
                let location = match mode {
                    Mode::Export => "运维电脑",
                    Mode::Import => "客户跳板机",
                    Mode::Secret => "无法传文件时",
                };
                div()
                    .id(location)
                    .role(Role::Group)
                    .aria_label(location)
                    .flex_shrink_0()
                    .child(
                        div()
                            .px_2()
                            .pt_2()
                            .pb_1()
                            .text_xs()
                            .text_color(theme.muted)
                            .child(location),
                    )
                    .child(
                        div()
                            .relative()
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
                            }),
                    )
            }))
    }

    fn render_inputs(&self, theme: WorkspaceTheme, disabled: bool, cx: &mut Context<Self>) -> Div {
        let is_import = self.mode == Mode::Import;
        let is_export = self.mode == Mode::Export;
        let intro = match self.mode {
            Mode::Export => {
                "在这里填一次地址、端口和允许的目标。客户跳板机只需导入文件并输入包口令。"
            }
            Mode::Secret => {
                "仅适用于口令部署的 relay。运维电脑保存信任和跳板资产，客户跳板机保存运行配置。两端参数和口令须一致。"
            }
            Mode::Import => {
                "首次配置请选择收到的 JSON 文件，用单独收到的包口令解密。已导入过的电脑可直接查看本机运行状态，再复制启动命令。"
            }
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().text_sm().text_color(theme.muted).child(intro))
            .when(is_export, |body| body.child(row().children([
                (false, "公钥部署 relay"),
                (true, "已有口令 relay"),
            ].map(|(secret, label)| {
                let button = pointer_button(label).small().label(label);
                let button = if secret == self.use_relay_secret { button.primary() } else { button.outline() };
                button.disabled_with_cursor(disabled)
                    .on_click(cx.listener(move |panel, _, window, cx| panel.select_relay(secret, window, cx)))
            }))))
            .when(!is_import, |body| {
                body.child(row().items_end()
                    .child(field("relay 主机名或 IPv4 地址", &self.host, theme, disabled))
                    .child(pointer_button("gateway-mount-address-toggle").small().outline()
                        .label(if self.separate_operator_host { "使用同一地址" } else { "区分两端地址" })
                        .disabled_with_cursor(disabled)
                        .on_click(cx.listener(|panel, _, _, cx| {
                            panel.separate_operator_host = !panel.separate_operator_host;
                            cx.notify();
                        }))))
                .child(
                    row()
                        .child(field("控制端口 · 跳板机连入", &self.relay_port, theme, disabled))
                        .child(field("挂载端口 · 运维电脑连入", &self.mount_port, theme, disabled)),
                )
                .when(self.separate_operator_host, |body| body
                    .child(field("挂载地址 · 运维电脑连入", &self.operator_host, theme, disabled)))
                .child(field(
                    "允许的目标（IP 或 CIDR 加端口，以逗号分隔）",
                    &self.targets,
                    theme,
                    disabled,
                ))
            })
            .when(is_export && self.use_relay_secret, |body| {
                body.child(secret_field("已有 relay 口令", &self.relay_secret, theme, disabled))
                    .child(div().text_sm().text_color(theme.muted).child("原口令只在本机使用。离线无法验证口令，请独立核对预检指纹。"))
            })
            .when(is_export && !self.use_relay_secret, |body| {
                body.child(div().rounded_md().bg(theme.panel_alt).p_3().flex().flex_col().gap_2()
                    .child(div().text_sm().child("新建 relay 前请限制两个端口的访问来源。在 Linux VPS 上依次执行两条命令，把第二条返回的公钥粘贴到下方。"))
                    .child(row()
                        .child(pointer_button("gateway-docker").small().outline().label("1  复制部署命令")
                            .disabled_with_cursor(disabled)
                            .on_click(cx.listener(|panel, _, window, cx| panel.copy_deployment(window, cx))))
                        .child(pointer_button("gateway-read-key").small().outline().label("2  复制读取公钥命令")
                            .disabled_with_cursor(disabled)
                            .on_click(cx.listener(|panel, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(READ_RELAY_KEY.to_owned()));
                                panel.notice = Some(("已复制读取命令。请在可信 VPS 控制台执行，只粘贴 .pub 公钥。".into(), false));
                                cx.notify();
                            }))))
                    .child(div().text_sm().text_color(theme.muted).child(if self.deployment.is_some() {
                        "部署命令已含本次挂载公钥。导出前请勿关闭向导。"
                    } else {
                        "已有公钥 relay 可直接填写主机公钥，导出后需在 relay 授权新的挂载公钥。"
                    })))
                .child(field("relay 主机公钥", &self.relay_key, theme, disabled))
            })
            .when(is_export || is_import, |body| {
                body.child(row().items_end()
                    .child(field(if is_export { "加密包保存位置" } else { "跳板机加密包" }, &self.path, theme, disabled))
                    .child(pointer_button("gateway-path-picker").small().outline()
                        .label(if is_export { "选择保存位置" } else { "选择文件" })
                        .disabled_with_cursor(disabled)
                        .on_click(cx.listener(|panel, _, window, cx| panel.choose_path(window, cx)))))
            })
            .child(
                row()
                    .child(secret_field(if self.mode == Mode::Secret { "口令" } else { "加密包口令" }, &self.password, theme, disabled))
                    .when(!is_import, |body| {
                        body.child(secret_field("确认口令", &self.repeat, theme, disabled))
                    }),
            )
            .when(!is_import, |body| body.child(div().text_sm().text_color(theme.muted).child(
                if is_export { "请用至少 16 字节的独立随机口令。文件和口令请分开传递。" } else { "请输入至少 16 字节的 relay 口令，支持粘贴。" }
            )))
            .when(is_import, |body| body.child(div().text_sm().text_color(theme.muted).child("请使用将来运行网关的 Windows 账号。原有配置不会被覆盖。")))
    }

    fn render_review(
        &self,
        review: &Review,
        theme: WorkspaceTheme,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let info = review.overview();
        let mount_endpoint = review.jump().map_or_else(|| info.gateway.clone(), |jump| jump.endpoint());
        let can_save_jump = matches!(review, Review::Secret(_));
        let origin = match review {
            Review::Export(_) if self.use_relay_secret => {
                "请独立核对指纹，口令输错也会生成一组不同的身份。若已有同地址、端口的跳板，仅在账号、密钥和访问范围一致时沿用。"
            }
            Review::Export(_) => {
                "请从可信渠道核对 relay 主机公钥指纹。下方网关身份由本次配置生成。"
            }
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
                    .child(review_item("gateway-server-identity", "挂载端口的网关身份", &mount_endpoint, &info.gateway_key, theme))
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
                        .when_some(export.public_output.as_ref(), |body, path| body.child(div().text_sm().child(format!("请在 relay 授权挂载公钥文件 {}", path.display()))))
                        .child(div().text_sm().text_color(theme.muted).child(if self.saved.asset {
                            "请分开交付 JSON 文件和包口令。在客户跳板机选择「导入加密包」。网关挂载后，在内网资产中选择此跳板。"
                        } else {
                            "加密包不含运维端私钥。请依次完成底部操作，保存本机信任并添加跳板资产。"
                        }))
                        .when(self.saved.trust, |body| body.child(self.forget_button(disabled, cx)))
                },
            )
            .when_some(
                match review { Review::Import(import) => Some(import), _ => None },
                |body, import| body.child(div().text_sm().child(format!("预检来源 {}", import.source.display()))),
            )
            .child(div().text_sm().text_color(theme.warn).child("启动前请限制 relay 两个端口的来源地址，只允许获授权的主机访问。"))
            .when(self.saved.main && self.mode != Mode::Export, |body| body.child(
                div().text_sm().child("已保存，尚未确认挂载。复制启动命令，用当前 Windows 账号在 PowerShell 运行，再点「查看本机运行状态」。")
            ))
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
                                .when(self.saved.trust, |row| row.child(self.forget_button(disabled, cx))),
                        ),
                )
            })
    }

    fn forget_button(&self, disabled: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        pointer_button("gateway-forget")
            .small()
            .ghost()
            .label("撤销本机信任")
            .disabled_with_cursor(disabled)
            .on_click(cx.listener(|panel, _, window, cx| panel.confirm_forget(window, cx)))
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

fn row() -> Div {
    div().flex().flex_wrap().items_center().gap(px(8.))
}

fn field(
    label: &'static str,
    input: &Entity<InputState>,
    theme: WorkspaceTheme,
    disabled: bool,
) -> Div {
    crate::dialog_style::labeled_field(
        label,
        Input::new(input)
            .aria_label(label)
            .small()
            .disabled(disabled),
    )
    .flex_1()
    .min_w(px(145.))
    .text_color(theme.text)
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
