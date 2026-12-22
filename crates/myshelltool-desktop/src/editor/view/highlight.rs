use std::{cell::RefCell, ops::Range, path::Path, rc::Rc, sync::LazyLock, time::Duration};

use gpui_kit::{
    Context, HighlightStyle, SharedString, Task, Window,
    base::input::{
        EditorState, FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter,
        InputHighlighterFactory, Rope,
    },
};
use regex::Regex;

const SYNC_LIMIT: usize = 24 * 1024;
const TOKEN_LIMIT: usize = 130_000;
const MAX_SYNTAX_LINE_BYTES: usize = 128 * 1024;

type Tokens = Vec<(Range<usize>, &'static str)>;

pub(super) fn language_for_path(path: &Path) -> &'static str {
    if path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            let name = name.to_ascii_lowercase();
            name == ".env" || name.starts_with(".env.")
        })
    {
        return "ini";
    }
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "json" => "json",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        "md" | "markdown" => "markdown",
        "xml" => "xml",
        "ini" | "conf" | "cfg" | "properties" => "ini",
        "sh" | "bash" => "bash",
        _ => "",
    }
}

pub(super) fn factory() -> InputHighlighterFactory {
    Rc::new(|name| {
        Some(Box::new(Highlighter {
            language: language(name)?,
            parsed: Rc::default(),
            pending: None,
        }))
    })
}

#[derive(Clone, Copy)]
struct Language {
    name: &'static str,
    lexer: &'static Regex,
}

