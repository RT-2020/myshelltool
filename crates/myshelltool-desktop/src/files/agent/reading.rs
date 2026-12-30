use std::{
    collections::VecDeque,
    io,
    pin::Pin,
    task::{Context, Poll},
};

use russh_sftp::{
    client::{Config, RawSftpSession, error::Error as SftpError},
    protocol::{File, FileAttributes, StatusCode},
};
use serde::Serialize;
use tokio::{
    io::{AsyncWrite, sink},
    sync::oneshot,
};
use tokio_util::sync::DropGuard;
use zeroize::Zeroizing;

use crate::files::{
    EntryKind, FileClient, FileEntry, FileError, OPERATION_TIMEOUT, RemoteRecycle, SftpRequest,
    SftpStream, TransferControl, canonicalize, join_remote_path, other, remote_entry, remote_error,
    remote_metadata,
    remote_overwrite::{Fingerprint, fingerprint},
};

use super::{checked_remote_target, valid_remote};

const DIRECTORY_SCAN_BUDGET: usize = 4096;
const SEARCH_DIRECTORIES: usize = 128;
const SEARCH_DEPTH: u8 = 8;
const MAX_TEXT_PAGE: usize = 16 * 1024;
const LINE_CONTEXT: usize = 32 * 1024;

pub(crate) struct DirectoryCursor {
    client: FileClient,
    raw: RawSftpSession,
    _close: DropGuard,
    handle: Option<String>,
    path: String,
    revision: FileAttributes,
    buffered: VecDeque<File>,
}

pub(crate) struct DirectoryPage {
    pub entries: Vec<FileEntry>,
    pub skipped: usize,
    pub scanned: usize,
    pub done: bool,
}

impl DirectoryCursor {
    async fn open(client: FileClient, path: &str) -> Result<Self, FileError> {
        if !valid_remote(path) {
            return Err(other("远端目录不允许共享。"));
        }
        let revision = directory_revision(&client, path).await?;
        let (raw, close) = open_raw(&client).await?;
        let handle = client
            .connected(async {
                Ok(raw
                    .opendir(path)
                    .await
                    .map_err(|error| remote_error("打开目录分页句柄", error))?
                    .handle)
            })
            .await?;
        let cursor = Self {
            client,
            raw,
            _close: close,
            handle: Some(handle),
            path: path.into(),
            revision,
            buffered: VecDeque::new(),
        };
        cursor.verify().await?;
        Ok(cursor)
    }

    async fn verify(&self) -> Result<(), FileError> {
        let actual = directory_revision(&self.client, &self.path).await?;
        if !same_revision(&self.revision, &actual) {
            return Err(FileError::Conflict);
        }
        Ok(())
    }

    async fn page(
        &mut self,
        limit: usize,
        scan_limit: usize,
        control: &TransferControl,
    ) -> Result<DirectoryPage, FileError> {
        self.verify().await?;
        let mut page = DirectoryPage {
            entries: Vec::new(),
            skipped: 0,
            scanned: 0,
            done: false,
        };
        let mut bytes = 0;
        let mut empty_batches = 0;
        while page.entries.len() < limit && page.scanned < scan_limit {
            self.client.check_transfer(control)?;
            if self.buffered.is_empty() {
                let Some(handle) = &self.handle else {
                    break;
                };
                let answer = self
                    .client
                    .transfer_step(control, async {
                        Ok(self.raw.readdir(handle.as_str()).await)
                    })
                    .await?;
                match answer {
                    Ok(batch) if !batch.files.is_empty() => self.buffered = batch.files.into(),
                    Ok(_) => {
                        empty_batches += 1;
                        if empty_batches > 1 {
                            return Err(other("远端没有推进目录分页，也未报告完成状态。"));
                        }
                        continue;
                    }
                    Err(SftpError::Status(status)) if status.status_code == StatusCode::Eof => {
                        let handle = self.handle.take().ok_or(FileError::Conflict)?;
                        self.client
                            .transfer_step(control, async {
                                self.raw
                                    .close(handle)
                                    .await
                                    .map_err(|error| remote_error("关闭目录分页句柄", error))?;
                                Ok(())
                            })
                            .await?;
                        break;
                    }
                    Err(error) => return Err(remote_error("读取远端目录分页", error)),
                }
            }
            let item = self.buffered.pop_front().ok_or(FileError::Conflict)?;
            page.scanned += 1;
            if matches!(item.filename.as_str(), "." | "..") {
                continue;
            }
            let path = join_remote_path(&self.path, &item.filename).ok();
            let Some(path) = path.filter(|path| valid_remote(path)) else {
                page.skipped += 1;
                continue;
            };
            if !item.attrs.file_type().is_dir() && !item.attrs.file_type().is_file() {
                page.skipped += 1;
                continue;
            }
            let weight = path.len() + item.filename.len() + 192;
            if bytes + weight > 96 * 1024 && !page.entries.is_empty() {
                self.buffered.push_front(item);
                page.scanned -= 1;
                break;
            }
            bytes += weight;
            page.entries
                .push(remote_entry(item.filename, path, &item.attrs));
        }
        self.verify().await?;
        page.done = self.handle.is_none() && self.buffered.is_empty();
        Ok(page)
    }
}

