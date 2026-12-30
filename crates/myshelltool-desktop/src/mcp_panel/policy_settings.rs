use super::*;
use crate::mcp::{
    McpScopeSnapshot, McpScopeState,
    policy::{PolicyMode, PolicySnapshot, PolicyStore},
};
use gpui_kit::Div;

type CatalogGuard = Arc<dyn Fn() -> bool + Send + Sync>;

pub(super) struct ModeSettings {
    pub(super) store: PolicyStore,
    revision: u64,
    review: Option<Review>,
    work: Option<Task<()>>,
    saving: bool,
    message: Option<(String, bool)>,
    _watch: Task<()>,
}

struct Review {
    mode: PolicySnapshot,
    scope: McpScopeSnapshot,
    catalog: Option<CatalogGuard>,
    assets: usize,
    excluded: Vec<String>,
    selected: PolicyMode,
}

impl ModeSettings {
    pub(super) fn new(
        directory: &std::path::Path,
        runtime: &Handle,
        cx: &mut Context<McpPanel>,
    ) -> Self {
        let store = PolicyStore::for_profile(directory);
        let mut changed = store.subscribe();
        let initial = store.clone();
        let load = runtime.spawn_blocking(move || initial.refresh());
        let _watch = cx.spawn(async move |panel, cx| {
            let _ = load.await;
            while changed.changed().await.is_ok() {
                if panel
                    .update(cx, |panel, cx| panel.mode_changed(cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            store,
            revision: 0,
            review: None,
            work: None,
            saving: false,
            message: None,
            _watch,
        }
    }
}

impl McpPanel {
    fn mode_changed(&mut self, cx: &mut Context<Self>) {
        let revision = self.mode_settings.store.current().revision();
        if revision != self.mode_settings.revision {
            let previous = self.mode_settings.revision;
            self.mode_settings.revision = revision;
            if previous != 0 {
                self.approvals.clear();
                self.agent_ui.reject();
                self.bind_targets();
                self.clear_sudo();
                self.request = None;
            }
            cx.notify();
        }
    }

    pub(super) fn close_mode_settings(&mut self, cx: &mut Context<Self>) {
        if !self.mode_settings.saving {
            self.mode_settings.work = None;
        }
        self.mode_settings.review = None;
        cx.notify();
    }

    fn review_mode_settings(&mut self, cx: &mut Context<Self>) {
        if self.mode_settings.work.is_some() {
            return;
        }
        self.mode_settings.review = None;
        self.mode_settings.message = None;
        let mode = self.mode_settings.store.clone();
        let scope = self.policy.store.clone();
        let load = self
            .runtime
            .spawn_blocking(move || (mode.refresh(), scope.refresh()));
        self.mode_settings.work = Some(cx.spawn(async move |panel, cx| {
            let loaded = load.await;
            let _ = panel.update(cx, |panel, cx| {
                panel.mode_settings.work = None;
                if let Ok((mode, scope)) = loaded {
                    let (catalog, excluded) = panel.mode_review_catalog(&scope);
                    let selected = if mode.can_recover() {
                        PolicyMode::Compatibility
                    } else if mode.mode == PolicyMode::Compatibility {
                        PolicyMode::Minimal
                    } else {
                        mode.mode
                    };
                    panel.bind_targets();
                    panel.mode_settings.review = Some(Review {
                        mode,
                        scope,
                        catalog,
                        assets: panel.authorized.len(),
                        excluded,
                        selected,
                    });
                } else {
                    panel.mode_settings.message = Some(("无法读取 MCP 模式。".into(), true));
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn save_mode_settings(&mut self, cx: &mut Context<Self>) {
        if self.mode_settings.work.is_some() {
            return;
        }
        let Some(review) = self.mode_settings.review.as_ref() else {
            return;
        };
        let Some(catalog) = review.catalog.clone() else {
            return;
        };
        let scope = review.scope.clone();
        let mode = review.mode.clone();
        let selected = review.selected;
        let store = self.mode_settings.store.clone();
        self.mode_settings.saving = true;
        let save = self
            .runtime
            .spawn(async move { store.save(mode, scope, catalog, selected).await });
        self.mode_settings.work = Some(cx.spawn(async move |panel, cx| {
            let result = save.await;
            let _ = panel.update(cx, |panel, cx| {
                panel.mode_settings.work = None;
                panel.mode_settings.saving = false;
                panel.mode_settings.review = None;
                panel.mode_settings.message = Some(match result {
                    Ok(Ok(snapshot)) => {
                        (format!("已保存 MCP {}。", mode_label(snapshot.mode)), false)
                    }
                    Ok(Err(error)) => (error, true),
                    Err(_) => ("MCP 模式保存中断，请重新读取。".into(), true),
                });
                panel.mode_changed(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn render_mode_settings(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let snapshot = self.mode_settings.store.current();
        let label = if snapshot.is_uninitialized() {
            "模式待初始化"
        } else {
            mode_label(snapshot.mode)
        };
        let authorized = if snapshot.mode == PolicyMode::Unavailable {
            0
        } else {
            self.authorized.len()
        };
        let summary = format!("{label} · {authorized} 台资产获授权可按需连接");
        let pending = self.mode_settings.work.is_some();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .id("mcp-mode-status")
                            .role(Role::Status)
                            .aria_label(summary.clone())
                            .child(summary),
                    )
                    .child(
                        pointer_button("mcp-mode-settings")
                            .small()
                            .outline()
                            .label(if snapshot.mode == PolicyMode::Compatibility {
                                "查看新版权限"
                            } else {
                                "模式设置"
                            })
                            .disabled_with_cursor(pending || self.mode_settings.review.is_some())
                            .on_click(
                                cx.listener(|panel, _, _, cx| panel.review_mode_settings(cx)),
                            ),
                    ),
            )
            .children(self.mode_settings.message.as_ref().map(|(message, error)| {
                div()
                    .id("mcp-mode-message")
                    .role(Role::Status)
                    .aria_label(message.clone())
                    .text_color(if *error { theme.danger } else { theme.muted })
                    .child(message.clone())
            }))
            .children(
                self.mode_settings
                    .review
                    .as_ref()
                    .map(|review| self.render_mode_review(review, cx)),
            )
    }

    fn render_mode_review(&self, review: &Review, cx: &Context<Self>) -> Div {
        let theme = WorkspaceTheme::read(cx);
        let pending = self.mode_settings.work.is_some();
        let migrating = review.mode.mode == PolicyMode::Compatibility;
        let recovering = review.mode.can_recover();
        let unavailable = review.mode.mode == PolicyMode::Unavailable && !recovering;
        let stale = review.mode != self.mode_settings.store.current()
            || review.scope != self.policy.store.current();
        let mut content = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded(px(6.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.panel_alt);
        if unavailable {
            let notice = if review.mode.is_uninitialized() {
                "启动 MCP 后会核对本机记录并初始化模式。"
            } else {
                "模式记录无法核实。请检查本机配置文件，恢复后重新读取。"
            };
            content = content.child(review_message("mcp-mode-review-unavailable", notice));
        } else {
            content = content.child(review_message(
                "mcp-mode-review-scope",
                format!(
                    "受影响的已授权资产 {} 台。{}",
                    review.assets,
                    exclusions(review)
                ),
            ));
        }
        if recovering {
            content = content.child(review_message(
                "mcp-mode-review-recovery",
                "恢复后使用原有逐次审批与文件选择流程。损坏的记录将单独备份。",
            ));
        } else if !unavailable {
            let local_files = if local_files_denied(&review.scope.state) {
                "现有策略禁止触及本机文件系统，直接路径传输仍受此限制。"
            } else {
                "文件工具按 Agent 提供的路径，以当前 Windows 用户权限访问本机文件。Agent 自身的目录限制可能无法约束这些操作。"
            };
            content = content
                .child(review_message(
                    "mcp-mode-review-commands",
                    "Minimal 自动执行获授权的普通命令。删除计划任务、重启主机和 Shell 写入可导致数据变更或停机。Strict 仅自动执行固定只读查询和精确白名单命令。",
                ))
                .child(review_message("mcp-mode-review-files", local_files))
                .child(review_message(
                    "mcp-mode-review-approvals",
                    "文件工具覆盖、回收已有项目及新建远程隧道仍需单独确认。已有 sudo 规则继续生效。可随时进入严格模式、停止服务或修改资产授权。",
                ))
                .child(div().flex().gap_2().flex_wrap().children(
                    [PolicyMode::Minimal, PolicyMode::Strict].map(|mode| {
                        pointer_button(mode.as_str())
                            .small()
                            .outline()
                            .label(if review.selected == mode {
                                format!("{}（已选择）", mode_label(mode))
                            } else {
                                mode_label(mode).to_owned()
                            })
                            .disabled_with_cursor(pending || review.selected == mode)
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                if let Some(review) = panel.mode_settings.review.as_mut() {
                                    review.selected = mode;
                                    cx.notify();
                                }
                            }))
                    }),
                ));
        }
        content
            .children(
                (!unavailable
                    && (stale
                        || review.catalog.is_none()
                        || matches!(review.scope.state, McpScopeState::Invalid)))
                .then(|| {
                    div().text_color(theme.danger).child(review_message(
                        "mcp-mode-review-stale",
                        "无法核对当前资产范围。请关闭后重新读取设置。",
                    ))
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        pointer_button("mcp-mode-cancel")
                            .small()
                            .outline()
                            .label(if migrating {
                                "暂时沿用现状"
                            } else {
                                "关闭"
                            })
                            .disabled_with_cursor(pending)
                            .on_click(cx.listener(|panel, _, _, cx| panel.close_mode_settings(cx))),
                    )
                    .children((!unavailable).then(|| {
                        pointer_button("mcp-mode-confirm")
                            .small()
                            .outline()
                            .label(if migrating {
                                "确认启用新版"
                            } else if recovering {
                                "恢复兼容模式"
                            } else {
                                "保存模式"
                            })
                            .disabled_with_cursor(
                                pending
                                    || stale
                                    || review.selected == review.mode.mode
                                    || review.catalog.is_none()
                                    || matches!(review.scope.state, McpScopeState::Invalid),
                            )
                            .on_click(cx.listener(|panel, _, _, cx| panel.save_mode_settings(cx)))
                    })),
            )
    }
}

fn review_message(id: &'static str, text: impl Into<String>) -> gpui_kit::Stateful<Div> {
    let text = text.into();
    div()
        .id(id)
        .role(Role::Status)
        .aria_label(text.clone())
        .child(text)
}

fn mode_label(mode: PolicyMode) -> &'static str {
    match mode {
        PolicyMode::Compatibility => "兼容模式（升级待确认）",
        PolicyMode::Minimal => "Minimal",
        PolicyMode::Strict => "Strict",
        PolicyMode::Unavailable => "模式不可用",
    }
}

fn local_files_denied(scope: &McpScopeState) -> bool {
    match scope {
        McpScopeState::Missing => false,
        McpScopeState::Invalid => true,
        McpScopeState::Configured(scope) => {
            !myshelltool_core::mcp_scope::evaluate_local_fs(scope).is_allowed()
        }
    }
}

fn exclusions(review: &Review) -> String {
    let McpScopeState::Configured(scope) = &review.scope.state else {
        return match review.scope.state {
            McpScopeState::Missing => "无显式资产排除。".into(),
            _ => "当前授权范围不可核实。".into(),
        };
    };
    if scope.deny_all {
        return "当前已禁止共享所有资产。".into();
    }
    let mut text = format!(
        "现有排除包含 {} 台单独排除的资产、{} 条分组规则。",
        scope.denied_asset_ids.len(),
        scope.denied_groups.len(),
    );
    if !review.excluded.is_empty() {
        text.push_str(&format!(
            "单独排除的资产包括 {}。",
            review.excluded.join("、")
        ));
    }
    if !scope.denied_groups.is_empty() {
        let groups = scope
            .denied_groups
            .iter()
            .take(6)
            .map(|group| safe_label(&group.path))
            .collect::<Vec<_>>();
        text.push_str(&format!("分组规则包括 {}。", groups.join("、")));
    }
    text
}
