use std::{
    borrow::Cow,
    ops::Range,
    time::{Duration, Instant},
};

use regex::{Captures, Regex, RegexBuilder};

use crate::files::FILE_EDITOR_LIMIT;

pub(super) const MAX_QUERY_BYTES: usize = 512;
const MAX_TEMPLATE_BYTES: usize = 8192;
const MAX_MATCHES: usize = 20_000;
const MAX_PREVIEWS: usize = 3;
const PREVIEW_CHARACTERS: usize = 100;
const MAX_CAPTURES: usize = 64;
const REGEX_BUDGET: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Options {
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum SearchError {
    QueryLimit,
    DocumentLimit,
    Pattern,
    MatchLimit,
    RegexBudget,
    Template,
    OutputLimit,
    Stale,
}

impl SearchError {
    pub fn message(&self) -> &'static str {
        match self {
            Self::QueryLimit => "查找表达式超过 512 字节。",
            Self::DocumentLimit => "正文超过 2 MiB，无法查找或替换。",
            Self::Pattern => "正则表达式无效或过于复杂。不支持环视和模式反向引用。",
            Self::MatchLimit => "匹配超过 20,000 项，无法执行全部替换。请缩小范围。",
            Self::RegexBudget => "正则处理超过限时，请缩小查找范围或简化表达式。",
            Self::Template => "替换文本过长、含 NUL 或引用了不存在的捕获组。",
            Self::OutputLimit => "替换结果超过 2 MiB，编辑内容未修改。",
            Self::Stale => "查找结果已变化，请重新预览。",
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Matches {
    pub ranges: Vec<Range<usize>>,
    pub truncated: bool,
    pub skipped_empty: bool,
}

pub(super) struct Plan {
    pub text: String,
    pub examples: Vec<(String, String)>,
    pub count: usize,
}

pub(super) struct Search {
    expression: Regex,
    options: Options,
}

impl Search {
    pub fn new(query: &str, options: Options) -> Result<Option<Self>, SearchError> {
        if query.len() > MAX_QUERY_BYTES {
            return Err(SearchError::QueryLimit);
        }
        if query.is_empty() {
            return Ok(None);
        }
        let pattern = if options.regex {
            query.to_owned()
        } else {
            regex::escape(query)
        };
        let expression = RegexBuilder::new(&pattern)
            .case_insensitive(!options.case_sensitive)
            .multi_line(true)
            .crlf(true)
            .size_limit(256 * 1024)
            .dfa_size_limit(512 * 1024)
            .nest_limit(64)
            .build()
            .map_err(|_| SearchError::Pattern)?;
        if expression.captures_len() > MAX_CAPTURES {
            return Err(SearchError::Pattern);
        }
        Ok(Some(Self {
            expression,
            options,
        }))
    }

    pub fn find(&self, source: &str) -> Result<Matches, SearchError> {
        check_document(source)?;
        let mut found = Matches::default();
        let started = Instant::now();
        for matched in self.expression.find_iter(source) {
            if self.options.regex && started.elapsed() >= REGEX_BUDGET {
                return Err(SearchError::RegexBudget);
            }
            if matched.is_empty() {
                found.skipped_empty = true;
                continue;
            }
            let range = matched.range();
            if self.options.whole_word && !whole_word(source, &range) {
                continue;
            }
            if splits_crlf(source, range.start) || splits_crlf(source, range.end) {
                continue;
            }
            if found.ranges.len() == MAX_MATCHES {
                found.truncated = true;
                break;
            }
            found.ranges.push(range);
        }
        Ok(found)
    }

    pub fn plan(
        &self,
        source: &str,
        found: &Matches,
        index: Option<usize>,
        template: &str,
    ) -> Result<Option<Plan>, SearchError> {
        check_document(source)?;
        if found.truncated && index.is_none() {
            return Err(SearchError::MatchLimit);
        }
        let selected = match index {
            Some(index) => found
                .ranges
                .get(index..index.saturating_add(1))
                .unwrap_or_default(),
            None => found.ranges.as_slice(),
        };
        if selected.is_empty() {
            return Ok(None);
        }
        if template.len() > MAX_TEMPLATE_BYTES || template.contains('\0') {
            return Err(SearchError::Template);
        }
        let template = if self.options.regex {
            decode_replacement_escapes(template, source)
        } else {
            Cow::Borrowed(template)
        };
        let fields = parse_template(&template, self.options.regex, &self.expression)?;
        let mut text = String::with_capacity(source.len());
        let mut examples = Vec::new();
        let mut previous = 0;
        let started = Instant::now();
        // Re-run captures on the same full source. A sliced match would break the
        // meaning of anchors and word boundaries. Visit only the approved spans.
        for span in selected {
            if self.options.regex && started.elapsed() >= REGEX_BUDGET {
                return Err(SearchError::RegexBudget);
            }
            let before = source.get(previous..span.start).ok_or(SearchError::Stale)?;
            let matched = source.get(span.clone()).ok_or(SearchError::Stale)?;
            if span.is_empty() || splits_crlf(source, span.start) || splits_crlf(source, span.end) {
                return Err(SearchError::Stale);
            }
            append(&mut text, before)?;
            let start = text.len();
            let captures = if self.options.regex {
                let captured = self
                    .expression
                    .captures_at(source, span.start)
                    .ok_or(SearchError::Stale)?;
                if captured.get(0).is_none_or(|m| m.range() != *span) {
                    return Err(SearchError::Stale);
                }
                Some(captured)
            } else {
                None
            };
            for field in &fields {
                let value = match field {
                    Field::Text(text) => text,
                    Field::Group(index) => capture(&captures, *index),
                };
                append(&mut text, value)?;
            }
            if examples.len() < MAX_PREVIEWS {
                examples.push((sample(matched), sample(&text[start..])));
            }
            previous = span.end;
        }
        append(&mut text, &source[previous..])?;
        Ok(Some(Plan {
            text,
            examples,
            count: selected.len(),
        }))
    }
}

fn check_document(source: &str) -> Result<(), SearchError> {
    if source.len() > FILE_EDITOR_LIMIT {
        return Err(SearchError::DocumentLimit);
    }
    Ok(())
}

fn append(output: &mut String, part: &str) -> Result<(), SearchError> {
    if part.len() > FILE_EDITOR_LIMIT.saturating_sub(output.len()) {
        return Err(SearchError::OutputLimit);
    }
    output.push_str(part);
    Ok(())
}

fn capture<'a>(captures: &Option<Captures<'a>>, index: usize) -> &'a str {
    captures
        .as_ref()
        .and_then(|captures| captures.get(index))
        .map_or("", |m| m.as_str())
}

enum Field<'a> {
    Text(&'a str),
    Group(usize),
}

fn parse_template<'a>(
    template: &'a str,
    use_regex: bool,
    expression: &Regex,
) -> Result<Vec<Field<'a>>, SearchError> {
    if template.len() > MAX_TEMPLATE_BYTES || template.contains('\0') {
        return Err(SearchError::Template);
    }
    if !use_regex {
        return Ok(vec![Field::Text(template)]);
    }
    let mut fields = Vec::new();
    let mut remainder = template;
    while let Some((text, field)) = remainder.split_once('$') {
        if !text.is_empty() {
            fields.push(Field::Text(text));
        }
        if let Some(suffix) = field.strip_prefix('$') {
            fields.push(Field::Text("$"));
            remainder = suffix;
        } else if let Some(suffix) = field.strip_prefix('&') {
            fields.push(Field::Group(0));
            remainder = suffix;
        } else if let Some(braced) = field.strip_prefix('{') {
            let (name, suffix) = braced.split_once('}').ok_or(SearchError::Template)?;
            let group = name
                .parse::<usize>()
                .ok()
                .or_else(|| expression.capture_names().position(|key| key == Some(name)));
            fields.push(Field::Group(
                group
                    .filter(|group| *group < expression.captures_len())
                    .ok_or(SearchError::Template)?,
            ));
            remainder = suffix;
        } else {
            let digits = field.bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 {
                fields.push(Field::Text("$"));
                remainder = field;
                continue;
            }
            // CodeMirror consumes the longest existing numeric reference (e.g. $12
            // is group 1 plus a literal 2 when group 12 is absent).
            let (count, group) = (1..=digits.min(3))
                .rev()
                .filter_map(|count| {
                    field[..count]
                        .parse::<usize>()
                        .ok()
                        .map(|group| (count, group))
                })
                .find(|(_, group)| *group < expression.captures_len())
                .ok_or(SearchError::Template)?;
            fields.push(Field::Group(group));
            remainder = &field[count..];
        }
    }
    fields.push(Field::Text(remainder));
    Ok(fields)
}

