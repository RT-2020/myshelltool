use crate::theme::{ButtonCursorExt, pointer_button};

use super::*;
use scoped_transfer::{Direction, Pair};

impl McpPanel {
    pub fn revoke_file_access(&mut self, cx: &mut Context<Self>) {
        self.file_access = false;
        self.clear_file_transfer();
        cx.notify();
    }

    fn clear_file_transfer(&mut self) {
        self.approvals.transfer_jobs().revoke();
        self.transfer_plan = None;
        self.transfer_preparation = None;
        self.active_transfer = None;
    }

    fn file_pair_is_current(&self, pair: &Pair, cx: &App) -> bool {
        self.file_access
            && self.scope.as_ref().is_some_and(|scope| {
                (scope.source.is_current)(cx)
                    && (scope.source.transfer_pair)(pair.direction, cx)
                        .is_some_and(|(current, _)| current == *pair)
            })
    }

    pub(super) fn recheck_file_transfer(&mut self, cx: &mut Context<Self>) {
        if self.transfer_plan.as_ref().is_some_and(|(plan, deadline)| {
            *deadline <= Instant::now() || !self.file_pair_is_current(&plan.pair, cx)
        }) {
            self.clear_file_transfer();
            cx.notify();
        }
        if let Some((pair, job)) = &self.active_transfer {
            if !self.file_pair_is_current(pair, cx) {
                job.stop();
            }
            if job.state().terminal() {
                self.active_transfer = None;
                cx.notify();
            }
        }
    }

