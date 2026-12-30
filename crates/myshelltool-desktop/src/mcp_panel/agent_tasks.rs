use super::*;
use crate::mcp::agent::{Bridge, Review, Source, SourceKind, UiRequest};
use gpui_kit::AnyElement;

type PathCheck = Rc<dyn Fn(&str, &App) -> bool>;

pub(super) struct AgentUi {
    bridge: Bridge,
    review: Option<Review>,
    path_check: Option<PathCheck>,
    expanded: bool,
    filter: usize,
    previous: Vec<(String, String, u64)>,
    recoveries: usize,
    cleanup: Option<String>,
}

impl AgentUi {
    pub(super) fn new(
        directory: PathBuf,
        approvals: &ApprovalChannel,
        window: &mut Window,
        cx: &mut Context<McpPanel>,
    ) -> Self {
        let (bridge, mut rx) = Bridge::new(directory);
        approvals.set_bridge(bridge.clone());
        cx.spawn_in(window, async move |owner, cx| {
            while let Some(request) = rx.recv().await {
                if owner
                    .update_in(cx, |panel, window, cx| {
                        panel.handle_agent_request(request, window, cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Self {
            bridge,
            review: None,
            path_check: None,
            expanded: false,
            filter: 0,
            previous: vec![],
            recoveries: 0,
            cleanup: None,
        }
    }
    pub(super) fn reject(&mut self) {
        if let Some(review) = self.review.take() {
            let _ = review.reply.send(false);
        }
    }
    pub(super) fn refresh(&mut self) -> bool {
        let expired = self.review.as_ref().is_some_and(|r| r.reply.is_closed());
        if expired {
            self.review = None;
        }
        let list = self
            .bridge
            .activities
            .lock()
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        let status = if item.elapsed.is_none() {
                            format!("{}:{}", item.status, item.started.elapsed().as_secs())
                        } else {
                            item.status.clone()
                        };
                        (item.id.clone(), status, item.bytes)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let recovered = self
            .bridge
            .recovered
            .lock()
            .map(|items| items.len())
            .unwrap_or_default();
        let cleanup = self.bridge.cleanup_summary();
        let changed = expired
            || self.previous != list
            || recovered != self.recoveries
            || cleanup != self.cleanup;
        self.cleanup = cleanup;
        self.previous = list;
        self.recoveries = recovered;
        changed
    }
}
impl McpPanel {
    pub fn set_agent_environment(&mut self, limit: u8, check: PathCheck) {
        self.agent_ui.bridge.set_limit(limit as usize);
        self.agent_ui.path_check = Some(check);
    }
    pub(super) fn bind_agent_sources(&self) {
        self.agent_ui.bridge.bind(
            self.authorized
                .iter()
                .map(|binding| {
                    let t = &self.targets[binding.index];
                    (
                        binding.id.clone(),
                        t.identity.clone(),
                        format!(
                            "{} · {}@{}:{}",
                            safe_label(&t.metadata.name),
                            safe_label(&t.username),
                            safe_label(&t.host),
                            t.port
                        ),
                    )
                })
                .collect(),
        );
    }
    fn handle_agent_request(
        &mut self,
        request: UiRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match request {
            UiRequest::Source { id, kind, reply } => {
                if reply.is_closed() {
                    return;
                }
                let source = self.agent_target(&id).and_then(|(target, _)| {
                    match kind {
                        SourceKind::Files => (target.files)(cx).map(Source::Files),
                        SourceKind::Diagnostics => (target.gui)(cx).map(Source::Diagnostics),
                        SourceKind::Forward => None,
                    }
                    .or_else(|| Some(Source::Saved(Box::new(target.background.as_ref()?().ok()?))))
                });
                let _ = reply.send(source);
            }
            UiRequest::CheckPath { path, reply } => {
                let _ = reply.send(
                    self.agent_ui
                        .path_check
                        .as_ref()
                        .is_some_and(|check| check(&path, cx)),
                );
            }
            UiRequest::Confirm(review) => {
                if review.reply.is_closed() {
                    return;
                }
                if self.request.is_some()
                    || self
                        .agent_ui
                        .review
                        .as_ref()
                        .is_some_and(|r| !r.reply.is_closed())
                    || review
                        .detail
                        .chars()
                        .any(|ch| !matches!(ch, '\n' | '\t') && mcp::unsafe_display_char(ch))
                {
                    let _ = review.reply.send(false);
                    return;
                }
                self.agent_ui.review = Some(review);
                if !self.is_presented() {
                    self.show(window, cx);
                }
                cx.notify();
            }
        }
    }
    pub(super) fn render_agent_review(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let review = self.agent_ui.review.as_ref()?;
        let id = review.id;
        let theme = WorkspaceTheme::read(cx);
        Some(
            div()
                .id("mcp-agent-review")
                .flex()
                .flex_col()
                .gap_2()
                .rounded_md()
                .border_1()
                .border_color(theme.border_strong)
                .p_3()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(review.title.clone()),
                )
                .child(
                    div()
                        .id("mcp-agent-review-content")
                        .max_h(px(180.))
                        .overflow_y_scroll()
                        .role(Role::Status)
                        .aria_label(review.detail.clone())
                        .child(review.detail.clone()),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            pointer_button("mcp-agent-deny")
                                .small()
                                .outline()
                                .label("拒绝")
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    if view.agent_ui.review.as_ref().is_none_or(|r| r.id != id) {
                                        return;
                                    }
                                    view.agent_ui.reject();
                                    cx.notify();
                                })),
                        )
                        .child(
                            pointer_button("mcp-agent-confirm")
                                .small()
                                .label("确认本次操作")
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    if view.agent_ui.review.as_ref().is_none_or(|r| r.id != id) {
                                        return;
                                    }
                                    if let Some(review) = view.agent_ui.review.take() {
                                        let _ = review.reply.send(true);
                                    }
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
    pub(super) fn render_agent_tasks(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tasks = self.agent_ui.bridge.activities.lock().ok()?.clone();
        let restores = self
            .agent_ui
            .bridge
            .recovered
            .lock()
            .ok()?
            .iter()
            .map(|item| {
                (
                    item.identity.clone(),
                    item.label.clone(),
                    item.receipt.path().to_owned(),
                )
            })
            .collect::<Vec<_>>();
        if tasks.is_empty() && restores.is_empty() && self.agent_ui.cleanup.is_none() {
            return None;
        }
        let theme = WorkspaceTheme::read(cx);
        let expanded = self.agent_ui.expanded;
        let active = tasks.iter().filter(|item| item.elapsed.is_none()).count();
        let title = format!(
            "后台任务 · {} 进行中 · {} 条记录 · {} 个回收项",
            active,
            tasks.len(),
            restores.len()
        );
        let mut panel = div().flex().flex_col().gap_2().child(
            pointer_button("mcp-agent-task-toggle")
                .small()
                .outline()
                .label(title)
                .on_click(cx.listener(|view, _, _, cx| {
                    view.agent_ui.expanded = !view.agent_ui.expanded;
                    cx.notify();
                })),
        );
        let mut rows = div()
            .id("mcp-agent-task-list")
            .flex()
            .flex_col()
            .gap_2()
            .max_h(px(240.))
            .overflow_y_scroll();
        if expanded {
            let mut filters = div().flex().flex_wrap().gap_1();
            for (i, title) in ["全部", "进行中", "待核对", "待清理", "已结束"]
                .into_iter()
                .enumerate()
            {
                filters = filters.child(
                    pointer_button(("mcp-task-filter", i))
                        .small()
                        .outline()
                        .label(title)
                        .disabled_with_cursor(self.agent_ui.filter == i)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.agent_ui.filter = i;
                            cx.notify();
                        })),
                );
            }
            panel = panel.child(filters);
        }
        let filter = if expanded { self.agent_ui.filter } else { 0 };
        let mut shown = 0;
        for (i, item) in tasks.into_iter().enumerate() {
            if !expanded && shown >= 2 {
                break;
            }
            let category = match item.status.as_str() {
                "unconfirmed" | "conflict" => 2,
                "cleanup_pending" => 3,
                _ if item.elapsed.is_none() => 1,
                _ => 4,
            };
            if filter != 0 && filter != category {
                continue;
            }
            shown += 1;
            let state = match item.status.as_str() {
                "running" => "执行中",
                "queued" => "排队中",
                "awaiting_approval" | "waiting_for_approval" => "待确认",
                "completed" | "done" => "已完成",
                "active" => "使用中",
                "checking" => "核对中",
                "connecting" => "连接中",
                "listening" => "监听中",
                "stopped" => "已停止",
                "refused" => "已拒绝",
                "conflict" => "版本冲突",
                "dispatching" => "发送中",
                "failed" => "失败",
                "unconfirmed" => "待核对",
                "cancelled" => "已取消",
                "cleanup_pending" => "待清理",
                other => other,
            };
            let bytes = if item.total > 0 {
                format!(" · {} / {} 字节", item.bytes, item.total)
            } else if item.bytes > 0 {
                format!(" · {} 字节", item.bytes)
            } else {
                String::new()
            };
            let elapsed = item
                .elapsed
                .unwrap_or_else(|| item.started.elapsed())
                .as_secs();
            let action = match item.action.as_str() {
                "ssh_exec" | "ssh_exec_async" => "远程命令",
                "exec_many" => "批量命令",
                "sftp_upload" => "上传",
                "sftp_download" => "下载",
                "sftp_write_file" => "写入文本",
                "tunnel_create" => "远程转发",
                "task_begin" | "task_finish" => "测试工作区",
                other => other,
            };
            let id = if expanded {
                format!(" · {}", item.id)
            } else {
                String::new()
            };
            let label = format!(
                "{} · {} · {} · {} 秒{}{}",
                item.label, action, state, elapsed, bytes, id
            );
            let cancel_label = if item.action == "tunnel_create" {
                "停止转发"
            } else {
                "取消"
            };
            rows = rows.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id(("mcp-agent-status", i))
                            .role(Role::Status)
                            .aria_label(label.clone())
                            .flex_1()
                            .min_w_0()
                            .text_color(theme.muted)
                            .child(label),
                    )
                    .children(item.cancel.map(|cancel| {
                        pointer_button(("mcp-agent-cancel", i))
                            .small()
                            .outline()
                            .label(cancel_label)
                            .disabled_with_cursor(cancel.is_cancelled())
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cancel.cancel();
                                cx.notify();
                            }))
                    })),
            );
        }
        if expanded && matches!(filter, 0 | 2 | 3) {
            for (index, line) in self
                .agent_ui
                .bridge
                .cleanup_details()
                .into_iter()
                .enumerate()
            {
                let line = safe_label(&line);
                rows = rows.child(
                    div()
                        .id(("mcp-cleanup-detail", index))
                        .role(Role::Status)
                        .aria_label(line.clone())
                        .child(line),
                );
                shown += 1;
            }
        }
        if expanded && shown == 0 {
            rows = rows.child("没有符合筛选条件的任务");
        }
        if expanded && filter == 0 {
            for (index, (identity, label, path)) in restores.into_iter().enumerate() {
                rows = rows.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(format!(
                            "{} · {}",
                            label,
                            safe_label(&path)
                        )))
                        .child(
                            pointer_button(("mcp-agent-restore", index))
                                .small()
                                .outline()
                                .label("还原回收项")
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.restore_agent_item(&identity, &path, cx)
                                })),
                        ),
                );
            }
        }
        panel = panel.children(self.agent_ui.cleanup.clone()).child(rows);
        Some(panel.into_any_element())
    }

    fn restore_agent_item(&mut self, identity: &str, path: &str, cx: &mut Context<Self>) {
        let Some(binding) = self
            .authorized
            .iter()
            .find(|b| self.targets[b.index].identity == identity)
        else {
            return;
        };
        let id = binding.id.clone();
        let approvals = self.approvals.clone();
        if !approvals.agent_allowed(Some(&id)) {
            return;
        }
        let receipts = self.agent_ui.bridge.recovered.clone();
        let Some(item) = receipts.lock().ok().and_then(|mut items| {
            let position = items
                .iter()
                .position(|item| item.identity == identity && item.receipt.path() == path)?;
            Some(items.remove(position))
        }) else {
            return;
        };
        let work = self.runtime.spawn(async move {
            let ok = approvals.agent_allowed(Some(&id))
                && item.client.restore_entry(&item.receipt).await.is_ok();
            if !ok && let Ok(mut items) = receipts.lock() {
                items.push(item);
            }
            ok
        });
        cx.spawn(async move |owner, cx| {
            let ok = work.await.unwrap_or(false);
            let _ = owner.update(cx, |view, cx| {
                if !ok {
                    view.error = Some("未确认回收项还原。请检查原路径、连接与授权。".into());
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
