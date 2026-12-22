use std::path::Path;

use gpui_kit::component::WindowExt;
use gpui_kit::{App, Context, ParentElement, Window, px};

use super::{EditorTarget, EditorView, Loaded, TextSettings};
use crate::{
    dialog_style::{dialog_body, dialog_path, workbench_dialog},
    editor::{decode, storage::Backup},
    files::{FileError, write_local_snapshot},
    theme::{WorkspaceTheme, pointer_button},
};

impl EditorView {
    pub(super) fn show_backups(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.backup_label.is_some() {
            return;
        }
        let Some((storage, key)) = self.persistence() else {
            return;
        };
        let target = self.target.clone();
        let intent = self.editor_intent(cx);
        self.perform(
            window,
            cx,
            async move {
                let canonical = super::copy_overwrite::normalized_backup_key(&target).await;
                tokio::task::spawn_blocking(move || {
                    let mut backups = storage.backups(&key)?;
                    if let Some(canonical) = canonical.filter(|canonical| canonical != &key) {
                        for backup in storage.backups(&canonical)? {
                            if !backups.iter().any(|old| {
                                old.bytes == backup.bytes && old.timestamp == backup.timestamp
                            }) {
                                backups.push(backup);
                            }
                        }
                        backups.sort_by_key(|backup| std::cmp::Reverse(backup.timestamp));
                        backups.truncate(3);
                    }
                    Ok(backups)
                })
                .await
                .map_err(|_| "备份读取任务已中断。")?
            },
            move |view, backups, window, cx| {
                if !view.still_intends(&intent, cx) || view.visible_scope(cx).is_none() {
                    return;
                }
                if backups.is_empty() {
                    view.message("没有写前备份。", false, cx);
                    return;
                }
                let source = view.target.path();
                let bytes = std::rc::Rc::new(backups);
                let editor = cx.weak_entity();
                window.open_dialog(cx, move |dialog, _, cx| {
                    let theme = WorkspaceTheme::read(cx);
                    workbench_dialog(dialog, px(580.), theme)
                        .title("写前备份")
                        .overlay_closable(true)
                        .child(
                            dialog_body(theme)
                                .child(dialog_path(source.clone(), theme))
                                .child("请选择一个版本，在独立只读标签中查看。")
                                .children(bytes.iter().enumerate().map(|(index, backup)| {
                                    let backups = bytes.clone();
                                    let editor = editor.clone();
                                    let intent = intent.clone();
                                    pointer_button(("editor-backup-version", index))
                                        .label(format!(
                                            "查看备份 {} · {} 字节",
                                            index + 1,
                                            backup.bytes.len()
                                        ))
                                        .tooltip(format!("Unix 时间 {}", backup.timestamp))
                                        .outline()
                                        .on_click(move |_, window, cx| {
                                            window.close_dialog(cx);
                                            let _ = editor.update(cx, |view, cx| {
                                                if view.still_intends(&intent, cx)
                                                    && view.visible_scope(cx).is_some()
                                                {
                                                    view.preview_backup(
                                                        &backups[index],
                                                        index,
                                                        window,
                                                        cx,
                                                    );
                                                } else {
                                                    view.message(
                                                        "原文档已变化，请重新打开备份列表。",
                                                        true,
                                                        cx,
                                                    );
                                                }
                                            });
                                        })
                                })),
                        )
                });
            },
        );
    }

