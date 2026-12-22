use std::{
    cell::RefCell,
    sync::{Arc, Weak},
};

use gpui_kit::component::{
    WindowExt,
    button::ButtonVariants,
    diff::{Diff, DiffMode, DiffState},
    label::Label,
};
use gpui_kit::{App, AppContext, Context, ParentElement, Styled, Window, div, px, relative};
use tokio_util::sync::CancellationToken;

use super::{
    EditorTarget, EditorView, TextSettings,
    conflict::{Difference, EditorIntent, build_difference},
    drafts::local_draft_spelling,
};
use crate::{
    dialog_style::{dialog_body, dialog_footer, dialog_path, workbench_dialog},
    editor::{decode, encode, storage::fingerprint, validation::ConfigLanguage},
    files::{
        EditorLocalCopyDestination, FileError, FileSnapshot, review_editor_local_copy_destination,
        write_reviewed_editor_local_copy,
    },
    theme::{WorkspaceTheme, pointer_button},
};

const COPY_REVIEW_LIFETIME: std::time::Duration = std::time::Duration::from_secs(120);

thread_local! {
    static COPY_WRITES: RefCell<Vec<Weak<CopyWrite>>> = const { RefCell::new(Vec::new()) };
}

pub(super) struct CopyWrite {
    pub cancel: CancellationToken,
    target: EditorTarget,
}

impl CopyWrite {
    pub fn acquire(target: EditorTarget, scope: &CancellationToken) -> Option<Arc<Self>> {
        COPY_WRITES.with_borrow_mut(|pending| {
            pending.retain(|write| write.strong_count() > 0);
            if scope.is_cancelled()
                || pending
                    .iter()
                    .filter_map(Weak::upgrade)
                    .any(|write| same_copy_target(&write.target, &target))
            {
                return None;
            }
            let write = Arc::new(Self {
                cancel: scope.child_token(),
                target,
            });
            pending.push(Arc::downgrade(&write));
            Some(write)
        })
    }

    pub fn cancel_for(target: &EditorTarget) {
        COPY_WRITES.with_borrow(|pending| {
            for write in pending.iter().filter_map(Weak::upgrade) {
                if same_copy_target(&write.target, target) {
                    write.cancel.cancel();
                }
            }
        });
    }

    pub fn cancel_for_opening(target: &EditorTarget) {
        COPY_WRITES.with_borrow(|pending| {
            for write in pending.iter().filter_map(Weak::upgrade) {
                // A newly opened spelling is unresolved until loading completes.
                if target.local() == write.target.local() {
                    write.cancel.cancel();
                }
            }
        });
    }
}

pub(super) fn same_copy_target(left: &EditorTarget, right: &EditorTarget) -> bool {
    match (left, right) {
        (EditorTarget::Local(left), EditorTarget::Local(right)) => {
            match (local_draft_spelling(left), local_draft_spelling(right)) {
                (Some(normal_left), Some(normal_right)) => same_local_spelling(
                    std::path::Path::new(&normal_left),
                    std::path::Path::new(&normal_right),
                ),
                _ => same_local_spelling(left, right),
            }
        }
        (
            EditorTarget::Remote {
                path: left,
                client: left_client,
                identity: left_identity,
            },
            EditorTarget::Remote {
                path: right,
                client: right_client,
                identity: right_identity,
            },
        ) => {
            crate::files::transfer_targets::remote_targets_overlap(left, right)
                && left.split('/').count() == right.split('/').count()
                && (left_client.same_session(right_client)
                    || left_identity
                        .as_ref()
                        .zip(right_identity.as_ref())
                        .is_none_or(|(left, right)| {
                            left == right
                                || left
                                    .split_once('\n')
                                    .zip(right.split_once('\n'))
                                    .is_some_and(
                                        |(
                                            (left_endpoint, left_key),
                                            (right_endpoint, right_key),
                                        )| {
                                            equivalent_endpoint(left_endpoint, right_endpoint)
                                                || left_key == right_key
                                        },
                                    )
                        }))
        }
        _ => false,
    }
}

fn same_local_spelling(left: &std::path::Path, right: &std::path::Path) -> bool {
    left.components().count() == right.components().count()
        && crate::files::transfer_targets::local_targets_overlap(left, right)
}

fn equivalent_endpoint(left: &str, right: &str) -> bool {
    fn strip_login(endpoint: &str) -> Option<&str> {
        endpoint.rsplit_once('@').map(|(_, host)| host)
    }
    strip_login(left).zip(strip_login(right)).map_or_else(
        || left.eq_ignore_ascii_case(right),
        |(left, right)| left.eq_ignore_ascii_case(right),
    )
}

