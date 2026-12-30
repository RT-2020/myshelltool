//! File operations scoped to an authenticated desktop SSH session.

#[cfg(feature = "desktop")]
mod download_reveal;
mod editor;
#[cfg(all(feature = "desktop", feature = "mcp"))]
pub(crate) mod agent;
mod local;
#[cfg(all(feature = "desktop", feature = "mcp"))]
pub mod mcp_transfer;
mod monitor;
mod mutations;
#[cfg(all(feature = "desktop", feature = "mcp"))]
pub(crate) mod task_cleanup;
mod overwrite;
#[cfg(any(feature = "desktop", test))]
mod permissions;
mod remote_overwrite;
mod transfer;
mod transfer_slots;
pub(crate) mod transfer_targets;
mod tree;

#[cfg(feature = "desktop")]
pub(crate) use download_reveal::reveal_download_if_current;
#[cfg(feature = "desktop")]
pub(crate) use editor::{
    EditorLocalCopyDestination, EditorNewDestination, EditorRemoteCopyDestination,
    review_editor_local_copy_destination, write_reviewed_editor_local_copy,
};
pub use editor::{FILE_EDITOR_LIMIT, FileSnapshot, read_local_snapshot, write_local_snapshot};
#[cfg(feature = "desktop")]
pub(crate) use local::list_default_local;
pub use local::{
    create_local_dir, join_local_path, list_local, list_local_below, read_local, stat_local,
};
pub use monitor::{MonitorClient, MonitorSample};
#[cfg(feature = "desktop")]
pub(crate) use monitor::{MountCapacity, MountSnapshot};
pub use mutations::{
    LocalRecycle, RemoteRecycle, create_local_below, recycle_local, rename_local, restore_local,
};
#[cfg(feature = "desktop")]
pub(crate) use overwrite::transfer_local_fingerprint;
pub use overwrite::{DownloadReplacement, LocalFileVersion, local_file_version};
#[cfg(feature = "desktop")]
pub use permissions::parse_remote_permissions;
#[cfg(feature = "desktop")]
pub(crate) use remote_overwrite::Fingerprint as RemoteTransferFingerprint;
pub use remote_overwrite::{RemoteUploadReview, UploadReplacement};
pub use transfer::{TransferControl, TransferProgress};
pub(crate) use transfer_slots::{MAX_TRANSFER_FILES, TransferSlots};
pub use tree::{TreeFailure, TreeMergeDecision, TreeMergeRequest, TreeSummary};

use std::{fmt, future::Future, sync::Arc, time::Duration};

use russh_sftp::{
    client::{Config as SftpConfig, SftpSession, error::Error as SftpError},
    protocol::{FileAttributes, StatusCode},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream},
    sync::{Mutex, mpsc, oneshot},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

const OPERATION_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PREVIEW: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum EntryKind {
    Directory,
    File,
    Symlink,
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub kind: EntryKind,
    pub size: u64,
    pub(crate) size_reported: bool,
    pub permissions: Option<u32>,
    pub modified: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirectoryListing {
    pub path: String,
    pub entries: Vec<FileEntry>,
}

#[derive(Debug, Eq, PartialEq)]
pub enum FileError {
    Conflict,
    Cancelled,
    Disconnected,
    CommitUnconfirmed(String),
    Other(String),
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Conflict => "目标已经存在，未覆盖原文件。",
            Self::Cancelled => "传输已取消。",
            Self::Disconnected => "SSH 会话已断开。",
            Self::CommitUnconfirmed(message) | Self::Other(message) => message,
        })
    }
}

impl std::error::Error for FileError {}

pub(crate) struct SftpRequest {
    pub reply: oneshot::Sender<Result<SftpStream, FileError>>,
    pub close: CancellationToken,
}

pub(crate) struct SftpStream {
    pub stream: DuplexStream,
    pub close: CancellationToken,
}

struct SftpConnection {
    session: SftpSession,
    close: CancellationToken,
}

impl Drop for SftpConnection {
    fn drop(&mut self) {
        self.close.cancel();
    }
}

