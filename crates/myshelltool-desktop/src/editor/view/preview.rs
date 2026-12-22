use std::{ops::Range, path::Path, time::Duration};

use gpui_kit::{
    Context, FontStyle, FontWeight, HighlightStyle, InteractiveElement, IntoElement, ParentElement,
    Role, StatefulInteractiveElement, Styled, StyledText, Window, div, px,
};
use markdown::{ParseOptions, mdast::Node};

use crate::theme::{MONO_FONT, WorkspaceTheme};

use super::EditorView;

const MAX_PREVIEW_BYTES: usize = 256 * 1024;
const MAX_BLOCKS: usize = 1600;
const MAX_DEPTH: usize = 32;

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
    Empty,
    Pending,
    Content(Vec<Block>),
    Limited,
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
            document: PreviewDocument::Empty,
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
            self.document = PreviewDocument::Empty;
        }
    }

    pub(super) fn render(&self, theme: WorkspaceTheme) -> impl IntoElement {
        let message = match &self.document {
            PreviewDocument::Empty => Some("没有可预览的正文。"),
            PreviewDocument::Pending => Some("正在更新预览…"),
            PreviewDocument::Limited => Some("内容超过预览限制，仍可在编辑区查看完整文件。"),
            PreviewDocument::Content(_) => None,
        };
        let blocks = match &self.document {
            PreviewDocument::Content(blocks) => blocks.as_slice(),
            _ => &[],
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
                    .children(blocks.iter().map(|block| {
                        let text = block.text.clone();
                        let styles = block
                            .spans
                            .iter()
                            .map(|(range, style)| (range.clone(), style.paint(theme)))
                            .collect::<Vec<_>>();
                        let element = div()
                            .min_w_0()
                            .ml(px(f32::from(block.indent) * 12.))
                            .whitespace_normal()
                            .text_color(theme.text);
                        let element = match block.kind {
                            Kind::Heading(depth) => element
                                .font_weight(FontWeight::BOLD)
                                .text_size(px(match depth {
                                    1 => 24.,
                                    2 => 21.,
                                    _ => 17.,
                                })),
                            Kind::Code => element
                                .font_family(MONO_FONT)
                                .bg(theme.panel)
                                .rounded_sm()
                                .p_2(),
                            Kind::Table => element
                                .font_family(MONO_FONT)
                                .border_b_1()
                                .border_color(theme.border)
                                .pb_1(),
                            Kind::Quote => element
                                .border_l_2()
                                .border_color(theme.accent_soft)
                                .pl_2()
                                .text_color(theme.muted),
                            Kind::Line => return element.h(px(1.)).bg(theme.border),
                            Kind::Paragraph => element,
                        };
                        element.child(StyledText::new(text).with_highlights(styles))
                    })),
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
            self.preview.document = PreviewDocument::Limited;
            return;
        }
        if source.len() == 0 {
            self.preview.document = PreviewDocument::Empty;
            return;
        }
        let source = source.to_string();
        let runtime = self.runtime.clone();
        let wait = cx.background_executor().timer(Duration::from_millis(165));
        if !matches!(self.preview.document, PreviewDocument::Content(_)) {
            self.preview.document = PreviewDocument::Pending;
        }
        self.preview_work = Some(cx.spawn(async move |view, cx| {
            wait.await;
            let parsed = runtime
                .spawn_blocking(move || build_document(&source))
                .await
                .unwrap_or(PreviewDocument::Limited);
            let _ = view.update(cx, |view, cx| {
                if view.preview.revision == revision {
                    view.preview.document = parsed;
                    view.preview_work = None;
                    cx.notify();
                }
            });
        }));
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Heading(u8),
    Paragraph,
    Quote,
    Table,
    Code,
    Line,
}

