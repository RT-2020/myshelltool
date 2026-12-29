mod review_surface;
mod surface;

use std::{
    cell::Cell,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::component::{WindowExt, dialog::DialogId, input::InputState};
use gpui_kit::{
    App, AppContext, ClipboardItem, Context, Entity, EventEmitter, ParentElement, PromptButton,
    PromptLevel, SharedString, Styled, Task, Window, div, px,
};
use tokio::runtime::Handle;
use tokio_util::task::AbortOnDropHandle;
use zeroize::Zeroizing;

use crate::sync::{
    BackupItem, Change, ChangeResult, DeviceCode, DevicePoll, GeneratedRecoveryPassword, GitHub,
    HistoryItem, MasterPassword, RemoteStatus, Review, SyncService, SyncStatus,
};
use crate::{
    dialog_style::{dialog_body, workbench_dialog},
    theme::WorkspaceTheme,
};

const AUTO_INTERVAL: Duration = Duration::from_secs(30);
const REVIEW_INTERVAL: Duration = Duration::from_secs(2);

pub enum SyncPanelEvent {
    AssetsChanged,
}

struct Pending {
    review: Review,
    password: Option<MasterPassword>,
    new_password: Option<MasterPassword>,
    generated: Option<GeneratedRecoveryPassword>,
    navigation: review_surface::ReviewNavigation,
}

pub struct SyncPanel {
    runtime: Handle,
    profile: Option<PathBuf>,
    service: Result<SyncService, String>,
    dialog: Option<DialogId>,
    embedded: bool,
    status: Option<SyncStatus>,
    binding: Option<String>,
    remote: Option<Result<RemoteStatus, String>>,
    notice: Option<(String, bool)>,
    busy: bool,
    automatic_running: bool,
    management_confirming: bool,
    recovery_guide: bool,
    pat: Entity<InputState>,
    master: Entity<InputState>,
    new_master: Entity<InputState>,
    generated: Option<(Change, GeneratedRecoveryPassword)>,
    gist: Entity<InputState>,
    review_filter: Entity<InputState>,
    _review_filter: gpui_kit::Subscription,
    backups: Vec<BackupItem>,
    history: Vec<HistoryItem>,
    pending: Option<Pending>,
    device: Option<(String, &'static str)>,
    device_task: Option<Task<()>>,
    _auto: Option<Task<()>>,
    _reviews: Option<Task<()>>,
}

impl EventEmitter<SyncPanelEvent> for SyncPanel {}

impl SyncPanel {
    #[cfg(feature = "test-support")]
    pub fn show_synthetic_history_for_test(
        &mut self,
        local: &myshelltool_core::ConnectionAssetStore,
        backup: &myshelltool_core::ConnectionAssetStore,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.service.is_ok() {
            return Err("合成审阅只能显示于禁网的测试面板。".into());
        }
        let review = Review::synthetic_history(local, backup)?;
        self.review_filter
            .update(cx, |filter, cx| filter.set_value("", window, cx));
        let navigation = review_surface::ReviewNavigation::new(&review.details);
        self.pending = Some(Pending {
            review,
            password: None,
            new_password: None,
            generated: None,
            navigation,
        });
        cx.notify();
        Ok(())
    }

    pub fn new(
        runtime: Handle,
        profile: Option<PathBuf>,
        network_allowed: bool,
        auto_allowed: bool,
        auto_blocked: impl Fn(&App) -> bool + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let service = if network_allowed {
            profile
                .clone()
                .ok_or_else(|| "无法确定原生客户端的配置目录。".to_owned())
                .and_then(|profile| SyncService::new(profile, Arc::new(GitHub)))
        } else {
            Err("当前为隔离测试环境，GitHub 同步已禁用。".into())
        };
        let _auto = service
            .as_ref()
            .ok()
            .filter(|_| auto_allowed)
            .cloned()
            .map(|service| {
                let runtime = runtime.clone();
                let timer = cx.background_executor().clone();
                cx.spawn(async move |panel, cx| {
                    loop {
                        timer.timer(AUTO_INTERVAL).await;
                        let control = panel.update(cx, |panel, cx| {
                            let busy = panel.blocks_automatic_sync() || auto_blocked(cx);
                            if !busy {
                                panel.automatic_running = true;
                                cx.notify();
                            }
                            busy
                        });
                        let Ok(busy) = control else {
                            return;
                        };
                        if busy {
                            service.reset_background_observation();
                            continue;
                        }
                        let service = service.clone();
                        let task = runtime.spawn(async move {
                            let result = service.auto_tick().await;
                            let status = (!matches!(result, Ok(false)))
                                .then(|| service.status().ok())
                                .flatten();
                            (result, status)
                        });
                        let result = task.await;
                        let _ = panel.update(cx, |panel, cx| {
                            panel.automatic_running = false;
                            match result {
                                Ok((Ok(false), _)) => cx.notify(),
                                Ok((remaining, status)) => {
                                    if status.is_some() {
                                        panel.status = status;
                                    }
                                    panel.remote = None;
                                    match remaining {
                                        Ok(_) => {
                                            panel.message("自动同步已提交加密备份。", false, cx)
                                        }
                                        Err(error) => panel.message(
                                            format!("本轮自动同步未完成。{error}"),
                                            true,
                                            cx,
                                        ),
                                    }
                                }
                                Err(_) => {
                                    panel.message("自动同步任务中断，请重新检查设置。", true, cx)
                                }
                            }
                        });
                    }
                })
            });
        let _reviews = service.as_ref().ok().cloned().map(|service| {
            let runtime = runtime.clone();
            let timer = cx.background_executor().clone();
            cx.spawn(async move |panel, cx| {
                loop {
                    timer.timer(REVIEW_INTERVAL).await;
                    let Ok(review) = panel.update(cx, |panel, _| {
                        panel.pending.as_ref().map(|pending| pending.review.clone())
                    }) else {
                        return;
                    };
                    let Some(review) = review else { continue };
                    let service = service.clone();
                    let reviewed = review.clone();
                    let check = runtime
                        .spawn_blocking(move || service.review_is_current(&reviewed))
                        .await;
                    if !matches!(check, Ok(Ok(true))) {
                        let _ =
                            panel.update(cx, |panel, cx| {
                                if panel.pending.as_ref().is_some_and(|pending| {
                                    pending.review.same_confirmation(&review)
                                }) {
                                    panel.pending = None;
                                    panel.remote = None;
                                    panel.message(
                                        "无法继续确认该审阅。资产、备份绑定、授权可能变化，或审阅已经过期。请重新审阅。",
                                        true,
                                        cx,
                                    );
                                }
                            });
                    }
                }
            })
        });
        let pat = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("GitHub PAT")
        });
        let master = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("备份主密码")
        });
        let new_master = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("新的备份主密码")
        });
        let gist = cx.new(|cx| InputState::new(window, cx).placeholder("Gist ID"));
        let review_filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("按安全显示名或变化筛选"));
        let _review_filter = cx.subscribe(
            &review_filter,
            |panel, input, event: &gpui_kit::component::input::InputEvent, cx| {
                if matches!(event, gpui_kit::component::input::InputEvent::Change)
                    && let Some(pending) = &mut panel.pending
                {
                    pending
                        .navigation
                        .query(&input.read(cx).value(), &pending.review.details);
                    cx.notify();
                }
            },
        );
        Self {
            runtime,
            profile,
            service,
            dialog: None,
            embedded: false,
            status: None,
            binding: None,
            remote: None,
            notice: None,
            busy: false,
            automatic_running: false,
            management_confirming: false,
            recovery_guide: false,
            pat,
            master,
            new_master,
            generated: None,
            gist,
            review_filter,
            _review_filter,
            backups: Vec::new(),
            history: Vec::new(),
            pending: None,
            device: None,
            device_task: None,
            _auto,
            _reviews,
        }
    }

    pub fn blocks_automatic_sync(&self) -> bool {
        self.has_sync_operation_in_progress()
            || self.management_confirming
            || self.pending.is_some()
            || self.device_task.is_some()
    }

    pub fn has_sync_operation_in_progress(&self) -> bool {
        self.busy || self.automatic_running
    }

    pub fn is_embedded(&self) -> bool {
        self.embedded
    }

    pub fn show_embedded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() || self.embedded {
            return;
        }
        self.embedded = true;
        self.refresh_view(window, cx);
        cx.notify();
    }

    pub fn hide_embedded(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.embedded {
            return true;
        }
        if !self.clear_view(window, cx) {
            return false;
        }
        self.embedded = false;
        cx.notify();
        true
    }

    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() || self.embedded {
            return;
        }
        let panel = cx.entity();
        let id = Rc::new(Cell::new(None));
        let shown = id.clone();
        let dialog_id = window.open_dialog(cx, move |dialog, _, cx| {
            let state = panel.read(cx);
            // A closing dialog can still be in the render tree during its exit animation.
            let visible = !state.embedded
                && state
                    .dialog
                    .is_none_or(|active| Some(active) == shown.get());
            let theme = WorkspaceTheme::read(cx);
            workbench_dialog(dialog, px(690.), theme)
                .h(px(650.))
                .title("GitHub Gist 同步")
                .keyboard(false)
                .close_button(false)
                .children(visible.then(|| dialog_body(theme).child(panel.clone())))
        });
        id.set(Some(dialog_id));
        self.dialog = Some(dialog_id);
        self.refresh_view(window, cx);
    }

    fn refresh_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.binding = self
            .profile
            .clone()
            .and_then(|root| SyncService::bound_backup_id(root).ok().flatten());
        self.load_status(window, cx);
    }

    fn hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.dialog else {
            return;
        };
        if self.clear_view(window, cx) {
            self.dialog = None;
            window.close_dialog_by_id(dialog, cx);
        }
    }

    fn clear_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.has_sync_operation_in_progress() || self.management_confirming {
            return false;
        }
        self.cancel_device(cx);
        self.pending = None;
        self.generated = None;
        self.remote = None;
        self.recovery_guide = false;
        self.binding = None;
        for input in [&self.pat, &self.master, &self.new_master] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        true
    }

    fn message(&mut self, text: impl Into<String>, error: bool, cx: &mut Context<Self>) {
        self.notice = Some((text.into(), error));
        cx.notify();
    }

    fn copy_bound_gist_id(&mut self, cx: &mut Context<Self>) {
        if self.blocks_automatic_sync() {
            return;
        }
        let result = self
            .profile
            .clone()
            .ok_or("无法确定本机同步目录。".to_owned())
            .and_then(SyncService::bound_backup_id);
        self.binding = result.as_ref().ok().and_then(Clone::clone);
        if self
            .status
            .as_ref()
            .is_some_and(|status| status.gist_id != self.binding)
        {
            self.status = None;
            self.remote = None;
        }
        match result {
            Ok(Some(id)) => {
                cx.write_to_clipboard(ClipboardItem::new_string(id));
                self.message("已复制备份 Gist ID。复制内容只有 ID。", false, cx);
            }
            Ok(None) => self.message("当前没有绑定的备份，未复制。", true, cx),
            Err(_) => self.message("无法核对当前备份绑定，未复制。", true, cx),
        }
    }

    fn perform<T, F>(
        &mut self,
        service: SyncService,
        work: impl FnOnce(SyncService) -> F,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        T: Send + 'static,
        F: std::future::Future<Output = Result<T, String>> + Send + 'static,
    {
        if self.busy || self.automatic_running || self.management_confirming {
            return;
        }
        self.busy = true;
        self.notice = None;
        let refresh = service.clone();
        let runtime = self.runtime.clone();
        let task = runtime.spawn(work(service));
        cx.spawn_in(window, async move |panel, cx| {
            let result = task
                .await
                .unwrap_or_else(|_| Err("同步任务已中断，请先核对远端状态。".into()));
            let status = if result.is_err() {
                runtime
                    .spawn_blocking(move || refresh.status())
                    .await
                    .ok()
                    .and_then(Result::ok)
            } else {
                None
            };
            let _ = panel.update_in(cx, |panel, window, cx| {
                panel.busy = false;
                match result {
                    Ok(value) => done(panel, value, window, cx),
                    Err(error) => {
                        panel.status = status;
                        panel.remote = None;
                        panel.message(error, true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn load_status(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(service) = self.service.clone() else {
            return;
        };
        self.perform(
            service,
            |service| async move {
                let status = service.status()?;
                let remote = if status.connected_account.is_some() && status.gist_id.is_some() {
                    Some(service.check().await)
                } else {
                    None
                };
                Ok((status, remote))
            },
            |panel, (status, remote), _, _| {
                panel.status = Some(status);
                panel.remote = remote;
            },
            window,
            cx,
        );
    }

    fn read_secret(
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<MasterPassword> {
        let value = Zeroizing::new(input.read(cx).value().to_string());
        input.update(cx, |input, cx| input.set_value("", window, cx));
        (!value.trim().is_empty()).then_some(value)
    }

    fn login_pat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(service) = self.service.clone() else {
            return;
        };
        let Some(token) = Self::read_secret(&self.pat, window, cx) else {
            self.message("请输入 GitHub PAT。", true, cx);
            return;
        };
        self.cancel_device(cx);
        self.perform(
            service,
            move |service| async move {
                service.login_pat(token).await?;
                service.status()
            },
            |panel, status, _, cx| {
                panel.status = Some(status);
                panel.message("已验证并保存 GitHub 授权。", false, cx);
            },
            window,
            cx,
        );
    }

    fn discover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(service) = self.service.clone() else {
            return;
        };
        self.perform(
            service,
            |service| async move { service.discover().await },
            |panel, backups, _, cx| {
                panel.message(format!("找到 {} 份私有备份。", backups.len()), false, cx);
                panel.backups = backups;
            },
            window,
            cx,
        );
    }

    fn history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(service) = self.service.clone() else {
            return;
        };
        self.perform(
            service,
            |service| async move { service.history().await },
            |panel, history, _, _| panel.history = history,
            window,
            cx,
        );
    }

    fn inspect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(service) = self.service.clone() else {
            return;
        };
        self.perform(
            service,
            |service| async move { Ok(service.check().await) },
            |panel, remote, _, _| panel.remote = Some(remote),
            window,
            cx,
        );
    }

    fn request(
        &mut self,
        action: Change,
        explicit_id: Option<String>,
        history: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(service) = self.service.clone() else {
            return;
        };
        let mut password = Self::read_secret(&self.master, window, cx);
        let mut new_password = (action == Change::ChangePassword)
            .then(|| Self::read_secret(&self.new_master, window, cx))
            .flatten();
        let generated = self.generated.take().and_then(|(intended, generated)| {
            let slot = match action {
                Change::Create if intended == action => &mut password,
                Change::ChangePassword if intended == action => &mut new_password,
                _ => return None,
            };
            if slot.is_some() {
                return None;
            }
            *slot = Some(generated.master_password());
            Some(generated)
        });
        if action == Change::ChangePassword && new_password.is_none() {
            self.message("请输入新的备份主密码。", true, cx);
            return;
        }
        let id = explicit_id.or_else(|| {
            matches!(action, Change::Pull | Change::ChooseRemote)
                .then(|| self.gist.read(cx).value().trim().to_owned())
                .filter(|value| !value.is_empty())
        });
        let for_review = password.clone();
        self.pending = None;
        self.perform(
            service,
            move |service| async move { service.review(action, id, history, for_review).await },
            move |panel, review, window, cx| {
                panel.review_filter.update(cx, |filter, cx| {
                    filter.set_value("", window, cx);
                });
                let navigation = review_surface::ReviewNavigation::new(&review.details);
                panel.pending = Some(Pending {
                    review,
                    password,
                    new_password,
                    generated,
                    navigation,
                });
                cx.notify();
            },
            window,
            cx,
        );
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Ok(service), Some(pending)) = (self.service.clone(), self.pending.take()) else {
            return;
        };
        self.remote = None;
        self.perform(
            service,
            move |service| async move {
                let result = service
                    .apply_with_recovery(
                        pending.review,
                        pending.password,
                        pending.new_password,
                        pending.generated,
                    )
                    .await?;
                // A successful restore must refresh the asset UI even if the status panel fails later.
                Ok((result, service.status()))
            },
            |panel, (result, status), _, cx| {
                panel.remote = None;
                let message = match result {
                    ChangeResult::UpdatedRemote => "已确认加密备份的云端修订。",
                    ChangeResult::RestoredLocal => {
                        cx.emit(SyncPanelEvent::AssetsChanged);
                        "恢复已写入原生资产和凭据文件。若工作区提示刷新失败，请重新加载资产。"
                    }
                };
                match status {
                    Ok(status) => {
                        panel.status = Some(status);
                        panel.message(message, false, cx);
                    }
                    Err(error) => {
                        panel.message(format!("{message}状态读取失败：{error}"), true, cx)
                    }
                }
            },
            window,
            cx,
        );
    }

    fn generate_recovery(&mut self, action: Change, window: &mut Window, cx: &mut Context<Self>) {
        let input = if action == Change::Create {
            &self.master
        } else {
            &self.new_master
        };
        input.update(cx, |input, cx| input.set_value("", window, cx));
        self.generated = Some((action, GeneratedRecoveryPassword::generate()));
        cx.notify();
    }

    fn copy_generated_recovery(&self, cx: &mut Context<Self>) {
        let password = self
            .generated
            .as_ref()
            .map(|(_, password)| password)
            .or_else(|| self.pending.as_ref()?.generated.as_ref());
        if let Some(password) = password {
            cx.write_to_clipboard(ClipboardItem::new_string(password.as_str().to_owned()));
        }
    }

    fn reveal_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(service) = self.service.clone() else {
            return;
        };
        self.perform(
            service,
            |service| async move {
                let password = service.reveal_recovery_password().await?;
                Ok((password, service.status().ok()))
            },
            |panel, (password, status), window, cx| {
                if status.is_some() {
                    panel.status = status;
                }
                let Some(password) = password else {
                    panel.message(
                        "没有能打开当前备份的本机恢复密码。手动输入的密码不会保存。",
                        false,
                        cx,
                    );
                    return;
                };
                window.open_dialog(cx, move |dialog, _, cx| {
                    use crate::theme::pointer_button;
                    use gpui_kit::component::Sizable;
                    let value: SharedString = password.as_str().to_owned().into();
                    let copy = value.clone();
                    workbench_dialog(dialog, px(470.), WorkspaceTheme::read(cx))
                        .title("当前备份的恢复密码")
                        .child(
                            dialog_body(WorkspaceTheme::read(cx))
                                .child("已验证该密码可以打开当前云端备份。请妥善保管。")
                                .child(div().font_family(crate::theme::MONO_FONT).child(value))
                                .child(
                                    pointer_button("sync-copy-recovery")
                                        .small()
                                        .label("复制密码")
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy.to_string(),
                                            ))
                                        }),
                                ),
                        )
                });
            },
            window,
            cx,
        );
    }

    fn clear_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Ok(service), Some(stamp)) = (
            self.service.clone(),
            self.status
                .as_ref()
                .and_then(|status| status.recovery_stamp.clone()),
        ) else {
            return;
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            "清除本机保存的恢复密码？",
            Some("云端加密备份和自动同步设置会保留。换机恢复仍需要原密码。"),
            &[
                PromptButton::Cancel("取消".into()),
                PromptButton::Other("清除本机密码".into()),
            ],
            cx,
        );
        cx.spawn_in(window, async move |panel, cx| {
            if matches!(answer.await, Ok(1)) {
                let _ = panel.update_in(cx, |panel, window, cx| {
                    panel.perform(
                        service,
                        move |service| async move {
                            service.clear_recovery_password(&stamp)?;
                            service.status()
                        },
                        |panel, status, _, cx| {
                            panel.status = Some(status);
                            panel.message("本机恢复密码已清除。", false, cx);
                        },
                        window,
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    fn manage(&mut self, action: Management, window: &mut Window, cx: &mut Context<Self>) {
        if self.service.is_err() || self.management_confirming {
            return;
        }
        let password = matches!(action, Management::EnableAuto)
            .then(|| Self::read_secret(&self.master, window, cx))
            .flatten();
        if matches!(action, Management::EnableAuto) && password.is_none() {
            self.message("启用本机免密需输入主密码。", true, cx);
            return;
        }
        let background_confirmation = match action {
            Management::Background(true) => {
                let Some(approval) = self
                    .status
                    .as_ref()
                    .and_then(|status| status.background_confirmation.clone())
                else {
                    self.message("请先核对备份绑定与免密状态，再启用自动推送。", true, cx);
                    return;
                };
                Some(approval)
            }
            _ => None,
        };
        if matches!(
            action,
            Management::Logout | Management::Unbind | Management::Background(true)
        ) {
            self.management_confirming = true;
            cx.notify();
            let text = if matches!(action, Management::Logout) {
                "退出本机 GitHub 授权？"
            } else if matches!(action, Management::Background(true)) {
                "允许本机在后台自动推送？"
            } else if self
                .status
                .as_ref()
                .is_some_and(|status| status.gist_id.is_some())
            {
                "解除本机备份绑定？"
            } else {
                "确认检查备份列表并重置本机创建状态？"
            };
            let result = window.prompt(
                gpui_kit::PromptLevel::Warning,
                text,
                Some(if matches!(action, Management::Background(true)) {
                    "即使不打开同步面板，应用启动后也会检查稳定的本机变更，并按已确认的云端修订推送。同步范围沿用当前设置。"
                } else {
                    "云端备份与本机资产都会保留。"
                }),
                &[
                    gpui_kit::PromptButton::Cancel("取消".into()),
                    gpui_kit::PromptButton::Other("确认".into()),
                ],
                cx,
            );
            cx.spawn_in(window, async move |panel, cx| {
                let confirmed = matches!(result.await, Ok(1));
                let _ = panel.update_in(cx, |panel, window, cx| {
                    panel.management_confirming = false;
                    if confirmed {
                        panel.apply_management(
                            action,
                            password,
                            background_confirmation,
                            window,
                            cx,
                        )
                    }
                    cx.notify();
                });
            })
            .detach();
        } else {
            self.apply_management(action, password, background_confirmation, window, cx);
        }
    }

    fn apply_management(
        &mut self,
        action: Management,
        password: Option<MasterPassword>,
        background_confirmation: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(service) = self.service.clone() else {
            return;
        };
        self.perform(
            service,
            move |service| async move {
                match action {
                    Management::Logout => service.logout()?,
                    Management::Unbind => service.unbind()?,
                    Management::EnableAuto | Management::DisableAuto => {
                        service.set_auto_sync(password).await?
                    }
                    Management::Credentials(enabled) => service.set_sync_credentials(enabled)?,
                    Management::Background(enabled) => {
                        service.set_background_sync(enabled, background_confirmation.as_deref())?
                    }
                }
                service.status()
            },
            |panel, status, _, cx| {
                panel.status = Some(status);
                panel.remote = None;
                panel.message("同步设置已保存。", false, cx);
            },
            window,
            cx,
        );
    }

    fn begin_device(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(service) = self.service.clone() else {
            return;
        };
        self.cancel_device(cx);
        self.perform(
            service.clone(),
            |service| async move { service.begin_device_login().await },
            move |panel, code, window, cx| panel.run_device(service, code, window, cx),
            window,
            cx,
        );
    }

    fn run_device(
        &mut self,
        service: SyncService,
        mut code: DeviceCode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.device = Some((code.user_code.clone(), code.verification_uri));
        let timer = cx.background_executor().clone();
        let runtime = self.runtime.clone();
        self.device_task = Some(cx.spawn_in(window, async move |panel, cx| {
            loop {
                timer
                    .timer(
                        code.interval
                            .min(code.expires_at.saturating_duration_since(Instant::now())),
                    )
                    .await;
                let service_for_poll = service.clone();
                let task = AbortOnDropHandle::new(runtime.spawn(async move {
                    let verdict = service_for_poll.poll_device_login(&mut code).await;
                    (verdict, code)
                }));
                let Ok((result, returned)) = task.await else {
                    return;
                };
                code = returned;
                let stop = panel.update_in(cx, |panel, window, cx| match result {
                    Ok(DevicePoll::Pending) => false,
                    Ok(DevicePoll::Retry(message)) => {
                        panel.message(message, false, cx);
                        false
                    }
                    Ok(DevicePoll::LoggedIn) => {
                        panel.device = None;
                        panel.load_status(window, cx);
                        true
                    }
                    Ok(DevicePoll::Ended(error)) | Err(error) => {
                        panel.device = None;
                        panel.message(error, true, cx);
                        true
                    }
                });
                if !matches!(stop, Ok(false)) {
                    return;
                }
            }
        }));
        cx.notify();
    }

    fn cancel_device(&mut self, cx: &mut Context<Self>) {
        self.device_task = None;
        self.device = None;
        cx.notify();
    }

    fn copy_device_code(&self, cx: &mut Context<Self>) {
        if let Some((code, _)) = &self.device {
            cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
        }
    }
}

#[derive(Clone, Copy)]
enum Management {
    Logout,
    Unbind,
    EnableAuto,
    DisableAuto,
    Credentials(bool),
    Background(bool),
}

fn relation_text(relation: myshelltool_core::sync::RemoteRelation) -> &'static str {
    use myshelltool_core::sync::RemoteRelation::*;
    match relation {
        Unknown => "云端基线尚未确认",
        Equal => "云端与记录一致",
        Newer => "云端有更新",
        Rewound => "云端版本回退",
        Diverged => "云端修订与记录分叉",
    }
}