fn decode_replacement_escapes<'a>(template: &'a str, source: &str) -> Cow<'a, str> {
    if !template.as_bytes().contains(&b'\\') {
        return Cow::Borrowed(template);
    }
    let mut cooked = String::with_capacity(template.len());
    let mut chars = template.chars().peekable();
    let crlf = myshelltool_core::text_codec::detect_eol(source)
        == myshelltool_core::text_codec::EolKind::Crlf;
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            cooked.push(ch);
            continue;
        }
        match chars.peek() {
            Some('n') => {
                chars.next();
                if crlf && !cooked.ends_with('\r') {
                    cooked.push('\r');
                }
                cooked.push('\n');
            }
            Some('r') => {
                chars.next();
                cooked.push('\r');
            }
            Some('t') => {
                chars.next();
                cooked.push('\t');
            }
            Some('\\') => {
                chars.next();
                cooked.push('\\');
            }
            _ => cooked.push('\\'),
        }
    }
    Cow::Owned(cooked)
}

fn splits_crlf(text: &str, offset: usize) -> bool {
    offset > 0
        && text.as_bytes().get(offset - 1) == Some(&b'\r')
        && text.as_bytes().get(offset) == Some(&b'\n')
}

fn whole_word(text: &str, range: &Range<usize>) -> bool {
    fn word(character: char) -> bool {
        character.is_alphanumeric() || character == '_'
    }
    !text[..range.start].chars().next_back().is_some_and(word)
        && !text[range.end..].chars().next().is_some_and(word)
}