pub(crate) async fn create_workspace(client: &FileClient, path: &str) -> Result<(), FileError> {
    if !valid_remote(path) || path == "/" {
        return Err(FileError::Conflict);
    }
    let (raw, _close) = open_raw(client).await?;
    let mut attrs = FileAttributes::empty();
    attrs.permissions = Some(0o700);
    raw.mkdir(path, attrs)
        .await
        .map_err(|error| remote_error("独占创建远端工作目录", error))?;
    Ok(())
}

async fn open_raw(client: &FileClient) -> Result<(RawSftpSession, DropGuard), FileError> {
    client
        .connected(async {
            let (reply, response) = oneshot::channel();
            client
                .0
                .open
                .send(SftpRequest {
                    reply,
                    close: client.0.disconnect.clone(),
                })
                .await
                .map_err(|_| FileError::Disconnected)?;
            let SftpStream { stream, close } =
                response.await.map_err(|_| FileError::Disconnected)??;
            let close = close.drop_guard();
            let raw = RawSftpSession::new_with_config(
                stream,
                Config {
                    request_timeout_secs: OPERATION_TIMEOUT.as_secs() + 5,
                    ..Config::default()
                },
            );
            let version = raw
                .init()
                .await
                .map_err(|error| remote_error("协商独立 SFTP 通道", error))?;
            if version.version != 3 {
                return Err(other("远端未协商受支持的 SFTP 版本。"));
            }
            Ok((raw, close))
        })
        .await
}

pub(crate) async fn list_page(
    client: FileClient,
    path: &str,
    cursor: Option<DirectoryCursor>,
    limit: usize,
    control: &TransferControl,
) -> Result<(DirectoryPage, Option<DirectoryCursor>), FileError> {
    let mut cursor = match cursor {
        Some(cursor) if cursor.path == path => cursor,
        Some(_) => return Err(FileError::Conflict),
        None => DirectoryCursor::open(client, path).await?,
    };
    let page = cursor
        .page(limit.clamp(1, 100), DIRECTORY_SCAN_BUDGET, control)
        .await?;
    let next = (!page.done).then_some(cursor);
    Ok((page, next))
}

async fn directory_revision(client: &FileClient, path: &str) -> Result<FileAttributes, FileError> {
    let connection = client.connection().await?;
    client
        .using_sftp(&connection, async {
            let session = &connection.session;
            if canonicalize(session, path).await? != path {
                return Err(FileError::Conflict);
            }
            remote_metadata(session, path)
                .await?
                .filter(|attrs| {
                    attrs.file_type().is_dir()
                        && attrs.mtime.is_some()
                        && attrs.permissions.is_some()
                })
                .ok_or_else(|| other("远端目录不存在，或未提供可用于续页核验的目录版本。"))
        })
        .await
}

