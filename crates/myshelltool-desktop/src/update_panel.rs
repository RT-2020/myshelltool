mod surface;

use std::{sync::Arc, time::Instant};

use gpui_kit::component::{WindowExt, dialog::DialogId};
use gpui_kit::{
    AnyWindowHandle, Context, EventEmitter, ParentElement, PromptButton, PromptLevel, Styled, Task,
    Window, px,
};
use tokio::{runtime::Handle, sync::watch};

use crate::markdown_preview::{self, Document};
use crate::update::{
    CheckResult, InstallationStatus, Release, StagedInstaller, Unavailable, UpdateError,
    UpdateService,
};

#[derive(Clone)]
pub enum UpdatePanelEvent {
    InstallRequested {
        installer: Arc<StagedInstaller>,
        window: AnyWindowHandle,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Checking,
    Current,
    Available,
    Downloading,
    Ready,
    CheckFailed(UpdateError),
    DownloadFailed(UpdateError),
}

pub struct UpdatePanel {
    runtime: Handle,
    service: Result<UpdateService, Unavailable>,
    dialog: Option<(AnyWindowHandle, DialogId)>,
    phase: Phase,
    release: Option<ReleaseDetails>,
    current_notes: Document,
    release_notes_expanded: bool,
    staged: Option<Arc<StagedInstaller>>,
    work: Option<Task<()>>,
    checking_on_start: bool,
    last_checked: Option<Instant>,
    progress: u8,
    confirmation: Option<Task<()>>,
    install_notice: Option<String>,
}

struct ReleaseDetails {
    release: Release,
    notes: Document,
    summary: Vec<String>,
}

impl ReleaseDetails {
    fn new(release: Release) -> Self {
        let notes = markdown_preview::parse(release.notes());
        let summary = notes.summary_lines();
        Self {
            release,
            notes,
            summary,
        }
    }
}

impl EventEmitter<UpdatePanelEvent> for UpdatePanel {}

impl UpdatePanel {
    pub fn new(
        runtime: Handle,
        installation: InstallationStatus,
        isolated: bool,
        _: &mut Context<Self>,
    ) -> Self {
        Self {
            runtime,
            service: UpdateService::for_installation(installation, isolated),
            dialog: None,
            phase: Phase::Idle,
            release: None,
            current_notes: markdown_preview::parse(
                crate::update::build_notes().unwrap_or_default(),
            ),
            release_notes_expanded: false,
            staged: None,
            work: None,
            checking_on_start: true,
            last_checked: None,
            progress: 0,
            confirmation: None,
            install_notice: None,
        }
    }

    pub fn start_silent_check(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.checking_on_start) && self.phase == Phase::Idle {
            self.check(cx);
        }
    }

    pub fn has_available_update(&self) -> bool {
        matches!(
            self.phase,
            Phase::Available | Phase::Downloading | Phase::Ready | Phase::DownloadFailed(_)
        )
    }

    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn show_update_notes_fixture(&mut self, notes: &str, cx: &mut Context<Self>) {
        assert!(matches!(self.service, Err(Unavailable::Isolated)));
        self.release = Some(ReleaseDetails::new(Release::for_display_test(notes)));
        self.release_notes_expanded = false;
        self.phase = Phase::Available;
        cx.notify();
    }