struct Block {
    kind: Kind,
    indent: u8,
    text: String,
    spans: Vec<(Range<usize>, Emphasis)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Emphasis {
    bold: bool,
    italic: bool,
    code: bool,
}

impl Emphasis {
    fn paint(self, theme: WorkspaceTheme) -> HighlightStyle {
        HighlightStyle {
            color: self.code.then_some(theme.accent),
            font_weight: self.bold.then_some(FontWeight::BOLD),
            font_style: self.italic.then_some(FontStyle::Italic),
            ..HighlightStyle::default()
        }
    }
}

fn build_document(source: &str) -> PreviewDocument {
    if source.len() > MAX_PREVIEW_BYTES {
        return PreviewDocument::Limited;
    }
    let Ok(node) = markdown::to_mdast(source, &ParseOptions::gfm()) else {
        return PreviewDocument::Limited;
    };
    let mut blocks = Vec::new();
    if !build_blocks(&node, &mut blocks, "", 0, false, 0) {
        return PreviewDocument::Limited;
    }
    if blocks.is_empty() {
        PreviewDocument::Empty
    } else {
        PreviewDocument::Content(blocks)
    }
}

fn build_blocks(
    node: &Node,
    out: &mut Vec<Block>,
    prefix: &str,
    indent: u8,
    quote: bool,
    depth: usize,
) -> bool {
    if out.len() >= MAX_BLOCKS || depth > MAX_DEPTH {
        return false;
    }
    let recurse = |children: &[Node], out: &mut Vec<Block>, prefix: &str, indent, quote| {
        children.iter().enumerate().all(|(index, child)| {
            build_blocks(
                child,
                out,
                if index == 0 { prefix } else { "" },
                indent,
                quote,
                depth + 1,
            )
        })
    };
    match node {
        Node::Root(root) => return recurse(&root.children, out, "", indent, quote),
        Node::Blockquote(node) => return recurse(&node.children, out, prefix, indent + 1, true),
        Node::List(node) => {
            return node.children.iter().enumerate().all(|(index, child)| {
                let marker = if node.ordered {
                    format!("{}. ", node.start.unwrap_or(1).saturating_add(index as u32))
                } else {
                    "• ".into()
                };
                build_blocks(child, out, &marker, indent + 1, quote, depth + 1)
            });
        }
        Node::ListItem(node) => {
            let mark = match node.checked {
                Some(true) => "☑ ",
                Some(false) => "☐ ",
                None => "",
            };
            return recurse(
                &node.children,
                out,
                &format!("{prefix}{mark}"),
                indent,
                quote,
            );
        }
        Node::Table(node) => return recurse(&node.children, out, "", indent, quote),
        Node::FootnoteDefinition(node) => return recurse(&node.children, out, "", indent, quote),
        _ => {}
    }
    let mut block = Block {
        kind: if quote { Kind::Quote } else { Kind::Paragraph },
        indent,
        text: prefix.to_owned(),
        spans: Vec::new(),
    };
    match node {
        Node::Heading(node) => {
            block.kind = Kind::Heading(node.depth);
            if !inline_nodes(&node.children, &mut block, Emphasis::default(), depth + 1) {
                return false;
            }
        }
        Node::Paragraph(node) => {
            if !inline_nodes(&node.children, &mut block, Emphasis::default(), depth + 1) {
                return false;
            }
        }
        Node::Code(node) => {
            block.kind = Kind::Code;
            block.text.push_str(&node.value);
        }
        Node::TableRow(node) => {
            block.kind = Kind::Table;
            for (index, cell) in node.children.iter().enumerate() {
                if index > 0 {
                    block.text.push_str("  │  ");
                }
                if !inline_node(cell, &mut block, Emphasis::default(), depth + 1) {
                    return false;
                }
            }
        }
        Node::ThematicBreak(_) => block.kind = Kind::Line,
        // HTML/MDX, definitions and any unknown syntax never become renderable objects.
        _ => return true,
    }
    out.push(block);
    true
}

fn inline_nodes(nodes: &[Node], block: &mut Block, style: Emphasis, depth: usize) -> bool {
    nodes
        .iter()
        .all(|node| inline_node(node, block, style, depth))
}

fn inline_node(node: &Node, block: &mut Block, style: Emphasis, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    let (text, style) = match node {
        Node::Strong(node) => {
            return inline_nodes(
                &node.children,
                block,
                Emphasis {
                    bold: true,
                    ..style
                },
                depth + 1,
            );
        }
        Node::Emphasis(node) => {
            return inline_nodes(
                &node.children,
                block,
                Emphasis {
                    italic: true,
                    ..style
                },
                depth + 1,
            );
        }
        Node::Delete(node) => return inline_nodes(&node.children, block, style, depth + 1),
        Node::Link(node) => return inline_nodes(&node.children, block, style, depth + 1),
        Node::LinkReference(node) => return inline_nodes(&node.children, block, style, depth + 1),
        Node::TableCell(node) => return inline_nodes(&node.children, block, style, depth + 1),
        Node::Text(node) => (node.value.as_str(), style),
        Node::InlineCode(node) => (
            node.value.as_str(),
            Emphasis {
                code: true,
                ..style
            },
        ),
        Node::Break(_) => ("\n", style),
        Node::Image(node) => (node.alt.as_str(), style),
        Node::ImageReference(node) => (node.alt.as_str(), style),
        _ => return true,
    };
    let start = block.text.len();
    block.text.push_str(text);
    if !text.is_empty() && style != Emphasis::default() {
        block.spans.push((start..block.text.len(), style));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_understands_blocks_and_never_materializes_html_image_or_link_targets() {
        let text = "# 标题\n\n- **bold** and [link](https://private.invalid/path)\n- ![image alt](file:///hidden)\n\n<script>hidden()</script>\n\n`literal`\n\n| a | b |\n| - | - |\n| c | d |";
        let PreviewDocument::Content(blocks) = build_document(text) else {
            panic!("valid preview");
        };
        assert!(matches!(blocks[0].kind, Kind::Heading(1)));
        assert!(
            blocks
                .iter()
                .any(|block| block.text.contains("bold and link") && !block.spans.is_empty())
        );
        assert!(blocks.iter().any(|block| block.text.contains("image alt")));
        assert!(blocks.iter().any(|block| matches!(block.kind, Kind::Table)));
        let painted = blocks
            .into_iter()
            .map(|block| block.text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !painted.contains("private.invalid")
                && !painted.contains("file:///")
                && !painted.contains("hidden()")
        );
        assert!(matches!(build_document(""), PreviewDocument::Empty));
    }
}
