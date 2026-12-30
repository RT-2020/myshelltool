use std::{path::Path, time::Duration};

use gpui_kit::{
    Context, InteractiveElement, IntoElement, ParentElement, Role, StatefulInteractiveElement,
    Styled, Window, div,
};

use crate::{
    markdown_preview::{self, Document, MAX_PREVIEW_BYTES},
    theme::WorkspaceTheme,
};

use super::EditorView;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PreviewMode {
    Edit,
    Split,
    Preview,
}

pub(super) struct Preview {
    markdown: bool,
    pub mode: PreviewMode,
    document: PreviewDocument,
    revision: u64,
}

enum PreviewDocument {
    Pending,
    Parsed(Document),
}

impl Preview {
    pub(super) fn new(path: &str) -> Self {
        let markdown = Path::new(path)
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
            });
        Self {
            markdown,
            mode: if markdown {
                PreviewMode::Split
            } else {
                PreviewMode::Edit
            },
            document: PreviewDocument::Parsed(Document::Empty),
            revision: 0,
        }
    }

    pub(super) fn is_markdown(&self) -> bool {
        self.markdown
    }

    pub(super) fn retarget(&mut self, path: &str) {
        let next = Self::new(path);
        if self.markdown != next.markdown {
            self.markdown = next.markdown;
            self.mode = next.mode;
            self.document = PreviewDocument::Parsed(Document::Empty);
        }
    }

    pub(super) fn render(&self, theme: WorkspaceTheme) -> impl IntoElement {
        let message = match &self.document {
            PreviewDocument::Parsed(Document::Empty) => Some("没有可预览的正文。"),
            PreviewDocument::Pending => Some("正在更新预览…"),
            PreviewDocument::Parsed(Document::Limited) => {
                Some("内容超过预览限制，仍可在编辑区查看完整文件。")
            }
            PreviewDocument::Parsed(Document::Content(_)) => None,
        };
        let content = match &self.document {
            PreviewDocument::Parsed(document) => Some(document.render(theme, false)),
            PreviewDocument::Pending => None,
        };
        div()
            .id("editor-markdown-preview")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_y_scroll()
            .border_1()
            .border_color(theme.border)
            .rounded_sm()
            .bg(theme.panel_alt)
            .p_3()
            .child(
                div()
                    .id("editor-preview-heading")
                    .role(Role::Label)
                    .aria_label("Markdown 预览")
                    .text_sm()
                    .text_color(theme.muted)
                    .child("Markdown 预览"),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(message.map(|message| div().text_color(theme.muted).child(message)))
                    .children(content),
            )
    }
}

impl EditorView {
    pub(super) fn set_preview_mode(
        &mut self,
        mode: PreviewMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.preview.is_markdown() || self.loaded.is_none() || self.preview.mode == mode {
            return;
        }
        self.preview.mode = mode;
        if mode == PreviewMode::Edit {
            self.preview_work.take();
        }
        if mode != PreviewMode::Preview {
            self.engine
                .update(cx, |engine, cx| engine.focus(window, cx));
        }
        self.queue_preview(cx);
        cx.notify();
    }

    pub(super) fn queue_preview(&mut self, cx: &mut Context<Self>) {
        self.preview_work.take();
        self.preview.revision = self.preview.revision.wrapping_add(1);
        let revision = self.preview.revision;
        if !self.preview.is_markdown()
            || self.preview.mode == PreviewMode::Edit
            || self.loaded.is_none()
        {
            return;
        }
        let source = self.engine.read(cx).text();
        if source.len() > MAX_PREVIEW_BYTES {
            self.preview.document = PreviewDocument::Parsed(Document::Limited);
            return;
        }
        if source.len() == 0 {
            self.preview.document = PreviewDocument::Parsed(Document::Empty);
            return;
        }
        let source = source.to_string();
        let runtime = self.runtime.clone();
        let wait = cx.background_executor().timer(Duration::from_millis(165));
        if !matches!(
            self.preview.document,
            PreviewDocument::Parsed(Document::Content(_))
        ) {
            self.preview.document = PreviewDocument::Pending;
        }
        self.preview_work = Some(cx.spawn(async move |view, cx| {
            wait.await;
            let parsed = runtime
                .spawn_blocking(move || markdown_preview::parse(&source))
                .await
                .unwrap_or(Document::Limited);
            let _ = view.update(cx, |view, cx| {
                if view.preview.revision == revision {
                    view.preview.document = PreviewDocument::Parsed(parsed);
                    view.preview_work = None;
                    cx.notify();
                }
            });
        }));
    }
}
