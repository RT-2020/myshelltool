use std::{future::Future, path::Path};

use gpui_kit::{Context, PromptButton, PromptLevel, Window};

use crate::files::{FileError, FileSnapshot};

use super::{
    EditorTarget, EditorView, TextSettings,
    conflict::{EditorIntent, SaveConflict},
    drafts::DraftBinding,
};
use crate::editor::{decode, encode, validation::ConfigLanguage};

enum SaveResult {
    Written(FileSnapshot, String, TextSettings, Box<DraftSaveUpdate>),
    Conflict(Option<FileSnapshot>),
    #[cfg(feature = "mcp")]
    SuggestionFailed(FileError),
}

enum DraftSaveUpdate {
    Unchanged,
    Destination(Result<Option<DraftBinding>, String>),
    Cleanup(Result<bool, String>),
}

impl EditorView {
    pub(super) fn perform<T: Send + 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl Future<Output = Result<T, String>> + Send + 'static,
        apply: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.status = None;
        self.failed = false;
        let work = self.runtime.spawn(work);
        cx.spawn_in(window, async move |view, cx| {
            let result = work
                .await
                .unwrap_or_else(|_| Err("编辑器任务已中断。".into()));
            let _ = view.update_in(cx, |view, window, cx| {
                view.busy = false;
                match result {
                    Ok(value) => apply(view, value, window, cx),
                    Err(error) => view.message(error, true, cx),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(in crate::editor) fn load(
        &mut self,
        encoding: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.load_expected(encoding, None, window, cx);
    }

    fn load_expected(
        &mut self,
        encoding: String,
        expected: Option<FileSnapshot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.backup_label.is_some() {
            return;
        }
        let target = self.target.clone();
        let storage = self.storage.clone();
        let intent = self.editor_intent(cx);
        if self.loaded.is_none() {
            self.settings.encoding = encoding.clone();
        }
        self.perform(
            window,
            cx,
            async move {
                let snapshot = target.read().await.map_err(|error| error.to_string())?;
                if expected.is_some_and(|reviewed| reviewed != snapshot) {
                    return Err("磁盘文件在审阅后再次变化，编辑内容已保留。请重新核对。".into());
                }
                let (text, bom) = decode(&snapshot.bytes, &encoding)?;
                let copy_identity = super::copy_overwrite::copy_identity(&target).await;
                let binding = match storage {
                    Some(storage) => super::drafts::read_binding(target, storage).await,
                    None => Ok(None),
                };
                Ok((
                    snapshot,
                    text,
                    TextSettings {
                        encoding,
                        bom,
                        ..TextSettings::default()
                    },
                    binding,
                    copy_identity,
                ))
            },
            move |view, (snapshot, text, settings, binding, copy_identity), window, cx| {
                if view.loaded.is_some() && !view.still_intends(&intent, cx) {
                    view.message("编辑内容已变化，未采用读回的文件。", true, cx);
                } else {
                    if let Some(identity) = &copy_identity {
                        super::copy_overwrite::CopyWrite::cancel_for(identity);
                    }
                    view.copy_identity = copy_identity;
                    view.install(snapshot, text, settings, window, cx);
                    view.install_binding(binding, "正文已读取。", cx);
                }
            },
        );
    }

    pub(super) fn reload_as(
        &mut self,
        encoding: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reload_expected(encoding, None, window, cx);
    }

    pub(super) fn reload_expected(
        &mut self,
        encoding: String,
        expected: Option<FileSnapshot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        if !self.dirty {
            self.load_expected(encoding, expected, window, cx);
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "重新加载将放弃当前未保存的编辑。",
            None,
            &[
                PromptButton::Cancel("取消".into()),
                PromptButton::Other("放弃并重新加载".into()),
            ],
            cx,
        );
        let intent = self.editor_intent(cx);
        cx.spawn_in(window, async move |view, cx| {
            if matches!(answer.await, Ok(1)) {
                let _ = view.update_in(cx, |view, window, cx| {
                    if view.still_intends(&intent, cx) {
                        view.load_expected(encoding, expected, window, cx);
                    } else {
                        view.message("编辑内容已变化，未重新加载。", true, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn save(&mut self, close_after: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.backup_label.is_some() {
            return;
        }
        if self
            .loaded
            .as_ref()
            .is_some_and(|loaded| loaded.snapshot.read_only)
        {
            if close_after && !self.dirty {
                self.close(window, cx);
            } else {
                self.message("原文件是只读的。可另存为副本，原文件不会被修改。", true, cx);
            }
            return;
        }
        if !self.dirty {
            if close_after {
                self.close(window, cx);
            }
            return;
        }
        let Some(baseline) = self.loaded.as_ref().map(|loaded| loaded.snapshot.clone()) else {
            return;
        };
        if self.target.local() {
            self.save_to(self.target.clone(), Some(baseline), close_after, window, cx);
        } else {
            self.confirm_remote_replace(baseline, close_after, window, cx);
        }
    }

    pub(super) fn confirm_reviewed_replace(
        &mut self,
        id: u128,
        intent: EditorIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.review_is_current(id, &intent, cx) {
            self.message("编辑内容或文件冲突已变化，请重新查看差异。", true, cx);
            return;
        }
        let Some(conflict) = self.conflict.clone() else {
            return;
        };
        if self.busy || conflict.snapshot.read_only {
            return;
        }
        let target = conflict.target.path();
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("覆盖已审阅的目标 {target}？"),
            Some("先备份已审阅的磁盘版本。此后文件再次变化，保存将停止。"),
            &[
                PromptButton::Cancel("取消".into()),
                PromptButton::Other("备份并覆盖".into()),
            ],
            cx,
        );
        cx.spawn_in(window, async move |view, cx| {
            if matches!(answer.await, Ok(1)) {
                let _ = view.update_in(cx, |view, window, cx| {
                    if view.review_is_current(id, &intent, cx) {
                        view.save_to(conflict.target, Some(conflict.snapshot), false, window, cx);
                    } else {
                        view.message(
                            "编辑内容或文件冲突已变化，未保存。请重新查看差异。",
                            true,
                            cx,
                        );
                    }
                });
            }
        })
        .detach();
    }

    fn confirm_remote_replace(
        &mut self,
        expected: FileSnapshot,
        close_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.persistence().is_none() {
            self.message(
                "缺少可信主机身份或编辑器备份目录，不能替换远程文件。可以另存为新文件。",
                true,
                cx,
            );
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "将编辑写回远程原文件？",
            Some("会先在本机备份原始内容，再核对远程版本。仅在服务端支持原子替换时写入。"),
            &[
                PromptButton::Cancel("取消".into()),
                PromptButton::Other("备份并保存".into()),
            ],
            cx,
        );
        let intent = self.editor_intent(cx);
        cx.spawn_in(window, async move |view, cx| {
            if matches!(answer.await, Ok(1)) {
                let _ = view.update_in(cx, |view, window, cx| {
                    if view.still_intends(&intent, cx) {
                        view.save_to(view.target.clone(), Some(expected), close_after, window, cx)
                    } else {
                        view.message("编辑内容已变化，未写回原文件。", true, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn save_as(
        &mut self,
        _close_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.loaded.is_none() {
            return;
        }
        let intent = self.editor_intent(cx);
        match &self.target {
            EditorTarget::Local(path) => {
                if self.backup_label.is_some() {
                    self.export_local_backup(window, cx);
                    return;
                }
                let directory = path.parent().unwrap_or_else(|| Path::new(""));
                let reply = cx.prompt_for_new_path(
                    directory,
                    path.file_name().and_then(|name| name.to_str()),
                );
                cx.spawn_in(window, async move |view, cx| {
                    let answer = reply.await;
                    let _ = view.update_in(cx, |view, window, cx| match answer {
                        Ok(Ok(Some(path))) => {
                            let target = EditorTarget::Local(path);
                            if !view.still_intends(&intent, cx) {
                                view.message("编辑内容已变化，未另存。", true, cx);
                            } else if view.target.same_document(&target) {
                                view.message("请使用不同的文件路径另存。", true, cx);
                            } else {
                                view.review_local_copy(target, intent.clone(), window, cx);
                            }
                        }
                        Ok(Ok(None)) => {}
                        _ => view.message("无法打开本机保存窗口。", true, cx),
                    });
                })
                .detach();
            }
            EditorTarget::Remote { .. } => self.remote_copy(window, cx),
        }
    }

    fn save_to(
        &mut self,
        target: EditorTarget,
        expected: Option<FileSnapshot>,
        close_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.loaded.is_none() || self.backup_label.is_some() {
            return;
        }
        let text = self.engine.read(cx).value().to_string();
        let intent = self.editor_intent(cx);
        let language = ConfigLanguage::for_path(&target.path());
        let settings = self.settings.clone();
        let persistence = self.storage.clone().zip(target.key());
        let written_target = target.clone();
        let retargeted = !self.target.same_document(&target);
        let destination_storage = retargeted.then(|| self.storage.clone()).flatten();
        let draft_cleanup = (!retargeted)
            .then(|| self.storage.clone().zip(self.draft_binding.clone()))
            .flatten();
        #[cfg(feature = "mcp")]
        let receipt = self.suggestion_receipt(&target, expected.as_ref(), cx);
        #[cfg(feature = "mcp")]
        let suggestion_guard = receipt.as_ref().map(|receipt| receipt.commit_guard());
        #[cfg(feature = "mcp")]
        let report_failure = receipt.is_some();
        self.perform(window, cx, async move {
            let (bytes, new_text, settings) = tokio::task::spawn_blocking(move || {
                if let Some(language) = language {
                    language.validate(&text)?;
                }
                let bytes = encode(&text, &settings)?;
                let (new_text, bom) = decode(&bytes, &settings.encoding)?;
                Ok::<_, String>((bytes, new_text, TextSettings { bom, ..settings }))
            }).await.map_err(|_| "保存前校验任务已中断。")??;
            if let Some(expected) = &expected {
                let current = match target.read().await {
                    Ok(current) if &current == expected => current,
                    Ok(current) => return Ok(SaveResult::Conflict(Some(current))),
                    Err(FileError::Disconnected) => {
                        #[cfg(feature = "mcp")]
                        if report_failure { return Ok(SaveResult::SuggestionFailed(FileError::Disconnected)); }
                        return Err(FileError::Disconnected.to_string());
                    }
                    Err(_) => return Ok(SaveResult::Conflict(None)),
                };
                let Some((storage, key)) = persistence else { return Err("无法建立编辑器备份，现有文件未写入。".into()); };
                tokio::task::spawn_blocking(move || storage.backup(&key, current.bytes)).await
                    .map_err(|_| "备份任务已中断，现有文件未写入。")??;
                #[cfg(feature = "mcp")]
                if report_failure && let EditorTarget::Remote { client, path, .. } = &target
                    && let Err(error) = client.verify_mcp_editor_target(path, expected).await {
                    return Ok(SaveResult::SuggestionFailed(error));
                }
            }
            #[cfg(feature = "mcp")]
            let written = match (&target, expected.as_ref(), suggestion_guard.as_ref()) {
                (EditorTarget::Remote { client, path, .. }, Some(expected), Some(guard)) =>
                    client.replace_guarded_editor_snapshot(path, bytes, expected, guard).await,
                _ => target.write(bytes, expected.as_ref()).await,
            };
            #[cfg(not(feature = "mcp"))]
            let written = target.write(bytes, expected.as_ref()).await;
            match written {
                Ok(snapshot) => {
                    let draft_update = if retargeted {
                        DraftSaveUpdate::Destination(match destination_storage {
                            Some(storage) => super::drafts::read_binding(target, storage).await,
                            None => Ok(None),
                        })
                    } else if let Some((storage, binding)) = draft_cleanup
                        && let Some(record) = binding.record
                        && super::drafts::equal_bytes(&record.draft, &snapshot.bytes)
                    {
                        DraftSaveUpdate::Cleanup(match target.matches_draft_key(&binding.key).await {
                            Ok(true) => tokio::task::spawn_blocking(move || storage.delete_draft(&binding.key, &record.version)).await
                                .unwrap_or_else(|_| Err("草稿清理任务已中断。".into())),
                            _ => Err("无法重新核对文件身份，原草稿已保留。".into()),
                        })
                    } else { DraftSaveUpdate::Unchanged };
                    Ok(SaveResult::Written(snapshot, new_text, settings, Box::new(draft_update)))
                },
                Err(FileError::Conflict) => {
                    let current = target.read().await.ok();
                    Ok(SaveResult::Conflict(current))
                }
                Err(error) => {
                    #[cfg(feature = "mcp")]
                    if report_failure { return Ok(SaveResult::SuggestionFailed(error)); }
                    Err(error.to_string())
                }
            }
        }, move |view, result, window, cx| match result {
            SaveResult::Written(snapshot, text, settings, draft_update) => {
                #[cfg(feature = "mcp")]
                if let Some(receipt) = &receipt {
                    use crate::mcp::editor_write::State;
                    let result = if window.is_window_active() && receipt.verify_bytes(&snapshot.bytes) && view.still_intends(&intent, cx) {
                        State::Saved(snapshot.bytes.len() as u64)
                    } else { State::Stale };
                    receipt.finish(result, cx);
                }
                if !view.still_intends(&intent, cx) {
                    view.message("已保存先前的版本，之后的编辑仍保留在当前文档。", false, cx);
                    return;
                }
                view.target = written_target;
                view.install(snapshot, text, settings, window, cx);
                view.draft_offer = false;
                view.message("已保存。", false, cx);
                match *draft_update {
                    DraftSaveUpdate::Destination(binding) => view.install_binding(binding, "文件已保存。", cx),
                    DraftSaveUpdate::Cleanup(Ok(true)) => {
                        if let Some(binding) = view.draft_binding.as_mut() {
                            binding.record = None;
                            binding.owned = false;
                        }
                    }
                    DraftSaveUpdate::Cleanup(Err(error)) => view.message(format!("文件已保存。{error}"), true, cx),
                    DraftSaveUpdate::Unchanged | DraftSaveUpdate::Cleanup(Ok(false)) => {}
                }
                if close_after { view.close(window, cx); }
            }
            SaveResult::Conflict(conflict) => {
                #[cfg(feature = "mcp")]
                if let Some(receipt) = &receipt { receipt.finish(crate::mcp::editor_write::State::Stale, cx); }
                let copy_target = !view.target.same_document(&written_target);
                view.conflict = conflict.map(|snapshot| SaveConflict { id: rand::random(), target: written_target, snapshot });
                let message = if view.conflict.is_some() { "文件已被其他操作修改，当前编辑和原文件均已保留。" }
                    else { "无法确认原文件版本或新目标已经存在，未覆盖任何文件。请重新加载或使用新文件名。" };
                let message = if copy_target && view.conflict.is_some() { "另存目标已存在。请查看差异或改用新名称，当前编辑和目标均已保留。" } else { message };
                view.message(message, true, cx);
            }
            #[cfg(feature = "mcp")]
            SaveResult::SuggestionFailed(error) => {
                if let Some(receipt) = &receipt { receipt.finish(Self::suggestion_error_state(&error), cx); }
                view.message(error.to_string(), true, cx);
            }
        });
    }

    pub(super) fn check_configuration(
        &mut self,
        language: ConfigLanguage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.engine.read(cx).value().to_string();
        self.perform(
            window,
            cx,
            async move {
                tokio::task::spawn_blocking(move || language.validate(&text))
                    .await
                    .map_err(|_| "语法校验任务已中断。")?
            },
            move |view, (), _, cx| {
                view.message(format!("{} 语法校验通过。", language.name()), false, cx)
            },
        );
    }

    pub(super) fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if !self.dirty {
            self.close(window, cx);
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "存在未保存的编辑。",
            None,
            &[
                PromptButton::Cancel("继续编辑".into()),
                PromptButton::Other("保存后关闭".into()),
                PromptButton::Other("放弃修改".into()),
            ],
            cx,
        );
        let intent = self.editor_intent(cx);
        cx.spawn_in(window, async move |view, cx| {
            let answer = answer.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if matches!(answer, Ok(1 | 2)) && !view.still_intends(&intent, cx) {
                    view.message("编辑内容已变化，未关闭文档。", true, cx);
                    return;
                }
                match answer {
                    Ok(1) => view.save(true, window, cx),
                    Ok(2) => view.close(window, cx),
                    _ => {}
                }
            });
        })
        .detach();
    }
}
