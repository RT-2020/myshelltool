use std::cell::Cell;

use gpui_kit::component::{
    WindowExt,
    button::ButtonVariants,
    input::{Input, InputState},
};
use gpui_kit::{
    App, AppContext, Context, InteractiveElement, ParentElement, Role, StatefulInteractiveElement,
    Styled, Window, div, px,
};
use tokio_util::sync::CancellationToken;

use super::{
    EditorTarget, EditorView,
    conflict::EditorIntent,
    copy_overwrite::{
        CopyDifference, CopyWrite, copy_difference, copy_write_error, ensure_target_draft_clear,
        store_copy_backup,
    },
    opening::{EditorRemoteContext, remote_path},
};
use crate::{
    dialog_style::{dialog_body, dialog_footer, workbench_dialog},
    editor::{encode, storage::fingerprint, validation::ConfigLanguage},
    files::{EditorNewDestination, EditorRemoteCopyDestination},
    theme::{WorkspaceTheme, pointer_button},
};

enum RemoteCopyTarget {
    Backup(EditorNewDestination),
    Document(EditorRemoteCopyDestination),
}

impl RemoteCopyTarget {
    fn path(&self) -> &str {
        match self {
            Self::Backup(target) => target.path(),
            Self::Document(target) => target.path(),
        }
    }

    fn original(&self) -> Option<&crate::files::FileSnapshot> {
        match self {
            Self::Backup(_) => None,
            Self::Document(target) => target.original(),
        }
    }
}

struct CopyReview {
    target: RemoteCopyTarget,
    bytes: Vec<u8>,
    comparison: Option<CopyDifference>,
}