    fn preview_backup(
        &mut self,
        backup: &Backup,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((workspace, origin_tab)) = self.workspace.clone() else {
            return;
        };
        let Some((loaded, scope)) = self.loaded.as_ref().zip(self.visible_scope(cx)) else {
            return;
        };
        let mut snapshot = loaded.snapshot.clone();
        snapshot.bytes.clone_from(&backup.bytes);
        snapshot.read_only = true;
        let settings = self.settings.clone();
        let origin = self.target.clone();
        let key = origin.key();
        let intent = self.editor_intent(cx);
        self.perform(
            window,
            cx,
            async move {
                tokio::task::spawn_blocking(move || {
                    let (text, bom) = decode(&snapshot.bytes, &settings.encoding)?;
                    Ok(Loaded {
                        snapshot,
                        text,
                        settings: TextSettings { bom, ..settings },
                    })
                })
                .await
                .map_err(|_| "备份解码任务已中断。")?
            },
            move |view, loaded, window, cx| {
                if scope.is_cancelled()
                    || !view.target.same_document(&origin)
                    || view.target.key() != key
                    || !view.still_intends(&intent, cx)
                {
                    view.message("备份来源已变化，原文档已保留。", true, cx);
                    return;
                }
                window.defer(cx, move |window, cx| {
                    let _ = workspace.update(cx, |workspace, cx| {
                        if !scope.is_cancelled() && workspace.shows(origin_tab) {
                            workspace.open_backup(
                                origin,
                                format!("备份 {}", index + 1),
                                loaded,
                                window,
                                cx,
                            );
                        }
                    });
                });
            },
        );
    }

    pub(super) fn visible_scope(&self, cx: &App) -> Option<tokio_util::sync::CancellationToken> {
        let (workspace, id) = self.workspace.as_ref()?;
        let workspace = workspace.upgrade()?;
        let workspace = workspace.read(cx);
        workspace
            .shows(*id)
            .then(|| workspace.remote_copy_scope.clone())
    }

    pub(super) fn export_local_backup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let EditorTarget::Local(origin) = &self.target else {
            return;
        };
        let Some(loaded) = self
            .loaded
            .as_ref()
            .filter(|_| self.visible_scope(cx).is_some())
        else {
            return;
        };
        let Some(directory) = origin.parent() else {
            return;
        };
        let Some(name) = origin.file_name().and_then(|name| name.to_str()) else {
            return;
        };
        let name = format!("backup-{name}");
        let origin = origin.clone();
        let bytes = loaded.snapshot.bytes.clone();
        let intent = self.editor_intent(cx);
        let reply = cx.prompt_for_new_path(directory, Some(&name));
        cx.spawn_in(window, async move |view, cx| {
            let selected = reply.await;
            let _ = view.update_in(cx, |view, window, cx| {
                let destination = match selected {
                    Ok(Ok(Some(destination))) => destination,
                    Ok(Ok(None)) => return,
                    _ => {
                        view.message("无法打开本机保存窗口。", true, cx);
                        return;
                    }
                };
                let Some(scope) = view.visible_scope(cx) else {
                    return;
                };
                if view.backup_label.is_none()
                    || !view.still_intends(&intent, cx)
                    || !view
                        .target
                        .same_document(&EditorTarget::Local(origin.clone()))
                {
                    return;
                }
                view.perform(
                    window,
                    cx,
                    async move {
                        let destination = distinct_local_target(&origin, &destination).await?;
                        if scope.is_cancelled() {
                            return Err("备份预览已失效，未创建副本。".into());
                        }
                        write_local_snapshot(&destination, bytes, None)
                            .await
                            .map_err(|error| match error {
                                FileError::Conflict => {
                                    "备份副本只能写入新路径，已有文件已保留。".into()
                                }
                                _ => error.to_string(),
                            })?;
                        Ok(())
                    },
                    |view, (), _, cx| view.message("已保存只读备份的副本。", false, cx),
                );
            });
        })
        .detach();
    }
}

async fn distinct_local_target(
    origin: &Path,
    destination: &Path,
) -> Result<std::path::PathBuf, String> {
    let resolve = async |path: &Path| {
        let parent = path.parent().ok_or("无法核对本机保存目录。")?;
        let name = path.file_name().ok_or("无法核对备份文件名。")?;
        let directory = tokio::fs::canonicalize(parent)
            .await
            .map_err(|_| "无法核对本机保存目录。")?;
        Ok::<_, String>(directory.join(name))
    };
    let origin = resolve(origin).await?;
    let destination = resolve(destination).await?;
    if origin.components().count() == destination.components().count()
        && crate::files::transfer_targets::local_targets_overlap(&origin, &destination)
    {
        Err("备份副本须使用新路径，原文件路径已保留。".into())
    } else {
        Ok(destination)
    }
}