#[derive(Clone)]
pub struct FileClient(Arc<FileClientState>);

struct FileClientState {
    open: mpsc::Sender<SftpRequest>,
    disconnect: CancellationToken,
    cached: Mutex<Option<Arc<SftpConnection>>>,
    remote_identity: std::sync::OnceLock<transfer_targets::RemoteIdentity>,
}

impl FileClient {
    pub(crate) fn new(open: mpsc::Sender<SftpRequest>, disconnect: CancellationToken) -> Self {
        Self(Arc::new(FileClientState {
            open,
            disconnect,
            cached: Mutex::new(None),
            remote_identity: std::sync::OnceLock::new(),
        }))
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn bind_remote_transfer_identity(
        &self,
        host: &str,
        port: u16,
        fingerprint: &str,
    ) -> bool {
        if fingerprint.is_empty() || port == 0 {
            return false;
        }
        let host = host.trim_end_matches('.');
        let Ok(endpoint) = crate::auth::endpoint(host, port) else {
            return false;
        };
        let identity = transfer_targets::RemoteIdentity {
            endpoint,
            fingerprint: fingerprint.to_owned(),
        };
        let existing = self.0.remote_identity.get_or_init(|| identity.clone());
        *existing == identity
    }

    fn remote_target(&self, path: String) -> transfer_targets::Target {
        transfer_targets::Target::Remote(self.0.remote_identity.get().cloned(), path)
    }

    async fn wait_remote_target(
        &self,
        path: String,
        cancel: &CancellationToken,
    ) -> Result<transfer_targets::Reservation<'static>, FileError> {
        self.wait_transfer_target(
            transfer_targets::REMOTE_TARGETS.acquire(self.remote_target(path)),
            cancel,
        )
        .await
    }

    async fn wait_transfer_target<T>(
        &self,
        reservation: impl Future<Output = Result<T, FileError>>,
        cancel: &CancellationToken,
    ) -> Result<T, FileError> {
        tokio::select! { biased;
            _ = self.0.disconnect.cancelled() => Err(FileError::Disconnected),
            _ = cancel.cancelled() => Err(FileError::Cancelled),
            reserved = reservation => reserved,
        }
    }

    pub(crate) fn monitor(&self) -> MonitorClient {
        let channel = Self::new(self.0.open.clone(), self.0.disconnect.child_token());
        MonitorClient::new(channel)
    }

    async fn connection(&self) -> Result<Arc<SftpConnection>, FileError> {
        self.connected(async {
            let mut cache = self.0.cached.lock().await;
            if let Some(connection) = cache.as_ref().filter(|entry| !entry.close.is_cancelled()) {
                return Ok(connection.clone());
            }
            let (send, receive) = oneshot::channel();
            self.0
                .open
                .send(SftpRequest {
                    reply: send,
                    close: self.0.disconnect.clone(),
                })
                .await
                .map_err(|_| FileError::Disconnected)?;
            let SftpStream { stream, close } =
                receive.await.map_err(|_| FileError::Disconnected)??;
            let guard = close.clone().drop_guard();
            let session = SftpSession::new_with_config(
                stream,
                SftpConfig {
                    // The application deadline must fire first so it can retire
                    // the entire child channel and release a stalled handle.
                    request_timeout_secs: OPERATION_TIMEOUT.as_secs() + 5,
                    ..Default::default()
                },
            )
            .await
            .map_err(|error| remote_error("初始化 SFTP 子系统", error))?;
            let connection = Arc::new(SftpConnection {
                session,
                close: guard.disarm(),
            });
            *cache = Some(connection.clone());
            Ok(connection)
        })
        .await
    }

    async fn connected<T>(
        &self,
        call: impl Future<Output = Result<T, FileError>>,
    ) -> Result<T, FileError> {
        tokio::select! {
            biased;
            _ = self.0.disconnect.cancelled() => Err(FileError::Disconnected),
            result = timeout(OPERATION_TIMEOUT, call) => result.map_err(|_| other("文件请求超时。"))?,
        }
    }

