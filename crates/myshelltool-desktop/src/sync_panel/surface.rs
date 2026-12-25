use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Sizable,
    button::{Button, ButtonVariants},
    input::Input,
    label::Label,
};
use gpui_kit::{
    Context, FontWeight, InteractiveElement, IntoElement, ParentElement, Render, Role,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use crate::{
    sync::Change,
    theme::{
        ButtonCursorExt, MONO_FONT, WorkspaceTheme, pointer_button, settings_card, settings_heading,
    },
};

use super::{Management, SyncPanel, relation_text};

impl Render for SyncPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        if let Some(pending) = &self.pending {
            return super::review_surface::render(self, pending, theme, cx).into_any_element();
        }
        let configured = self
            .status
            .as_ref()
            .and_then(|status| status.gist_id.as_ref())
            .is_some();
        let unconfirmed = self
            .status
            .as_ref()
            .is_some_and(|status| status.unconfirmed_creation);
        let signed_in = self
            .status
            .as_ref()
            .and_then(|status| status.connected_account.as_ref())
            .is_some();
        let auto = self
            .status
            .as_ref()
            .is_some_and(|status| status.auto_sync_enabled);
        let background = self
            .status
            .as_ref()
            .is_some_and(|status| status.automatic_push_enabled);
        let with_credentials = self
            .status
            .as_ref()
            .is_none_or(|status| status.sync_credentials);
        let busy = self.busy
            || self.automatic_running
            || self.management_confirming
            || self.pending.is_some();
        let disabled = self.service.is_err() || busy;
        let enabled = !disabled && signed_in;
        let verified_baseline = self.remote.as_ref().is_some_and(|remote| {
            remote.as_ref().is_ok_and(|remote| {
                remote.relation == myshelltool_core::sync::RemoteRelation::Equal
            })
        });
        let recovery_saved = self
            .status
            .as_ref()
            .is_some_and(|status| status.recovery_stamp.is_some());
        let row = || div().flex().flex_wrap().items_center().gap_2();

        let account = self
            .status
            .as_ref()
            .and_then(|status| status.connected_account.as_ref())
            .map(|account| format!("GitHub 账号 {}", account.login))
            .unwrap_or_else(|| "尚未登录 GitHub".into());
        let binding = self
            .status
            .as_ref()
            .map_or(self.binding.as_deref(), |status| {
                status
                    .gist_id
                    .as_deref()
                    .filter(|_| !status.unconfirmed_creation)
            })
            .filter(|id| crate::sync::valid_gist_id(id))
            .map(|id| format!("已绑定备份 · {}", &id[id.len().saturating_sub(6)..]))
            .unwrap_or_else(|| "尚未绑定加密备份".into());

        div()
            .id("native-sync-panel")
            .flex()
            .flex_col()
            .gap(px(12.))
            .min_w_0()
            .when(!self.embedded, |panel| panel.child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("资产和凭据备份"),
                    )
                    .child(
                        pointer_button("sync-close")
                            .small()
                            .ghost()
                            .label("关闭")
                            .disabled_with_cursor(self.has_sync_operation_in_progress() || self.management_confirming)
                            .on_click(cx.listener(|panel, _, window, cx| panel.hide(window, cx)))
                    ),
            ))
            .children(
                self.service
                    .as_ref()
                    .err()
                    .map(|error| message("sync-service-error", error.clone(), true, theme)),
            )
            .children(
                self.status.as_ref().and_then(|status| status.auto_cache_problem.as_ref())
                    .map(|error| message("sync-cache-error", error.clone(), true, theme)),
            )
            .when(self.busy, |panel| {
                panel.child(message("sync-in-progress", "同步任务正在处理…".to_owned(), false, theme))
            })
            .children(
                self.notice
                    .as_ref()
                    .map(|(text, error)| message("sync-notice", text.clone(), *error, theme)),
            )
            .child(
                settings_card(theme)
                    .child(settings_heading("GitHub 授权", IconName::Github, theme))
                    .when(!signed_in, |card| card.child(
                        div().text_size(px(12.)).text_color(theme.muted)
                            .child("登录后，可创建私有 Gist 备份或恢复同一账号下的备份。"),
                    ))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme.muted)
                            .child(account),
                    )
                    .child(
                        row().items_end()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(140.))
                                    .child(crate::dialog_style::labeled_field("GitHub 访问令牌",Input::new(&self.pat).small().disabled(disabled).aria_label("GitHub 访问令牌"))),
                            )
                            .child(
                                pointer_button("sync-login-pat")
                                    .small()
                                    .outline()
                                    .label("验证并保存 PAT")
                                    .disabled_with_cursor(disabled)
                                    .on_click(cx.listener(|panel, _, window, cx| {
                                        panel.login_pat(window, cx)
                                    })),
                            )
                            .child(
                                pointer_button("sync-device-login")
                                    .small()
                                    .outline()
                                    .label("设备码登录")
                                    .disabled_with_cursor(disabled)
                                    .on_click(cx.listener(|panel, _, window, cx| {
                                        panel.begin_device(window, cx)
                                    })),
                            )
                            .child(
                                pointer_button("sync-logout")
                                    .small()
                                    .ghost()
                                    .label("退出授权")
                                    .disabled_with_cursor(!enabled)
                                    .on_click(cx.listener(|panel, _, window, cx| {
                                        panel.manage(Management::Logout, window, cx)
                                    })),
                            ),
                    )
                    .children(self.device.as_ref().map(|(code, uri)| {
                        let uri = *uri;
                        row()
                            .child(div().font_family(MONO_FONT).child(code.clone()))
                            .child(
                                pointer_button("sync-device-copy")
                                    .small()
                                    .outline()
                                    .label("复制设备码")
                                    .on_click(
                                        cx.listener(|panel, _, _, cx| panel.copy_device_code(cx)),
                                    ),
                            )
                            .child(
                                pointer_button("sync-device-browser")
                                    .small()
                                    .primary()
                                    .label("在浏览器打开 GitHub")
                                    .on_click(move |_, _, cx| cx.open_url(uri)),
                            )
                            .child(
                                pointer_button("sync-device-cancel")
                                    .small()
                                    .ghost()
                                    .label("取消授权")
                                    .on_click(
                                        cx.listener(|panel, _, _, cx| panel.cancel_device(cx)),
                                    ),
                            )
                    })),
            )
            .child(
                settings_card(theme)
                    .child(settings_heading("资产和凭据备份", IconName::Cloud, theme))
                    .child(
                        div()
                            .id("sync-current-binding")
                            .role(Role::Status)
                            .aria_label(binding.clone())
                            .text_size(px(12.))
                            .text_color(theme.muted)
                            .child(binding),
                    )
                    .child(row().child(
                        pointer_button("sync-recovery-guide")
                            .small()
                            .outline()
                            .label(if self.recovery_guide { "收起换机恢复指引" } else { "换机恢复指引" })
                            .on_click(cx.listener(|panel, _, _, cx| {
                                panel.recovery_guide = !panel.recovery_guide;
                                cx.notify();
                            })),
                    ).children(self.recovery_guide.then(|| pointer_button("sync-copy-gist-id")
                        .small().outline().label("复制当前备份 Gist ID")
                        .disabled_with_cursor(busy || self.profile.is_none())
                        .on_click(cx.listener(|panel, _, _, cx| panel.copy_bound_gist_id(cx))))))
                    .children(self.recovery_guide.then(|| message(
                        "sync-recovery-help",
                        "在新电脑登录同一 GitHub 账号，先尝试发现备份。若列表中找不到，可填写本机当前绑定的 Gist ID。恢复仍需要原主密码。复制只包含 ID，不包含令牌、密码或链接。".into(),
                        false,
                        theme,
                    )))
                    .children(
                        self.status
                            .as_ref()
                            .and_then(|status| status.last_synced_at.as_ref())
                            .map(|time| {
                                div()
                                    .text_size(px(12.))
                                    .text_color(theme.muted)
                                    .child(format!("最近同步 {time}"))
                            }),
                    )
                    .children(self.remote.as_ref().map(|remote| match remote {
                        Ok(remote) => message(
                            "sync-cloud-status",
                            format!(
                                "云端版本 {}（{}）。{}，{}。",
                                remote.version,
                                &remote.revision[..7],
                                relation_text(remote.relation),
                                if remote.local_changed {
                                    "本机有更改"
                                } else {
                                    "本机与上次同步一致"
                                }
                            ),
                            false,
                            theme,
                        ),
                        Err(error) => message("sync-cloud-status", format!("无法核对云端状态。{error}"), true, theme),
                    }))
                    .when(configured && self.remote.is_none(), |panel| {
                        panel.child(
                            div()
                                .text_size(px(12.))
                                .text_color(theme.muted)
                                .child("请先检查云端版本，再推送本机改动。"),
                        )
                    })
                    .child(
                        row().items_end()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(140.))
                                    .child(crate::dialog_style::labeled_field("备份 Gist ID",Input::new(&self.gist).small().disabled(!enabled).aria_label("备份 Gist ID"))),
                            )
                            .child(
                                pointer_button("sync-discover")
                                    .small()
                                    .outline()
                                    .label("发现备份")
                                    .disabled_with_cursor(!enabled)
                                    .on_click(cx.listener(|panel, _, window, cx| {
                                        panel.discover(window, cx)
                                    })),
                            )
                            .child(
                                pointer_button("sync-check")
                                    .small()
                                    .outline()
                                    .label("检查远端")
                                    .disabled_with_cursor(!enabled || !configured)
                                    .on_click(cx.listener(|panel, _, window, cx| {
                                        panel.inspect(window, cx)
                                    })),
                            )
                            .child(
                                pointer_button("sync-history")
                                    .small()
                                    .outline()
                                    .label("查看历史")
                                    .disabled_with_cursor(!enabled || !configured)
                                    .on_click(cx.listener(|panel, _, window, cx| {
                                        panel.history(window, cx)
                                    })),
                            ),
                    )
                    .when(unconfirmed && !configured, |card| {
                        card.child(Label::new("上次创建的结果尚未确认。请先检查备份列表，避免创建重复备份。").text_sm().text_color(theme.warn))
                    })
                    .when(!self.backups.is_empty(), |panel| {
                        panel.child(
                            div()
                                .id("sync-backup-list")
                                .role(Role::Region)
                                .aria_label("发现的备份")
                                .when(!self.embedded, |list| list.max_h(px(135.)).overflow_y_scroll())
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .children(self.backups.iter().enumerate().map(|(index, backup)| {
                                    let id = backup.id.clone();
                                    let text = format!(
                                        "备份 …{} · {}",
                                        &id[id.len().saturating_sub(6)..],
                                        backup.updated_at.as_deref().unwrap_or("时间未知")
                                    );
                                    pointer_button(("sync-backup-item", index))
                                        .small()
                                        .ghost()
                                        .label(text)
                                        .disabled_with_cursor(!enabled)
                                        .on_click(cx.listener(move |panel, _, window, cx| {
                                            panel.request(Change::Pull, Some(id.clone()), None, window, cx)
                                        }))
                                })),
                        )
                    })
                    .when(!self.history.is_empty(), |panel| {
                        panel.child(
                            div()
                                .id("sync-history-list")
                                .role(Role::Region)
                                .aria_label("备份历史")
                                .when(!self.embedded, |list| list.max_h(px(135.)).overflow_y_scroll())
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .children(self.history.iter().enumerate().map(|(index, entry)| {
                                    let revision = entry.revision.clone();
                                    let text = format!(
                                        "修订 {} · {}",
                                        &revision[..7],
                                        entry.committed_at.as_deref().unwrap_or("时间未知")
                                    );
                                    pointer_button(("sync-history-item", index))
                                        .small()
                                        .ghost()
                                        .label(text)
                                        .disabled_with_cursor(!enabled)
                                        .on_click(cx.listener(move |panel, _, window, cx| {
                                            panel.request(
                                                Change::ChooseRemote,
                                                None,
                                                Some(revision.clone()),
                                                window,
                                                cx,
                                            )
                                        }))
                                })),
                        )
                    }),
            )
            .child(settings_card(theme)
                .child(settings_heading("主密码与备份操作", IconName::KeyRound, theme))
                .child(
                row()
                    .child(
                        pointer_button("sync-generate-recovery")
                            .small()
                            .outline()
                            .label(if configured {
                                "生成新恢复密码"
                            } else {
                                "生成恢复密码"
                            })
                            .disabled_with_cursor(!enabled)
                            .on_click(cx.listener(move |panel, _, window, cx| {
                                panel.generate_recovery(
                                    if configured {
                                        Change::ChangePassword
                                    } else {
                                        Change::Create
                                    },
                                    window,
                                    cx,
                                )
                            })),
                    )
                    .when(
                        self.generated.is_some()
                            || self
                                .pending
                                .as_ref()
                                .is_some_and(|pending| pending.generated.is_some()),
                        |row| {
                            row.child(
                                pointer_button("sync-copy-generated-recovery")
                                    .small()
                                    .ghost()
                                    .label("复制已生成的密码")
                                    .on_click(cx.listener(|panel, _, _, cx| {
                                        panel.copy_generated_recovery(cx)
                                    })),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(theme.muted)
                                    .child("请先另存一份。手动输入会覆盖本次生成值。"),
                            )
                        },
                    )
                    .when(recovery_saved, |row| {
                        row.child(
                            pointer_button("sync-reveal-recovery")
                                .small()
                                .outline()
                                .label("查看本机恢复密码")
                                .disabled_with_cursor(!enabled || !configured)
                                .on_click(cx.listener(|panel, _, window, cx| {
                                    panel.reveal_recovery(window, cx)
                                })),
                        )
                        .child(
                            pointer_button("sync-clear-recovery")
                                .small()
                                .ghost()
                                .label("清除本机恢复密码")
                                .disabled_with_cursor(disabled)
                                .on_click(cx.listener(|panel, _, window, cx| {
                                    panel.clear_recovery(window, cx)
                                })),
                        )
                    }),
            )
                .child(
                row()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(150.))
                            .child(crate::dialog_style::labeled_field("当前备份密码",Input::new(&self.master).small().disabled(!enabled).aria_label("当前备份密码"))),
                    )
                    .child(
                        div().flex_1().min_w(px(150.)).child(
                            crate::dialog_style::labeled_field("新备份密码",Input::new(&self.new_master).aria_label("新备份密码").small().disabled(!enabled || !configured)),
                        ),
                    ),
            )
                .child(
                row()
                    .child(change_button(
                        "sync-create",
                        "创建私有备份",
                        Change::Create,
                        !enabled || configured,
                        cx,
                    ))
                    .child(change_button(
                        "sync-push",
                        "推送本机",
                        Change::Push,
                        !enabled || !configured || !verified_baseline,
                        cx,
                    ))
                    .child(change_button(
                        "sync-pull",
                        "拉取或更换备份…",
                        Change::Pull,
                        !enabled,
                        cx,
                    ))
                    .child(change_button(
                        "sync-use-local",
                        "冲突选用本机…",
                        Change::ChooseLocal,
                        !enabled || !configured,
                        cx,
                    ))
                    .child(change_button(
                        "sync-new-password",
                        "更换主密码…",
                        Change::ChangePassword,
                        !enabled || !configured,
                        cx,
                    )),
                ),
            )
            .child(settings_card(theme)
                .child(settings_heading("高级设置", IconName::Settings, theme))
                .child(
                row()
                    .child(
                        pointer_button("sync-credentials-toggle")
                            .small()
                            .outline()
                            .label(if with_credentials {
                                "已包含凭据"
                            } else {
                                "仅备份资产"
                            })
                            .disabled_with_cursor(disabled)
                            .on_click(cx.listener(move |panel, _, window, cx| {
                                panel.manage(Management::Credentials(!with_credentials), window, cx)
                            })),
                    )
                    .child(
                        pointer_button("sync-auto-toggle")
                            .small()
                            .outline()
                            .label(if auto {
                                "关闭本机免密"
                            } else {
                                "启用本机免密"
                            })
                            .disabled_with_cursor(!enabled || !configured)
                            .on_click(cx.listener(move |panel, _, window, cx| {
                                panel.manage(
                                    if auto {
                                        Management::DisableAuto
                                    } else {
                                        Management::EnableAuto
                                    },
                                    window,
                                    cx,
                                )
                            })),
                    )
                    .child(
                        pointer_button("sync-background-toggle").small().outline()
                            .label(if background { "关闭自动推送" } else { "启用自动推送…" })
                            .disabled_with_cursor(!enabled || !configured || (!auto && !background))
                            .on_click(cx.listener(move |panel, _, window, cx| {
                                panel.manage(Management::Background(!background), window, cx)
                            })),
                    )
                    .child(
                        pointer_button("sync-unbind")
                            .small()
                            .ghost()
                            .label(if configured { "解除本机绑定" } else { "重置待确认的创建" })
                            .disabled_with_cursor(disabled || (!configured && !unconfirmed))
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.manage(Management::Unbind, window, cx)
                            })),
                    ),
                )
                .when(configured, |card| {
                    card.child(Label::new("本机免密会保存由当前 Windows 用户保护的派生密钥。自动推送需另行授权。").text_sm().text_color(theme.muted))
                }),
            )
            .into_any_element()
    }
}

fn change_button(
    id: &'static str,
    label: &'static str,
    change: Change,
    disabled: bool,
    cx: &mut Context<SyncPanel>,
) -> Button {
    pointer_button(id)
        .small()
        .outline()
        .label(label)
        .disabled_with_cursor(disabled)
        .on_click(
            cx.listener(move |panel, _, window, cx| panel.request(change, None, None, window, cx)),
        )
}

fn message(
    id: &'static str,
    value: String,
    error: bool,
    theme: WorkspaceTheme,
) -> impl IntoElement {
    div()
        .id(id)
        .role(Role::Status)
        .aria_label(value.clone())
        .rounded_sm()
        .p(px(6.))
        .text_size(px(12.))
        .text_color(if error { theme.danger } else { theme.muted })
        .bg(theme.panel_alt)
        .child(value)
}
