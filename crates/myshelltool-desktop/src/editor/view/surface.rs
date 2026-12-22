use gpui_kit::component::{
    Sizable, WindowExt,
    button::ButtonVariants,
    input::{Editor, Replace, Search},
    scroll::ScrollableElement,
};
use gpui_kit::{
    Context, FontWeight, InteractiveElement, IntoElement, ParentElement, Render, Role,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px, relative,
};
use myshelltool_core::text_codec::{self, SUPPORTED_ENCODING_LABELS};

use super::{EditorView, preview::PreviewMode};
use crate::{
    dialog_style::{dialog_body, workbench_dialog},
    editor::{LineEndings, validation::ConfigLanguage},
    theme::{ButtonCursorExt, MONO_FONT, WorkspaceTheme, pointer_button},
};

impl Render for EditorView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let loaded = self.loaded.is_some();
        let usable = loaded && !self.busy;
        let backup = self.backup_label.is_some();
        let read_only = self
            .loaded
            .as_ref()
            .is_some_and(|loaded| loaded.snapshot.read_only);
        let can_save = usable && self.dirty && !read_only;
        let can_review_conflict = usable && self.conflict.is_some();
        let can_draft = usable && self.persistence().is_some();
        let eol_label = match self.settings.eol {
            LineEndings::Crlf => "CRLF",
            LineEndings::Lf => "LF",
            LineEndings::Preserve => match self
                .loaded
                .as_ref()
                .map(|loaded| text_codec::detect_eol(&loaded.text))
            {
                Some(text_codec::EolKind::Crlf) => "原样 CRLF",
                Some(text_codec::EolKind::Lf) => "原样 LF",
                Some(text_codec::EolKind::Mixed) => "保留混合换行",
                None => "原样",
            },
        };
        div()
            .id("native-editor")
            .flex()
            .flex_col()
            .flex_1()
            .gap(px(8.))
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .capture_key_down(cx.listener(Self::handle_document_key))
            .on_action(
                cx.listener(|view, _: &Search, window, cx| view.open_find(false, window, cx)),
            )
            .on_action(
                cx.listener(|view, _: &Replace, window, cx| view.open_find(true, window, cx)),
            )
            .child(
                div()
                    .id("editor-tools")
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .min_h_0()
                    .max_h(relative(0.48))
                    .gap(px(8.))
                    .overflow_y_scrollbar()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(MONO_FONT)
                                    .child(self.target.path()),
                            )
                            .when(self.dirty, |row| {
                                row.child(div().text_color(theme.warn).child("未保存"))
                            })
                            .when(read_only, |row| {
                                let notice = if backup {
                                    "只读备份 · 可查找、复制或另存副本"
                                } else {
                                    "只读 · 可查找、复制或另存副本"
                                };
                                row.child(
                                    div()
                                        .id("editor-read-only")
                                        .role(Role::Status)
                                        .aria_label(notice)
                                        .text_color(theme.muted)
                                        .child(notice),
                                )
                            })
                            .child(
                                pointer_button("editor-close")
                                    .small()
                                    .ghost()
                                    .label("关闭")
                                    .disabled_with_cursor(self.busy)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.request_close(window, cx)
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.))
                            .border_y_1()
                            .border_color(theme.border_soft)
                            .py(px(4.))
                            .child(
                                pointer_button("editor-save")
                                    .small()
                                    .primary()
                                    .label("保存")
                                    .disabled_with_cursor(!can_save)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.save(false, window, cx)
                                    })),
                            )
                            .child(
                                pointer_button("editor-save-as")
                                    .small()
                                    .ghost()
                                    .label("另存为")
                                    .disabled_with_cursor(!usable)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.save_as(false, window, cx)
                                    })),
                            )
                            .when(self.target.local() && !backup, |toolbar| {
                                toolbar.child(
                                    pointer_button("editor-upload-copy")
                                        .small()
                                        .ghost()
                                        .label("上传到远端")
                                        .disabled_with_cursor(!usable)
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.remote_copy(window, cx)
                                        })),
                                )
                            })
                            .child(
                                pointer_button("editor-reload")
                                    .small()
                                    .ghost()
                                    .label("重新加载")
                                    .disabled_with_cursor(self.busy || backup)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.reload_as(view.settings.encoding.clone(), window, cx)
                                    })),
                            )
                            .when_some(
                                ConfigLanguage::for_path(&self.target.path()),
                                |toolbar, language| {
                                    toolbar.child(
                                        pointer_button("editor-validate-config")
                                            .small()
                                            .ghost()
                                            .label(format!("校验 {}", language.name()))
                                            .disabled_with_cursor(!usable)
                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                view.check_configuration(language, window, cx)
                                            })),
                                    )
                                },
                            )
                            .child(
                                pointer_button("editor-draft-save")
                                    .small()
                                    .ghost()
                                    .label("保存草稿")
                                    .disabled_with_cursor(!can_draft)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.save_draft(window, cx)
                                    })),
                            )
                            .child(
                                pointer_button("editor-draft-load")
                                    .small()
                                    .ghost()
                                    .label("加载草稿")
                                    .disabled_with_cursor(!can_draft)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.load_draft(window, cx)
                                    })),
                            )
                            .child(
                                pointer_button("editor-backups")
                                    .small()
                                    .ghost()
                                    .label("备份")
                                    .disabled_with_cursor(!can_draft)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.show_backups(window, cx)
                                    })),
                            ),
                    )
                    .child(self.document_tools(theme, cx))
                    .when(self.replacement.open, |content| {
                        content.child(self.replacement_tools(theme, cx))
                    })
                    .when(!self.target.local(), |this| {
                        this.child(
                            div()
                                .text_size(px(12.))
                                .text_color(theme.muted)
                                .child("远程原位保存需要服务端支持原子替换。也可另存为新文件。"),
                        )
                    })
                    .when(self.busy, |this| {
                        this.child(
                            div()
                                .id("editor-status")
                                .role(Role::Status)
                                .text_color(theme.muted)
                                .child("正在处理文件…"),
                        )
                    })
                    .children(self.status.as_ref().filter(|_| !self.busy).map(|status| {
                        div()
                            .id("editor-status")
                            .role(Role::Status)
                            .aria_label(status.clone())
                            .text_color(if self.failed {
                                theme.danger
                            } else {
                                theme.muted
                            })
                            .child(status.clone())
                    }))
                    .when(can_review_conflict, |this| {
                        this.child(
                            pointer_button("editor-conflict-replace")
                                .small()
                                .label("查看保存差异…")
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.review_conflict(window, cx)
                                })),
                        )
                    }),
            )
            .children((self.draft_offer && !self.busy).then(|| {
                let label = "发现尚未写入当前文件的草稿";
                div()
                    .id("editor-draft-recovery")
                    .role(Role::Status)
                    .aria_label(label)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .child(label)
                    .child(
                        pointer_button("editor-recover-draft")
                            .small()
                            .primary()
                            .label("恢复草稿…")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.restore_offered_draft(window, cx)
                            })),
                    )
                    .child(
                        pointer_button("editor-discard-draft")
                            .small()
                            .outline()
                            .label("丢弃草稿…")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.discard_offered_draft(window, cx)
                            })),
                    )
                    .child(
                        pointer_button("editor-defer-draft")
                            .small()
                            .ghost()
                            .label("保留草稿")
                            .on_click(cx.listener(|view, _, _, cx| view.defer_draft_offer(cx))),
                    )
            }))
            .children(self.replacement_preview(theme, cx))
            .children({
                #[cfg(feature = "mcp")]
                {
                    self.suggestion_controls(cx)
                        .map(IntoElement::into_any_element)
                }
                #[cfg(not(feature = "mcp"))]
                {
                    None::<gpui_kit::AnyElement>
                }
            })
            .when(loaded, |this| {
                this.child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .overflow_hidden()
                        .gap_2()
                        .when(self.preview.mode != PreviewMode::Preview, |body| {
                            body.child(
                                div().flex_1().min_w_0().min_h_0().h_full().child(
                                    Editor::new(&self.engine)
                                        .h(relative(1.))
                                        .min_h_0()
                                        .w_full()
                                        .font_family(MONO_FONT)
                                        .readonly(self.busy || read_only)
                                        .aria_label(if backup {
                                            "只读备份正文"
                                        } else {
                                            "文件正文"
                                        }),
                                ),
                            )
                        })
                        .when(self.preview.mode != PreviewMode::Edit, |body| {
                            body.child(self.preview.render(theme))
                        }),
                )
            })
            .child(
                div()
                    .id("editor-document-status")
                    .flex()
                    .flex_shrink_0()
                    .min_h_0()
                    .max_h(relative(0.24))
                    .overflow_y_scrollbar()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(6.))
                            .items_center()
                            .text_size(px(12.))
                            .text_color(theme.muted)
                            .when(loaded, |row| {
                                let (line, column, total) = self.cursor_report;
                                let status = format!("行 {line}，列 {column}，共 {total} 行");
                                row.child(
                                    div()
                                        .id("editor-position")
                                        .role(Role::Status)
                                        .aria_label(status.clone())
                                        .child(status),
                                )
                            })
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(format!("编码 {}", self.settings.encoding)),
                            )
                            .child(
                                pointer_button("editor-encoding-open")
                                    .small()
                                    .ghost()
                                    .label("按编码读取…")
                                    .disabled_with_cursor(self.busy || backup)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.select_encoding(true, window, cx)
                                    })),
                            )
                            .child(
                                pointer_button("editor-encoding-save")
                                    .small()
                                    .ghost()
                                    .label("保存编码…")
                                    .disabled_with_cursor(!usable || read_only)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.select_encoding(false, window, cx)
                                    })),
                            )
                            .child(
                                pointer_button("editor-eol")
                                    .small()
                                    .ghost()
                                    .label(eol_label)
                                    .disabled_with_cursor(!usable || read_only)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.settings.eol = match view.settings.eol {
                                            LineEndings::Preserve => LineEndings::Lf,
                                            LineEndings::Lf => LineEndings::Crlf,
                                            LineEndings::Crlf => LineEndings::Preserve,
                                        };
                                        view.recheck_dirty(cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                pointer_button("editor-bom")
                                    .small()
                                    .ghost()
                                    .label(if self.settings.bom {
                                        "UTF-8 BOM"
                                    } else {
                                        "无 BOM"
                                    })
                                    .disabled_with_cursor(
                                        !usable || read_only || self.settings.encoding != "utf-8",
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.settings.bom = !view.settings.bom;
                                        view.recheck_dirty(cx);
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
    }
}

impl EditorView {
    fn select_encoding(&self, read: bool, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = WorkspaceTheme::read(cx);
            workbench_dialog(dialog, px(580.), theme)
                .overlay_closable(true)
                .title(if read {
                    "按编码重新读取"
                } else {
                    "选择保存编码"
                })
                .child(dialog_body(theme).child(
                    div().flex().flex_wrap().gap(px(8.)).children(
                        SUPPORTED_ENCODING_LABELS.iter().copied().enumerate().map(
                            |(index, label)| {
                                let view = view.clone();
                                pointer_button(("editor-encoding-option", index))
                                    .label(label)
                                    .outline()
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        let _ = view.update(cx, |view, cx| {
                                            if read {
                                                view.reload_as(label.into(), window, cx);
                                            } else {
                                                view.settings.encoding = label.to_owned();
                                                if label != "utf-8" {
                                                    view.settings.bom = false;
                                                }
                                                view.recheck_dirty(cx);
                                                cx.notify();
                                            }
                                        });
                                    })
                            },
                        ),
                    ),
                ))
        });
    }
}
