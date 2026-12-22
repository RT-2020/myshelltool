use gpui_kit::component::{
    Sizable, WindowExt,
    button::ButtonVariants,
    diff::{Diff, DiffMode, DiffState},
};
use gpui_kit::{
    App, AppContext, Context, InteractiveElement, IntoElement, ParentElement, Role,
    StatefulInteractiveElement, Styled, Task, Window, div, px,
};
use sha2::{Digest, Sha256};
use std::{
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use super::{
    EditorTarget, EditorView,
    conflict::{EditorIntent, build_difference},
};
use crate::{
    dialog_style::{dialog_body, dialog_footer, dialog_path, workbench_dialog},
    files::{FileClient, FileError, FileSnapshot},
    mcp::{
        ApprovalChannel,
        editor_write::{self, Job, State},
    },
    theme::{ButtonCursorExt, WorkspaceTheme, pointer_button},
};

#[derive(Clone)]
pub struct McpEditorScope {
    approvals: ApprovalChannel,
    asset: String,
    client: FileClient,
    current: Rc<dyn Fn(&App) -> bool>,
}

impl McpEditorScope {
    pub(crate) fn new(
        approvals: ApprovalChannel,
        asset: String,
        client: FileClient,
        current: Rc<dyn Fn(&App) -> bool>,
    ) -> Self {
        Self {
            approvals,
            asset,
            client,
            current,
        }
    }

    pub(super) fn revoke(&self) {
        self.approvals.editor_writes().revoke();
    }
}

struct Armed {
    scope: McpEditorScope,
    id: u128,
    intent: EditorIntent,
    expires: Instant,
    applied: Option<Arc<Job>>,
}

impl Drop for Armed {
    fn drop(&mut self) {
        self.scope
            .approvals
            .editor_writes()
            .retire(self.id, State::Stale);
    }
}

#[derive(Default)]
pub(super) struct Suggestion {
    lease: Option<Armed>,
    work: Option<Task<()>>,
    ready: bool,
}

#[derive(Clone)]
pub(super) struct SaveReceipt {
    job: Arc<Job>,
    scope: McpEditorScope,
    digest: [u8; 32],
}

impl SaveReceipt {
    pub(super) fn commit_guard(&self) -> impl Fn() -> bool + Send + Sync + use<> {
        let job = self.job.clone();
        move || job.scope_current()
    }

    pub(super) fn verify_bytes(&self, bytes: &[u8]) -> bool {
        <[u8; 32]>::from(Sha256::digest(bytes)) == self.digest
    }

    pub(super) fn finish(&self, result: State, cx: &App) {
        self.job.transition(if (self.scope.current)(cx) {
            result
        } else {
            State::Stale
        });
    }
}

impl EditorView {
    fn suggestion_scope(&self, cx: &App) -> Option<McpEditorScope> {
        if self.backup_label.is_some() {
            return None;
        }
        let (workspace, id) = self.workspace.as_ref()?;
        let workspace = workspace.upgrade()?;
        let workspace = workspace.read(cx);
        let scope = workspace.mcp_editor_scope.as_ref()?;
        let EditorTarget::Remote { client, path, .. } = &self.target else {
            return None;
        };
        (workspace.shows(*id)
            && client.same_session(&scope.client)
            && (scope.current)(cx)
            && scope
                .approvals
                .scope_preview_allows(Some(&scope.asset), false)
            && editor_write::ordinary_path(path))
        .then_some(scope.clone())
    }

    fn stage_suggestion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_edit_body()
            || self.suggestion.lease.is_some()
            || self.suggestion.work.is_some()
        {
            return;
        }
        let Some(scope) = self.suggestion_scope(cx) else {
            return;
        };
        let Some(scope_stamp) = scope.approvals.scope_stamp(&scope.asset) else {
            return;
        };
        let Some(loaded) = self.loaded.as_ref() else {
            return;
        };
        if self.settings.encoding != "utf-8"
            || self.settings.bom
            || self.target.key().is_none()
            || !editor_write::ordinary_text(&loaded.text)
            || !editor_write::ordinary_text(&self.engine.read(cx).value())
        {
            self.message("仅可为普通 UTF-8 文档启用此次建议。", true, cx);
            return;
        }
        let baseline = loaded.snapshot.clone();
        let path = self.target.path();
        let client = scope.client.clone();
        let intent = self.editor_intent(cx);
        let validation = self
            .runtime
            .spawn(async move { client.verify_mcp_editor_target(&path, &baseline).await });
        self.suggestion.work = Some(cx.spawn_in(window, async move |editor, cx| {
            let result = validation.await;
            let current = editor
                .update_in(cx, |view, _, cx| {
                    if !matches!(result, Ok(Ok(())))
                        || !view.still_intends(&intent, cx)
                        || view.suggestion_scope(cx).is_none()
                    {
                        view.suggestion.work = None;
                        view.message("未能核实当前普通文档，未启用建议。", true, cx);
                        return false;
                    }
                    let expires = Instant::now() + editor_write::LEASE;
                    let Some(id) = scope.approvals.arm_reviewed_editor_suggestion(
                        scope.asset.clone(),
                        view.target.path(),
                        Some(scope_stamp),
                    ) else {
                        view.suggestion.work = None;
                        return false;
                    };
                    view.suggestion.lease = Some(Armed {
                        scope,
                        id,
                        intent,
                        expires,
                        applied: None,
                    });
                    view.status = None;
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !current {
                return;
            }
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(140))
                    .await;
                if !editor
                    .update_in(cx, |view, window, cx| view.check_suggestion(window, cx))
                    .unwrap_or(false)
                {
                    return;
                }
            }
        }));
        cx.notify();
    }

    fn check_suggestion(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        let current = self.suggestion_scope(cx).is_some() && window.is_window_active();
        let valid = self.suggestion.lease.as_ref().is_some_and(|lease| {
            current
                && lease.expires > Instant::now()
                && self.still_intends(&lease.intent, cx)
                && lease
                    .applied
                    .as_ref()
                    .is_none_or(|job| !job.state().is_terminal())
        });
        if !valid {
            self.cancel_suggestion(State::Stale, cx);
            return false;
        }
        let ready = self.pending_suggestion().is_some();
        if self.suggestion.ready != ready {
            self.suggestion.ready = ready;
            cx.notify();
        }
        true
    }

    fn pending_suggestion(&self) -> Option<Arc<Job>> {
        let lease = self.suggestion.lease.as_ref()?;
        if lease.applied.is_some() {
            return None;
        }
        lease
            .scope
            .approvals
            .editor_writes()
            .job(lease.id)
            .filter(|job| job.state() == State::Waiting)
    }

    fn cancel_suggestion(&mut self, result: State, cx: &mut Context<Self>) {
        if let Some(lease) = self.suggestion.lease.take() {
            lease
                .scope
                .approvals
                .editor_writes()
                .retire(lease.id, result);
        }
        self.suggestion.work = None;
        self.suggestion.ready = false;
        cx.notify();
    }

    fn review_suggestion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(job) = self.pending_suggestion() else {
            return;
        };
        let Some(lease) = self
            .suggestion
            .lease
            .as_ref()
            .filter(|lease| self.still_intends(&lease.intent, cx))
        else {
            return;
        };
        let source = self.engine.read(cx).value();
        let Ok(difference) = build_difference(&source, &job.content) else {
            self.cancel_suggestion(State::Failed, cx);
            return;
        };
        if difference.files.is_empty()
            || difference.limited
            || difference.clipped_lines
            || difference.omissions.iter().any(Option::is_some)
        {
            self.cancel_suggestion(State::Refused, cx);
            self.message("无法显示完整可应用差异，或者建议没有变更。", true, cx);
            return;
        }
        let diff = cx.new(|cx| DiffState::new(difference.files, cx).with_mode(DiffMode::Split));
        let owner = cx.weak_entity();
        let id = lease.id;
        let target = self.target.path();
        let height = (window.viewport_size().height - px(100.)).min(px(650.));
        let width = (window.viewport_size().width - px(45.)).min(px(980.));
        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = WorkspaceTheme::read(cx);
            let apply = owner.clone();
            let reject = owner.clone();
            let close = owner.clone();
            workbench_dialog(dialog, width, theme)
                .title("审阅 MCP 文本建议")
                .h(height)
                .on_close(move |_, _, cx| {
                    let _ = close.update(cx, |view, cx| {
                        if view.suggestion.lease.as_ref().is_some_and(|lease| {
                            lease.id == id && lease.applied.is_none() && !view.busy
                        }) {
                            view.cancel_suggestion(State::Refused, cx);
                        }
                    });
                })
                .child(
                    dialog_body(theme)
                        .h_full()
                        .min_h_0()
                        .child(dialog_path(target.clone(), theme))
                        .child(format!("建议 {} 字节", job.content.len()))
                        .child(format!("请求意图 {}", job.intent.as_str()))
                        .child("左侧是当前草稿，右侧是建议。应用可撤销，普通保存前不会写入。")
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .h(gpui_kit::relative(1.))
                                .child(Diff::new(&diff)),
                        ),
                )
                .footer(
                    dialog_footer(theme)
                        .child(
                            pointer_button("mcp-editor-refuse")
                                .label("拒绝建议")
                                .on_click(move |_, window, cx| {
                                    let _ = reject.update(cx, |view, cx| {
                                        view.cancel_suggestion(State::Refused, cx)
                                    });
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            pointer_button("mcp-editor-apply")
                                .primary()
                                .label("应用到未保存草稿")
                                .on_click(move |_, window, cx| {
                                    let _ = apply.update(cx, |view, cx| {
                                        view.prepare_apply_suggestion(id, window, cx)
                                    });
                                    window.close_dialog(cx);
                                }),
                        ),
                )
        });
    }

    fn prepare_apply_suggestion(&mut self, id: u128, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_edit_body()
            || self.suggestion_scope(cx).is_none()
            || !window.is_window_active()
        {
            return;
        }
        let Some(baseline) = self.loaded.as_ref().map(|loaded| loaded.snapshot.clone()) else {
            return;
        };
        let EditorTarget::Remote { client, path, .. } = self.target.clone() else {
            return;
        };
        self.perform(
            window,
            cx,
            async move { Ok(client.verify_mcp_editor_target(&path, &baseline).await) },
            move |view, verified, window, cx| {
                if verified.is_ok() {
                    view.apply_suggestion(id, window, cx);
                } else {
                    view.cancel_suggestion(State::Stale, cx);
                    view.message("磁盘文件已变化或无法核对，未应用建议。", true, cx);
                }
            },
        );
    }

    fn apply_suggestion(&mut self, id: u128, window: &mut Window, cx: &mut Context<Self>) {
        let Some(job) = self.pending_suggestion() else {
            return;
        };
        if self.suggestion_scope(cx).is_none()
            || !window.is_window_active()
            || !self.can_edit_body()
            || !job.authorization_current()
            || !self
                .suggestion
                .lease
                .as_ref()
                .is_some_and(|lease| lease.id == id && self.still_intends(&lease.intent, cx))
            || !job.transition(State::DraftOnly)
        {
            self.cancel_suggestion(State::Stale, cx);
            return;
        }
        self.engine.update(cx, |engine, cx| {
            engine.replace_all(job.content.to_string(), window, cx)
        });
        let intent = self.editor_intent(cx);
        if let Some(lease) = &mut self.suggestion.lease {
            lease.intent = intent;
            lease.applied = Some(job);
        }
        self.suggestion.ready = false;
        self.recheck_dirty(cx);
        self.queue_preview(cx);
        self.update_replace_query(cx);
        self.message(
            "建议已应用到未保存草稿。请按普通流程另行核对并保存。",
            false,
            cx,
        );
    }

    pub(super) fn suggestion_receipt(
        &self,
        target: &EditorTarget,
        expected: Option<&FileSnapshot>,
        cx: &App,
    ) -> Option<SaveReceipt> {
        let lease = self.suggestion.lease.as_ref()?;
        let job = lease.applied.as_ref()?.clone();
        let loaded = self.loaded.as_ref()?;
        if self.suggestion_scope(cx).is_none()
            || !self.still_intends(&lease.intent, cx)
            || !self.target.same_document(target)
            || expected != Some(&loaded.snapshot)
            || job.state() != State::DraftOnly
        {
            return None;
        }
        let encoded = crate::editor::encode(&job.content, &self.settings).ok()?;
        if encoded != job.content.as_bytes() {
            return None;
        }
        Some(SaveReceipt {
            job,
            scope: lease.scope.clone(),
            digest: Sha256::digest(encoded).into(),
        })
    }

    pub(super) fn suggestion_error_state(error: &FileError) -> State {
        match error {
            FileError::CommitUnconfirmed(_) | FileError::Disconnected => State::Unconfirmed,
            FileError::Conflict => State::Stale,
            _ => State::Failed,
        }
    }

    pub(super) fn suggestion_controls(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        self.suggestion_scope(cx)?;
        let theme = WorkspaceTheme::read(cx);
        Some(
            div()
                .flex()
                .gap(px(5.))
                .items_center()
                .child(
                    pointer_button("mcp-editor-enable")
                        .small()
                        .ghost()
                        .label("允许一次 MCP 文本建议")
                        .disabled_with_cursor(
                            !self.can_edit_body() || self.suggestion.work.is_some(),
                        )
                        .on_click(
                            cx.listener(|view, _, window, cx| view.stage_suggestion(window, cx)),
                        ),
                )
                .children(self.suggestion.ready.then(|| {
                    pointer_button("mcp-editor-review")
                        .small()
                        .outline()
                        .label("审阅 MCP 文本建议")
                        .on_click(
                            cx.listener(|view, _, window, cx| view.review_suggestion(window, cx)),
                        )
                }))
                .children(self.suggestion.lease.as_ref().map(|lease| {
                    let label = if lease.applied.is_some() {
                        "建议仅在草稿"
                    } else {
                        "一次授权有效，最长 100 秒"
                    };
                    div()
                        .id("mcp-editor-suggestion-status")
                        .role(Role::Status)
                        .aria_label(label)
                        .text_color(theme.muted)
                        .child(label)
                }))
                .children(self.suggestion.lease.as_ref().map(|_| {
                    pointer_button("mcp-editor-revoke")
                        .small()
                        .ghost()
                        .label("撤销此次建议授权")
                        .on_click(
                            cx.listener(|view, _, _, cx| view.cancel_suggestion(State::Stale, cx)),
                        )
                })),
        )
    }
}
