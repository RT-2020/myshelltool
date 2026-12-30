use std::ops::Range;

use gpui_kit::{
    FontStyle, FontWeight, HighlightStyle, InteractiveElement, IntoElement, ParentElement, Role,
    StatefulInteractiveElement, StrikethroughStyle, Styled, StyledText, div, px,
};
use markdown::{ParseOptions, mdast::Node};

use crate::theme::{MONO_FONT, WorkspaceTheme};

pub(crate) const MAX_PREVIEW_BYTES: usize = 256 * 1024;
const MAX_BLOCKS: usize = 1600;
const MAX_DEPTH: usize = 32;

pub(crate) enum Document {
    Empty,
    Content(Vec<Block>),
    Limited,
}

impl Document {
    pub(crate) fn render(&self, theme: WorkspaceTheme, compact: bool) -> impl IntoElement + use<> {
        let blocks = match self {
            Self::Content(blocks) => blocks.as_slice(),
            _ => &[],
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .children(blocks.iter().enumerate().map(|(index, block)| {
                let styles = block
                    .spans
                    .iter()
                    .map(|(range, style)| (range.clone(), style.paint(theme)))
                    .collect::<Vec<_>>();
                let element = div()
                    .id(("markdown-block", index))
                    .min_w_0()
                    .ml(px(f32::from(block.indent) * 12.))
                    .whitespace_normal()
                    .text_color(theme.text);
                let element = match block.kind {
                    Kind::Heading(depth) => element
                        .role(Role::Heading)
                        .aria_level(usize::from(depth))
                        .font_weight(FontWeight::BOLD)
                        .text_size(px(match (compact, depth) {
                            (true, 1) => 17.,
                            (true, _) => 15.,
                            (false, 1) => 24.,
                            (false, 2) => 21.,
                            (false, _) => 17.,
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
                let element = if matches!(block.kind, Kind::Heading(_)) {
                    element.aria_label(block.text.clone())
                } else {
                    element.role(Role::Label).aria_value(block.text.clone())
                };
                element.child(StyledText::new(block.text.clone()).with_highlights(styles))
            }))
    }

    pub(crate) fn summary_lines(&self) -> Vec<String> {
        const MAX_CHARS: usize = 72;
        let Self::Content(blocks) = self else {
            return Vec::new();
        };
        let shorten = |text: &str| {
            let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
            match line.char_indices().nth(MAX_CHARS) {
                Some((end, _)) => format!("{}…", &line[..end]),
                None => line,
            }
        };
        let mut lines: Vec<_> = blocks
            .iter()
            .filter(|block| matches!(block.kind, Kind::Paragraph | Kind::Quote))
            .map(|block| block.text.trim())
            .filter(|text| !text.is_empty())
            .take(2)
            .map(shorten)
            .collect();
        if lines.is_empty()
            && let Some(block) = blocks.iter().find(|block| !block.text.trim().is_empty())
        {
            lines.push(shorten(&block.text));
        }
        lines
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

pub(crate) struct Block {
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
    strike: bool,
}

impl Emphasis {
    fn paint(self, theme: WorkspaceTheme) -> HighlightStyle {
        HighlightStyle {
            color: self.code.then_some(theme.accent),
            font_weight: self.bold.then_some(FontWeight::BOLD),
            font_style: self.italic.then_some(FontStyle::Italic),
            strikethrough: self.strike.then_some(StrikethroughStyle {
                thickness: px(1.),
                color: None,
            }),
            ..HighlightStyle::default()
        }
    }
}

pub(crate) fn parse(source: &str) -> Document {
    if source.len() > MAX_PREVIEW_BYTES {
        return Document::Limited;
    }
    let Ok(node) = markdown::to_mdast(source, &ParseOptions::gfm()) else {
        return Document::Limited;
    };
    let mut blocks = Vec::new();
    if !build_blocks(&node, &mut blocks, "", 0, false, 0) {
        return Document::Limited;
    }
    if blocks.is_empty() {
        Document::Empty
    } else {
        Document::Content(blocks)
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
        Node::Delete(node) => {
            return inline_nodes(
                &node.children,
                block,
                Emphasis {
                    strike: true,
                    ..style
                },
                depth + 1,
            );
        }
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
        let Document::Content(blocks) = parse(text) else {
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
        assert!(matches!(parse(""), Document::Empty));
    }

    #[test]
    fn summary_uses_two_rendered_items_and_preserves_utf8_boundaries() {
        let long = "更".repeat(100);
        let doc = parse(&format!("## 新版\n\n- **第一条**\n- {long}\n- 第三条"));
        assert_eq!(
            doc.summary_lines(),
            ["• 第一条".to_owned(), format!("• {}…", "更".repeat(70))]
        );
        assert_eq!(parse("## 维护更新").summary_lines(), ["维护更新"]);
    }
}