fn same_revision(before: &FileAttributes, after: &FileAttributes) -> bool {
    before.file_type() == after.file_type()
        && before.mtime == after.mtime
        && before.size == after.size
        && before.permissions == after.permissions
        && before.uid == after.uid
        && before.gid == after.gid
}

pub(crate) struct SearchResults {
    pub entries: Vec<FileEntry>,
    pub scanned: usize,
    pub filtered: usize,
    pub skipped: usize,
    pub unreadable_directories: usize,
    pub depth_limited: usize,
    pub truncated: bool,
}

pub(crate) async fn search(
    client: FileClient,
    path: &str,
    depth: u8,
    limit: usize,
    mut matches: impl FnMut(&FileEntry) -> bool,
    control: &TransferControl,
) -> Result<SearchResults, FileError> {
    let depth = depth.min(SEARCH_DEPTH);
    let mut queue = VecDeque::from([(path.to_owned(), 0)]);
    let mut result = SearchResults {
        entries: Vec::new(),
        scanned: 0,
        filtered: 0,
        skipped: 0,
        unreadable_directories: 0,
        depth_limited: 0,
        truncated: false,
    };
    let mut directories = 1;
    let mut bytes = 0;
    while let Some((directory, level)) = queue.pop_front() {
        let mut cursor = match DirectoryCursor::open(client.clone(), &directory).await {
            Ok(cursor) => cursor,
            Err(error) if level == 0 => return Err(error),
            Err(_) => {
                result.unreadable_directories += 1;
                continue;
            }
        };
        loop {
            let page = match cursor
                .page(100, DIRECTORY_SCAN_BUDGET - result.scanned, control)
                .await
            {
                Ok(page) => page,
                Err(FileError::Cancelled) => return Err(FileError::Cancelled),
                Err(error) if level == 0 && result.scanned == 0 => return Err(error),
                Err(_) => {
                    result.unreadable_directories += 1;
                    break;
                }
            };
            result.scanned += page.scanned;
            result.skipped += page.skipped;
            for entry in page.entries {
                if entry.kind == EntryKind::Directory {
                    if level < depth && directories < SEARCH_DIRECTORIES {
                        queue.push_back((entry.path.clone(), level + 1));
                        directories += 1;
                    } else if depth != 0 {
                        result.depth_limited += 1;
                    }
                }
                if matches(&entry) {
                    bytes += entry.path.len() + entry.name.len() + 192;
                    if result.entries.len() >= limit || bytes > 96 * 1024 {
                        result.truncated = true;
                        return Ok(result);
                    }
                    result.entries.push(entry);
                } else {
                    result.filtered += 1;
                }
            }
            if result.scanned >= DIRECTORY_SCAN_BUDGET {
                result.truncated = !page.done || !queue.is_empty();
                return Ok(result);
            }
            if page.done {
                break;
            }
        }
    }
    Ok(result)
}

pub(crate) struct TextRevision(Fingerprint);

#[derive(Serialize)]
pub(crate) struct TextPage {
    pub offset: u64,
    pub end: u64,
    pub next_offset: Option<u64>,
    pub eof: bool,
    pub total: u64,
    pub text: String,
}

