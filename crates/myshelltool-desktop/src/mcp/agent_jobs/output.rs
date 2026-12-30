use std::collections::VecDeque;

use serde::Serialize;
use zeroize::Zeroize;

pub(super) const MAX_PAGE: usize = 1024 * 1024;
pub(super) const DEFAULT_PAGE: usize = 64 * 1024;
const MAX_STREAM: usize = 3 * 1024 * 1024;
// Keep an entire text record for redaction before publishing any of it.
const MAX_LINE: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Stream {
    #[default]
    Stdout,
    Stderr,
}

#[derive(Default)]
pub(super) struct Output {
    pub stdout: Buffer,
    pub stderr: Buffer,
}

impl Output {
    pub fn stream(&self, stream: Stream) -> &Buffer {
        match stream {
            Stream::Stdout => &self.stdout,
            Stream::Stderr => &self.stderr,
        }
    }

    pub fn retained(&self) -> usize {
        self.stdout.retained() + self.stderr.retained()
    }

    pub fn discard(&mut self) {
        self.stdout.discard();
        self.stderr.discard();
    }

    pub fn has_pages(&self) -> bool {
        !self.stdout.bytes.is_empty() || !self.stderr.bytes.is_empty()
    }

    pub fn evict_pages(&mut self) {
        self.stdout.bytes = VecDeque::new();
        self.stderr.bytes = VecDeque::new();
    }

    pub fn finish(&mut self, complete: bool) {
        self.stdout.finish(complete);
        self.stderr.finish(complete);
    }
}

#[derive(Default)]
pub(super) struct Buffer {
    bytes: VecDeque<u8>,
    line: Vec<u8>,
    total: u64,
    received: u64,
    omitted: u64,
    oversized_line: u64,
    protected_block: bool,
}

#[derive(Serialize)]
pub(super) struct Range {
    pub available_from: u64,
    pub available_to: u64,
    pub received_bytes: u64,
    pub omitted_input_bytes: u64,
    pub dropped_head_bytes: u64,
}

#[derive(Serialize)]
pub(super) struct Page {
    pub stream: Stream,
    pub offset: u64,
    pub next_offset: u64,
    pub page_bytes: usize,
    pub eof: bool,
    pub end_of_cache: bool,
    pub truncated: bool,
    #[serde(flatten)]
    pub range: Range,
    pub text: String,
}

impl Buffer {
    pub fn retain(&mut self, mut data: &[u8]) {
        self.received = self.received.saturating_add(data.len() as u64);
        while !data.is_empty() {
            let newline = data.iter().position(|&byte| byte == b'\n');
            let take = newline.map_or(data.len(), |i| i + 1);
            let (record, following) = data.split_at(take);
            data = following;
            if self.oversized_line > 0 || self.line.len() + take > MAX_LINE {
                if self.oversized_line == 0 {
                    let beginning = if self.line.is_empty() {
                        record
                    } else {
                        &self.line
                    };
                    let beginning = &beginning[..beginning.len().min(128)];
                    self.protected_block |=
                        private_key_boundary(&String::from_utf8_lossy(beginning), "BEGIN");
                }
                self.oversized_line = self
                    .oversized_line
                    .saturating_add(self.line.len() as u64)
                    .saturating_add(take as u64);
                self.line.as_mut_slice().zeroize();
                self.line.clear();
            } else {
                let target = self.line.len() + record.len();
                if target > self.line.capacity() {
                    let grown = (self.line.capacity() * 2).max(target).min(MAX_LINE);
                    self.line.reserve_exact(grown - self.line.len());
                }
                self.line.extend_from_slice(record);
            }
            if newline.is_some() {
                self.publish(true);
            }
        }
    }

    pub fn retained(&self) -> usize {
        self.bytes.capacity() + self.line.capacity()
    }

    pub fn discard(&mut self) {
        self.omitted = self.omitted.saturating_add(self.line.len() as u64);
        self.omitted = self.omitted.saturating_add(self.oversized_line);
        self.line.as_mut_slice().zeroize();
        self.line = Vec::new();
        self.bytes = VecDeque::new();
        self.oversized_line = 0;
    }