    pub fn report_install_blocked(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.install_notice = Some(message.into());
        cx.notify();
    }

    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((shown, _)) = self.dialog {
            if shown
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
            {
                return;
            }
            self.dialog = None;
        }
        let handle = window.window_handle();
        let panel = cx.entity();
        let weak = panel.downgrade();
        let id = window.open_dialog(cx, move |dialog, window, cx| {
            let weak = weak.clone();
            crate::dialog_style::workbench_dialog(
                dialog,
                (window.viewport_size().width - px(80.)).min(px(680.)),
                crate::theme::WorkspaceTheme::read(cx),
            )
            .h(px(580.))
            .title("关于与更新")
            .overlay_closable(false)
            .on_close(move |_, _, cx| {
                let _ = weak.update(cx, |panel, cx| {
                    panel.dialog = None;
                    cx.notify();
                });
            })
            .child(panel.clone())
        });
        self.dialog = Some((handle, id));
        cx.notify();
    }

    fn hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, id)) = self.dialog.take() {
            window.close_dialog_by_id(id, cx);
        }
        cx.notify();
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        let Ok(service) = self.service.clone() else {
            return;
        };
        if self.work.is_some() || self.confirmation.is_some() {
            return;
        }
        self.release = None;
        self.release_notes_expanded = false;
        self.staged = None;
        self.install_notice = None;
        self.progress = 0;
        self.phase = Phase::Checking;
        let task = self.runtime.spawn(async move { service.check().await });
        self.work = Some(cx.spawn(async move |panel, cx| {
            let result = task.await.unwrap_or(Err(UpdateError::Network));
            let _ = panel.update(cx, |panel, cx| {
                panel.work = None;
                panel.last_checked = Some(Instant::now());
                panel.phase = match result {
                    Ok(CheckResult::Current) => Phase::Current,
                    Ok(CheckResult::Available(release)) => {
                        panel.release = Some(ReleaseDetails::new(release));
                        Phase::Available
                    }
                    Err(error) => Phase::CheckFailed(error),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn download(&mut self, cx: &mut Context<Self>) {
        let (Ok(service), Some(details)) = (self.service.clone(), self.release.as_ref()) else {
            return;
        };
        if self.work.is_some()
            || self.confirmation.is_some()
            || !matches!(self.phase, Phase::Available | Phase::DownloadFailed(_))
        {
            return;
        }
        let release = details.release.clone();
        self.phase = Phase::Downloading;
        self.install_notice = None;
        self.progress = 0;
        let (progress, mut observe) = watch::channel(0);
        let mut work = tokio_util::task::AbortOnDropHandle::new(self.runtime.spawn(async move {
            service
                .download(release, move |bytes, total| {
                    let next = ((bytes.saturating_mul(100) / total.max(1)).min(100)) as u8;
                    progress.send_if_modified(|current| {
                        if *current == next {
                            return false;
                        }
                        *current = next;
                        true
                    });
                })
                .await
        }));
        self.work = Some(cx.spawn(async move |panel, cx| {
            let result = loop {
                tokio::select! {
                    biased;
                    result = &mut work => break result.unwrap_or(Err(UpdateError::Storage)),
                    Ok(()) = observe.changed() => {
                        let progress = *observe.borrow_and_update();
                        let _ = panel.update(cx, |panel, cx| {
                            panel.progress = progress;
                            cx.notify();
                        });
                    }
                }
            };
            let _ = panel.update(cx, |panel, cx| {
                panel.work = None;
                panel.phase = match result {
                    Ok(staged) => {
                        panel.staged = Some(Arc::new(staged));
                        panel.progress = 100;
                        Phase::Ready
                    }
                    Err(error) => Phase::DownloadFailed(error),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn request_install(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(staged) = self
            .staged
            .clone()
            .filter(|_| self.phase == Phase::Ready && self.confirmation.is_none())
        else {
            return;
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            "关闭当前应用并打开原生安装程序？",
            Some("开始安装前需要结束活动会话和文件操作并保存编辑。安装程序会另行显示安装页面。"),
            &[
                PromptButton::Cancel("暂不安装".into()),
                PromptButton::Other("退出并打开安装程序".into()),
            ],
            cx,
        );
        self.confirmation = Some(cx.spawn_in(window, async move |panel, cx| {
            let confirmed = matches!(answer.await, Ok(1));
            let _ = panel.update_in(cx, |panel, window, cx| {
                panel.confirmation = None;
                if let Some(installer) =
                    confirmed_installer(confirmed, panel.phase, panel.staged.as_ref(), staged)
                {
                    panel.install_notice = None;
                    cx.emit(UpdatePanelEvent::InstallRequested {
                        installer,
                        window: window.window_handle(),
                    });
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

fn confirmed_installer<T>(
    confirmed: bool,
    phase: Phase,
    current: Option<&Arc<T>>,
    reviewed: Arc<T>,
) -> Option<Arc<T>> {
    (confirmed
        && phase == Phase::Ready
        && current.is_some_and(|current| Arc::ptr_eq(current, &reviewed)))
    .then_some(reviewed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_install_event_without_confirmation_of_the_same_staged_file_in_ready_state() {
        let reviewed = Arc::new("synthetic release");
        let replacement = Arc::new("synthetic release");
        let requests = std::cell::Cell::new(0);
        let simulate = |confirmed, phase, actual| {
            if confirmed_installer(confirmed, phase, actual, reviewed.clone()).is_some() {
                requests.set(requests.get() + 1);
            }
        };
        simulate(false, Phase::Ready, Some(&reviewed));
        simulate(true, Phase::Available, Some(&reviewed));
        simulate(true, Phase::Ready, Some(&replacement));
        simulate(true, Phase::Ready, None);
        assert_eq!(requests.get(), 0);
        simulate(true, Phase::Ready, Some(&reviewed));
        assert_eq!(requests.get(), 1);
    }
}
