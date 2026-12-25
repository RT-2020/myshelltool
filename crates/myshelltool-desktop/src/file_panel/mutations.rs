use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui_kit::component::{
    WindowExt,
    button::ButtonVariants,
    input::{Input, InputState},
};
use gpui_kit::{
    App, AppContext, Context, ParentElement, PromptButton, PromptLevel, Styled, Window, div, px,
};

use crate::{
    dialog_style::{dialog_body, dialog_footer, dialog_path, workbench_dialog},
    files::{
        EntryKind, FileClient, FileEntry, FileError, LocalRecycle, RemoteRecycle,
        create_local_below, join_local_path, join_remote_path, recycle_local, rename_local,
        restore_local,
    },
    theme::{WorkspaceTheme, pointer_button},
};

use super::FilePanel;

#[derive(Clone)]
enum Location {
    Local { root: PathBuf },
    Remote { client: FileClient },
}

pub(super) enum RecycleItem {
    Local {
        root: PathBuf,
        receipt: Arc<LocalRecycle>,
    },
    Remote {
        receipt: Arc<RemoteRecycle>,
    },
}

impl RecycleItem {
    pub fn is_local(&self) -> bool {
        matches!(self, Self::Local { .. })
    }

    fn path(&self) -> String {
        match self {
            Self::Local { receipt, .. } => receipt.path().to_string_lossy().into_owned(),
            Self::Remote { receipt } => receipt.path().to_owned(),
        }
    }
}

impl FilePanel {
    pub fn register_mcp_remote_recycle(
        &mut self,
        receipt: Arc<RemoteRecycle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.client.is_none() || self.connection_generation == 0 {
            return false;
        }
        let parent = receipt
            .path()
            .rsplit_once('/')
            .map(|(dir, _)| if dir.is_empty() { "/" } else { dir });
        let should_refresh = parent.is_some() && self.current_path() == parent;
        self.recovered.push(RecycleItem::Remote { receipt });
        self.mutation_info("MCP 回收项已加入当前文件面板，可从回收项恢复。".into(), cx);
        if should_refresh {
            self.refresh(window, cx);
        }
        cx.notify();
        true
    }

    pub(super) fn can_change_permissions(&self) -> bool {
        self.selected_mutation(false).is_some_and(|(_, entry)| {
            entry.kind == EntryKind::File
                && entry.permissions.is_some_and(|mode| mode <= 0o777)
                && entry.modified.is_some()
        })
    }

