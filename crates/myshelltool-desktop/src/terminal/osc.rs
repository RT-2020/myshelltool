//! Metadata for one authenticated SSH stream. Never emits terminal input.

use std::net::IpAddr;

const MAX_OSC_BYTES: usize = 4096;
const MAX_TITLE_CHARS: usize = 200;

#[derive(Clone, Copy, Default)]
enum State {
    #[default]
    Ground,
    Escape,
    Osc,
    OscEscape,
    OscDiscard,
    OscDiscardEscape,
    Discard,
    DiscardEscape,
}

#[derive(Default)]
pub struct OscMetadata {
    state: State,
    buffer: Vec<u8>,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct MetadataUpdate {
    pub title: Option<String>,
    pub directory: Option<String>,
}

impl OscMetadata {
    pub fn feed(&mut self, bytes: &[u8], ssh_host: &str) -> MetadataUpdate {
        let mut updates = MetadataUpdate::default();
        for &byte in bytes {
            use State::*;
            self.state = match (self.state, byte) {
                (Ground, b'\x1b') | (Escape, b'\x1b') => Escape,
                (Escape | OscEscape, b']') => {
                    self.buffer.clear();
                    Osc
                }
                // Ignore other terminal control strings as a unit. Their
                // payload is not a shell OSC report.
                (Escape, b'P' | b'X' | b'^' | b'_') => Discard,
                (Osc, b'\x07') | (OscEscape, b'\\') => {
                    self.dispatch(ssh_host, &mut updates);
                    Ground
                }
                (Osc, b'\x1b') => OscEscape,
                (Discard, b'\x1b') => DiscardEscape,
                (OscDiscard, b'\x1b') | (OscDiscardEscape, b'\x1b') => OscDiscardEscape,
                (OscDiscard, b'\x07') | (OscDiscardEscape, b'\\') => Ground,
                (DiscardEscape, b'\x1b') => DiscardEscape,
                (DiscardEscape, b'\\')
                | (
                    Osc | OscDiscard | OscDiscardEscape | Discard | DiscardEscape,
                    b'\x18' | b'\x1a',
                ) => {
                    self.buffer.clear();
                    Ground
                }
                (Discard | DiscardEscape, _) => Discard,
                (OscDiscard | OscDiscardEscape, _) => OscDiscard,
                (Osc, b'\x00'..=b'\x1f' | b'\x7f') => {
                    self.buffer.clear();
                    OscDiscard
                }
                (Osc, _) if self.buffer.len() < MAX_OSC_BYTES => {
                    self.buffer.push(byte);
                    Osc
                }
                (Osc, _) => {
                    // Out-of-budget OSCs are never partially interpreted.
                    // Discard until ST. BEL is handled by the overflow state
                    // below so a further genuine OSC can be recognized.
                    self.buffer.clear();
                    OscDiscard
                }
                _ => Ground,
            };
        }
        updates
    }