    async fn using_sftp<T>(
        &self,
        connection: &SftpConnection,
        call: impl Future<Output = Result<T, FileError>>,
    ) -> Result<T, FileError> {
        tokio::select! {
            biased;
            _ = self.0.disconnect.cancelled() => Err(FileError::Disconnected),
            _ = connection.close.cancelled() => Err(other("SFTP 通道已关闭，可重试文件操作。")),
            result = timeout(OPERATION_TIMEOUT, call) => match result {
                Ok(result) => result,
                Err(_) => {
                    connection.close.cancel();
                    Err(other("文件请求超时，已关闭 SFTP 通道，可重试。"))
                }
            },
        }
    }

    pub async fn canonicalize(&self, path: &str) -> Result<String, FileError> {
        let connection = self.connection().await?;
        self.using_sftp(&connection, canonicalize(&connection.session, path))
            .await
    }

    /// Called by the native MCP panel's explicit local sampling action.
    #[cfg(all(feature = "desktop", feature = "mcp"))]
    pub async fn sample_mcp_disk_capacity(
        &self,
        path: &str,
    ) -> Result<crate::mcp::DiskCapacity, FileError> {
        if !crate::mcp::shareable_path(path) {
            return Err(other("只能采集当前已核实的普通远端目录。"));
        }
        let connection = self.connection().await?;
        let session = &connection.session;
        self.using_sftp(&connection, async {
            let confirmed = |path| async move {
                Ok::<bool, FileError>(
                    canonicalize(session, path).await? == path
                        && remote_metadata(session, path)
                            .await?
                            .is_some_and(|attrs| attrs.file_type().is_dir()),
                )
            };
            if !confirmed(path).await? {
                return Err(other("远端目录已变化或不是普通目录。"));
            }
            let raw = session
                .fs_info(path)
                .await
                .map_err(|error| remote_error("读取远端目录容量", error))?
                .ok_or_else(|| other("当前 SFTP 服务没有提供文件系统容量扩展。"))?;
            if !confirmed(path).await? {
                return Err(other("采集期间远端目录已变化。"));
            }
            crate::mcp::DiskCapacity::checked(raw)
                .ok_or_else(|| other("服务器容量计数不一致或超出上限。"))
        })
        .await
    }

    pub async fn list(&self, path: Option<&str>) -> Result<DirectoryListing, FileError> {
        self.list_directory(path, false).await
    }

    #[cfg(feature = "desktop")]
    pub async fn list_terminal_directory(&self, path: &str) -> Result<DirectoryListing, FileError> {
        if !path.starts_with('/') || path.starts_with("//") || path.contains('\\') {
            return Err(other("终端未报告有效的远程绝对路径。"));
        }
        self.list_directory(Some(path), true).await
    }

    async fn list_directory(
        &self,
        path: Option<&str>,
        exact: bool,
    ) -> Result<DirectoryListing, FileError> {
        let connection = self.connection().await?;
        let session = &connection.session;
        self.using_sftp(&connection, async {
            let requested = path.filter(|path| !path.is_empty()).unwrap_or(".");
            let path = canonicalize(session, requested).await?;
            if exact
                && (path != requested.trim_end_matches('/') && !(path == "/" && requested == "/")
                    || !remote_metadata(session, &path)
                        .await?
                        .is_some_and(|attrs| attrs.file_type().is_dir()))
            {
                return Err(other("终端目录未能核实为同一路径的普通远程目录。"));
            }
            let mut entries = Vec::new();
            for item in session
                .read_dir(path.as_str())
                .await
                .map_err(|error| remote_error("读取远端目录", error))?
            {
                let name = item.file_name();
                let full_path = join_remote_path(&path, &name)?;
                entries.push(remote_entry(name, full_path, &item.metadata()));
            }
            Ok(directory(path, entries))
        })
        .await
    }

