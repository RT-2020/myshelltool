use gpui_kit::{
    Context, InteractiveElement, ParentElement, StatefulInteractiveElement, Styled, Window,
    assets::IconName, component::WindowExt, div, px,
};
use myshelltool_desktop::{
    dialog_style::{dialog_body, workbench_dialog},
    file_panel::{DownloadNotice, TransferOverview},
    theme::WorkspaceTheme,
};

use super::{
    Workbench,
    controls::{icon, quiet},
};

impl Workbench {
    pub(super) fn note_download_completion(&mut self, session: usize, notice: DownloadNotice) {
        self.download_notices
            .retain(|(id, _)| self.sessions.iter().any(|session| session.id == *id));
        if notice.count == 0 {
            return;
        }
        if self.download_notices.len() == 8 {
            self.download_notices.pop_front();
        }
        self.download_notices.push_back((session, notice));
    }

    pub(super) fn download_completion_notice(
        &self,
        cx: &Context<Self>,
    ) -> Option<impl gpui_kit::IntoElement> {
        let (index, (id, notice)) = self
            .download_notices
            .iter()
            .cloned()
            .enumerate()
            .find(|(_, (id, _))| self.sessions.iter().any(|session| session.id == *id))?;
        let theme = WorkspaceTheme::read(cx);
        let label = if notice.can_reveal() {
            "在文件夹中显示下载文件".to_owned()
        } else {
            format!("已下载 {} 个文件", notice.count)
        };
        let dismiss_notice = notice.clone();
        Some(
            div()
                .id("download-completion-notice")
                .flex()
                .items_center()
                .gap_1()
                .child(
                    quiet("open-completed-downloads", theme.success, cx)
                        .h(px(22.))
                        .label(label)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            if view.download_notices.get(index).is_none_or(|entry| {
                                entry.0 != id || entry.1.sequence != notice.sequence
                            }) {
                                return;
                            }
                            if let (Some(transfer_id), Some(expected)) =
                                (notice.transfer_id, notice.reveal_version())
                                && let Some(session) =
                                    view.sessions.iter_mut().find(|session| session.id == id)
                            {
                                session.files.update(cx, |files, cx| {
                                    files.reveal_completed_download(
                                        transfer_id,
                                        expected,
                                        window,
                                        cx,
                                    )
                                });
                            }
                            view.download_notices.remove(index);
                            view.reveal_session_queue(id, window, cx);
                        })),
                )
                .child(
                    quiet("dismiss-completed-downloads", theme.muted, cx)
                        .h(px(22.))
                        .label("×")
                        .accessibility_label("关闭下载提醒")
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if view.download_notices.get(index).is_some_and(|entry| {
                                entry.0 == id && entry.1.sequence == dismiss_notice.sequence
                            }) {
                                view.download_notices.remove(index);
                                cx.notify();
                            }
                        })),
                ),
        )
    }

    pub(super) fn transfer_queue_button(
        &self,
        cx: &Context<Self>,
    ) -> Option<gpui_kit::component::button::Button> {
        let mut total = TransferOverview::default();
        for session in &self.sessions {
            let current = session.files.read(cx).transfer_overview();
            total.pending += current.pending;
            total.running += current.running;
            total.attention += current.attention;
            total.finished += current.finished;
        }
        if total.total() == 0 {
            return None;
        }
        let status = format!("传输 {}", total.total());
        let label = format!(
            "打开本窗口传输队列，{} 个排队，{} 个进行中，{} 个待处理，{} 个已结束",
            total.pending, total.running, total.attention, total.finished
        );
        let theme = WorkspaceTheme::read(cx);
        Some(
            quiet(
                "workbench-transfer-queue",
                if total.attention == 0 {
                    theme.muted
                } else {
                    theme.warn
                },
                cx,
            )
            .h(px(22.))
            .icon(icon(IconName::ArrowRightLeft, 12., theme.muted))
            .label(status)
            .accessibility_label(label)
            .on_click(cx.listener(|view, _, window, cx| {
                view.open_workbench_transfer_queue(window, cx);
            })),
        )
    }

    fn open_workbench_transfer_queue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entries: Vec<_> = self
            .sessions
            .iter()
            .filter_map(|session| {
                let counts = session.files.read(cx).transfer_overview();
                (counts.total() > 0).then(|| (session.id, session.target.title(), counts))
            })
            .collect();
        if let [(id, _, _)] = entries.as_slice() {
            self.reveal_session_queue(*id, window, cx);
        } else if !entries.is_empty() {
            let owner = cx.weak_entity();
            window.open_dialog(cx, move |dialog, _, cx| {
                let theme = WorkspaceTheme::read(cx);
                workbench_dialog(dialog, px(580.), theme).title("本窗口传输队列").child(
                    dialog_body(theme).child(div().id("workbench-transfer-session-list").max_h(px(320.)).overflow_y_scroll().flex().flex_col().gap_2()
                        .children(entries.iter().map(|(id, target, counts)| {
                            let id = *id;
                            let owner = owner.clone();
                            let label = format!("{target} · 标签 {} · {} 个排队 / {} 个进行中 / {} 个待处理 / {} 个已结束",
                                id + 1, counts.pending, counts.running, counts.attention, counts.finished);
                            quiet(("open-session-queue", id), theme.text, cx).w_full().label(label)
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = owner.update(cx, |view, cx| view.reveal_session_queue(id, window, cx));
                                })
                        }))),
                )
            });
        }
    }

    fn reveal_session_queue(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.activate(id, window, cx);
        if let Some(session) = self.sessions.iter_mut().find(|session| session.id == id) {
            session.files_open = true;
            session.tunnels_open = false;
            session
                .files
                .update(cx, |files, cx| files.show_transfer_queue(cx));
            cx.notify();
        }
    }
}