impl EditorView {
    pub(super) fn remote_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.loaded.is_none() {
            return;
        }
        let Some((remote, scope)) = self.remote_copy_context(cx) else {
            self.message("请在工作台选择当前文档对应的已确认 SSH 会话。", true, cx);
            return;
        };
        let uploading = self.target.local() && self.backup_label.is_none();
        let backup = self.backup_label.is_some();
        let intent = self.editor_intent(cx);
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("/目录/新文件名"));
        let error = cx.new(|_| None::<String>);
        let focus = Cell::new(false);
        let view = cx.weak_entity();
        window.open_dialog(cx, move |dialog, window, cx| {
            if !focus.replace(true) {
                input.update(cx, |input, cx| input.focus(window, cx));
            }
            let current_input = input.clone();
            let current_error = error.clone();
            let submit_view = view.clone();
            let remote = remote.clone();
            let label = remote.host_label.clone();
            let scope = scope.clone();
            let intent = intent.clone();
            let submit = move |window: &mut Window, cx: &mut App| {
                let value = current_input.read(cx).value();
                let path = match remote_path(&value) {
                    Ok(path) if path == value.as_str() => path,
                    Ok(_) => {
                        current_error.update(cx, |validation, cx| {
                            *validation = Some("请直接输入规范远程路径，避免重复斜杠。".into());
                            cx.notify();
                        });
                        return false;
                    }
                    Err(error) => {
                        current_error.update(cx, |validation, cx| {
                            *validation = Some(error.to_owned());
                            cx.notify();
                        });
                        return false;
                    }
                };
                let _ = submit_view.update(cx, |view, cx| {
                    view.review_remote_copy(
                        path,
                        remote.clone(),
                        scope.clone(),
                        intent.clone(),
                        window,
                        cx,
                    );
                });
                true
            };
            let clicked = submit.clone();
            let theme = WorkspaceTheme::read(cx);
            workbench_dialog(dialog, px(580.), theme)
                .overlay_closable(true)
                .title(if uploading {
                    "上传到远端"
                } else {
                    "另存为远程副本"
                })
                .child(
                    dialog_body(theme)
                        .child(format!("目标 SSH 会话 {label}"))
                        .child(if backup {
                            "请输入远程绝对路径。只读备份仅能另存为新文件。"
                        } else {
                            "请输入远程绝对路径。已有普通文件需要审阅并明确确认覆盖。"
                        })
                        .child(crate::dialog_style::labeled_field(
                            "远程文件路径",
                            Input::new(&input).aria_label("远程文件路径"),
                        ))
                        .children(error.read(cx).as_ref().map(|error| {
                            div()
                                .id("editor-copy-path-error")
                                .role(Role::Status)
                                .aria_label(error.clone())
                                .text_color(theme.danger)
                                .child(error.clone())
                        })),
                )
                .footer(
                    dialog_footer(theme)
                        .child(
                            pointer_button("editor-copy-cancel")
                                .label("取消")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            pointer_button("editor-copy-review")
                                .label("核对远程目标")
                                .primary()
                                .on_click(move |_, window, cx| {
                                    if clicked(window, cx) {
                                        window.close_dialog(cx);
                                    }
                                }),
                        ),
                )
                .on_ok(move |_, window, cx| submit(window, cx))
        });
    }

    fn remote_copy_context(&self, cx: &App) -> Option<(EditorRemoteContext, CancellationToken)> {
        let (workspace, tab) = self.workspace.as_ref()?;
        let workspace = workspace.upgrade()?;
        let workspace = workspace.read(cx);
        if !workspace.shows(*tab) {
            return None;
        }
        let remote = workspace.remote.as_ref()?;
        let identity = remote
            .identity
            .as_ref()
            .filter(|identity| !identity.is_empty())?;
        if let EditorTarget::Remote {
            client,
            identity: source,
            ..
        } = &self.target
            && (!remote.client.same_session(client) || source.as_ref() != Some(identity))
        {
            return None;
        }
        Some((remote.clone(), workspace.remote_copy_scope.clone()))
    }

    fn review_remote_copy(
        &mut self,
        path: String,
        remote: EditorRemoteContext,
        scope: CancellationToken,
        intent: EditorIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if scope.is_cancelled() || !self.still_intends(&intent, cx) {
            self.message("编辑内容或 SSH 会话已变化，未创建远程副本。", true, cx);
            return;
        }
        let source_path = self.target.path();
        let remote_source = (!self.target.local()).then(|| source_path.clone());
        let version = if self.backup_label.is_some() {
            "只读备份"
        } else if self.dirty {
            "当前未保存的编辑"
        } else {
            "当前已载入的文档"
        };
        let text = self.engine.read(cx).value().to_string();
        let settings = self.settings.clone();
        let backup_bytes = self
            .backup_label
            .as_ref()
            .and(self.loaded.as_ref())
            .map(|loaded| loaded.snapshot.bytes.clone());
        let language = ConfigLanguage::for_path(&path);
        let client = remote.client.clone();
        let identity = remote.identity.clone();
        let storage = self.storage.clone();
        let checking = scope.clone();
        self.perform(
            window,
            cx,
            async move {
                let target = if backup_bytes.is_some() {
                    let target = client.review_editor_new_destination(&path, &checking).await.map_err(copy_write_error)?;
                    if let Some(source) = remote_source {
                        let current = client.canonicalize(&source).await.map_err(|error| {
                            format!("无法核对原远程文件归属。{error}")
                        })?;
                        if source == target.path() || current == target.path() {
                            return Err("另存目标与原文件相同，请使用新路径。".into());
                        }
                    }
                    RemoteCopyTarget::Backup(target)
                } else {
                    RemoteCopyTarget::Document(client.review_editor_remote_copy_destination(&path, remote_source.as_deref(), &checking).await.map_err(copy_write_error)?)
                };
                let original = target.original().map(|snapshot| snapshot.bytes.clone());
                if original.is_some() {
                    let target = EditorTarget::Remote { path: target.path().to_owned(), client, identity };
                    ensure_target_draft_clear(&target, storage.as_ref()).await?;
                }
                let (bytes, comparison) = tokio::task::spawn_blocking(move || {
                    if let Some(bytes) = backup_bytes {
                        return Ok((bytes, None));
                    }
                    if let Some(language) = language {
                        language.validate(&text)?;
                    }
                    let bytes = encode(&text, &settings)?;
                    let comparison = original.as_ref().map(|original| copy_difference(original, &bytes, &settings)).transpose()?;
                    Ok::<_, String>((bytes, comparison))
                })
                .await
                .map_err(|_| "远程副本校验任务已中断。")??;
                Ok(CopyReview { target, bytes, comparison })
            },
            move |view, CopyReview { target: reviewed, bytes, comparison }, window, cx| {
                if scope.is_cancelled() || !view.still_intends(&intent, cx) {
                    view.message("编辑内容或 SSH 会话已变化，未创建远程副本。", true, cx);
                    return;
                }
                let target = EditorTarget::Remote {
                    path: reviewed.path().to_owned(), client: remote.client.clone(), identity: remote.identity.clone(),
                };
                if !view.can_copy_to(&target, cx) {
                    view.message("目标正在编辑，未写入远程文件。", true, cx);
                    return;
                }
                let digest = fingerprint(&bytes);
                let location = format!("SSH 会话 {}\n远端目标 {}\n来源 {}", remote.identity.as_deref().unwrap_or(&remote.host_label), target.path(), source_path);
                let detail = format!(
                    "{location}\n版本 {} · {} 字节 · SHA-256 {}\n原文档及草稿会保留。目标已存在时停止。",
                    version, bytes.len(), &digest[..12],
                );
                let overwrite = comparison.is_some();
                let write = move |view: &mut EditorView, window: &mut Window, cx: &mut Context<EditorView>| {
                    if scope.is_cancelled() || !view.still_intends(&intent, cx) {
                        view.message("编辑内容或 SSH 会话已变化，未创建远程副本。", true, cx);
                        return;
                    }
                    if !view.can_copy_to(&target, cx) {
                        view.message("目标正在编辑，未写入远程文件。", true, cx);
                        return;
                    }
                    let Some(reservation) = CopyWrite::acquire(target.clone(), &scope) else {
                        view.message("另一个编辑器正在使用该目标，未写入远程文件。", true, cx);
                        return;
                    };
                    let path = target.path();
                    let storage = view.storage.clone();
                    view.perform(window, cx, async move {
                        let _draft_lock = if let Some(original) = reviewed.original() {
                            let storage = storage.as_ref().ok_or("无法建立目标备份，未覆盖远程文件。")?;
                            Some(store_copy_backup(storage, &target, original, &reservation.cancel).await?)
                        } else {
                            None
                        };
                        match reviewed {
                            RemoteCopyTarget::Backup(review) => remote.client.write_reviewed_editor_copy(review, bytes, reservation.cancel.clone()).await,
                            RemoteCopyTarget::Document(review) => remote.client.write_reviewed_editor_remote_copy(review, bytes, reservation.cancel.clone()).await,
                        }.map_err(copy_write_error)?;
                        Ok(())
                    }, move |view, (), _, cx| {
                        let status = if overwrite { "已备份并覆盖远程目标" } else { "远程副本已保存到" };
                        view.message(format!("{status} {path}。原文档及草稿已保留。"), false, cx);
                    });
                };
                if let Some(comparison) = comparison {
                    view.show_copy_difference(location, comparison, window, cx, write);
                    return;
                }
                view.show_create_copy(detail, window, cx, write);
            },
        );
    }
}