pub(super) async fn copy_identity(target: &EditorTarget) -> Option<EditorTarget> {
    match target {
        EditorTarget::Local(path) => Some(EditorTarget::Local(
            tokio::fs::canonicalize(path).await.ok()?,
        )),
        EditorTarget::Remote {
            path,
            client,
            identity,
        } => Some(EditorTarget::Remote {
            path: client.canonicalize(path).await.ok()?,
            client: client.clone(),
            identity: identity.clone(),
        }),
    }
}

pub(super) struct CopyDifference {
    difference: Difference,
    version: String,
    byte_details: String,
}

pub(super) fn copy_difference(
    original: &[u8],
    replacement: &[u8],
    settings: &TextSettings,
) -> Result<CopyDifference, String> {
    let (original_text, original_bom) = decode(original, &settings.encoding)
        .map_err(|_| "无法按当前保存编码核对目标文件。请使用新文件名。")?;
    let (replacement_text, replacement_bom) = decode(replacement, &settings.encoding)?;
    let original_round_trip = TextSettings {
        encoding: settings.encoding.clone(),
        bom: original_bom,
        ..TextSettings::default()
    };
    if encode(&original_text, &original_round_trip)? != original {
        return Err("目标包含无法无损审阅的原始字节。请使用新文件名。".into());
    }
    let difference = build_difference(&original_text, &replacement_text)?;
    let eol = |text: &str| {
        let crlf = text.matches("\r\n").count();
        let lf = text.matches('\n').count() - crlf;
        let cr = text.matches('\r').count() - crlf;
        format!("CRLF {crlf} · LF {lf} · CR {cr}")
    };
    let original_hash = fingerprint(original);
    let replacement_hash = fingerprint(replacement);
    let version = format!(
        "目标现有版本 {} 字节 / SHA-256 {}\n待写版本 {} 字节 / SHA-256 {}",
        original.len(),
        &original_hash[..12],
        replacement.len(),
        &replacement_hash[..12],
    );
    let bom = |value| {
        if value {
            "含 UTF-8 BOM"
        } else {
            "无 UTF-8 BOM"
        }
    };
    let byte_details = format!(
        "按 {} 解码。左侧 {} · {}；右侧 {} · {}。",
        settings.encoding,
        bom(original_bom),
        eol(&original_text),
        bom(replacement_bom),
        eol(&replacement_text),
    );
    Ok(CopyDifference {
        difference,
        version,
        byte_details,
    })
}

