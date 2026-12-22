//! Browser targets derived only from visible terminal cells.
use alacritty_terminal::{
    grid::Dimensions,
    index::{Column, Line, Point},
    term::cell::{Flags, LineLength},
};
use url::Url;

use super::model::TerminalModel;

const MAX_URL: usize = 2048;
const MAX_LINE: usize = 16384;
const MAX_ROWS: i32 = 32;

#[derive(Clone, Eq, PartialEq)]
pub(super) struct Link {
    pub first: Point,
    pub last: Point,
    pub url: Url,
}

impl TerminalModel {
    pub(super) fn web_link_at(&self, hit: Point) -> Option<Link> {
        let grid = self.grid.grid();
        let visible_first = Line(-(grid.display_offset() as i32));
        let visible_last = visible_first + (i32::from(self.size.rows) - 1);
        if !(visible_first..=visible_last).contains(&hit.line)
            || hit.column >= Column(self.grid.columns())
        {
            return None;
        }
        let wrapped = |line: Line| {
            grid[line][self.grid.last_column()]
                .flags
                .contains(Flags::WRAPLINE)
        };
        let mut first = hit.line;
        while first > self.grid.topmost_line() && wrapped(first - 1) {
            if hit.line - first >= MAX_ROWS {
                return None;
            }
            first -= 1;
        }
        let mut last = hit.line;
        while last < self.grid.bottommost_line() && wrapped(last) {
            if last - first >= MAX_ROWS {
                return None;
            }
            last += 1;
        }
        let mut text = String::new();
        let mut cells = Vec::new();
        let mut offset = None;
        for n in first.0..=last.0 {
            let line = Line(n);
            let row = &grid[line];
            for column in 0..row.line_length().0 {
                let col = Column(column);
                let cell = &row[col];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                let wide = cell.flags.contains(Flags::WIDE_CHAR);
                if hit.line == line && (hit.column == col || (wide && hit.column == col + 1)) {
                    offset = Some(text.len());
                }
                cells.push((text.len(), Point::new(line, col)));
                // Treat invisible glyphs as invalid URL characters. OSC hyperlink metadata
                // is intentionally ignored even when attached to an eligible visible URL.
                if cell.flags.contains(Flags::HIDDEN) {
                    text.push('\u{fffd}');
                } else {
                    text.push(cell.c);
                    text.extend(cell.zerowidth().into_iter().flatten().copied());
                }
                if text.len() > MAX_LINE {
                    return None;
                }
            }
        }

        let hit = offset?;
        let token_start = text[..hit].rfind(separator).map_or(0, |i| {
            i + text[i..].chars().next().map_or(0, char::len_utf8)
        });
        let token_end = text[hit..]
            .find(separator)
            .map_or(text.len(), |end| hit + end);
        let token = &text[token_start..token_end];
        let raw = trim_token(token);
        let start = token_start + token.len() - token.trim_start_matches(['(', '[', '{']).len();
        let end = start + raw.len();
        if !(start..end).contains(&hit) {
            return None;
        }
        let url = validate(raw)?;
        let start = cells
            .get(
                cells
                    .partition_point(|(byte, _)| *byte <= start)
                    .checked_sub(1)?,
            )?
            .1;
        let end = cells
            .get(
                cells
                    .partition_point(|(byte, _)| *byte < end)
                    .checked_sub(1)?,
            )?
            .1;
        if start.line < visible_first || end.line > visible_last {
            return None;
        }
        Some(Link {
            first: start,
            last: end,
            url,
        })
    }
}

fn separator(c: char) -> bool {
    (!forbidden(c) && c.is_whitespace()) || matches!(c, '"' | '\'' | '<' | '>' | '\x60')
}

fn trim_token(token: &str) -> &str {
    let mut url = token.trim_start_matches(['(', '[', '{']);
    while let Some(c) = url.chars().next_back() {
        let trim = match c {
            ')' | ']' | '}' => {
                let open = match c {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                url.matches(c).count() > url.matches(open).count()
            }
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            _ => false,
        };
        if !trim {
            break;
        }
        url = &url[..url.len() - c.len_utf8()];
    }
    url
}

fn forbidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{00ad}' | '\u{034f}' | '\u{061c}' | '\u{115f}'..='\u{1160}'
        | '\u{17b4}'..='\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}'
        | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}'
        | '\u{feff}' | '\u{ffa0}' | '\u{fff9}'..='\u{fffd}' | '\u{1bca0}'..='\u{1bca3}'
        | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