pub(crate) async fn read_page(
    client: &FileClient,
    path: &str,
    previous: Option<&TextRevision>,
    offset: u64,
    limit: usize,
    control: &TransferControl,
) -> Result<(TextPage, TextRevision), FileError> {
    let connection = client.connection().await?;
    let path = checked_remote_target(client, &connection, path).await?;
    let session = &connection.session;
    let window_start = offset.saturating_sub(LINE_CONTEXT as u64);
    let requested_end = offset.saturating_add(limit.clamp(1, MAX_TEXT_PAGE) as u64);
    let window_end = requested_end.saturating_add(LINE_CONTEXT as u64);
    let mut window = TextWindow::new(window_start, window_end);
    // Capture the page from the same byte stream that produces the file digest.
    let revision = fingerprint(client, session, &path, &mut window, control).await;
    if window.invalid || !window.tail.is_empty() {
        return Err(other(
            "远端内容不是可安全展示的 UTF-8 文本，请使用文件下载。",
        ));
    }
    let revision = revision?;
    if revision.attrs.mtime.is_none()
        || previous.is_some_and(|old| !old.0.matches(&revision))
        || offset > revision.bytes
    {
        return Err(FileError::Conflict);
    }
    let bytes = &window.bytes;
    let page_end = requested_end.min(revision.bytes);
    let start = (offset - window_start) as usize;
    let end = text_boundary(
        bytes,
        start,
        (page_end - window_start) as usize,
        window_start == 0,
        window_end >= revision.bytes,
    )?;
    let end_offset = window_start + end as u64;
    let text = std::str::from_utf8(&bytes[start..end])
        .map_err(|_| other("远端内容不是可安全展示的 UTF-8 文本，请使用文件下载。"))?
        .to_owned();
    let eof = end_offset == revision.bytes;
    let page = TextPage {
        offset,
        end: end_offset,
        next_offset: (!eof).then_some(end_offset),
        eof,
        total: revision.bytes,
        text,
    };
    Ok((page, TextRevision(revision)))
}

struct TextWindow {
    start: u64,
    end: u64,
    position: u64,
    bytes: Zeroizing<Vec<u8>>,
    tail: Zeroizing<Vec<u8>>,
    invalid: bool,
}

impl TextWindow {
    fn new(start: u64, end: u64) -> Self {
        Self {
            start,
            end,
            position: 0,
            bytes: Zeroizing::new(Vec::new()),
            tail: Zeroizing::new(Vec::new()),
            invalid: false,
        }
    }

