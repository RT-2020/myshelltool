use gpui_kit::component::{
    Selectable, Sizable,
    button::ButtonVariants,
    input::{Input, Position, RopeExt},
};
use gpui_kit::{
    Context, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use myshelltool_core::text_codec::{EolKind, detect_eol};
use std::path::Path;

use crate::{
    editor::{
        LineEndings,
        formatting::{JsonLayout, jump_line, reformat_json},
        validation::ConfigLanguage,
    },
    theme::{ButtonCursorExt, WorkspaceTheme, pointer_button},
};

use super::{EditorView, folding, highlight, preview::PreviewMode};

impl EditorView {
    pub(super) fn document_tools(
        &self,
        theme: WorkspaceTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let usable = self.loaded.is_some() && !self.busy;
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(
                pointer_button("editor-search-text")
                    .small()
                    .ghost()
                    .label("查找")
                    .tooltip("Ctrl+F")
                    .disabled_with_cursor(!usable)
                    .on_click(cx.listener(|view, _, window, cx| view.open_find(false, window, cx))),
            )
            .child(
                pointer_button("editor-replace-text")
                    .small()
                    .ghost()
                    .label("替换")
                    .tooltip("Ctrl+Shift+F")
                    .disabled_with_cursor(!self.can_edit_body())
                    .on_click(cx.listener(|view, _, window, cx| view.open_find(true, window, cx))),
            )
            .when(!self.jump_open, |row| {
                row.child(
                    pointer_button("editor-jump")
                        .small()
                        .ghost()
                        .label("跳行")
                        .tooltip("Ctrl+G")
                        .disabled_with_cursor(!usable)
                        .on_click(cx.listener(|view, _, window, cx| view.open_jump(window, cx))),
                )
            })
            .when(self.jump_open, |row| {
                row.child(
                    div()
                        .track_focus(&self.jump_focus)
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .w(px(78.))
                                .child(Input::new(&self.jump).small().aria_label("跳转到行")),
                        )
                        .child(
                            pointer_button("editor-submit-jump")
                                .small()
                                .ghost()
                                .label("跳转")
                                .on_click(
                                    cx.listener(|view, _, window, cx| view.submit_jump(window, cx)),
                                ),
                        )
                        .child(
                            pointer_button("editor-cancel-jump")
                                .small()
                                .ghost()
                                .label("取消跳行")
                                .on_click(
                                    cx.listener(|view, _, window, cx| view.close_jump(window, cx)),
                                ),
                        ),
                )
            })
            .when(
                ConfigLanguage::for_path(&self.target.path()) == Some(ConfigLanguage::Json),
                |row| {
                    row.child(
                        pointer_button("editor-json-format")
                            .small()
                            .ghost()
                            .label("格式化 JSON")
                            .disabled_with_cursor(!self.can_edit_body())
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.format_json(JsonLayout::Indented, window, cx)
                            })),
                    )
                    .child(
                        pointer_button("editor-json-minify")
                            .small()
                            .ghost()
                            .label("压缩 JSON")
                            .disabled_with_cursor(!self.can_edit_body())
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.format_json(JsonLayout::Compact, window, cx)
                            })),
                    )
                },
            )
            .when(
                folding::supports(highlight::language_for_path(Path::new(&self.target.path()))),
                |row| {
                    row.child(
                        pointer_button("editor-fold-all")
                            .small()
                            .ghost()
                            .label("折叠全部")
                            .disabled_with_cursor(!usable)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.fold_document(true, window, cx)
                            })),
                    )
                    .child(
                        pointer_button("editor-unfold-all")
                            .small()
                            .ghost()
                            .label("展开全部")
                            .disabled_with_cursor(!usable)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.fold_document(false, window, cx)
                            })),
                    )
                },
            )
            .when(self.preview.is_markdown(), |row| {
                row.child(
                    div()
                        .flex()
                        .gap_1()
                        .items_center()
                        .text_color(theme.muted)
                        .children(
                            [
                                ("editor-preview-edit", "仅编辑", PreviewMode::Edit),
                                ("editor-preview-split", "分栏预览", PreviewMode::Split),
                                ("editor-preview-only", "仅预览", PreviewMode::Preview),
                            ]
                            .into_iter()
                            .map(|(id, label, mode)| {
                                pointer_button(id)
                                    .small()
                                    .outline()
                                    .label(label)
                                    .selected(self.preview.mode == mode)
                                    .disabled_with_cursor(!usable)
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.set_preview_mode(mode, window, cx)
                                    }))
                            }),
                        ),
                )
            })
    }

    pub(super) fn handle_document_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = &event.keystroke;
        if event.prefer_character_input || key.modifiers.alt || key.modifiers.platform {
            return;
        }
        if key.key == "escape" && self.jump_open {
            self.close_jump(window, cx);
        } else if key.key == "escape" && self.replacement.open {
            self.hide_replace(window, cx);
        } else if key.modifiers.control && key.key == "g" && !key.modifiers.shift {
            if !event.is_held {
                self.open_jump(window, cx);
            }
        } else if key.modifiers.control && key.modifiers.shift && key.key == "f" {
            if !event.is_held {
                self.open_find(true, window, cx);
            }
        } else if key.modifiers.control && key.key == "s" {
            if !event.is_held {
                if key.modifiers.shift {
                    self.save_as(false, window, cx);
                } else {
                    self.save(false, window, cx);
                }
            }
        } else {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn can_edit_body(&self) -> bool {
        !self.busy
            && self
                .loaded
                .as_ref()
                .is_some_and(|loaded| !loaded.snapshot.read_only)
    }

    pub(super) fn open_find(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.loaded.is_none() || self.busy || replace && !self.can_edit_body() {
            return;
        }
        self.show_editor_body();
        self.show_document_search(replace, window, cx);
    }

    fn open_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loaded.is_none() || self.busy {
            return;
        }
        self.show_editor_body();
        self.jump_open = true;
        self.jump.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn submit_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.jump_open || self.busy {
            return;
        }
        let lines = self.engine.read(cx).text().lines_len();
        let Some(line) = jump_line(&self.jump.read(cx).value(), lines) else {
            self.message(format!("请输入 1 到 {lines} 之间的行号。"), true, cx);
            return;
        };
        self.jump_open = false;
        self.engine.update(cx, |engine, cx| {
            let position = Position::new(line, 0);
            engine.unfold_at(position, cx);
            engine.set_cursor_position(position, window, cx);
        });
        cx.notify();
    }

    fn close_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.jump_open = false;
        self.engine
            .update(cx, |engine, cx| engine.focus(window, cx));
        cx.notify();
    }

    fn show_editor_body(&mut self) {
        if self.preview.mode == PreviewMode::Preview {
            self.preview.mode = PreviewMode::Split;
        }
    }

    fn fold_document(&mut self, fold: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.loaded.is_none() || self.busy {
            return;
        }
        if fold && self.engine.read(cx).fold_candidates().is_empty() {
            self.message("当前没有可折叠的代码块。", false, cx);
            return;
        }
        self.show_editor_body();
        self.engine.update(cx, |engine, cx| {
            if fold {
                engine.fold_all(cx);
            } else {
                engine.unfold_all(cx);
            }
            engine.focus(window, cx);
        });
        cx.notify();
    }

    fn format_json(&mut self, layout: JsonLayout, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_edit_body()
            || ConfigLanguage::for_path(&self.target.path()) != Some(ConfigLanguage::Json)
        {
            return;
        }
        let content = self.engine.read(cx).value();
        let eol = match self.settings.eol {
            LineEndings::Crlf => "\r\n",
            LineEndings::Preserve if detect_eol(&content) == EolKind::Crlf => "\r\n",
            _ => "\n",
        };
        match reformat_json(&content, layout, eol) {
            Ok(updated) if updated.as_str() != content.as_ref() => {
                self.engine.update(cx, |engine, cx| {
                    engine.replace_all(updated, window, cx);
                    engine.focus(window, cx);
                });
                self.recheck_dirty(cx);
                cx.notify();
            }
            Ok(_) => self.message("JSON 已是所选格式。", false, cx),
            Err(error) => self.message(error, true, cx),
        }
    }
}