    fn prepare_file_transfer(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.file_access
            || !self.approvals.scope_allows(None, true)
            || self.instance.is_none()
            || self.transfer_preparation.is_some()
        {
            return;
        }
        let Some((pair, client, stamp)) = self
            .scope
            .as_ref()
            .filter(|scope| (scope.source.verify_current)(cx))
            .and_then(|scope| {
                let (pair, client) = (scope.source.transfer_pair)(direction, cx)?;
                Some((pair, client, self.approvals.scope_stamp(&scope.id)?))
            })
        else {
            self.error = Some("请先在工作台打开两侧目录，选中一项安全的普通文本文件。".into());
            cx.notify();
            return;
        };
        self.clear_file_transfer();
        let work = tokio_util::task::AbortOnDropHandle::new(
            self.runtime
                .spawn(pair.prepare(client, tokio_util::sync::CancellationToken::new())),
        );
        self.transfer_preparation = Some(cx.spawn_in(window, async move |entity, cx| {
            let result = work.await;
            let _ = entity.update(cx, |panel, cx| {
                panel.transfer_preparation = None;
                if !panel.file_access {
                    return;
                }
                match result {
                    Ok(Ok(plan)) if panel.file_pair_is_current(&plan.pair, cx) => {
                        let Some(scope) = panel.scope.as_ref() else {
                            return;
                        };
                        let deadline = Instant::now() + mcp::transfers::PLAN_TTL;
                        let operation = match plan.pair.direction {
                            Direction::Upload => Operation::SftpUpload,
                            Direction::Download => Operation::SftpDownload,
                        };
                        if !panel.approvals.arm_reviewed_transfer(
                            operation,
                            scope.id.clone(),
                            plan.pair.local_text().to_owned(),
                            plan.pair.remote.clone(),
                            deadline,
                            stamp,
                        ) {
                            return;
                        }
                        panel.error = None;
                        panel.transfer_plan = Some((plan, deadline));
                    }
                    Ok(Err(crate::files::FileError::Conflict)) => {
                        panel.error = Some("目标已经存在或文件发生变化；MCP 传输不能覆盖。".into())
                    }
                    _ => panel.error = Some("无法核实所选普通文本或方向，未授权传输。".into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn matched_plan(
        &self,
        prompt: &ApprovalPrompt,
        cx: &App,
    ) -> Option<&(Arc<scoped_transfer::Plan>, Instant)> {
        let request = prompt.transfer.as_ref()?;
        self.scope
            .as_ref()
            .filter(|scope| prompt.asset_id.as_ref() == Some(&scope.id))?;
        let direction = if prompt.operation == Operation::SftpUpload {
            Direction::Upload
        } else {
            Direction::Download
        };
        self.transfer_plan.as_ref().filter(|(plan, until)| {
            *until > Instant::now()
                && self.file_pair_is_current(&plan.pair, cx)
                && plan.pair.direction == direction
                && plan.pair.local_text() == request.local
                && plan.pair.remote == request.remote
        })
    }

    pub(super) fn transfer_can_approve(&self, prompt: &ApprovalPrompt, cx: &App) -> bool {
        prompt.transfer.is_none() || self.matched_plan(prompt, cx).is_some()
    }

    pub(super) fn answer_file_transfer(
        &mut self,
        prompt: ApprovalPrompt,
        approved: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let approval = (|| {
            if !approved {
                return Err("用户拒绝本机文件传输。");
            }
            let request = prompt.transfer.as_ref().ok_or("缺少传输核对信息。")?;
            let scope = self.scope.as_ref().ok_or("请求不属于当前会话范围。")?;
            if !(scope.source.verify_current)(cx) || !self.approvals.scope_allows(None, true) {
                return Err("当前会话或附加文件许可已失效。");
            }
            let (plan, deadline) = self
                .matched_plan(&prompt, cx)
                .ok_or("本机授权已失效，或请求路径与已选文件不匹配。")?;
            let job = self
                .approvals
                .transfer_jobs()
                .get(&request.id, &scope.id)
                .ok_or("传输请求已撤销。")?;
            Ok((
                plan.clone(),
                *deadline,
                scope.source.queue_transfer.clone(),
                job,
            ))
        })();
        self.request = None;
        match approval {
            Err(message) => {
                if prompt.transfer.is_some() {
                    self.transfer_plan = None;
                }
                self.approvals.respond(prompt.id, Err(message));
            }
            Ok((plan, deadline, enqueue, job)) => {
                if !self
                    .approvals
                    .respond(prompt.id, Ok(serde_json::Value::Null))
                {
                    return;
                }
                self.transfer_plan = None;
                self.active_transfer = Some((plan.pair.clone(), job.clone()));
                cx.spawn_in(window, async move |entity, cx| {
                    if !job.wait_grant().await {
                        return;
                    }
                    let accepted = entity
                        .update_in(cx, |panel, window, cx| {
                            if deadline <= Instant::now()
                                || !panel.file_pair_is_current(&plan.pair, cx)
                                || job.cancel.is_cancelled()
                            {
                                return false;
                            }
                            enqueue(plan, job.clone(), window, cx)
                        })
                        .unwrap_or(false);
                    if !accepted {
                        job.stop();
                    }
                })
                .detach();
            }
        }
        cx.notify();
    }

    pub(super) fn render_transfer_review(
        &self,
        prompt: &ApprovalPrompt,
        cx: &App,
    ) -> Option<impl IntoElement> {
        let request = prompt.transfer.as_ref()?;
        let detail = if let Some((plan, _)) = self.matched_plan(prompt, cx) {
            format!(
                "本机 {}\n远端 {}\n{} 字节 · SHA-256 {}\n请求意图 {}",
                plan.pair.local_text(),
                plan.pair.remote,
                plan.bytes,
                plan.sha256(),
                safe_label(&request.intent)
            )
        } else {
            "请求与本机刚核对的文件不一致，或访问许可已失效。".into()
        };
        Some(
            div()
                .id("mcp-transfer-review")
                .role(Role::Status)
                .aria_label(detail.clone())
                .child(detail),
        )
    }

    pub(super) fn render_file_access(&self, cx: &Context<Self>) -> impl IntoElement {
        let blocked = self.transfer_preparation.is_some() || self.active_transfer.is_some();
        let enabled = self.file_access;
        let allowed = self.policy_preview_allows(true, cx);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                pointer_button("mcp-file-access-toggle")
                    .small()
                    .outline()
                    .label(if enabled {
                        "关闭本机文件传输许可"
                    } else {
                        "启用本机文件传输许可"
                    })
                    .disabled_with_cursor(!allowed && !enabled)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if enabled {
                            view.revoke_file_access(cx);
                        } else if view
                            .scope
                            .as_ref()
                            .is_some_and(|scope| (scope.source.verify_current)(cx))
                            && view.approvals.scope_allows(None, true)
                        {
                            view.file_access = true;
                            cx.notify();
                        }
                    })),
            )
            .children((enabled && allowed).then(|| {
                div()
                    .flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        pointer_button("mcp-file-upload-select")
                            .small()
                            .outline()
                            .label("核对当前选定的上传文件")
                            .disabled_with_cursor(blocked)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.prepare_file_transfer(Direction::Upload, window, cx)
                            })),
                    )
                    .child(
                        pointer_button("mcp-file-download-select")
                            .small()
                            .outline()
                            .label("核对当前选定的下载文件")
                            .disabled_with_cursor(blocked)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.prepare_file_transfer(Direction::Download, window, cx)
                            })),
                    )
            }))
            .children(self.transfer_plan.as_ref().map(|(plan, _)| {
                let detail = format!(
                    "单次文件传输已核对 · 本机 {} · 远端 {}",
                    plan.pair.local_text(),
                    plan.pair.remote
                );
                div()
                    .id("mcp-file-transfer-ready")
                    .role(Role::Status)
                    .aria_label(detail.clone())
                    .child(detail)
            }))
    }
}