impl EditorView {
    pub(super) fn show_create_copy(
        &self,
        detail: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        confirm: impl FnOnce(&mut EditorView, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let owner = cx.weak_entity();
        let confirm = std::rc::Rc::new(RefCell::new(Some(confirm)));
        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = WorkspaceTheme::read(cx);
            let owner = owner.clone();
            let confirm = confirm.clone();
            workbench_dialog(dialog, px(580.), theme)
                .title("创建远程副本？")
                .child(dialog_body(theme).child(Label::new(detail.clone())))
                .footer(
                    dialog_footer(theme)
                        .child(
                            pointer_button("editor-confirm-copy-cancel")
                                .label("取消")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            pointer_button("editor-confirm-copy-write")
                                .label("确认创建副本")
                                .primary()
                                .on_click(move |_, window, cx| {
                                    if let Some(confirm) = confirm.borrow_mut().take() {
                                        window.close_dialog(cx);
                                        let _ =
                                            owner.update(cx, |view, cx| confirm(view, window, cx));
                                    }
                                }),
                        ),
                )
        });
    }

    pub(super) fn review_local_copy(
        &mut self,
        target: EditorTarget,
        intent: EditorIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (EditorTarget::Local(source), EditorTarget::Local(destination)) =
            (&self.target, target)
        else {
            return;
        };
        let Some(scope) = self.visible_scope(cx) else {
            return;
        };
        let source = source.clone();
        let settings = self.settings.clone();
        let storage = self.storage.clone();
        let text = self.engine.read(cx).value().to_string();
        let checking = scope.clone();
        self.perform(
            window,
            cx,
            async move {
                let review: EditorLocalCopyDestination =
                    review_editor_local_copy_destination(&destination, Some(&source), &checking)
                        .await
                        .map_err(copy_write_error)?;
                if review.original().is_some() {
                    ensure_target_draft_clear(
                        &EditorTarget::Local(review.path().to_owned()),
                        storage.as_ref(),
                    )
                    .await?;
                }
                let source_name = source.to_string_lossy().into_owned();
                let language = ConfigLanguage::for_path(&review.path().to_string_lossy());
                let original = review.original().map(|snapshot| snapshot.bytes.clone());
                let (bytes, new_text, settings, comparison) =
                    tokio::task::spawn_blocking(move || {
                        if let Some(language) = language {
                            language.validate(&text)?;
                        }
                        let bytes = encode(&text, &settings)?;
                        let (new_text, bom) = decode(&bytes, &settings.encoding)?;
                        let comparison = original
                            .as_ref()
                            .map(|original| copy_difference(original, &bytes, &settings))
                            .transpose()?;
                        Ok::<_, String>((
                            bytes,
                            new_text,
                            TextSettings { bom, ..settings },
                            comparison,
                        ))
                    })
                    .await
                    .map_err(|_| "本机副本校验任务已中断。")??;
                Ok((review, source_name, bytes, new_text, settings, comparison))
            },
            move |view,
                  (review, source_name, bytes, new_text, settings, comparison),
                  window,
                  cx| {
                let target = EditorTarget::Local(review.path().to_owned());
                if scope.is_cancelled()
                    || !view.still_intends(&intent, cx)
                    || !view.can_copy_to(&target, cx)
                {
                    view.message("来源已变化或目标正在编辑，未另存。", true, cx);
                    return;
                }
                let overwrite = comparison.is_some();
                let location = format!("本机来源 {source_name}\n本机目标 {}", target.path());
                let write = move |view: &mut EditorView,
                                  window: &mut Window,
                                  cx: &mut Context<EditorView>| {
                    if scope.is_cancelled()
                        || !view.still_intends(&intent, cx)
                        || !view.can_copy_to(&target, cx)
                    {
                        view.message("来源已变化或目标正在编辑，未另存。", true, cx);
                        return;
                    }
                    let Some(reservation) = CopyWrite::acquire(target.clone(), &scope) else {
                        view.message("另一个编辑器正在使用该目标，未另存。", true, cx);
                        return;
                    };
                    let storage = view.storage.clone();
                    let written = target.clone();
                    view.perform(
                        window,
                        cx,
                        async move {
                            let draft_lock = match review.original() {
                                Some(original) => Some(
                                    store_copy_backup(
                                        storage.as_ref().ok_or("无法建立目标备份，未覆盖文件。")?,
                                        &written,
                                        original,
                                        &reservation.cancel,
                                    )
                                    .await?,
                                ),
                                None => None,
                            };
                            let snapshot = write_reviewed_editor_local_copy(
                                review,
                                bytes,
                                reservation.cancel.clone(),
                            )
                            .await
                            .map_err(copy_write_error)?;
                            drop(draft_lock);
                            let binding = match storage {
                                Some(storage) => {
                                    super::drafts::read_binding(written, storage).await
                                }
                                None => Ok(None),
                            };
                            Ok((snapshot, binding, reservation))
                        },
                        move |view, (snapshot, binding, _reservation), window, cx| {
                            if !view.still_intends(&intent, cx) || !view.can_copy_to(&target, cx) {
                                view.message("副本已保存。原标签和未保存编辑仍保留。", false, cx);
                                return;
                            }
                            view.copy_identity = Some(target.clone());
                            view.target = target;
                            view.install(snapshot, new_text, settings, window, cx);
                            view.install_binding(binding, "文件已保存。", cx);
                            if !view.failed {
                                view.message(
                                    if overwrite {
                                        "已备份并覆盖本机目标，来源草稿已保留。"
                                    } else {
                                        "已保存。"
                                    },
                                    false,
                                    cx,
                                );
                            }
                        },
                    );
                };
                if let Some(comparison) = comparison {
                    view.show_copy_difference(location, comparison, window, cx, write);
                } else {
                    write(view, window, cx);
                }
            },
        );
    }

    pub(super) fn can_copy_to(&self, target: &EditorTarget, cx: &App) -> bool {
        self.workspace
            .as_ref()
            .and_then(|(workspace, tab)| Some((workspace.upgrade()?, *tab)))
            .is_some_and(|(workspace, tab)| {
                let workspace = workspace.read(cx);
                workspace.shows(tab) && workspace.can_copy_to(tab, target, cx)
            })
    }

    pub(super) fn show_copy_difference(
        &self,
        location: String,
        comparison: CopyDifference,
        window: &mut Window,
        cx: &mut Context<Self>,
        confirm: impl FnOnce(&mut EditorView, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let unreviewable = comparison.difference.limited || comparison.difference.clipped_lines;
        let has_changes = !comparison.difference.files.is_empty();
        let diff =
            cx.new(|cx| DiffState::new(comparison.difference.files, cx).with_mode(DiffMode::Split));
        let owner = cx.weak_entity();
        let confirm = std::rc::Rc::new(RefCell::new(Some(confirm)));
        let reviewed = std::time::Instant::now();
        let width = (window.viewport_size().width - px(52.)).min(px(980.));
        let height = (window.viewport_size().height - px(110.)).min(px(660.));
        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = WorkspaceTheme::read(cx);
            let owner = owner.clone();
            let confirm = confirm.clone();
            workbench_dialog(dialog, width, theme).title("核对覆盖目标的差异").h(height)
                .child(dialog_body(theme).min_h_0().h_full()
                    .child(dialog_path(location.clone(), theme))
                    .child(Label::new(comparison.version.clone()))
                    .child(Label::new(comparison.byte_details.clone()))
                    .child(Label::new("左侧为目标文件当前内容，右侧为将写入的版本。覆盖前会在本机保存原件备份。"))
                    .children(unreviewable.then(|| Label::new("部分差异无法完整显示。请使用另一文件名。")))
                    .children(comparison.difference.omissions.iter().flatten().map(|note| Label::new(note.clone())))
                    .children((!has_changes).then(|| Label::new("没有可见文本差异，请核对上方的编码和版本信息。")))
                    .children(has_changes.then(|| div().flex_1().min_h_0().h(relative(1.)).child(Diff::new(&diff)))))
                .footer(dialog_footer(theme)
                    .child(pointer_button("editor-copy-overwrite-cancel").label("返回编辑")
                        .on_click(|_, window, cx| window.close_dialog(cx)))
                    .children((!unreviewable).then(|| pointer_button("editor-copy-overwrite-confirm")
                        .label("备份并覆盖目标").danger()
                        .on_click(move |_, window, cx| {
                            if let Some(confirm) = confirm.borrow_mut().take() {
                                window.close_dialog(cx);
                                let _ = owner.update(cx, |view, cx| {
                                    if reviewed.elapsed() >= COPY_REVIEW_LIFETIME {
                                        view.message("覆盖审阅已过期，请重新核对目标。", true, cx);
                                    } else {
                                        confirm(view, window, cx);
                                    }
                                });
                            }
                        }))))
        });
    }
}