    pub(super) fn request_permissions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_change_permissions() {
            return;
        }
        let Some((Location::Remote { client }, entry)) = self.selected_mutation(false) else {
            return;
        };
        let Some(original) = entry.permissions else {
            return;
        };
        let prefilled = format!("{original:04o}");
        let field = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(prefilled)
                .placeholder("0640")
        });
        let owner = cx.weak_entity();
        let generation = (self.connection_generation, self.directory_generation);
        show_name_dialog(
            NameDialog {
                title: "调整远端文件权限",
                label: "新权限",
                action: "确定",
                description: "只支持普通文件与常规读、写、执行位。",
                path: entry.path.clone(),
            },
            &field,
            window,
            cx,
            move |text, window, cx| {
                let Ok(mode) = crate::files::parse_remote_permissions(text) else {
                    let _ = owner.update(cx, |panel, cx| {
                        panel.mutation_notice(
                            "请输入如 640 或 0755 的八进制权限，不能设置特殊位。".into(),
                            cx,
                        )
                    });
                    return false;
                };
                let client = client.clone();
                let entry = entry.clone();
                matches!(
                    owner.update(cx, |panel, cx| {
                        if generation != (panel.connection_generation, panel.directory_generation)
                            || panel.mutation_busy
                            || !panel
                                .selected_mutation(false)
                                .is_some_and(|(_, current)| current == entry)
                        {
                            return false;
                        }
                        panel.review_permissions(client, entry, mode, generation, window, cx);
                        true
                    }),
                    Ok(true)
                )
            },
        );
    }

    fn review_permissions(
        &mut self,
        client: FileClient,
        entry: FileEntry,
        mode: u32,
        generation: (u64, u64),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mutation_busy = true;
        let path = entry.path.clone();
        let task = tokio_util::task::AbortOnDropHandle::new(
            self.runtime
                .spawn(async move { client.review_remote_permissions(&entry, mode).await }),
        );
        cx.spawn_in(window, async move |owner, cx| {
            let result = task.await;
            let verified = match result {
                Ok(Ok(verified)) => verified,
                result => {
                    let _ = owner.update(cx, |panel, cx| {
                        panel.mutation_busy = false;
                        if generation == (panel.connection_generation, panel.directory_generation) {
                            let message = match result {
                                Ok(Err(error)) => format!("未修改权限。{error}"),
                                _ => "权限预检任务未完成。".into(),
                            };
                            panel.mutation_notice(message, cx);
                        }
                        cx.notify();
                    });
                    return;
                }
            };
            let confirmation = owner.update_in(cx, |panel, window, cx| {
                if generation != (panel.connection_generation, panel.directory_generation) {
                    panel.mutation_busy = false;
                    cx.notify();
                    return None;
                }
                let previous = verified.previous();
                let message = format!("远端路径 {path}\n权限 {previous:04o} → {mode:04o}\n依次对应拥有者、所属组与其他用户。组及其他用户的读写执行范围可能改变。");
                Some(window.prompt(
                    PromptLevel::Warning, "确认写入远端文件权限？", Some(&message),
                    &[PromptButton::Cancel("取消".into()), PromptButton::Other("确认写入权限".into())], cx,
                ))
            });
            let Ok(Some(confirmation)) = confirmation else { return };
            let accepted = matches!(confirmation.await, Ok(1));
            let _ = owner.update_in(cx, |panel, window, cx| {
                panel.mutation_busy = false;
                if accepted && generation == (panel.connection_generation, panel.directory_generation)
                    && panel.selected_mutation(false).is_some_and(|(_, current)| current.path == path)
                {
                    panel.run_mutation(false, generation.0, window, cx, async move {
                        verified.apply().await?;
                        Ok(None)
                    });
                }
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    fn selected_mutation(&self, local: bool) -> Option<(Location, FileEntry)> {
        let (location, listing, selected) = if local {
            let root = self.local.root.clone()?;
            if self.local.request.is_some() {
                return None;
            }
            (
                Location::Local { root },
                self.local.listing.as_ref()?,
                &self.local.selected,
            )
        } else {
            if self.directory_task.is_some() {
                return None;
            }
            (
                Location::Remote {
                    client: self.client.clone()?,
                },
                self.listing.as_ref()?,
                &self.selected,
            )
        };
        if selected.len() != 1
            || self.mutation_busy
            || self
                .transfers
                .iter()
                .any(|transfer| transfer.state.active())
        {
            return None;
        }
        let entry = listing.entries.iter().find(|entry| {
            selected.contains(&entry.path)
                && matches!(entry.kind, EntryKind::File | EntryKind::Directory)
        })?;
        Some((location, entry.clone()))
    }

    pub(super) fn can_mutate(&self, local: bool) -> bool {
        self.selected_mutation(local).is_some()
    }

    pub(super) fn can_restore(&self, local: bool) -> bool {
        !self.mutation_busy && self.recovered.iter().any(|entry| entry.is_local() == local)
    }

    pub(super) fn request_rename(
        &mut self,
        local: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((location, entry)) = self.selected_mutation(local) else {
            return;
        };
        let generation = self.connection_generation;
        let input = cx.new(|cx| InputState::new(window, cx).default_value(entry.name.clone()));
        let panel = cx.weak_entity();
        show_name_dialog(
            NameDialog {
                title: "重命名",
                label: "新名称",
                action: "重命名",
                description: "现有同名目标会保留。",
                path: entry.path.clone(),
            },
            &input,
            window,
            cx,
            move |name, window, cx| {
                let valid = name != entry.name
                    && match &location {
                        Location::Local { .. } => join_local_path(Path::new("."), name).is_ok(),
                        Location::Remote { .. } => join_remote_path("/", name).is_ok(),
                    };
                if !valid {
                    return false;
                }
                let location = location.clone();
                let entry = entry.clone();
                let name = name.to_owned();
                panel
                    .update(cx, |panel, cx| {
                        if !panel
                            .selected_mutation(local)
                            .is_some_and(|(_, current)| current == entry)
                        {
                            panel.mutation_notice(
                                "选中的源已变化。请刷新目录后重新确认。".into(),
                                cx,
                            );
                            return;
                        }
                        panel.run_mutation(local, generation, window, cx, async move {
                            match location {
                                Location::Local { root } => {
                                    rename_local(&root, &entry, &name).await?
                                }
                                Location::Remote { client } => {
                                    client.rename_entry(&entry, &name).await?
                                }
                            }
                            Ok(None)
                        });
                    })
                    .is_ok()
            },
        );
    }

    pub(super) fn request_recycle(
        &mut self,
        local: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((location, entry)) = self.selected_mutation(local) else {
            return;
        };
        let generation = self.connection_generation;
        let detail = format!(
            "将保留「{}」的内容，并将其移到同目录下的回收路径。",
            entry.name
        );
        let response = window.prompt(
            PromptLevel::Warning,
            "移出当前文件列表？",
            Some(&detail),
            &[
                PromptButton::Cancel("取消".into()),
                PromptButton::Other("移入回收项".into()),
            ],
            cx,
        );
        cx.spawn_in(window, async move |panel, cx| {
            if !matches!(response.await, Ok(1)) {
                return;
            }
            let _ = panel.update_in(cx, |panel, window, cx| {
                if !panel
                    .selected_mutation(local)
                    .is_some_and(|(_, current)| current == entry)
                {
                    panel.mutation_notice("选中的源已变化。请刷新目录后重新确认。".into(), cx);
                    return;
                }
                panel.run_mutation(local, generation, window, cx, async move {
                    Ok(Some(match location {
                        Location::Local { root } => {
                            let receipt = Arc::new(recycle_local(&root, &entry).await?);
                            RecycleItem::Local { root, receipt }
                        }
                        Location::Remote { client } => RecycleItem::Remote {
                            receipt: Arc::new(client.recycle_reviewed_entry(&entry).await?),
                        },
                    }))
                });
            });
        })
        .detach();
    }

    pub(super) fn restore_recycled(
        &mut self,
        local: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mutation_busy {
            return;
        }
        let Some(index) = self
            .recovered
            .iter()
            .rposition(|entry| entry.is_local() == local)
        else {
            return;
        };
        let recovered_path = self.recovered[index].path();
        let location = match &self.recovered[index] {
            RecycleItem::Local { root, receipt } => Restore::Local(root.clone(), receipt.clone()),
            RecycleItem::Remote { receipt } => {
                let Some(client) = self.client.clone() else {
                    return;
                };
                Restore::Remote(client, receipt.clone())
            }
        };
        let generation = self.connection_generation;
        self.mutation_busy = true;
        let task = self.runtime.spawn(async move {
            match location {
                Restore::Local(root, receipt) => restore_local(&root, &receipt).await,
                Restore::Remote(client, receipt) => client.restore_entry(&receipt).await,
            }
        });
        cx.spawn_in(window, async move |panel, cx| {
            let result = task
                .await
                .unwrap_or_else(|_| Err(FileError::Other("还原任务已中断。".into())));
            let _ = panel.update_in(cx, |panel, window, cx| {
                panel.mutation_busy = false;
                if !local && panel.connection_generation != generation {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(()) => {
                        panel.recovered.retain(|entry| {
                            entry.is_local() != local || entry.path() != recovered_path
                        });
                        panel.refresh_mutation(local, window, cx);
                    }
                    Err(error) => panel.mutation_notice(error.to_string(), cx),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn new_local_directory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((root, parent)) = self
            .local
            .root
            .clone()
            .zip(self.local.current_path().map(Path::to_path_buf))
        else {
            return;
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("目录名"));
        let weak = cx.weak_entity();
        show_name_dialog(
            NameDialog {
                title: "新建本机目录",
                label: "目录名",
                action: "创建",
                description: "将在当前本机目录下创建。同名目录和文件会保留。",
                path: parent.display().to_string(),
            },
            &input,
            window,
            cx,
            move |name, window, cx| {
                if join_local_path(&parent, name).is_err() {
                    return false;
                }
                let name = name.to_owned();
                let (root, parent) = (root.clone(), parent.clone());
                weak.update(cx, |panel, cx| {
                    panel.run_mutation(true, panel.connection_generation, window, cx, async move {
                        create_local_below(&root, &parent, &name).await?;
                        Ok(None)
                    })
                })
                .is_ok()
            },
        );
    }

    fn run_mutation(
        &mut self,
        local: bool,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
        operation: impl std::future::Future<Output = Result<Option<RecycleItem>, FileError>>
        + Send
        + 'static,
    ) {
        if self.mutation_busy || (!local && self.connection_generation != generation) {
            return;
        }
        self.mutation_busy = true;
        let task = self.runtime.spawn(operation);
        cx.spawn_in(window, async move |panel, cx| {
            let result = task.await.unwrap_or_else(|_| {
                Err(FileError::Other(
                    "文件修改任务已中断。请刷新目录核对。".into(),
                ))
            });
            let _ = panel.update_in(cx, |panel, window, cx| {
                panel.mutation_busy = false;
                if !local && panel.connection_generation != generation {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(receipt) => {
                        if let Some(receipt) = receipt {
                            panel.mutation_info(format!("内容保留在 {}", receipt.path()), cx);
                            panel.recovered.push(receipt);
                        }
                        panel.refresh_mutation(local, window, cx);
                    }
                    Err(error) => panel.mutation_notice(error.to_string(), cx),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn refresh_mutation(&mut self, local: bool, window: &mut Window, cx: &mut Context<Self>) {
        if local {
            self.refresh_local(window, cx);
        } else {
            self.refresh(window, cx);
        }
    }

    fn mutation_notice(&mut self, message: String, cx: &mut Context<Self>) {
        self.queue_visible = true;
        self.queue_error = Some(message);
        self.queue_notice_is_info = false;
        cx.notify();
    }

    fn mutation_info(&mut self, message: String, cx: &mut Context<Self>) {
        self.queue_visible = true;
        self.queue_error = Some(message);
        self.queue_notice_is_info = true;
        cx.notify();
    }
}

enum Restore {
    Local(PathBuf, Arc<LocalRecycle>),
    Remote(FileClient, Arc<RemoteRecycle>),
}

struct NameDialog {
    title: &'static str,
    label: &'static str,
    action: &'static str,
    description: &'static str,
    path: String,
}

fn show_name_dialog(
    prompt: NameDialog,
    input: &gpui_kit::Entity<InputState>,
    window: &mut Window,
    cx: &mut Context<FilePanel>,
    submit: impl Fn(&str, &mut Window, &mut App) -> bool + 'static,
) {
    let input = input.clone();
    let submit = std::rc::Rc::new(submit);
    window.open_dialog(cx, move |dialog, _, cx| {
        let theme = WorkspaceTheme::read(cx);
        let input_for_submit = input.clone();
        let submit = submit.clone();
        let confirm = move |window: &mut Window, cx: &mut App| {
            let name = input_for_submit.read(cx).value();
            submit(&name, window, cx)
        };
        let click = confirm.clone();
        workbench_dialog(dialog, px(580.), theme)
            .title(prompt.title)
            .child(
                dialog_body(theme)
                    .child(crate::dialog_style::labeled_field(
                        prompt.label,
                        Input::new(&input).aria_label(prompt.label),
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted)
                            .child(prompt.description),
                    )
                    .child(dialog_path(prompt.path.clone(), theme)),
            )
            .footer(
                dialog_footer(theme)
                    .child(
                        pointer_button("cancel-file-mutation")
                            .label("取消")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        pointer_button("confirm-file-mutation")
                            .label(prompt.action)
                            .primary()
                            .on_click(move |_, window, cx| {
                                if click(window, cx) {
                                    window.close_dialog(cx);
                                }
                            }),
                    ),
            )
            .on_ok(move |_, window, cx| confirm(window, cx))
    });
}