fn validate(raw: &str) -> Option<Url> {
    if raw.len() > MAX_URL
        || raw
            .chars()
            .any(|c| forbidden(c) || c == '\\' || c.is_whitespace())
    {
        return None;
    }
    let (scheme, rest) = raw.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains(['@', '%']) {
        return None;
    }
    // Check strict percent escapes, including encodings the parser would otherwise preserve.
    let mut decoded = Vec::with_capacity(raw.len());
    let mut bytes = raw.as_bytes().iter().copied();
    let hex = |b| char::from(b).to_digit(16).map(|v| v as u8);
    while let Some(b) = bytes.next() {
        decoded.push(if b == b'%' {
            (hex(bytes.next()?)? << 4) | hex(bytes.next()?)?
        } else {
            b
        });
    }
    let decoded = std::str::from_utf8(&decoded).ok()?;
    if decoded.chars().any(|c| forbidden(c) || c == '\\') {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    if url.host().is_none()
        || !url.as_str().is_ascii()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query_pairs().any(|(key, _)| sensitive_key(&key))
        || url.fragment().is_some_and(|fragment| {
            url::form_urlencoded::parse(fragment.as_bytes())
                .any(|(key, _)| sensitive_key(key.rsplit('?').next().unwrap_or(&key)))
        })
    {
        return None;
    }
    Some(url)
}

fn sensitive_key(key: &str) -> bool {
    let key: String = key
        .to_ascii_lowercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    [
        "password",
        "passwd",
        "passphrase",
        "accesskey",
        "apikey",
        "secret",
        "credential",
        "token",
        "signature",
        "authorization",
    ]
    .into_iter()
    .any(|s| key.contains(s))
        || matches!(key.as_str(), "pwd" | "auth" | "sig" | "key" | "code")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::model::TerminalSize;
    use alacritty_terminal::grid::Scroll;

    fn at(term: &TerminalModel, line: i32, col: usize) -> Option<String> {
        term.web_link_at(Point::new(Line(line), Column(col)))
            .map(|link| link.url.into())
    }

    #[test]
    fn detects_visible_plain_links_across_wide_cells_soft_wrap_and_history() {
        let mut term = TerminalModel::new();
        term.resize(TerminalSize {
            columns: 14,
            rows: 4,
            ..Default::default()
        });
        term.write("界 (https://example.invalid/例).".as_bytes());
        for col in 4..14 {
            assert_eq!(
                at(&term, 0, col).as_deref(),
                Some("https://example.invalid/%E4%BE%8B")
            );
        }
        assert_eq!(
            at(&term, 1, 0).as_deref(),
            Some("https://example.invalid/%E4%BE%8B")
        );
        assert!(at(&term, 0, 0).is_none());
        assert!(at(&term, 0, 3).is_none());
        for _ in 0..5 {
            term.write(b"\r\nscroll");
        }
        assert!(at(&term, 0, 4).is_none());
        term.scroll(Scroll::Top);
        let first = -(term.grid.grid().display_offset() as i32);
        assert_eq!(
            at(&term, first, 4).as_deref(),
            Some("https://example.invalid/%E4%BE%8B")
        );
    }

    #[test]
    fn rejects_non_web_tokens_userinfo_invisible_and_credential_shaped_targets() {
        for invalid in [
            "file:///etc/hosts",
            "ssh://example.invalid",
            "javascript:open()",
            "https:///example.invalid",
            "https://name@example.invalid",
            "https://name:sample@example.invalid",
            "https://example.invalid/x?access_token=x",
            "https://example.invalid/x#password=x",
            "https://example.invalid/x?%74oken=x",
            "https://example.invalid/%00",
            "https://example.invalid/%E2%80%AE",
            "https://example.invalid/\u{202e}",
            "https://example.invalid/%zz",
            "https://example.invalid\\other",
            "https://%65xample.invalid/",
        ] {
            assert!(validate(invalid).is_none(), "disallowed URL shape accepted");
        }
        assert_eq!(
            validate("http://[::1]:8080/x?q=read")
                .map(String::from)
                .as_deref(),
            Some("http://[::1]:8080/x?q=read")
        );
        assert!(validate("https://例子.example/文本").is_some());
        let mut term = TerminalModel::new();
        term.write(b"\x1b]8;;https://example.invalid/hidden\x1b\\click here\x1b]8;;\x1b\\");
        assert!(at(&term, 0, 3).is_none());
        term.write(b"\r\n\x1b]8;;https://example.invalid/substituted\x1b\\https://example.invalid/shown\x1b]8;;\x1b\\");
        assert_eq!(
            at(&term, 1, 4).as_deref(),
            Some("https://example.invalid/shown")
        );
        term.write(b"\r\nhttps://example.invalid/\x1b[8ma\x1b[0m");
        assert!(at(&term, 2, 4).is_none());
    }
}