    pub fn finish(&mut self, complete: bool) {
        if complete && (!self.line.is_empty() || self.oversized_line > 0) {
            self.publish(false);
        }
        self.omitted = self.omitted.saturating_add(self.line.len() as u64);
        self.omitted = self.omitted.saturating_add(self.oversized_line);
        self.line.as_mut_slice().zeroize();
        self.line = Vec::new();
        self.oversized_line = 0;
    }

    fn publish(&mut self, newline: bool) {
        if self.oversized_line > 0 {
            self.omitted = self.omitted.saturating_add(self.oversized_line);
            self.oversized_line = 0;
            self.append(b"[oversized output record omitted]");
        } else {
            let mut line = std::mem::take(&mut self.line);
            let content = if newline {
                let record = &line[..line.len() - 1];
                record.strip_suffix(b"\r").unwrap_or(record)
            } else {
                &line
            };
            let raw = String::from_utf8_lossy(content);
            if private_key_boundary(&raw, "BEGIN") {
                self.protected_block = true;
                self.append(b"[private key omitted]");
            } else if self.protected_block {
                self.protected_block = !private_key_boundary(&raw, "END");
                self.omitted = self.omitted.saturating_add(line.len() as u64);
                line.as_mut_slice().zeroize();
                line.clear();
                self.line = line;
                return;
            } else {
                let mut safe = raw
                    .chars()
                    .map(|ch| {
                        if super::super::unsafe_display_char(ch) && ch != '\t' {
                            '�'
                        } else {
                            ch
                        }
                    })
                    .collect::<String>();
                // Omit the entire credential-bearing record. A field
                // replacement could leave parts of a quoted value visible.
                let changed = myshelltool_core::redact_output(&safe) != safe
                    || myshelltool_core::redact_command(&safe) != safe
                    || sensitive_header(&safe);
                if changed {
                    self.append(b"[credential-bearing output omitted]");
                } else {
                    self.append(safe.as_bytes());
                }
                safe.zeroize();
            }
            line.as_mut_slice().zeroize();
            line.clear();
            self.line = line;
        }
        if newline {
            self.append(b"\n");
        }
    }

    fn append(&mut self, bytes: &[u8]) {
        debug_assert!(std::str::from_utf8(bytes).is_ok());
        self.total = self.total.saturating_add(bytes.len() as u64);
        let drop = (self.bytes.len() + bytes.len()).saturating_sub(MAX_STREAM);
        let drop_from_old = drop.min(self.bytes.len());
        self.bytes.drain(..drop_from_old);
        let mut start = drop - drop_from_old;
        if self.bytes.is_empty() {
            while bytes.get(start).is_some_and(|byte| !is_boundary(*byte)) {
                start += 1;
            }
        }
        while self.bytes.front().is_some_and(|byte| !is_boundary(*byte)) {
            self.bytes.pop_front();
        }
        let target = self.bytes.len() + bytes.len() - start;
        if target > self.bytes.capacity() {
            let grown = (self.bytes.capacity() * 2).max(target).min(MAX_STREAM);
            self.bytes.reserve_exact(grown - self.bytes.len());
        }
        self.bytes.extend(bytes[start..].iter().copied());
    }

    pub fn range(&self) -> Range {
        let start = self.total - self.bytes.len() as u64;
        Range {
            available_from: start,
            available_to: self.total,
            received_bytes: self.received,
            omitted_input_bytes: self.omitted,
            dropped_head_bytes: start,
        }
    }

    pub fn page(
        &self,
        stream: Stream,
        offset: u64,
        limit: usize,
        complete: bool,
    ) -> Result<Page, &'static str> {
        let range = self.range();
        let start = (offset.clamp(range.available_from, range.available_to) - range.available_from)
            as usize;
        if self
            .bytes
            .get(start)
            .is_some_and(|byte| !is_boundary(*byte))
        {
            return Err("offset 必须位于 UTF-8 字符边界，请使用上一页的 next_offset。");
        }
        let mut end = (start + limit).min(self.bytes.len());
        while self.bytes.get(end).is_some_and(|byte| !is_boundary(*byte)) {
            end -= 1;
        }
        if end == start && start < self.bytes.len() {
            return Err("limit 太小，无法读取下一个 UTF-8 字符。");
        }
        let bytes = self.bytes.range(start..end).copied().collect::<Vec<_>>();
        let text = String::from_utf8(bytes).map_err(|_| "缓存输出的 UTF-8 编码无效。")?;
        let end_of_cache = end == self.bytes.len();
        Ok(Page {
            stream,
            offset: range.available_from + start as u64,
            next_offset: range.available_from + end as u64,
            page_bytes: end - start,
            eof: end_of_cache && complete,
            end_of_cache,
            truncated: range.dropped_head_bytes != 0 || range.omitted_input_bytes != 0,
            range,
            text,
        })
    }
}