    pub async fn stat(&self, path: &str) -> Result<Option<FileEntry>, FileError> {
        check_remote_path(path)?;
        let connection = self.connection().await?;
        self.using_sftp(&connection, remote_metadata(&connection.session, path))
            .await
            .map(|entry| {
                entry.map(|attributes| {
                    remote_entry(remote_name(path).to_owned(), path.to_owned(), &attributes)
                })
            })
    }

    #[cfg(feature = "desktop")]
    pub async fn read_link(&self, path: &str) -> Result<String, FileError> {
        check_remote_path(path)?;
        let connection = self.connection().await?;
        let session = &connection.session;
        self.using_sftp(&connection, async {
            if !remote_metadata(session, path)
                .await?
                .is_some_and(|entry| entry.file_type().is_symlink())
            {
                return Err(other("选中的远端项目不是符号链接。"));
            }
            let target = session
                .read_link(path)
                .await
                .map_err(|error| remote_error("读取远端链接目标", error))?;
            if target.len() > 4096 || target.chars().any(char::is_control) {
                return Err(other("链接目标含无法安全显示的字符。"));
            }
            Ok(target)
        })
        .await
    }

    pub async fn read_file(&self, path: &str, limit: usize) -> Result<Vec<u8>, FileError> {
        check_remote_path(path)?;
        let connection = self.connection().await?;
        self.using_sftp(
            &connection,
            read_preview_from(&connection.session, path, limit),
        )
        .await
    }

    #[cfg(all(feature = "desktop", feature = "mcp"))]
    pub async fn read_verified_preview(
        &self,
        path: &str,
        limit: usize,
    ) -> Result<(Vec<u8>, Option<String>), FileError> {
        check_remote_path(path)?;
        let connection = self.connection().await?;
        let session = &connection.session;
        self.using_sftp(&connection, async {
            let before = if crate::mcp::shareable_path(path) {
                canonicalize(session, path)
                    .await
                    .ok()
                    .filter(|resolved| resolved == path)
            } else {
                None
            };
            let bytes = read_preview_from(session, path, limit).await?;
            let verified = match before {
                Some(before)
                    if canonicalize(session, path)
                        .await
                        .is_ok_and(|after| after == before) =>
                {
                    Some(before)
                }
                _ => None,
            };
            Ok((bytes, verified))
        })
        .await
    }

    pub async fn create_dir(&self, path: &str) -> Result<(), FileError> {
        let connection = self.connection().await?;
        let session = &connection.session;
        self.using_sftp(&connection, async {
            let destination = remote_destination(session, path).await?;
            if remote_metadata(session, &destination).await?.is_some() {
                return Err(FileError::Conflict);
            }
            match session.create_dir(destination.as_str()).await {
                Ok(()) => Ok(()),
                Err(error) => {
                    if remote_metadata(session, &destination).await?.is_some() {
                        Err(FileError::Conflict)
                    } else {
                        Err(remote_error("创建远端目录", error))
                    }
                }
            }
        })
        .await
    }
}

async fn read_preview_from(
    session: &SftpSession,
    path: &str,
    limit: usize,
) -> Result<Vec<u8>, FileError> {
    let mut file = remote_input(session, path).await?;
    let result = read_preview(&mut file, limit).await;
    let close = file.shutdown().await;
    let bytes = result?;
    close.map_err(|error| io_error("关闭远端预览", error))?;
    Ok(bytes)
}

async fn remote_destination(session: &SftpSession, path: &str) -> Result<String, FileError> {
    check_remote_path(path)?;
    let Some((parent, name)) = path.rsplit_once('/').filter(|_| path.starts_with('/')) else {
        return Err(other("请指定远端目标的绝对路径。"));
    };
    let parent = canonicalize(session, if parent.is_empty() { "/" } else { parent }).await?;
    join_remote_path(&parent, name)
}