fn sample(text: &str) -> String {
    let mut value = String::new();
    let mut next = text.chars();
    for ch in next.by_ref().take(PREVIEW_CHARACTERS) {
        match ch {
            '\r' => value.push('␍'),
            '\n' => value.push('↵'),
            '\t' => value.push('⇥'),
            ch if ch.is_control() => value.push('�'),
            ch => value.push(ch),
        }
    }
    if next.next().is_some() {
        value.push('…');
    }
    if value.is_empty() {
        value.push_str("（空）");
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    fn regex(pattern: &str) -> Search {
        Search::new(
            pattern,
            Options {
                regex: true,
                ..Options::default()
            },
        )
        .unwrap()
        .unwrap()
    }

    #[test]
    fn captures_named_optional_and_numeric_group_replacements_preserve_utf8_crlf() {
        let text = "一=23\r\n二=8\r\n";
        let search = regex(r"^(?P<key>\p{L}+)=(\d+)(a)?$");
        let hits = search.find(text).unwrap();
        let plan = search
            .plan(text, &hits, None, "${key}:$2$3:$&:$$:$12")
            .unwrap()
            .unwrap();
        assert_eq!(plan.text, "一:23:一=23:$:一2\r\n二:8:二=8:$:二2\r\n");
        assert_eq!(plan.count, 2);
        assert_eq!(plan.examples[0].0, "一=23");
        assert_eq!(
            search.plan(text, &hits, None, "${missing}").err(),
            Some(SearchError::Template)
        );
        assert_eq!(
            search
                .plan(text, &hits, Some(0), "$1\\n$2")
                .unwrap()
                .unwrap()
                .text,
            "一\r\n23\r\n二=8\r\n"
        );
    }

    #[test]
    fn empty_and_zero_width_matches_do_not_insert_or_split_crlf() {
        let text = "甲\r\n乙\r\n";
        assert!(
            Search::new(
                "",
                Options {
                    regex: true,
                    ..Options::default()
                }
            )
            .unwrap()
            .is_none()
        );
        let empty = regex("^|$");
        let hits = empty.find(text).unwrap();
        assert!(hits.skipped_empty && hits.ranges.is_empty());
        assert!(empty.plan(text, &hits, None, "inserted").unwrap().is_none());
        assert!(regex(r"\r").find(text).unwrap().ranges.is_empty());
        assert!(regex(r"\n").find(text).unwrap().ranges.is_empty());
        let whole = regex(r"\r\n");
        let hits = whole.find(text).unwrap();
        assert_eq!(
            whole.plan(text, &hits, None, "|").unwrap().unwrap().text,
            "甲|乙|"
        );
        assert!(
            Search::new(
                "(?=甲)",
                Options {
                    regex: true,
                    ..Options::default()
                }
            )
            .is_err()
        );
    }

    #[test]
    fn document_output_and_match_caps_leave_original_text_intact() {
        let text = "x".repeat(MAX_MATCHES + 1);
        let search = regex("x");
        let hits = search.find(&text).unwrap();
        assert!(hits.truncated);
        assert_eq!(
            search.plan(&text, &hits, None, "y").err(),
            Some(SearchError::MatchLimit)
        );
        assert_eq!(
            search
                .plan(&text, &hits, Some(0), "y")
                .unwrap()
                .unwrap()
                .count,
            1
        );
        let text = "x".repeat(FILE_EDITOR_LIMIT);
        let hits = search.find(&text).unwrap();
        assert_eq!(
            search.plan(&text, &hits, Some(0), "yy").err(),
            Some(SearchError::OutputLimit)
        );
        assert_eq!(
            search.find(&(text + "x")).err(),
            Some(SearchError::DocumentLimit)
        );
    }

    #[test]
    fn literal_mode_does_not_expand_dollars() {
        let search = Search::new("甲", Options::default()).unwrap().unwrap();
        let source = "甲;甲";
        let hits = search.find(source).unwrap();
        assert_eq!(
            search
                .plan(source, &hits, None, "$1")
                .unwrap()
                .unwrap()
                .text,
            "$1;$1"
        );
    }
}
