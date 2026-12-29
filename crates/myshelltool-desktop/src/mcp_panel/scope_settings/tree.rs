use super::*;
use draft::Node;
use gpui_kit::{KeyDownEvent, MouseButton, ScrollStrategy, component::Icon, uniform_list};
use rules::{Change, State, sudo_label};
use std::ops::Range;

fn line() -> Div {
    // GPUI lays out uniform list items as individual roots. Explicitly fill
    // the measured list width so the right columns align with the header.
    div()
        .w_full()
        .flex()
        .items_center()
        .gap_2()
        .min_w_0()
        .px_3()
}
fn status(text: &str) -> Div {
    div()
        .w(px(72.))
        .flex_none()
        .truncate()
        .child(text.to_owned())
}
fn reason(text: &str) -> Div {
    div()
        .w(px(138.))
        .flex_none()
        .truncate()
        .child(text.to_owned())
}
fn actions(narrow: bool) -> Div {
    div()
        .flex()
        .items_center()
        .justify_end()
        .gap_2()
        .flex_none()
        .w(px(if narrow { 92. } else { 224. }))
}

impl McpPanel {
    fn policy_tree_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified() || !self.policy.tree_focus.is_focused(window) {
            return;
        }
        let Some(edit) = &mut self.policy.editing else {
            return;
        };
        if edit.visible.is_empty() {
            return;
        }
        let cursor = edit
            .nav()
            .selected
            .and_then(|s| edit.visible.iter().position(|n| *n == s));
        let pos = cursor.unwrap_or_default();
        let node = edit.visible[pos];
        let next = match event.keystroke.key.as_str() {
            "up" => pos.saturating_sub(1),
            "down" => cursor.map_or(0, |n| (n + 1).min(edit.visible.len() - 1)),
            "left" | "right" | "enter" if !event.is_held => {
                let key = event.keystroke.key.as_str();
                match node {
                    Node::Group(idx) => {
                        let open = !edit.nav().collapsed.contains(&idx);
                        if key == "enter" || key == "left" && open || key == "right" && !open {
                            edit.toggle(idx);
                        }
                    }
                    Node::Asset(idx) if key == "enter" => edit.page = Page::Detail(idx),
                    _ => {}
                }
                pos
            }
            _ => return,
        };
        edit.nav_mut().selected = Some(edit.visible[next]);
        edit.nav()
            .scroll
            .scroll_to_item(next, ScrollStrategy::Nearest);
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn policy_tree(&self, edit: &Editing, narrow: bool, cx: &Context<Self>) -> Div {
        let theme = WorkspaceTheme::read(cx);
        let busy = edit.blocked() || self.policy.work.is_some();
        let count = edit.visible.len();
        let missing = edit.pending_count;
        let counts = edit.preview.counts;
        let mut toolbar = div()
            .flex()
            .items_center()
            .gap_2()
            .flex_none()
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.policy.target_filter)
                        .small()
                        .prefix(
                            Icon::new(IconName::Search)
                                .size(px(14.))
                                .text_color(theme.muted),
                        )
                        .aria_label("搜索授权资产")
                        .cleanable(true),
                ),
            )
            .child(
                pointer_button("mcp-policy-exceptions")
                    .label("只看例外")
                    .selected(edit.exceptions)
                    .small()
                    .outline()
                    .on_click(cx.listener(|panel, _, _, cx| {
                        if let Some(edit) = &mut panel.policy.editing {
                            edit.exceptions = !edit.exceptions;
                            edit.search(edit.query.clone());
                            cx.notify();
                        }
                    })),
            );
        if missing > 0 {
            toolbar = toolbar.child(
                pointer_button("mcp-policy-pending")
                    .label(format!("待核对 {missing}"))
                    .small()
                    .outline()
                    .on_click(cx.listener(|p, _, _, cx| p.policy_page(Page::Pending, cx))),
            );
        }
        let content = div()
            .id("mcp-policy-focus")
            .w_full()
            .track_focus(&self.policy.tree_focus)
            .tab_index(0)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|panel, _, window, cx| panel.policy.tree_focus.focus(window, cx)),
            )
            .on_key_down(cx.listener(Self::policy_tree_key))
            .when(count == 0, |body| {
                body.child(
                    div()
                        .id("mcp-tree-empty")
                        .role(Role::Status)
                        .aria_label("没有符合条件的资产")
                        .text_center()
                        .py_5()
                        .text_color(theme.muted)
                        .child("没有符合条件的资产"),
                )
            })
            .when(count > 0, |body| {
                body.child(
                    uniform_list(
                        "mcp-policy-tree",
                        count,
                        cx.processor(move |panel, range: Range<usize>, _, cx| {
                            let Some(edit) = &panel.policy.editing else {
                                return Vec::<Div>::new();
                            };
                            range
                                .filter_map(|i| {
                                    let node = *edit.visible.get(i)?;
                                    Some(panel.policy_tree_row(edit, node, narrow, busy, cx))
                                })
                                .collect()
                        }),
                    )
                    .track_scroll(&edit.nav().scroll)
                    .w_full()
                    .flex_1()
                    .min_h_0(),
                )
            });
        let summary = format!("共 {} 台  ·  {}", counts.total, counts.label());
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_2()
            .child(toolbar)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border)
                    .overflow_hidden()
                    .child(
                        line()
                            .flex_none()
                            .h(px(34.))
                            .bg(theme.panel_alt)
                            .text_color(theme.muted)
                            .text_size(px(12.))
                            .child(div().flex_1().min_w_0().child("资产 / 分组"))
                            .child(status("后台访问"))
                            .when(!narrow, |e| e.child(reason("生效原因")))
                            .child(actions(narrow).pr_2().child("操作")),
                    )
                    .child(content),
            )
            .child(
                div()
                    .id("mcp-tree-totals")
                    .role(Role::Status)
                    .aria_label(summary.clone())
                    .flex_none()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(theme.muted)
                    .child(summary),
            )
    }

    fn policy_tree_row(
        &self,
        edit: &Editing,
        node: Node,
        narrow: bool,
        busy: bool,
        cx: &Context<Self>,
    ) -> Div {
        let data = &edit.catalog.data;
        let theme = WorkspaceTheme::read(cx);
        let selected = edit.nav().selected == Some(node);
        let layout = line()
            .h(px(46.))
            .border_t_1()
            .border_color(theme.border_soft)
            .text_size(px(13.))
            .when(selected, |r| r.bg(theme.accent_soft))
            .hover(|r| r.bg(theme.hover));
        match node {
            Node::Group(idx) => {
                let group = &data.groups[idx];
                let open = !edit.nav().collapsed.contains(&idx);
                let path = safe_label(&group.path);
                let title = if open { "收起" } else { "展开" };
                let denied = edit.draft.group(&group.path).is_some();
                let action = if denied {
                    "恢复继承"
                } else {
                    "排除整组"
                };
                let counts = edit.preview.groups[idx].label();
                let notice = if denied {
                    "已排除整组"
                } else if edit
                    .draft
                    .scope
                    .denied_groups
                    .iter()
                    .any(|g| g.excludes(&group.path, None))
                {
                    "继承排除"
                } else {
                    ""
                };
                let summary = format!("{path} · {counts} · {notice}");
                let group_label = div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(px(13.))
                        .text_color(theme.muted),
                    )
                    .child(
                        Icon::new(IconName::Folder)
                            .size(px(15.))
                            .text_color(theme.accent),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(group.label.clone()),
                    );
                layout
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .pl(px(group.depth.min(6) as f32 * 16.))
                            .child(
                                pointer_button(("mcp-expand", idx))
                                    .small()
                                    .ghost()
                                    .w_full()
                                    .aria_expanded(open)
                                    .accessibility_label(format!("{title} {path}"))
                                    .child(group_label)
                                    .on_click(cx.listener(move |panel, _, window, cx| {
                                        if let Some(edit) = &mut panel.policy.editing {
                                            edit.toggle(idx);
                                            panel.policy.tree_focus.focus(window, cx);
                                            cx.notify();
                                        }
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id(("mcp-group-totals", idx))
                            .role(Role::Status)
                            .aria_label(summary)
                            .flex_none()
                            .w(px(if narrow { 72. } else { 218. }))
                            .truncate()
                            .text_size(px(12.))
                            .text_color(theme.muted)
                            .child(counts),
                    )
                    .child(
                        actions(narrow)
                            .when(!narrow, |a| {
                                a.child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(theme.warn)
                                        .child(notice),
                                )
                            })
                            .child(
                                pointer_button(("mcp-group", idx))
                                    .small()
                                    .outline()
                                    .w(px(88.))
                                    .label(action)
                                    .accessibility_label(format!("{action} {path}"))
                                    .disabled_with_cursor(busy)
                                    .on_click(cx.listener(move |panel, _, _, cx| {
                                        panel.policy_page(Page::Group(idx), cx)
                                    })),
                            ),
                    )
            }
            Node::Asset(idx) => {
                let asset = &data.assets[idx];
                let group = &data.groups[asset.group];
                let outcome = &edit.preview.outcomes[idx];
                let action = edit.draft.primary(asset, &group.path);
                let label = action.label();
                let text = outcome.state.label();
                let color = match outcome.state {
                    State::Available => theme.success,
                    State::Denied => theme.danger,
                    State::Unavailable => theme.warn,
                    State::MissingGrant => theme.muted,
                };
                let summary = format!("{} · {text} · {}", asset.name, outcome.reason);
                let detail = if narrow {
                    outcome.reason.clone()
                } else {
                    asset.address.clone()
                };
                let host = div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(IconName::Server)
                            .size(px(14.))
                            .text_color(theme.muted),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .items_start()
                            .line_height(px(17.))
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .truncate()
                                    .child(asset.name.clone()),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(theme.muted)
                                    .text_size(px(12.))
                                    .child(detail),
                            ),
                    )
                    .when(asset.jump_only, |e| {
                        e.child(
                            div()
                                .text_size(px(12.))
                                .text_color(theme.muted)
                                .child("仅作跳板"),
                        )
                    });
                layout
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .pl(px((group.depth + 1).min(6) as f32 * 16.))
                            .child(
                                pointer_button(("mcp-detail", idx))
                                    .small()
                                    .ghost()
                                    .w_full()
                                    .h(px(40.))
                                    .child(host)
                                    .accessibility_label(format!("详情 {}", asset.name))
                                    .on_click(cx.listener(move |panel, _, _, cx| {
                                        panel.policy_detail(idx, cx)
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id(("mcp-outcome", idx))
                            .role(Role::Status)
                            .aria_label(summary)
                            .w(px(72.))
                            .flex_none()
                            .text_color(color)
                            .child(text),
                    )
                    .when(!narrow, |layout| {
                        layout.child(
                            reason(&outcome.reason)
                                .text_color(theme.muted)
                                .text_size(px(12.)),
                        )
                    })
                    .child(
                        actions(narrow)
                            .when(!narrow, |e| {
                                e.child(
                                    pointer_button(("mcp-sudo", idx))
                                        .small()
                                        .ghost()
                                        .w(px(126.))
                                        .label(if outcome.state == State::Available {
                                            format!("sudo · {}", sudo_label(outcome.sudo))
                                        } else {
                                            "详情".into()
                                        })
                                        .on_click(cx.listener(move |panel, _, _, cx| {
                                            panel.policy_detail(idx, cx)
                                        })),
                                )
                            })
                            .child(
                                pointer_button(("mcp-action", idx))
                                    .small()
                                    .outline()
                                    .w(px(88.))
                                    .label(label)
                                    .accessibility_label(format!("{label} {}", asset.name))
                                    .disabled_with_cursor(
                                        busy || !data
                                            .ids
                                            .get(&asset.id)
                                            .is_some_and(Option::is_some),
                                    )
                                    .on_click(cx.listener(move |panel, _, _, cx| {
                                        panel.policy_asset_action(idx, action, cx)
                                    })),
                            ),
                    )
            }
        }
    }

    pub(super) fn policy_asset_action(
        &mut self,
        idx: usize,
        action: Change,
        cx: &mut Context<Self>,
    ) {
        self.update_policy(Some(idx), cx, |edit| {
            let data = &edit.catalog.data;
            let asset = &data.assets[idx];
            edit.draft
                .change(asset, &data.groups[asset.group].path, action);
            edit.nav_mut().selected = Some(Node::Asset(idx));
        });
    }

    fn policy_detail(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let Some(edit) = &mut self.policy.editing {
            edit.nav_mut().selected = Some(Node::Asset(idx));
        }
        self.policy_page(Page::Detail(idx), cx);
    }
}