fn is_boundary(byte: u8) -> bool {
    byte & 0b1100_0000 != 0b1000_0000
}

fn private_key_boundary(line: &str, marker: &str) -> bool {
    // Include PEM/OpenSSH and PuTTY exports. Never return their marker or body.
    line.contains("PuTTY-User-Key-File-") && marker == "BEGIN"
        || line.contains("PRIVATE KEY-----") && line.contains(marker)
        || line.contains("SSH2 ENCRYPTED PRIVATE KEY") && line.contains(marker)
}

fn sensitive_header(line: &str) -> bool {
    line.trim_start()
        .split_once(':')
        .is_some_and(|(name, value)| {
            !value.trim().is_empty()
                && ["authorization", "proxy-authorization"]
                    .iter()
                    .any(|header| name.trim_end().eq_ignore_ascii_case(header))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_whole_records_before_exposing_any_page() {
        let mut output = Buffer::default();
        output.retain(b"DB_PASS");
        assert_eq!(
            output.page(Stream::Stdout, 0, 1024, false).unwrap().text,
            ""
        );
        output.retain(b"WORD=\"multiple words\"\nsafe\n");
        let first = output.page(Stream::Stdout, 0, 18, false).unwrap();
        let second = output
            .page(Stream::Stdout, first.next_offset, 64, false)
            .unwrap();
        assert_eq!(
            first.text + &second.text,
            "[credential-bearing output omitted]\nsafe\n"
        );
        assert!(second.end_of_cache && !second.eof);
    }

    #[test]
    fn truncation_keeps_utf8_boundaries_and_reports_the_gap() {
        let mut output = Buffer::default();
        let data = "测试结果\n".repeat(MAX_STREAM / 12);
        output.append(data.as_bytes());
        assert!(output.retained() <= MAX_STREAM);
        assert!(output.range().dropped_head_bytes > 0);
        assert!(
            !output
                .page(Stream::Stderr, 0, 8, false)
                .unwrap()
                .text
                .starts_with('�')
        );
        output.discard();
        output.append("内容".as_bytes());
        let head = output.page(Stream::Stderr, 0, 4, true).unwrap();
        assert_eq!(head.offset, data.len() as u64);
        assert_eq!(head.text, "内");
        assert!(head.truncated && !head.eof);
        let tail = output
            .page(Stream::Stderr, head.next_offset, 4, true)
            .unwrap();
        assert_eq!(tail.text, "容");
        assert!(tail.eof);
    }

    #[test]
    fn oversized_and_unconfirmed_partial_output_is_omitted() {
        let mut output = Buffer::default();
        output.retain(&vec![b'x'; MAX_LINE]);
        output.retain(b"x\nknown\nunfinished");
        output.finish(false);
        let page = output.page(Stream::Stdout, 0, 1024, false).unwrap();
        assert_eq!(page.text, "[oversized output record omitted]\nknown\n");
        assert_eq!(
            page.range.omitted_input_bytes,
            (MAX_LINE + 2 + "unfinished".len()) as u64
        );
        assert!(page.truncated && page.end_of_cache && !page.eof);
    }

    #[test]
    fn hides_private_key_blocks_across_packets() {
        let mut output = Buffer::default();
        output.retain(b"-----BEGIN OPENSSH PRIVATE KEY-----\nxxx");
        output.retain(b"\n-----END OPENSSH PRIVATE KEY-----\nafter\n");
        assert_eq!(
            output.page(Stream::Stdout, 0, 1024, true).unwrap().text,
            "[private key omitted]\nafter\n"
        );
    }
}
