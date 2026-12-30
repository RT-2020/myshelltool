use super::*;
use draft::Pending;
use myshelltool_core::mcp_scope::{canonical_group_path, evaluate_local_fs, group_matches};
use rules::{Change, SUDO, State, sudo_label};

fn message(id: &'static str, text: impl Into<String>) -> gpui_kit::Stateful<Div> {
    let text = text.into();
    div()
        .id(id)
        .role(Role::Status)
        .aria_label(text.clone())
        .child(text)
}
fn section(title: &str) -> Div {
    div()
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(px(15.))
        .child(title.to_owned())
}
fn list(id: &'static str) -> gpui_kit::Stateful<Div> {
    div()
        .id(id)
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap_2()
}

impl McpPanel {
    pub(super) fn policy_body(&self, edit: &Editing, narrow: bool, cx: &Context<Self>) -> Div {
        let theme = WorkspaceTheme::read(cx);
        let busy = edit.blocked() || self.policy.work.is_some();
        let mut body = div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .min_h_0()
            .pt_3()
            .text_size(px(13.))
            .text_color(theme.text)
            .border_t_1()
            .border_color(theme.border);
        if edit.stale {
            body = body.child(
                message(
                    "mcp-policy-stale",
                    "授权范围或资产清单已经变化，本次修改不能保存。请取消后重新读取。",
                )
                .text_color(theme.danger),
            );
        } else if edit.catalog.guard.is_none() {
            body = body.child(
                message(
                    "mcp-policy-loading",
                    "无法核实资产目录或信任状态，请重新读取。",
                )
                .text_color(theme.danger),
            );
        } else if let Some((error, true)) = &self.policy.status {
            body = body.child(message("mcp-policy-error", error).text_color(theme.danger));
        }
        if let Some(action) = edit.confirmation {
            return body.child(self.review(edit, action, cx));
        }
        if edit.invalid() {
            return if edit.reviewed.can_recover() {
                body.child(
                    message(
                        "mcp-recovery",
                        "已暂停共享。请设置明确的限制，恢复后仅允许指定资产，原授权将清空。",
                    )
                    .text_color(theme.warn),
                )
                .child(self.advanced(edit, busy, cx))
            } else {
                body.child(
                    message(
                        "mcp-invalid",
                        "配置版本不受支持或无法安全保留原件，请检查文件和客户端版本。",
                    )
                    .text_color(theme.danger),
                )
            };
        }
        let current = edit.page;
        let title = match current {
            Page::Tree => match edit.draft.all_assets {
                Some(true) if edit.draft.scope.deny_all => "已拒绝全部共享",
                Some(true)
                    if !edit.draft.scope.allowed_groups.is_empty()
                        || !edit.draft.scope.allowed_tags.is_empty() =>
                {
                    "仅允许匹配分组或标签的资产，排除规则优先"
                }
                Some(true) => "新资产默认允许，排除规则优先",
                Some(false) => "仅允许已指定的资产",
                None => "沿用旧会话，按需单独授权后台连接",
            },
            Page::Advanced => "高级设置",
            Page::Detail(_) => "资产权限与 sudo",
            Page::Pending => "待核对的授权记录",
            Page::Group(_) => "核对分组影响",
        };
        let header = div()
            .flex()
            .items_center()
            .gap_2()
            .flex_none()
            .h(px(30.))
            .when(current == Page::Tree, |r| {
                r.child(
                    pointer_button("mcp-mode")
                        .small()
                        .outline()
                        .selected(edit.draft.all_assets == Some(true))
                        .label(edit.draft.mode())
                        .disabled_with_cursor(busy)
                        .on_click(cx.listener(|panel, _, _, cx| {
                            panel.change_policy(cx, |edit| {
                                edit.draft.all_assets = Some(edit.draft.all_assets != Some(true));
                            })
                        })),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(if current == Page::Tree {
                        theme.muted
                    } else {
                        theme.text
                    })
                    .child(title),
            )
            .child(
                pointer_button("mcp-policy-page")
                    .small()
                    .outline()
                    .label(if current == Page::Tree {
                        "高级设置"
                    } else {
                        "返回资产树"
                    })
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.policy_page(
                            if current == Page::Tree {
                                Page::Advanced
                            } else {
                                Page::Tree
                            },
                            cx,
                        )
                    })),
            );
        body.child(header).child(match current {
            Page::Tree => self.policy_tree(edit, narrow, cx),
            Page::Detail(index) => self.detail(edit, index, busy, cx),
            Page::Advanced => self.advanced(edit, busy, cx),
            Page::Group(index) => self.group_review(edit, index, busy, cx),
            Page::Pending => self.pending_rows(edit, busy, cx),
        })
    }

    pub(super) fn policy_footer(
        &self,
        edit: Option<&Editing>,
        theme: WorkspaceTheme,
        cx: &Context<Self>,
    ) -> Div {
        let Some(edit) = edit else {
            return dialog_footer(theme).h(px(60.));
        };
        let saving = self.policy.work.is_some();
        let blocked = edit.blocked() || saving;
        let invalid = edit.invalid();
        let (added, removed) = edit.preview.delta(&edit.before);
        let mut summary = format!(
            "新增允许 {added} 台  ·  撤销 {removed} 台  ·  条件不足 {} 台",
            edit.preview.counts.unavailable
        );
        if edit.draft.scope.is_restricted() != edit.original.scope.is_restricted() {
            let notice = if evaluate_local_fs(&edit.draft.scope).is_allowed() {
                "本机文件仍需审批"
            } else {
                "本机文件转为禁止"
            };
            summary.push_str("  ·  ");
            summary.push_str(notice);
        }
        let footer = dialog_footer(theme).h(px(60.)).flex_nowrap();
        if let Some(action) = edit.confirmation {
            let label = match action {
                Action::Save => "确认保存范围变更",
                Action::Recover => "确认恢复授权范围",
                Action::Reset => "确认清空附加限制",
                Action::RevertV1 => "确认回退 v1",
                Action::BlockV1 => "确认拒绝全部并回退",
            };
            return footer
                .child(div().flex_1())
                .child(
                    pointer_button("mcp-cancel-confirm")
                        .small()
                        .outline()
                        .label("取消本次确认")
                        .disabled_with_cursor(saving)
                        .on_click(cx.listener(|p, _, _, cx| {
                            if let Some(edit) = &mut p.policy.editing {
                                edit.confirmation = None;
                                cx.notify();
                            }
                        })),
                )
                .child(
                    pointer_button("mcp-confirm")
                        .small()
                        .danger()
                        .label(label)
                        .disabled_with_cursor(blocked)
                        .on_click(
                            cx.listener(move |p, _, window, cx| p.save_policy(action, window, cx)),
                        ),
                );
        }
        footer
            .when(!invalid && edit.page == Page::Advanced, |bar| {
                bar.child(
                    pointer_button("mcp-policy-reset")
                        .small()
                        .ghost()
                        .label("清空附加限制")
                        .disabled_with_cursor(blocked)
                        .on_click(cx.listener(|panel, _, window, cx| {
                            panel.save_policy(Action::Reset, window, cx)
                        })),
                )
            })
            .child(
                message("mcp-delta", summary)
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.muted)
                    .text_size(px(12.)),
            )
            .child(
                pointer_button("mcp-policy-cancel-edit")
                    .small()
                    .outline()
                    .label("取消范围编辑")
                    .disabled_with_cursor(saving)
                    .on_click(cx.listener(|p, _, window, cx| p.close_policy_dialog(window, cx))),
            )
            .child(
                pointer_button("mcp-policy-save")
                    .small()
                    .primary()
                    .label(if invalid {
                        "审阅恢复授权范围"
                    } else {
                        "保存授权范围"
                    })
                    .disabled_with_cursor(blocked || matches!(edit.page, Page::Group(_)))
                    .on_click(cx.listener(move |p, _, window, cx| {
                        p.save_policy(
                            if invalid {
                                Action::Recover
                            } else {
                                Action::Save
                            },
                            window,
                            cx,
                        )
                    })),
            )
    }

    fn group_review(&self, edit: &Editing, idx: usize, busy: bool, cx: &Context<Self>) -> Div {
        let data = &edit.catalog.data;
        let path = &data.groups[idx].path;
        let restore = edit.draft.group(path).is_some();
        let mut next = edit.draft.clone();
        next.toggle_group(path.clone());
        let projection = Projection::new(&next, data);
        let (added, removed) = projection.delta(&edit.preview);
        let newly_denied = projection
            .counts
            .denied
            .saturating_sub(edit.preview.counts.denied);
        let total = edit.preview.groups[idx].total;
        let visible = edit.filtered_count(idx);
        let path = path.clone();
        let label = if restore {
            "确认恢复继承"
        } else {
            "确认排除整组"
        };
        let notice = if restore {
            "移除本组排除和附属例外。保留父组、子组及独立单机规则。"
        } else {
            "本次排除包含所有子组、隐藏项及今后加入的主机。单机排除仍然生效。"
        };
        div().flex_1().min_h_0().flex().flex_col().child(
            list("mcp-group-review")
                .child(section(&safe_label(&path)))
                .child(message(
                    "mcp-group-summary",
                    format!(
                        "全组 {total} 台，当前显示 {visible} 台，隐藏 {} 台",
                        total.saturating_sub(visible)
                    ),
                ))
                .child(message(
                    "mcp-group-diff",
                    if restore {
                        format!("新增允许 {added} 台")
                    } else {
                        format!("新增排除 {newly_denied} 台，当前可后台连接减少 {removed} 台")
                    },
                ))
                .child(notice)
                .child(
                    row().child(
                        pointer_button("mcp-apply-group")
                            .label(label)
                            .small()
                            .primary()
                            .disabled_with_cursor(busy)
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.change_policy(cx, |edit| {
                                    edit.draft.toggle_group(path.clone());
                                    edit.page = Page::Tree;
                                })
                            })),
                    ),
                ),
        )
    }

    fn detail(&self, edit: &Editing, idx: usize, busy: bool, cx: &Context<Self>) -> Div {
        let theme = WorkspaceTheme::read(cx);
        let data = &edit.catalog.data;
        let asset = &data.assets[idx];
        let path = &data.groups[asset.group].path;
        let outcome = &edit.preview.outcomes[idx];
        let draft = &edit.draft;
        let explicit = draft.scope.denied_asset_ids.contains(&asset.id);
        let mut changes = vec![if explicit {
            Change::Inherit
        } else {
            Change::Exclude
        }];
        if asset.identity.is_some() && !explicit {
            if draft
                .scope
                .denied_groups
                .iter()
                .any(|rule| rule.excludes(path, asset.identity.as_deref()))
            {
                changes.push(Change::Except);
            }
            if outcome.exception {
                changes.push(Change::Inherit);
            }
            if outcome.sudo.is_some() {
                changes.push(Change::Revoke);
            } else if draft.all_assets != Some(true) {
                changes.push(Change::Grant);
            }
        }
        let sudo = outcome.sudo.unwrap_or(SudoPolicy::Disabled);
        let allowed = outcome.state == State::Available;
        let hint = match sudo {
            SudoPolicy::Disabled => "仅使用登录账号权限。",
            SudoPolicy::Server => "使用服务器仍有效的 sudo 认证。",
            SudoPolicy::Passwordless => "仅执行服务器允许免密运行的操作。",
            SudoPolicy::Once => "仅限指定服务操作，每次审批时输入密码。",
            SudoPolicy::Saved => {
                "自动管理指定服务，无需逐次确认。请先在编辑资产中设置密码和服务清单。"
            }
        };
        let blocked = busy || data.ids.get(&asset.id).is_none_or(Option::is_none);
        let detail = list("mcp-policy-details")
            .child(section(&asset.name))
            .child(format!("{}  ·  {}", safe_label(path), asset.address))
            .child(message(
                "mcp-background-state",
                format!(
                    "后台访问  ·  {}  ·  {}",
                    outcome.state.label(),
                    outcome.reason
                ),
            ))
            .child(
                div()
                    .text_color(theme.muted)
                    .child("当前会话也需符合授权范围，文件操作仍需单独确认。"),
            )
            .children(
                asset
                    .unavailable
                    .as_ref()
                    .map(|reason| div().text_color(theme.warn).child(reason.clone())),
            )
            .children(
                draft
                    .scope
                    .denied_groups
                    .iter()
                    .filter(|r| group_matches(&r.path, path))
                    .map(|r| {
                        let label = if r.excludes(path, asset.identity.as_deref()) {
                            "继承排除"
                        } else {
                            "单独允许"
                        };
                        div().child(format!("{}  ·  {label}", safe_label(&r.path)))
                    }),
            )
            .child(
                row().children(changes.into_iter().enumerate().map(|(i, change)| {
                    pointer_button(("mcp-change", i))
                        .small()
                        .outline()
                        .label(change.label())
                        .disabled_with_cursor(blocked)
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            panel.policy_asset_action(idx, change, cx)
                        }))
                })),
            )
            .child(
                div()
                    .border_t_1()
                    .border_color(theme.border)
                    .pt_3()
                    .child(section("sudo 提权")),
            )
            .child(
                row().children(SUDO.into_iter().enumerate().map(|(i, (mode, label))| {
                    pointer_button(("mcp-sudo-mode", i))
                        .small()
                        .outline()
                        .selected(sudo == mode)
                        .label(label)
                        .disabled_with_cursor(blocked || !allowed)
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            panel.update_policy(Some(idx), cx, |edit| {
                                let asset = &edit.catalog.data.assets[idx];
                                if mode != SudoPolicy::Disabled
                                    || edit.preview.outcomes[idx].sudo.is_some()
                                {
                                    edit.draft.set_grant(asset, Some(mode));
                                }
                            })
                        }))
                })),
            )
            .child(div().text_color(theme.muted).child(if allowed {
                hint
            } else {
                "当前不可后台连接，需要先完成授权并核实身份。"
            }));
        div().flex().flex_col().flex_1().min_h_0().child(detail)
    }

    fn pending_rows(&self, edit: &Editing, busy: bool, cx: &Context<Self>) -> Div {
        let scope = &edit.draft.scope;
        let records = edit.pending();
        div().flex().flex_col().flex_1().min_h_0().child(
            list("mcp-missing")
                .child("这些记录暂时无法关联当前目录。移除后，需要重新设置。")
                .when(records.is_empty(), |e| e.child("没有待核对的记录。"))
                .children(records.into_iter().enumerate().map(|(i, pending)| {
                    let label = match pending {
                        Pending::Group(g) => format!(
                            "预设或已移除的分组 · {}",
                            safe_label(&scope.denied_groups[g].path)
                        ),
                        Pending::Exception(g, _) => format!(
                            "未匹配的单机放行 {} · {}",
                            i + 1,
                            safe_label(&scope.denied_groups[g].path)
                        ),
                        Pending::Grant(g) => format!(
                            "未匹配的身份授权 {} · {}",
                            i + 1,
                            sudo_label(Some(edit.draft.grants[g].sudo))
                        ),
                        Pending::Asset(_) => format!("已删除或无法显示的排除项 {}", i + 1),
                    };
                    row().child(div().flex_1().min_w_0().child(label)).child(
                        pointer_button(("mcp-remove-pending", i))
                            .label("移除")
                            .small()
                            .outline()
                            .disabled_with_cursor(busy)
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.change_policy(cx, |edit| pending.remove(&mut edit.draft))
                            })),
                    )
                })),
        )
    }

    fn advanced(&self, edit: &Editing, busy: bool, cx: &Context<Self>) -> Div {
        let theme = WorkspaceTheme::read(cx);
        let scope = &edit.draft.scope;
        let kind = self.policy.kind;
        let options = options(&edit.catalog.data, scope, kind);
        let total = options.len();
        let query = self.policy.filter.read(cx).value().trim().to_lowercase();
        let visible = options
            .into_iter()
            .filter(|o| o.label.to_lowercase().contains(&query))
            .collect::<Vec<_>>();
        let count = visible.len();
        let summary = format!("符合筛选 {count} 项，共 {total} 项");
        let choices = gpui_kit::uniform_list(
            "mcp-policy-choices",
            count,
            cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|i| {
                        let option = &visible[i];
                        let key = option.key.clone();
                        pointer_button(("mcp-option", i))
                            .small()
                            .h(px(30.))
                            .w_full()
                            .ghost()
                            .flex_none()
                            .selected(option.selected)
                            .disabled_with_cursor(busy)
                            .accessibility_label(option.label.clone())
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .items_center()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .w(px(16.))
                                            .flex_none()
                                            .text_color(theme.accent)
                                            .children(option.selected.then_some("✓")),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .child(option.label.clone()),
                                    ),
                            )
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.change_policy(cx, |edit| {
                                    if kind == Kind::Exclusions
                                        && let Some(&Some(idx)) = edit.catalog.data.ids.get(&key)
                                    {
                                        let data = &edit.catalog.data;
                                        let asset = &data.assets[idx];
                                        let change =
                                            if edit.draft.scope.denied_asset_ids.contains(&key) {
                                                Change::Inherit
                                            } else {
                                                Change::Exclude
                                            };
                                        edit.draft.change(
                                            asset,
                                            &data.groups[asset.group].path,
                                            change,
                                        );
                                        return;
                                    }
                                    let scope = &mut edit.draft.scope;
                                    let values = match kind {
                                        Kind::Groups => &mut scope.allowed_groups,
                                        Kind::Tags => &mut scope.allowed_tags,
                                        Kind::Exclusions => &mut scope.denied_asset_ids,
                                    };
                                    if let Some(pos) = values.iter().position(|v| v == &key) {
                                        values.remove(pos);
                                    } else {
                                        values.push(key.clone());
                                    }
                                })
                            }))
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.policy.option_scroll)
        .w_full()
        .flex_1()
        .min_h_0();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_2()
            .child(
                div()
                    .text_color(theme.muted)
                    .child("允许组包含子组。分组、标签满足任一即可，留空不限。排除规则优先。"),
            )
            .child(row().children(Kind::ALL.into_iter().enumerate().map(
                |(index, (category, label))| {
                    pointer_button(("mcp-policy-kind", index))
                        .small()
                        .outline()
                        .selected(category == kind)
                        .label(label)
                        .on_click(cx.listener(move |panel, _, window, cx| {
                            panel.policy.kind = category;
                            panel.policy.option_scroll = gpui_kit::UniformListScrollHandle::new();
                            panel
                                .policy
                                .filter
                                .update(cx, |field, cx| field.set_value("", window, cx));
                            cx.notify();
                        }))
                },
            )))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.policy.filter)
                                .small()
                                .aria_label("筛选授权范围"),
                        ),
                    )
                    .child(
                        message("mcp-options-summary", summary)
                            .text_color(theme.muted)
                            .text_size(px(12.)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .overflow_hidden()
                    .min_h(px(72.))
                    .border_1()
                    .border_color(theme.border)
                    .rounded(px(6.))
                    .gap_1()
                    .p_1()
                    .when(count > 0, |body| body.child(choices))
                    .when(count == 0, |body| body.child("没有符合条件的条目。")),
            )
            .child(
                row()
                    .child(
                        pointer_button("mcp-policy-local-fs")
                            .small()
                            .outline()
                            .selected(scope.allow_local_fs)
                            .label(if scope.allow_local_fs {
                                "禁止本机文件传输"
                            } else {
                                "允许本机文件传输"
                            })
                            .disabled_with_cursor(busy || !scope.is_restricted())
                            .on_click(cx.listener(|panel, _, _, cx| {
                                panel.change_policy(cx, |edit| {
                                    edit.draft.scope.allow_local_fs =
                                        !edit.draft.scope.allow_local_fs
                                })
                            })),
                    )
                    .child(
                        div()
                            .text_color(theme.muted)
                            .text_size(px(12.))
                            .child("仅在有限制时生效，仍须选择文件并逐次确认。"),
                    ),
            )
            .when(!edit.invalid(), |body| {
                body.child(
                    div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.policy.future)
                                    .small()
                                    .aria_label("预设分组路径"),
                            ),
                        )
                        .child(
                            pointer_button("mcp-prepare-group")
                                .label("预先排除分组")
                                .small()
                                .outline()
                                .disabled_with_cursor(busy)
                                .on_click(cx.listener(|panel, _, window, cx| {
                                    let value = panel.policy.future.read(cx).value().to_string();
                                    if let Some(path) =
                                        canonical_group_path(&value).filter(|p| p.len() <= 512)
                                    {
                                        let Some(edit) = &panel.policy.editing else {
                                            return;
                                        };
                                        if edit.draft.group(&path).is_some() {
                                            panel.policy.status =
                                                Some(("该分组已排除。".to_owned(), true));
                                            cx.notify();
                                            return;
                                        }
                                        if let Some(&idx) = edit.catalog.data.paths.get(&path) {
                                            panel.policy_page(Page::Group(idx), cx);
                                            return;
                                        }
                                        panel.change_policy(cx, |edit| {
                                            edit.draft.toggle_group(path)
                                        });
                                        panel.policy.future.update(cx, |field, cx| {
                                            field.set_value("", window, cx)
                                        });
                                        panel.policy_page(Page::Tree, cx);
                                    } else {
                                        panel.policy.status = Some((
                                            "分组路径不合法，不能有空层级且长度不能超过 512 字节。"
                                                .into(),
                                            true,
                                        ));
                                        cx.notify();
                                    }
                                })),
                        ),
                )
                .child(row().when(edit.reviewed.schema() == 2, |r| {
                    r.child(
                        pointer_button("mcp-back-v1")
                            .small()
                            .outline()
                            .label("回退 v1")
                            .disabled_with_cursor(busy || !scope.denied_groups.is_empty())
                            .on_click(
                                cx.listener(|p, _, w, cx| p.save_policy(Action::RevertV1, w, cx)),
                            ),
                    )
                    .child(
                        pointer_button("mcp-block-v1")
                            .small()
                            .outline()
                            .label("拒绝全部并回退 v1")
                            .disabled_with_cursor(busy)
                            .on_click(
                                cx.listener(|p, _, w, cx| p.save_policy(Action::BlockV1, w, cx)),
                            ),
                    )
                }))
            })
    }

    fn review(&self, edit: &Editing, action: Action, cx: &Context<Self>) -> Div {
        let theme = WorkspaceTheme::read(cx);
        let data = &edit.catalog.data;
        let rules = action.rules(edit);
        let scope = &rules.scope;
        let old = &edit.original.scope;
        let projection = Projection::new(&rules, data);
        let (added, removed) = projection.delta(&edit.before);
        let title = match action {
            Action::Save => "确认授权范围变更",
            Action::Recover => "备份原损坏配置，撤销旧授权并恢复限制",
            Action::Reset => "关闭全部授权并清空白名单及所有附加限制",
            Action::RevertV1 => "回退到 v1，旧版将不能持续排除分组",
            Action::BlockV1 => "备份现有规则并回退 v1，拒绝全部共享",
        };
        let summary = if scope.deny_all {
            "所有资产均被拒绝。"
        } else if scope.allowed_groups.is_empty() && scope.allowed_tags.is_empty() {
            "除明确排除项外，按访问模式授权。"
        } else {
            "匹配任一允许组或标签的资产仍须满足其他限制。"
        };
        let file = if !evaluate_local_fs(scope).is_allowed() {
            "附加范围禁止本机文件传输。"
        } else if self.mode_settings.store.current().mode.is_enabled() {
            "本机文件传输遵循当前 MCP 模式和路径保护规则。"
        } else {
            "本机文件传输仍需明确选择文件并逐次确认。"
        };
        let mut body = list("mcp-review")
            .child(section(title))
            .child(message(
                "mcp-review-summary",
                format!(
                    "{}  ·  新增允许 {added} 台，撤销 {removed} 台。{summary}",
                    rules.mode()
                ),
            ))
            .child(div().text_color(theme.muted).child(file));
        if edit.reviewed.schema() == 1 && !scope.denied_groups.is_empty() {
            body = body.child(div().text_color(theme.warn).child(
                "保存分组规则将使用 v2 格式。已有 v1 文件会先备份，旧版客户端无法读取 v2 并将停止共享。"
            ));
        }
        if rules.all_assets == Some(true) && edit.original.all_assets != Some(true) {
            body = body.child("当前和以后新增的可用资产均默认允许普通访问，排除规则继续生效。");
        }
        if old.allowed_groups != scope.allowed_groups || old.allowed_tags != scope.allowed_tags {
            for (label, values) in [
                ("允许分组", &scope.allowed_groups),
                ("允许标签", &scope.allowed_tags),
            ] {
                let selection = if values.is_empty() {
                    "未选择".into()
                } else {
                    values
                        .iter()
                        .map(|v| safe_label(v))
                        .collect::<Vec<_>>()
                        .join("、")
                };
                body = body.child(format!("{label} · {selection}"));
            }
        }
        let removed_unknown = old
            .denied_asset_ids
            .iter()
            .filter(|id| !scope.denied_asset_ids.contains(id) && !data.ids.contains_key(*id))
            .count();
        if removed_unknown > 0 {
            body = body.child(format!(
                "解除 {removed_unknown} 项当前无法关联的单机排除，恢复这些资产后不再保留原保护。"
            ));
        }
        for group in &old.denied_groups {
            if rules.group(&group.path).is_none() {
                body = body.child(format!(
                    "取消排除 {}，后续加入的主机按上级和其他规则处理。",
                    safe_label(&group.path)
                ));
            }
        }
        for group in &scope.denied_groups {
            if edit.original.group(&group.path) != Some(group) {
                body = body.child(format!(
                    "排除 {} 及今后加入的主机，保留 {} 项单独放行。",
                    safe_label(&group.path),
                    group.except_identities.len()
                ));
            }
        }
        for (i, asset) in data.assets.iter().enumerate() {
            let before = &edit.before.outcomes[i];
            let after = &projection.outcomes[i];
            if before.state != after.state
                || before.sudo != after.sudo
                || before.exception != after.exception
            {
                let path = safe_label(&data.groups[asset.group].path);
                let text = format!(
                    "{path} / {} · {}  |  {} → {} · {} · sudo {}",
                    asset.name,
                    asset.address,
                    before.state.label(),
                    after.state.label(),
                    after.reason,
                    sudo_label(after.sudo)
                );
                body = body.child(
                    div()
                        .border_t_1()
                        .border_color(theme.border_soft)
                        .pt_2()
                        .child(text)
                        .when(after.sudo == Some(SudoPolicy::Saved), |d| {
                            d.child(
                                div()
                                    .text_color(theme.danger)
                                    .child("本机代用将自动提权管理指定服务，无需逐次审批。"),
                            )
                        }),
                );
            }
        }
        div().flex().flex_col().flex_1().min_h_0().child(body)
    }
}

