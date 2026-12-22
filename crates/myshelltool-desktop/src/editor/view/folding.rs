use gpui_kit::base::input::FoldRange;
use markdown::{ParseOptions, mdast::Node};

const MAX_FOLDS: usize = 8192;
// Keep the extra structural parse for Markdown and XML off large documents.
const PARSE_LIMIT: usize = 256 * 1024;

pub(super) fn supports(language: &str) -> bool {
    matches!(
        language,
        "json" | "yaml" | "toml" | "xml" | "markdown" | "ini"
    )
}

pub(super) fn candidates(language: &str, text: &str) -> Vec<FoldRange> {
    let mut output = match language {
        "yaml" => indentation(text),
        "toml" | "ini" => sections(text),
        "xml" if text.len() <= PARSE_LIMIT => xml(text),
        "markdown" if text.len() <= PARSE_LIMIT => markdown(text),
        _ => Vec::new(),
    };
    output.sort_unstable_by_key(|fold| (fold.start_line, std::cmp::Reverse(fold.end_line)));
    output.dedup_by_key(|fold| fold.start_line);
    output.truncate(MAX_FOLDS);
    output
}

fn push(output: &mut Vec<FoldRange>, first: usize, last: usize) {
    if first < last && output.len() < MAX_FOLDS {
        output.push(FoldRange::new(first, last));
    }
}

fn sections(text: &str) -> Vec<FoldRange> {
    let mut output = Vec::new();
    let mut section = None;
    let mut last_entry = None;
    let mut quoted = None;
    for (line, text) in text.lines().enumerate() {
        let text = text.trim();
        if let Some(quote) = quoted {
            if text.contains(quote) {
                quoted = None;
            }
            last_entry = Some(line);
            continue;
        }
        if text.is_empty() || text.starts_with(['#', ';']) {
            continue;
        }
        if let Some(end) = section_header_end(text) {
            let rest = text[end..].trim();
            if rest.is_empty() || rest.starts_with(['#', ';']) {
                if let Some((section, last)) = section.zip(last_entry) {
                    push(&mut output, section, last);
                }
                section = Some(line);
                last_entry = None;
                continue;
            }
        }
        for marker in ["\"\"\"", "'''"] {
            if text.matches(marker).count() % 2 == 1 {
                quoted = Some(marker);
                break;
            }
        }
        last_entry = Some(line);
    }
    if let Some((section, last)) = section.zip(last_entry) {
        push(&mut output, section, last);
    }
    output
}

fn section_header_end(text: &str) -> Option<usize> {
    let inner = text.strip_prefix('[')?;
    let (inner, suffix) = inner
        .strip_prefix('[')
        .map_or((inner, "]"), |inner| (inner, "]]"));
    let (name, tail) = inner.split_once(suffix)?;
    (!name.trim().is_empty()).then_some(text.len() - tail.len())
}

fn indentation(text: &str) -> Vec<FoldRange> {
    let mut output = Vec::new();
    let mut parents = Vec::<(usize, usize)>::new();
    let mut previous = None;
    let mut scalar_floor = None;
    for (line, content) in text.lines().enumerate() {
        let body = content.trim_start_matches(' ');
        let indent = content.len() - body.len();
        if body.is_empty() || body.starts_with('#') {
            continue;
        }
        if let Some(floor) = scalar_floor {
            if indent > floor {
                previous = Some(line);
                continue;
            }
            scalar_floor = None;
        }
        while let Some(&(start, header_indent)) = parents.last() {
            if indent > header_indent {
                break;
            }
            if let Some(last) = previous {
                push(&mut output, start, last);
            }
            parents.pop();
        }
        let statement = body.split(" #").next().unwrap_or(body).trim_end();
        let scalar = statement
            .rsplit_once(':')
            .is_some_and(|(_, value)| matches!(value.trim().chars().next(), Some('|' | '>')));
        if scalar || statement.ends_with(':') || statement == "-" {
            parents.push((line, indent));
        }
        if scalar {
            scalar_floor = Some(indent);
        }
        previous = Some(line);
    }
    if let Some(last) = previous {
        for (start, _) in parents {
            push(&mut output, start, last);
        }
    }
    output
}

fn xml(text: &str) -> Vec<FoldRange> {
    let Ok(tree) = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            nodes_limit: 40_000,
            ..Default::default()
        },
    ) else {
        return Vec::new();
    };
    let lines = line_starts(text);
    let mut output = Vec::new();
    for node in tree.descendants().filter(|node| node.is_element()) {
        let range = node.range();
        let row = |offset| {
            lines
                .partition_point(|point| *point <= offset)
                .saturating_sub(1)
        };
        push(
            &mut output,
            row(range.start),
            row(range.end.saturating_sub(1)),
        );
        if output.len() >= MAX_FOLDS {
            break;
        }
    }
    output
}

fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(offset, _)| offset + 1))
        .collect()
}

fn markdown(text: &str) -> Vec<FoldRange> {
    let Ok(Node::Root(root)) = markdown::to_mdast(text, &ParseOptions::gfm()) else {
        return Vec::new();
    };
    let mut active = Vec::new();
    let mut output = Vec::new();
    for node in &root.children {
        match node {
            Node::Heading(heading) => {
                let Some(position) = &heading.position else {
                    continue;
                };
                let previous_line = position.start.line.saturating_sub(2);
                while let Some(&(rank, row)) = active.last() {
                    if rank < heading.depth {
                        break;
                    }
                    push(&mut output, row, previous_line);
                    active.pop();
                }
                active.push((heading.depth, position.start.line - 1));
            }
            Node::Code(code) => {
                if let Some(position) = &code.position {
                    push(&mut output, position.start.line - 1, position.end.line - 1);
                }
            }
            _ => {}
        }
    }
    let end = text
        .trim_end_matches(['\r', '\n'])
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count();
    for (_, row) in active {
        push(&mut output, row, end);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_folds_come_from_supported_block_structure() {
        for (language, text, ranges) in [
            (
                "yaml",
                "top:\r\n  child:\r\n    a: true\r\nother: false",
                vec![FoldRange::new(0, 2), FoldRange::new(1, 2)],
            ),
            (
                "toml",
                "[one]\nvalue=1\n[two]\nvalue=2\n",
                vec![FoldRange::new(0, 1), FoldRange::new(2, 3)],
            ),
            (
                "ini",
                "[a]\nx=y\n[b]\nm=n",
                vec![FoldRange::new(0, 1), FoldRange::new(2, 3)],
            ),
            (
                "xml",
                "<root>\n <node\n    attr=\"a\" />\n</root>\n",
                vec![FoldRange::new(0, 3), FoldRange::new(1, 2)],
            ),
            (
                "markdown",
                "# Title\ntext\n## Inner\nline\n# Next\nlast",
                vec![
                    FoldRange::new(0, 3),
                    FoldRange::new(2, 3),
                    FoldRange::new(4, 5),
                ],
            ),
        ] {
            assert_eq!(candidates(language, text), ranges, "{language}");
        }
        assert!(candidates("xml", "<a>\n<!-- <x> -->\n</bad>").is_empty());
        assert_eq!(
            candidates("yaml", "note: |\n  text:\n    data\nready: yes"),
            [FoldRange::new(0, 2)]
        );
        assert!(candidates("bash", "echo plain").is_empty());
    }
}