async fn remote_input(
    session: &SftpSession,
    path: &str,
) -> Result<russh_sftp::client::fs::File, FileError> {
    if !remote_metadata(session, path)
        .await?
        .is_some_and(|status| status.file_type().is_file())
    {
        return Err(other("远端文件不存在，或不是普通文件。"));
    }
    let file = session
        .open(path)
        .await
        .map_err(|error| remote_error("打开远端文件", error))?;
    if !file
        .metadata()
        .await
        .map_err(|error| remote_error("核对远端文件属性", error))?
        .file_type()
        .is_file()
    {
        return Err(other("远端文件不是普通文件。"));
    }
    Ok(file)
}

async fn canonicalize(session: &SftpSession, path: &str) -> Result<String, FileError> {
    check_remote_path(path)?;
    let resolved = session
        .canonicalize(path)
        .await
        .map_err(|error| remote_error("解析远端路径", error))?;
    if !resolved.starts_with('/') || resolved.contains('\0') {
        return Err(other("SFTP 服务未返回有效的绝对路径。"));
    }
    Ok(resolved)
}

async fn remote_metadata(
    session: &SftpSession,
    path: &str,
) -> Result<Option<FileAttributes>, FileError> {
    match session.symlink_metadata(path).await {
        Ok(metadata) => Ok(Some(metadata)),
        Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => Ok(None),
        Err(error) => Err(remote_error("核对远端文件状态", error)),
    }
}

fn remote_entry(name: String, path: String, attrs: &FileAttributes) -> FileEntry {
    // The mode values overlap (a symlink has the regular-file high bit).
    // file_type compares the complete masked type instead of testing bits separately.
    let kind = match attrs.file_type() {
        russh_sftp::protocol::FileType::Dir => EntryKind::Directory,
        russh_sftp::protocol::FileType::File => EntryKind::File,
        russh_sftp::protocol::FileType::Symlink => EntryKind::Symlink,
        russh_sftp::protocol::FileType::Other => EntryKind::Other,
    };
    FileEntry {
        name,
        path,
        kind,
        size: attrs.len(),
        size_reported: attrs.size.is_some(),
        permissions: attrs.permissions.map(|mode| mode & 0o7777),
        modified: attrs.mtime.map(u64::from),
    }
}

pub fn join_remote_path(directory: &str, filename: &str) -> Result<String, FileError> {
    check_remote_path(directory)?;
    if filename.is_empty() || matches!(filename, "." | "..") || filename.contains(['/', '\0']) {
        return Err(other("远端文件名必须是单一路径组件。"));
    }
    Ok(format!("{}/{filename}", directory.trim_end_matches('/')))
}

fn check_remote_path(path: &str) -> Result<(), FileError> {
    if path.is_empty() || path.contains('\0') {
        return Err(other("远端路径无效。"));
    }
    Ok(())
}

fn remote_name(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or("/")
}

fn directory(path: String, mut entries: Vec<FileEntry>) -> DirectoryListing {
    entries.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.cmp(&b.name)));
    DirectoryListing { path, entries }
}

async fn read_preview(
    reader: &mut (impl tokio::io::AsyncRead + Unpin),
    limit: usize,
) -> Result<Vec<u8>, FileError> {
    let limit = limit.min(MAX_PREVIEW);
    let mut bytes = Vec::new();
    reader
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| io_error("读取文件预览", error))?;
    if bytes.len() > limit {
        return Err(other("文件超过预览上限，请先下载。"));
    }
    Ok(bytes)
}

fn remote_error(action: &str, error: SftpError) -> FileError {
    match error {
        SftpError::Status(status)
            if matches!(
                status.status_code,
                StatusCode::NoConnection | StatusCode::ConnectionLost
            ) =>
        {
            FileError::Disconnected
        }
        SftpError::Status(status) => {
            FileError::Other(format!("{action}失败（{}）。", status.status_code))
        }
        SftpError::Timeout => FileError::Other(format!("{action}超时。")),
        _ => FileError::Other(format!("{action}失败。")),
    }
}

fn io_error(action: &str, error: std::io::Error) -> FileError {
    FileError::Other(format!("{action}失败（{}）。", error.kind()))
}

pub(crate) fn other(message: &str) -> FileError {
    FileError::Other(message.to_owned())
}