// The language service is a local lexical highlighter. Validation stays with the
// format's parser. Each lexer consumes strings and comments as whole tokens before
// considering keywords or punctuation, so their contents cannot be painted as code.
fn language(name: &str) -> Option<Language> {
    static JSON: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?P<property>"(?:[^"\\\r\n]|\\.)*"[\t ]*:)|(?P<string>"(?:[^"\\\r\n]|\\.)*")|(?P<number>-?\b(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[Ee][+-]?[0-9]+)?)|(?P<constant>\b(?:true|false|null)\b)|(?P<punctuation>[\[\]{},:])"#).unwrap()
    });
    static YAML: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?m)(?P<string>"(?:[^"\\\r\n]|\\.)*"|'(?:[^'\r\n]|'')*')|(?P<comment>(?:^|[\t ])\#[^\r\n]*)|(?P<property>^[ \t]*(?:-[ \t]+)?[^\s\[\]{},#][^:\r\n#]*:[\t ]+|^[ \t]*[^\s\[\]{},#][^:\r\n#]*:$)|(?P<variable>[&*!][\w.-]+)|(?P<number>\b[0-9]+(?:\.[0-9]+)?\b)|(?P<constant>\b(?:true|false|null)\b)|(?P<punctuation>[\[\]{},:])"#).unwrap()
    });
    static TOML: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?ms)(?P<comment>\#[^\r\n]*)|(?P<string>"""(?:\\.|[^"\\]|"[^"]|""[^"])*"""|'''(?:[^']|'[^']|''[^'])*'''|"(?:[^"\\\r\n]|\\.)*"|'[^'\r\n]*')|(?P<title>^[ \t]*\[\[?[^\r\n]+?\]\]?)|(?P<property>^[ \t]*[\w. -]+[ \t]*=)|(?P<number>[+-]?\b[0-9][0-9A-Fa-f_.+-]*\b)|(?P<constant>\b(?:true|false|inf|nan)\b)"#).unwrap()
    });
    static XML: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?s)(?P<comment><!--.*?-->)|(?P<string><!\[CDATA\[.*?\]\]>|"[^"]*"|'[^']*')|(?P<title></?[\p{L}_:][\w.:-]*|<\?[\w:-]+)|(?P<property>\b[\p{L}_:][\w.:-]*[ \t]*=)|(?P<constant>&(?:\w+|\#[xX]?[0-9A-Fa-f]+);)|(?P<punctuation>/?>)"#).unwrap()
    });
    static INI: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?m)(?P<comment>^[ \t]*[;#!][^\r\n]*)|(?P<title>^[ \t]*\[[^\]\r\n]*\])|(?P<property>^[ \t]*[^=:\r\n]+[=:])|(?P<string>"[^"\r\n]*"|'[^'\r\n]*')|(?P<constant>\b(?:true|false|yes|no|on|off)\b)|(?P<number>\b[0-9]+(?:\.[0-9]+)?\b)"#).unwrap()
    });
    static BASH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?m)(?P<string>"(?:[^"\\\r\n]|\\.)*"|'[^'\r\n]*')|(?P<comment>(?:^|[\t ])\#[^\r\n]*)|(?P<variable>\$\{[^}\r\n]*\}|\$[[:alpha:]_][[:alnum:]_]*|\$[0-9?@!])|(?P<constant>\b(?:true|false)\b)|(?P<keyword>\b(?:if|then|elif|else|fi|for|in|do|done|while|until|case|esac|function|return|export|local|readonly|set)\b)|(?P<number>\b[0-9]+\b)"#).unwrap()
    });
    static MARKDOWN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?ms)(?P<comment><!--.*?-->)|(?P<string>^[ \t]*```[^\r\n]*\r?\n.*?^[ \t]*```[ \t]*$|`[^`\r\n]+`)|(?P<title>^[ \t]*#{1,6}(?:[ \t]+[^\r\n]+)?$)|(?P<property>\[[^\]\r\n]*\]\([^\)\r\n]*\))|(?P<punctuation>^[ \t]*(?:[-*+]|[0-9]+[.)]|>)[ \t]+)"#).unwrap()
    });
    let (name, lexer) = match name {
        "json" => ("json", &*JSON),
        "yaml" => ("yaml", &*YAML),
        "toml" => ("toml", &*TOML),
        "xml" => ("xml", &*XML),
        "ini" => ("ini", &*INI),
        "bash" => ("bash", &*BASH),
        "markdown" => ("markdown", &*MARKDOWN),
        _ => return None,
    };
    Some(Language { name, lexer })
}

#[derive(Default)]
struct Highlights {
    tokens: Tokens,
    folds: Vec<FoldRange>,
}

struct Highlighter {
    language: Language,
    parsed: Rc<RefCell<Highlights>>,
    pending: Option<Task<()>>,
}

impl InputHighlighter for Highlighter {
    fn language(&self) -> SharedString {
        self.language.name.into()
    }

    fn update(
        &mut self,
        _: Option<InputEdit>,
        text: &Rope,
        _: bool,
        _: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        self.pending.take();
        let language = self.language;
        if text.len() <= SYNC_LIMIT {
            *self.parsed.borrow_mut() = parse(language, &text.to_string());
        } else if text.len() <= crate::files::FILE_EDITOR_LIMIT {
            *self.parsed.borrow_mut() = Highlights::default();
            let parsed = self.parsed.clone();
            let source = text.clone();
            let executor = cx.background_executor().clone();
            self.pending = Some(cx.spawn(async move |editor, cx| {
                executor.timer(Duration::from_millis(110)).await;
                let newest = executor
                    .spawn(async move {
                        use gpui_kit::base::input::RopeExt;
                        if source
                            .iter_lines()
                            .any(|line| line.len() > MAX_SYNTAX_LINE_BYTES)
                        {
                            Highlights::default()
                        } else {
                            parse(language, &source.to_string())
                        }
                    })
                    .await;
                let folds = newest.folds.clone();
                *parsed.borrow_mut() = newest;
                let _ = editor.update(cx, |editor, cx| {
                    editor.apply_highlighter_fold_candidates(folds, cx);
                    cx.notify();
                });
            }));
        } else {
            *self.parsed.borrow_mut() = Highlights::default();
        }
    }

    fn styles(
        &self,
        range: &Range<usize>,
        resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let parsed = self.parsed.borrow();
        let mut result = Vec::new();
        let mut start = range.start;
        let first = parsed
            .tokens
            .partition_point(|(token, _)| token.end <= start);
        for (token, style) in parsed.tokens[first..]
            .iter()
            .take_while(|(token, _)| token.start < range.end)
        {
            let left = token.start.max(start);
            let right = token.end.min(range.end);
            if start < left {
                result.push((start..left, HighlightStyle::default()));
            }
            result.push((left..right, resolver.style(style).unwrap_or_default()));
            start = right;
        }
        if start < range.end {
            result.push((start..range.end, HighlightStyle::default()));
        }
        result
    }

    fn fold_ranges(&self, _: &Rope) -> Vec<FoldRange> {
        self.parsed.borrow().folds.clone()
    }
}

fn parse(language: Language, text: &str) -> Highlights {
    if text
        .split('\n')
        .any(|line| line.len() > MAX_SYNTAX_LINE_BYTES)
    {
        return Highlights::default();
    }
    let mut result = Highlights::default();
    let mut braces = Vec::new();
    let mut rest = 0;
    let mut line = 0;
    let group_names = language.lexer.capture_names().flatten().collect::<Vec<_>>();
    for occurrence in language.lexer.captures_iter(text).take(TOKEN_LIMIT) {
        let Some((group, matched)) = group_names
            .iter()
            .find_map(|name| occurrence.name(name).map(|matched| (*name, matched)))
        else {
            continue;
        };
        let mut range = matched.range();
        if language.name == "json" && group == "property" {
            range.end = range.start + matched.as_str().trim_end_matches(':').trim_end().len();
        }
        let style = match group {
            "property" => "property",
            "title" => "title",
            "string" => "string",
            "comment" => "comment",
            "number" => "number",
            "constant" => "constant",
            "variable" => "variable",
            "keyword" => "keyword",
            _ => "punctuation",
        };
        if language.name == "json" && group == "punctuation" {
            line += text[rest..range.start]
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count();
            rest = range.end;
            match matched.as_str() {
                "{" | "[" => braces.push((matched.as_str(), line)),
                "}" | "]" => {
                    if let Some((open, start)) = braces.pop()
                        && matches!((open, matched.as_str()), ("{", "}") | ("[", "]"))
                        && start < line
                    {
                        result.folds.push(FoldRange::new(start, line));
                    }
                }
                _ => {}
            }
        }
        result.tokens.push((range, style));
    }
    result
        .folds
        .sort_unstable_by_key(|fold| (fold.start_line, std::cmp::Reverse(fold.end_line)));
    if language.name != "json" {
        result.folds = super::folding::candidates(language.name, text);
    }
    result.folds.dedup_by_key(|fold| fold.start_line);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_lexers_color_values_and_keep_comments_and_strings_intact() {
        for (name, text, expected) in [
            (
                "json",
                "{\n \"中文\": [\"true\", 7, null]\n}",
                &["property", "string", "number", "constant"][..],
            ),
            (
                "yaml",
                "name: 'hello' # in comment\nready: true",
                &["property", "string", "comment", "constant"],
            ),
            (
                "toml",
                "[group]\nname = \"value\" # note\nsize = 17",
                &["title", "property", "string", "comment", "number"],
            ),
            (
                "xml",
                "<root data=\"1\"><!-- <hidden> --></root>",
                &["title", "property", "string", "comment"],
            ),
            (
                "ini",
                "[group]\nname=value\n;example",
                &["title", "property", "comment"],
            ),
            (
                "bash",
                "if true; then echo \"# text\" # done",
                &["keyword", "constant", "string", "comment"],
            ),
            (
                "markdown",
                "# Header\n\n`inline` [link](path)",
                &["title", "string", "property"],
            ),
        ] {
            let data = parse(language(name).unwrap(), text);
            assert!(
                expected
                    .iter()
                    .all(|style| data.tokens.iter().any(|(_, actual)| style == actual)),
                "{name}"
            );
            assert!(
                data.tokens
                    .windows(2)
                    .all(|pair| pair[0].0.end <= pair[1].0.start)
            );
            assert!(
                data.tokens
                    .iter()
                    .all(|(span, _)| text.get(span.clone()).is_some())
            );
        }
        assert_eq!(
            parse(language("json").unwrap(), "{\n  \"text\": \"}{\"\n}").folds,
            [FoldRange::new(0, 2)]
        );
    }

    #[test]
    fn a_two_mib_single_line_skips_highlight_without_touching_text() {
        use crate::files::FILE_EDITOR_LIMIT;
        let text = format!("\"{}\"", "a".repeat(FILE_EDITOR_LIMIT - 2));
        assert_eq!(text.len(), FILE_EDITOR_LIMIT);
        let result = parse(language("json").unwrap(), &text);
        assert!(result.tokens.is_empty() && result.folds.is_empty());
        // Once the same data is spread across ordinary lines, the lexer remains useful.
        let lines = "\n[true, 42]".repeat(25_000);
        assert!(!parse(language("json").unwrap(), &lines).tokens.is_empty());
    }
}