struct Choice {
    key: String,
    label: String,
    selected: bool,
}
fn options(catalog: &catalog::Catalog, scope: &McpScope, kind: Kind) -> Vec<Choice> {
    let (values, selected) = match kind {
        Kind::Groups => (
            Some(catalog.paths.keys().collect::<BTreeSet<_>>()),
            &scope.allowed_groups,
        ),
        Kind::Tags => (
            Some(catalog.tags.iter().collect::<BTreeSet<_>>()),
            &scope.allowed_tags,
        ),
        Kind::Exclusions => (None, &scope.denied_asset_ids),
    };
    if let Some(mut values) = values {
        values.extend(selected.iter());
        return values
            .into_iter()
            .map(|key| Choice {
                key: key.clone(),
                label: safe_label(key),
                selected: selected.contains(key),
            })
            .collect();
    }
    catalog
        .assets
        .iter()
        .enumerate()
        .map(|(i, asset)| Choice {
            key: asset.id.clone(),
            label: format!("{} · 资产 {}", asset.name, i + 1),
            selected: selected.contains(&asset.id),
        })
        .chain(
            selected
                .iter()
                .filter(|id| !catalog.ids.contains_key(*id))
                .enumerate()
                .map(|(i, key)| Choice {
                    key: key.clone(),
                    label: format!("已删除或无法显示的排除项 {}", i + 1),
                    selected: true,
                }),
        )
        .collect()
}
