use gpui_kit::component::{
    WindowExt,
    button::ButtonVariants,
    diff::{Diff, DiffFile, DiffMode, DiffState},
    label::Label,
};
use gpui_kit::{App, AppContext, Context, ParentElement, Styled, Window, div, px, relative};

use super::{EditorTarget, EditorView, TextSettings};
use crate::{
    dialog_style::{dialog_body, dialog_footer, dialog_path, workbench_dialog},
    editor::{decode, encode, storage::fingerprint},
    files::FileSnapshot,
    theme::{WorkspaceTheme, pointer_button},
};

#[derive(Clone)]
pub(super) struct SaveConflict {
    pub(super) id: u128,
    pub(super) target: EditorTarget,
    pub(super) snapshot: FileSnapshot,
}

#[derive(Clone)]
pub(super) struct EditorIntent {
    document: u64,
    text_hash: String,
    settings: TextSettings,
}

impl EditorView {
    pub(super) fn editor_intent(&self, cx: &App) -> EditorIntent {
        EditorIntent {
            document: self.document_generation,
            text_hash: fingerprint(self.engine.read(cx).value().as_bytes()),
            settings: self.settings.clone(),
        }
    }

    pub(super) fn still_intends(&self, intent: &EditorIntent, cx: &App) -> bool {
        self.document_generation == intent.document
            && self.settings == intent.settings
            && fingerprint(self.engine.read(cx).value().as_bytes()) == intent.text_hash
    }

    pub(super) fn review_conflict(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(conflict) = self.conflict.clone() else {
            return;
        };
        let intent = self.editor_intent(cx);
        let text = self.engine.read(cx).value().to_string();
        let settings = self.settings.clone();
        let original = conflict.snapshot.bytes.clone();
        self.perform(
            window,
            cx,
            async move {
                tokio::task::spawn_blocking(move || {
                    let (original_text, original_bom) = decode(&original, &settings.encoding)
                        .map_err(
                            |_| "无法按当前编码查看磁盘版本。请保留编辑并换一个另存文件名。",
                        )?;
                    let proposed = encode(&text, &settings)?;
                    let (proposed_text, proposed_bom) = decode(&proposed, &settings.encoding)?;
                    let mut difference = build_difference(&original_text, &proposed_text)?;
                    difference.bom_changed = original_bom != proposed_bom;
                    Ok(difference)
                })
                .await
                .map_err(|_| "差异计算任务中断。")?
            },
            move |view, difference, window, cx| {
                if !view.review_is_current(conflict.id, &intent, cx) {
                    view.message("编辑内容已变化，请重新查看差异。", true, cx);
                    return;
                }
                view.show_difference(conflict, intent, difference, window, cx);
            },
        );
    }

    pub(super) fn review_is_current(&self, id: u128, intent: &EditorIntent, cx: &App) -> bool {
        self.conflict
            .as_ref()
            .is_some_and(|conflict| conflict.id == id)
            && self.still_intends(intent, cx)
    }

