use gpui_kit::{App, Context, PromptLevel, Window};

use super::{SessionState, Workbench};

enum EditorCloseBaseline {
    Clean,
    Approved(Vec<myshelltool_desktop::editor::CloseDocument>),
}

impl EditorCloseBaseline {
    fn still_valid(&self, view: &Workbench, cx: &App) -> bool {
        let editor = view.editor.read(cx);
        match self {
            Self::Clean => !editor.has_unsaved(cx),
            Self::Approved(stamp) => editor.close_documents(cx).as_ref() == Some(stamp),
        }
    }
}

impl Workbench {
    fn has_active_connections(&self) -> bool {
        self.sessions.iter().any(|session| {
            session.transport.is_some()
                || matches!(session.state, SessionState::ReconnectWaiting(_))
        })
    }

    fn has_inflight_file_work(&self, cx: &App) -> bool {
        self.editor.read(cx).has_pending_operations(cx)
            || self
                .sessions
                .iter()
                .any(|session| !session.files.read(cx).can_detach_for_handoff())
    }

    pub(super) fn idle_for_upgrade(&self, requested_here: bool, cx: &App) -> bool {
        #[cfg(feature = "sync")]
        if self
            .sync_panel
            .as_ref()
            .is_some_and(|panel| panel.read(cx).blocks_automatic_sync())
        {
            return false;
        }
        !self.has_active_connections()
            && !self.has_inflight_file_work(cx)
            && !self.editor.read(cx).has_unsaved(cx)
            && !self.asset_editor.is_open()
            && self.jump_center.page.is_none()
            && !self.asset_import.is_open()
            && self.settings.allows_upgrade(requested_here, cx)
            && self.handoff.is_none()
            && !self.closing_drafts
            && self.closing_prompt.is_none()
    }

    pub(super) fn confirm_window_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.closing_drafts || self.closing_prompt.is_some() {
            return false;
        }
        if self.block_close_for_activity(cx) {
            return false;
        }
        self.suspend_reconnects_while_closing(cx);
        if self.editor.read(cx).has_unsaved(cx) {
            self.prompt_about_editor(window, cx);
        } else if self.has_active_connections() {
            self.confirm_disconnect_and_close(EditorCloseBaseline::Clean, window, cx);
        } else {
            self.record_window_close(window, cx);
            return true;
        }
        false
    }

    fn suspend_reconnects_while_closing(&mut self, cx: &mut Context<Self>) {
        for session in &mut self.sessions {
            let Some(key) = session.retry_window.handshake_key.take() else {
                continue;
            };
            // Dropping this exact handle closes its event receiver and cancels authentication.
            // A later successful result from the cancelled worker cannot attach to the tab.
            session.transport = None;
            if !super::reconnect::schedule(session, Some(key)) {
                session.state = SessionState::Closed;
            }
        }
        cx.notify();
    }

    fn block_close_for_activity(&mut self, cx: &mut Context<Self>) -> bool {
        #[cfg(feature = "sync")]
        if self
            .sync_panel
            .as_ref()
            .is_some_and(|panel| panel.read(cx).has_sync_operation_in_progress())
        {
            self.window_notice = Some("资产同步正在进行，请等待结果后再关闭窗口。");
            cx.notify();
            return true;
        }
        if self.has_inflight_file_work(cx) || self.handoff.is_some() {
            self.window_notice =
                Some("文件操作、传输或会话交接正在进行。请等待完成或取消后再关闭窗口。");
            cx.notify();
            true
        } else {
            false
        }
    }

    fn record_window_close(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.window_layout_task = None;
        #[cfg(feature = "mcp")]
        if self.is_main {
            self.stop_mcp_for_shutdown(cx);
        }
        let keep = self.desktop.close_member(
            self.is_main,
            self.asset_window_id.as_deref(),
            window.window_handle(),
        );
        self.persist_window_layout(window, keep, cx);
    }

    fn prompt_about_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let choice = window.prompt(
            PromptLevel::Warning,
            "有尚未保存的文件修改",
            Some("草稿保存在本机，源文件保持原样。"),
            &["返回编辑器", "保存草稿并继续", "放弃修改并继续"],
            cx,
        );
        self.closing_prompt = Some(cx.spawn_in(window, async move |view, cx| {
            let answer = choice.await.ok();
            let _ = view.update_in(cx, |view, window, cx| {
                view.closing_prompt = None;
                match answer {
                    Some(1) => view.save_drafts_and_close(window, cx),
                    Some(2) => {
                        let approved = view.editor.read(cx).close_documents(cx);
                        view.close_after_editor(approved, window, cx);
                    }
                    _ => view.editor.update(cx, |editor, cx| editor.show(window, cx)),
                }
                cx.notify();
            });
        }));
    }

    fn close_after_editor(
        &mut self,
        approved: Option<Vec<myshelltool_desktop::editor::CloseDocument>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.block_close_for_activity(cx) {
            return;
        }
        let Some(approved) = approved else {
            self.window_notice = Some("无法核对待关闭的编辑器修改，窗口保持打开。");
            cx.notify();
            return;
        };
        if self.has_active_connections() {
            self.confirm_disconnect_and_close(EditorCloseBaseline::Approved(approved), window, cx);
        } else {
            self.record_window_close(window, cx);
            window.remove_window();
        }
    }

    fn confirm_disconnect_and_close(
        &mut self,
        editor_baseline: EditorCloseBaseline,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let choice = window.prompt(
            PromptLevel::Warning,
            "关闭窗口会断开本窗口的 SSH 会话",
            Some("进行中的认证和自动重连也会取消。其他窗口的会话仍会保留。"),
            &["保留窗口", "断开并关闭"],
            cx,
        );
        self.closing_prompt = Some(cx.spawn_in(window, async move |view, cx| {
            let answer = choice.await.ok();
            let _ = view.update_in(cx, |view, window, cx| {
                view.closing_prompt = None;
                if answer != Some(1) || view.block_close_for_activity(cx) {
                    return;
                }
                if !editor_baseline.still_valid(view, cx) {
                    view.window_notice =
                        Some("确认期间编辑器内容发生变化，窗口保持打开。请重新确认关闭。");
                    cx.notify();
                    return;
                }
                let ids: Vec<_> = view.sessions.iter().map(|session| session.id).collect();
                for id in ids {
                    view.disconnect(id, cx);
                }
                view.record_window_close(window, cx);
                window.remove_window();
            });
        }));
    }

    fn save_drafts_and_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.closing_drafts = true;
        let view = cx.weak_entity();
        self.editor.update(cx, |editor, cx| {
            editor.save_dirty_drafts(window, cx, move |result, window, cx| {
                let handle = window.window_handle();
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, cx| {
                        let _ = view.update(cx, |view, cx| {
                            view.closing_drafts = false;
                            match result {
                                Ok(_) => {
                                    let approved = view.editor.read(cx).close_documents(cx);
                                    view.close_after_editor(approved, window, cx);
                                }
                                Err(error) => {
                                    view.editor.update(cx, |editor, cx| editor.show(window, cx));
                                    let dismiss = window.prompt(
                                        PromptLevel::Warning,
                                        "无法保存草稿，窗口保持打开",
                                        Some(&error),
                                        &["返回编辑器"],
                                        cx,
                                    );
                                    cx.spawn(async move |_, _| {
                                        let _ = dismiss.await;
                                    })
                                    .detach();
                                }
                            }
                            cx.notify();
                        });
                    });
                });
            })
        });
    }
}