pub(super) async fn store_copy_backup(
    storage: &super::EditorStorage,
    target: &EditorTarget,
    expected: &FileSnapshot,
    cancel: &CancellationToken,
) -> Result<std::fs::File, String> {
    let lock = {
        let storage = storage.clone();
        tokio::task::spawn_blocking(move || storage.lock_drafts())
            .await
            .map_err(|_| "草稿核对任务已中断，未覆盖文件。")??
    };
    ensure_target_draft_clear(target, Some(storage)).await?;
    if cancel.is_cancelled() || &target.read().await.map_err(copy_write_error)? != expected {
        return Err("文件或编辑状态已变化，未覆盖文件。".into());
    }
    let key = normalized_backup_key(target)
        .await
        .ok_or("无法核对目标备份身份，未覆盖文件。")?;
    let storage = storage.clone();
    let bytes = expected.bytes.clone();
    tokio::task::spawn_blocking(move || storage.backup(&key, bytes))
        .await
        .map_err(|_| "目标备份写入任务已中断，未覆盖文件。")??;
    Ok(lock)
}

pub(super) async fn ensure_target_draft_clear(
    target: &EditorTarget,
    storage: Option<&super::EditorStorage>,
) -> Result<(), String> {
    let storage = storage
        .cloned()
        .ok_or("无法核对目标的编辑器草稿，未覆盖文件。")?;
    let binding = super::drafts::read_binding(target.clone(), storage).await?;
    if binding.is_none_or(|binding| binding.record.is_some()) {
        return Err("目标有独立草稿或无法核对其归属。请先打开目标处理草稿。".into());
    }
    Ok(())
}

pub(super) async fn normalized_backup_key(target: &EditorTarget) -> Option<super::DocumentKey> {
    match target {
        EditorTarget::Local(path) => {
            let canonical = tokio::fs::canonicalize(path).await.ok()?;
            Some(super::DocumentKey::Local(local_draft_spelling(&canonical)?))
        }
        EditorTarget::Remote { .. } => target.key(),
    }
}

pub(super) fn copy_write_error(error: FileError) -> String {
    match error {
        FileError::Conflict => "目标已存在或审阅期间发生变化，未覆盖文件。".into(),
        FileError::CommitUnconfirmed(message) => format!("{message} 请手工核对目标后再操作。"),
        _ => error.to_string(),
    }
}