    fn show_difference(
        &self,
        conflict: SaveConflict,
        intent: EditorIntent,
        difference: Difference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let has_text_changes = !difference.files.is_empty();
        let fallback = difference.limited;
        let bom_changed = difference.bom_changed;
        let omissions = difference.omissions;
        let clipped_lines = difference.clipped_lines;
        let diff = cx.new(|cx| DiffState::new(difference.files, cx).with_mode(DiffMode::Split));
        let height = (window.viewport_size().height - px(110.)).min(px(660.));
        let width = (window.viewport_size().width - px(52.)).min(px(980.));
        let target = conflict.target.path();
        let writable = !fallback
            && !conflict.snapshot.read_only
            && self.storage.is_some()
            && conflict.target.key().is_some();
        let reload_original = self.target.same_document(&conflict.target);
        let reviewed = conflict.snapshot.clone();
        let editor = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = WorkspaceTheme::read(cx);
            let overwrite = editor.clone();
            let reload = editor.clone();
            let retain = editor.clone();
            let overwrite_intent = intent.clone();
            let reload_intent = intent.clone();
            let reviewed = reviewed.clone();
            let id = conflict.id;
            workbench_dialog(dialog, width, theme)
                .title("核对保存差异")
                .h(height)
                .child(
                    dialog_body(theme)
                        .min_h_0()
                        .h_full()
                        .child(dialog_path(target.clone(), theme))
                        .child(Label::new(
                            "左侧是本次审阅的磁盘版本，右侧是准备写入的编辑版本。",
                        ))
                        .children(fallback.then(|| {
                            Label::new(
                                "差异过长，以下预览有省略。请使用另存为保存编辑，覆盖已停用。",
                            )
                        }))
                        .children(omissions.iter().flatten().enumerate().map(|(index, note)| {
                            Label::new(note.clone()).id(("editor-diff-omission", index))
                        }))
                        .children(
                            clipped_lines.then(|| Label::new("部分长行仅显示前 900 个字符。")),
                        )
                        .children((!has_text_changes).then(|| {
                            Label::new("没有可见文本差异，磁盘版本或保存设置仍可能不同。")
                        }))
                        .children(bom_changed.then(|| Label::new("两侧 UTF-8 BOM 设置不同。")))
                        .children(has_text_changes.then(|| {
                            div()
                                .flex_1()
                                .min_h_0()
                                .h(relative(1.))
                                .child(Diff::new(&diff))
                        })),
                )
                .footer(
                    dialog_footer(theme)
                        .child(
                            pointer_button("editor-diff-close")
                                .label("返回编辑")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            pointer_button("editor-diff-save-as")
                                .label("另存为…")
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = retain
                                        .update(cx, |view, cx| view.save_as(false, window, cx));
                                }),
                        )
                        .children(reload_original.then(|| {
                            pointer_button("editor-diff-reload")
                                .label("重新加载原路径…")
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = reload.update(cx, |view, cx| {
                                        if view.review_is_current(id, &reload_intent, cx) {
                                            view.reload_expected(
                                                view.settings.encoding.clone(),
                                                Some(reviewed.clone()),
                                                window,
                                                cx,
                                            );
                                        } else {
                                            view.message("编辑内容已变化，请重新核对。", true, cx);
                                        }
                                    });
                                })
                        }))
                        .children(writable.then(|| {
                            pointer_button("editor-diff-overwrite")
                                .label("确认覆盖审阅版本…")
                                .primary()
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = overwrite.update(cx, |view, cx| {
                                        view.confirm_reviewed_replace(
                                            id,
                                            overwrite_intent.clone(),
                                            window,
                                            cx,
                                        )
                                    });
                                })
                        })),
                )
        });
    }
}

pub(super) struct Difference {
    pub(super) files: Vec<DiffFile>,
    pub(super) limited: bool,
    bom_changed: bool,
    pub(super) omissions: [Option<String>; 2],
    pub(super) clipped_lines: bool,
}

const MAX_LINES: usize = 650;
const MAX_ROW_CHARS: usize = 900;

pub(super) fn build_difference(original: &str, edited: &str) -> Result<Difference, String> {
    if original == edited {
        return Ok(Difference {
            files: vec![],
            limited: false,
            bom_changed: false,
            omissions: [None, None],
            clipped_lines: false,
        });
    }
    let mut before = original.split_inclusive('\n').peekable();
    let mut after = edited.split_inclusive('\n').peekable();
    let mut preceding = 0;
    while before.peek() == after.peek() && before.peek().is_some() {
        before.next();
        after.next();
        preceding += 1;
    }
    // Removing the common trailing lines keeps an isolated edit fully
    // reviewable even if it sits in a large file.
    loop {
        match (before.clone().next_back(), after.clone().next_back()) {
            (Some(old), Some(new)) if old == new => {
                before.next_back();
                after.next_back();
            }
            _ => break,
        }
    }
    let before_count = before.clone().count();
    let after_count = after.clone().count();
    let limited_lines = before_count > MAX_LINES || after_count > MAX_LINES;
    let mut patch = String::from("--- disk.txt\n+++ editor.txt\n");
    let (omissions, clipped_lines) = if limited_lines {
        let head_before = before_count.min(MAX_LINES / 2);
        let head_after = after_count.min(MAX_LINES / 2);
        let tail_before = (before_count - head_before).min(MAX_LINES / 2);
        let tail_after = (after_count - head_after).min(MAX_LINES / 2);
        let end_before = before_count - tail_before;
        let end_after = after_count - tail_after;
        let clipped_first = append_hunk(
            &mut patch,
            &before.clone().take(head_before).collect::<Vec<_>>(),
            &after.clone().take(head_after).collect::<Vec<_>>(),
            preceding,
            preceding,
        );
        let clipped_last = append_hunk(
            &mut patch,
            &before.skip(end_before).collect::<Vec<_>>(),
            &after.skip(end_after).collect::<Vec<_>>(),
            preceding + end_before,
            preceding + end_after,
        );
        let omitted = |side, first, end| {
            (first < end).then(|| {
                format!(
                    "{side}第 {} 至 {} 行未显示。",
                    preceding + first + 1,
                    preceding + end
                )
            })
        };
        (
            [
                omitted("磁盘版本", head_before, end_before),
                omitted("编辑版本", head_after, end_after),
            ],
            clipped_first || clipped_last,
        )
    } else {
        (
            [None, None],
            append_hunk(
                &mut patch,
                &before.collect::<Vec<_>>(),
                &after.collect::<Vec<_>>(),
                preceding,
                preceding,
            ),
        )
    };
    let files = DiffFile::parse(&patch).map_err(|_| "无法生成差异预览，未写入任何文件。")?;
    Ok(Difference {
        files,
        limited: limited_lines || clipped_lines,
        bom_changed: false,
        omissions,
        clipped_lines,
    })
}