    fn dispatch(&mut self, ssh_host: &str, updates: &mut MetadataUpdate) {
        if let Ok(sequence) = std::str::from_utf8(&self.buffer)
            && let Some((code, data)) = sequence.split_once(';')
        {
            match code {
                "0" | "1" | "2" => {
                    let title = data
                        .chars()
                        .filter(|&value| printable(value))
                        .take(MAX_TITLE_CHARS)
                        .collect::<String>();
                    if !title.trim().is_empty() {
                        updates.title = Some(title);
                    }
                }
                "7" => {
                    if let Some(directory) = directory(data, ssh_host) {
                        updates.directory = Some(directory);
                    }
                }
                _ => {}
            }
        }
        self.buffer.clear();
    }
}

pub(crate) fn printable(value: char) -> bool {
    !value.is_control()
        && !matches!(value, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn directory(data: &str, ssh_host: &str) -> Option<String> {
    let path = if let Some(uri) = data.strip_prefix("file://") {
        let slash = uri.find('/')?;
        let (authority, path) = uri.split_at(slash);
        if !authority.is_empty() && !same_host(authority, ssh_host) || path.contains(['?', '#']) {
            return None;
        }
        decode(path)?
    } else {
        // The previous client also accepted an absolute path. A raw POSIX
        // name does not carry URI query, authority or escape semantics.
        data.to_owned()
    };
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.contains('\\')
        || !path.chars().all(printable)
        || myshelltool_core::is_lossy_remote_path(&path)
        // SFTP reserves this range as a reversible byte surrogate. OSC is
        // Unicode and has no original wire bytes to disambiguate it.
        || path.chars().any(|value| ('\u{e000}'..='\u{e0ff}').contains(&value))
        || path.split('/').skip(1).any(|component| {
            matches!(component, "." | "..")
                || component.as_bytes().get(1) == Some(&b':')
                    && component.as_bytes()[0].is_ascii_alphabetic()
        })
    {
        return None;
    }
    Some(path)
}

fn same_host(authority: &str, ssh_host: &str) -> bool {
    let ip = |value: &str| value.parse::<IpAddr>().ok();
    if let Some(ip6) = authority
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
    {
        return matches!((ip(ip6), ip(ssh_host)), (Some(a @ IpAddr::V6(_)), Some(b)) if a == b);
    }
    if authority.contains([':', '@', '%', '\\', '[', ']', '?', '#'])
        || authority.chars().any(char::is_whitespace)
    {
        return false;
    }
    match (ip(authority), ip(ssh_host)) {
        (Some(a), Some(b)) => a == b,
        (None, None) => authority.eq_ignore_ascii_case(ssh_host),
        _ => false,
    }
}

fn decode(value: &str) -> Option<String> {
    let mut bytes = value.bytes();
    let mut output = Vec::with_capacity(value.len());
    while let Some(next) = bytes.next() {
        if next == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            let decoded = (high * 16 + low) as u8;
            if matches!(decoded, b'/' | b'\\') {
                return None;
            }
            output.push(decoded);
        } else {
            output.push(next);
        }
    }
    String::from_utf8(output).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arbitrary_fragmentation_matches_bell_and_full_string_terminator() {
        let bytes =
            b"noise\x1b]0;title; detail\x07\x1b]7;file://box.test/a/%E6%96%87%20%E4%BB%B6\x1b\\";
        for split in 0..=bytes.len() {
            let mut parser = OscMetadata::default();
            let first = parser.feed(&bytes[..split], "box.test");
            let second = parser.feed(&bytes[split..], "box.test");
            assert_eq!(
                first.title.or(second.title).as_deref(),
                Some("title; detail")
            );
            assert_eq!(
                first.directory.or(second.directory).as_deref(),
                Some("/a/文 件")
            );
        }
        let mut parser = OscMetadata::default();
        assert_eq!(
            parser
                .feed(b"\x1b]7;file:///unfinished\x1b", "box.test")
                .directory,
            None
        );
        assert_eq!(parser.feed(b"[0m", "box.test").directory, None);
    }

    #[test]
    fn rejects_wrong_hosts_local_path_forms_controls_and_traversal() {
        for data in [
            "file://other.test/home",
            "file://box.test:22/home",
            "file://user@box.test/home",
            "file:////server/share",
            "file:///C:/Users",
            "C:/Users",
            r"\server\share",
            "file:///a%2fetc",
            "file:///a%5cb",
            "file:///a/%2e%2e/secret",
            "file:///a%00b",
            "file:///a%GG",
            "file:///a%FF",
            "file:///a%EE%80%81",
            "file:///a?secret",
            "/a/../secret",
        ] {
            assert_eq!(directory(data, "box.test"), None, "{data}");
        }
        assert_eq!(
            directory("file://BOX.TEST/home/me", "box.test").as_deref(),
            Some("/home/me")
        );
        assert_eq!(
            directory("file://[::1]/home", "0:0:0:0:0:0:0:1").as_deref(),
            Some("/home")
        );
        assert_eq!(
            directory("file:///home/me", "box.test").as_deref(),
            Some("/home/me")
        );
    }

    #[test]
    fn transport_streams_never_share_fragments_and_titles_are_bounded() {
        let mut one = OscMetadata::default();
        let mut two = OscMetadata::default();
        one.feed(b"\x1b]7;file:///", "host");
        assert_eq!(two.feed(b"home\x07", "host").directory, None);
        assert_eq!(
            one.feed(b"home\x07", "host").directory.as_deref(),
            Some("/home")
        );
        for code in [1, 2] {
            let title = format!("\x1b]{code};{}\u{202e}\x07", "文".repeat(201));
            assert_eq!(
                two.feed(title.as_bytes(), "host").title.unwrap(),
                "文".repeat(200)
            );
        }
    }

    #[test]
    fn metadata_inside_other_strings_and_overlong_osc_is_never_dispatched() {
        let mut parser = OscMetadata::default();
        let oversized = format!(
            "\x1b]7;file:///{}\x07\x1b]1;after\x07",
            "x".repeat(MAX_OSC_BYTES + 1)
        );
        let output = parser.feed(oversized.as_bytes(), "host");
        assert_eq!(output.directory, None);
        assert_eq!(output.title.as_deref(), Some("after"));
        let other = parser.feed(b"\x1bP\x1b]7;file:///inside-dcs\x07\x1b\\", "host");
        assert_eq!(other.directory, None);
    }
}