    fn append(&mut self, incoming: &[u8]) -> io::Result<()> {
        let end = self
            .position
            .checked_add(incoming.len() as u64)
            .ok_or(io::ErrorKind::InvalidData)?;
        let overlap_start = self.position.max(self.start);
        let overlap_end = end.min(self.end);
        if overlap_start < overlap_end {
            self.bytes.extend_from_slice(
                &incoming[(overlap_start - self.position) as usize
                    ..(overlap_end - self.position) as usize],
            );
        }
        self.position = end;
        if !self.valid_utf8_chunk(incoming) {
            self.invalid = true;
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    fn valid_utf8_chunk(&mut self, mut bytes: &[u8]) -> bool {
        let allowed = |text: &str| {
            !text
                .chars()
                .any(|ch| crate::mcp::unsafe_display_char(ch) && !matches!(ch, '\n' | '\r' | '\t'))
        };
        if !self.tail.is_empty() {
            for (index, byte) in bytes.iter().copied().enumerate() {
                self.tail.push(byte);
                match std::str::from_utf8(&self.tail) {
                    Ok(text) => {
                        if !allowed(text) {
                            return false;
                        }
                        self.tail.clear();
                        bytes = &bytes[index + 1..];
                        break;
                    }
                    Err(error) if error.error_len().is_some() => return false,
                    Err(_) => {}
                }
            }
            if !self.tail.is_empty() {
                return true;
            }
        }
        match std::str::from_utf8(bytes) {
            Ok(text) => allowed(text),
            Err(error) if error.error_len().is_none() => {
                let (valid, tail) = bytes.split_at(error.valid_up_to());
                self.tail.extend_from_slice(tail);
                std::str::from_utf8(valid).is_ok_and(allowed)
            }
            Err(_) => false,
        }
    }
}

impl AsyncWrite for TextWindow {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Poll::Ready(self.append(bytes).map(|()| bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

fn text_boundary(
    bytes: &[u8],
    start: usize,
    mut end: usize,
    starts_at_zero: bool,
    ends_at_eof: bool,
) -> Result<usize, FileError> {
    let unsafe_line = || other("无法安全展示完整的文本行，请使用文件下载。");
    let line_start = bytes[..start]
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map(|pos| pos + 1)
        .or_else(|| starts_at_zero.then_some(0))
        .ok_or_else(unsafe_line)?;
    let line_end = if end > start && bytes[end - 1] == b'\n' {
        end
    } else {
        bytes[end..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|pos| end + pos + 1)
            .or_else(|| ends_at_eof.then_some(bytes.len()))
            .ok_or_else(unsafe_line)?
    };
    let text = std::str::from_utf8(&bytes[line_start..line_end])
        .map_err(|_| other("远端内容不是可安全展示的 UTF-8 文本，请使用文件下载。"))?;
    if !text.is_char_boundary(start - line_start) || !crate::mcp::shareable_transfer_text(text) {
        return Err(unsafe_line());
    }
    let wanted = end;
    while !text.is_char_boundary(end - line_start) {
        end -= 1;
    }
    if wanted > start && end == start {
        return Err(other("页大小无法容纳下一个完整 UTF-8 字符。"));
    }
    Ok(end)
}

pub(crate) struct RecyclePlan {
    entry: FileEntry,
    attrs: FileAttributes,
    version: Option<Fingerprint>,
}

impl RecyclePlan {
    pub(crate) async fn prepare(
        client: &FileClient,
        path: &str,
        control: &TransferControl,
    ) -> Result<Self, FileError> {
        let connection = client.connection().await?;
        let path = checked_remote_target(client, &connection, path).await?;
        crate::files::mutations::protect_remote_system_path(&path)?;
        let session = &connection.session;
        let attrs = client
            .transfer_step(control, remote_metadata(session, &path))
            .await?
            .ok_or(FileError::Conflict)?;
        let name = path
            .rsplit('/')
            .next()
            .ok_or(FileError::Conflict)?
            .to_owned();
        let entry = remote_entry(name, path, &attrs);
        if !matches!(entry.kind, EntryKind::File | EntryKind::Directory)
            || entry.modified.is_none()
            || entry.permissions.is_none()
        {
            return Err(FileError::Conflict);
        }
        let version = if entry.kind == EntryKind::File {
            let version = fingerprint(client, session, &entry.path, &mut sink(), control).await?;
            if !same_revision(&version.attrs, &attrs) {
                return Err(FileError::Conflict);
            }
            Some(version)
        } else {
            None
        };
        Ok(Self {
            entry,
            attrs,
            version,
        })
    }

    pub(crate) fn path(&self) -> &str {
        &self.entry.path
    }

    pub(crate) async fn execute(
        self,
        client: &FileClient,
        control: &TransferControl,
    ) -> Result<RemoteRecycle, FileError> {
        let _target = client
            .wait_remote_target(self.entry.path.clone(), &control.cancel)
            .await?;
        let connection = client.connection().await?;
        let current = client
            .transfer_step(
                control,
                remote_metadata(&connection.session, &self.entry.path),
            )
            .await?
            .ok_or(FileError::Conflict)?;
        if !same_revision(&self.attrs, &current) {
            return Err(FileError::Conflict);
        }
        if let Some(expected) = self.version {
            let actual = fingerprint(
                client,
                &connection.session,
                &self.entry.path,
                &mut sink(),
                control,
            )
            .await?;
            if !actual.matches(&expected) {
                return Err(FileError::Conflict);
            }
        }
        client.recycle_agent_entry(&self.entry, control).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_page_checks_full_lines_and_utf8_boundaries() {
        let bytes = "hello 世界\nsecond\n".as_bytes();
        assert_eq!(text_boundary(bytes, 0, 10, true, true).unwrap(), 9);
        assert!(text_boundary(bytes, 7, 10, true, true).is_err());
        assert!(text_boundary(b"info Password=example\n", 0, 6, true, true).is_err());
        assert!(text_boundary(b"unknown prior text\n", 3, 8, false, true).is_err());
    }

    #[test]
    fn text_window_captures_exact_digest_input_and_detects_binary_outside_the_page() {
        let mut window = TextWindow::new(2, 5);
        for bytes in [
            b"ab\xe4".as_slice(),
            b"\xb8".as_slice(),
            b"\x96cd".as_slice(),
        ] {
            window.append(bytes).unwrap();
        }
        assert_eq!(window.bytes.as_slice(), "世".as_bytes());
        assert!(window.tail.is_empty());
        assert!(window.append(b"\0").is_err());
        assert!(window.invalid);
    }
}