fn append_hunk(
    patch: &mut String,
    before: &[&str],
    after: &[&str],
    old_offset: usize,
    new_offset: usize,
) -> bool {
    if before.is_empty() && after.is_empty() {
        return false;
    }
    let mut clipped = false;
    let width = after.len() + 1;
    let mut lengths = vec![0u16; (before.len() + 1) * width];
    for i in (0..before.len()).rev() {
        for j in (0..after.len()).rev() {
            lengths[i * width + j] = if before[i] == after[j] {
                lengths[(i + 1) * width + j + 1] + 1
            } else {
                lengths[(i + 1) * width + j].max(lengths[i * width + j + 1])
            };
        }
    }
    let old_start = old_offset + usize::from(!before.is_empty());
    let new_start = new_offset + usize::from(!after.is_empty());
    use std::fmt::Write as _;
    let _ = writeln!(
        patch,
        "@@ -{old_start},{} +{new_start},{} @@",
        before.len(),
        after.len()
    );
    let (mut i, mut j) = (0, 0);
    while i < before.len() || j < after.len() {
        let (prefix, line) = if i < before.len() && j < after.len() && before[i] == after[j] {
            let line = before[i];
            i += 1;
            j += 1;
            (' ', line)
        } else if j == after.len()
            || (i < before.len() && lengths[(i + 1) * width + j] >= lengths[i * width + j + 1])
        {
            let line = before[i];
            i += 1;
            ('-', line)
        } else {
            let line = after[j];
            j += 1;
            ('+', line)
        };
        patch.push(prefix);
        let row = line.strip_suffix('\n').unwrap_or(line);
        for (index, ch) in row.chars().enumerate() {
            if index == MAX_ROW_CHARS {
                patch.push('…');
                clipped = true;
                break;
            }
            match ch {
                '\r' => patch.push_str("[CR]"),
                '\t' => patch.push('\t'),
                ch if ch.is_control() => {
                    let _ = write!(patch, "[U+{:04X}]", u32::from(ch));
                }
                ch => patch.push(ch),
            }
        }
        patch.push('\n');
        if !line.ends_with('\n') {
            patch.push_str("\\ No newline at end of file\n");
        }
    }
    clipped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_preserves_line_alignment_and_detects_eols_and_truncation() {
        let diff = build_difference("prefix\nold\nkeep\n", "prefix\nnew\nkeep\n").unwrap();
        let [file] = diff.files.as_slice() else {
            panic!("expected one reviewed file")
        };
        assert_eq!((file.additions(), file.deletions()), (1, 1));
        assert!(!diff.limited);
        let eol = build_difference("a\r\n", "a\n").unwrap();
        assert_eq!(eol.files[0].deletions(), 1);
        assert!(
            build_difference("", &"new\n".repeat(MAX_LINES + 1))
                .unwrap()
                .limited
        );
        assert!(
            build_difference(&"x".repeat(MAX_ROW_CHARS + 1), "new")
                .unwrap()
                .limited
        );
        assert!(build_difference("same", "same").unwrap().files.is_empty());
    }

    #[test]
    fn large_documents_keep_isolated_edits_reviewable_and_label_omitted_lines() {
        let unchanged = "unchanged\n".repeat(1_300);
        let before = format!("{unchanged}old\n{unchanged}");
        let after = format!("{unchanged}new\n{unchanged}");
        let isolated = build_difference(&before, &after).unwrap();
        assert!(!isolated.limited);
        assert_eq!(
            (isolated.files[0].additions(), isolated.files[0].deletions()),
            (1, 1)
        );
        assert!(
            isolated.files[0]
                .source_lines()
                .any(|(position, text)| position.line() == 1_301 && text == "new")
        );

        let before = (1..=900)
            .map(|line| format!("old-{line}\n"))
            .collect::<String>();
        let after = (1..=900)
            .map(|line| format!("new-{line}\n"))
            .collect::<String>();
        let separated = build_difference(&before, &after).unwrap();
        assert!(separated.limited);
        assert_eq!(
            separated.omissions[0].as_deref(),
            Some("磁盘版本第 326 至 575 行未显示。")
        );
        assert_eq!(
            separated.omissions[1].as_deref(),
            Some("编辑版本第 326 至 575 行未显示。")
        );
        assert!(
            separated.files[0]
                .source_lines()
                .any(|(position, text)| position.line() == 900 && text == "new-900")
        );
        assert!(
            !separated.files[0]
                .source_lines()
                .any(|(position, _)| position.line() == 400)
        );
    }
}
