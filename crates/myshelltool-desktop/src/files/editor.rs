//! Bounded byte snapshots and guarded editor writes.

#[cfg(all(feature = "desktop", test))]
mod copy_tests;
#[cfg(feature = "desktop")]
mod local_copy;
pub(super) mod posix;

#[cfg(feature = "desktop")]
pub(crate) use local_copy::{
    EditorLocalCopyDestination, review_editor_local_copy_destination,
    write_reviewed_editor_local_copy,
};

use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use russh_sftp::{
    client::{SftpSession, error::Error as SftpError},
    protocol::{FileAttributes, FileType, OpenFlags, StatusCode},
};
use tokio::{fs, io::AsyncWriteExt, sync::Mutex};
use tokio_util::sync::CancellationToken;

use super::{
    EntryKind, FileClient, FileError, SftpConnection, io_error, join_remote_path,
    local::{local_destination, local_input, local_kind},
    other, read_preview, remote_destination, remote_error, remote_input, remote_metadata,
    remote_overwrite::{DirectoryIdentity, confirm_directory},
    transfer::publish_remote_checked,
};

#[cfg(feature = "desktop")]
use super::remote_overwrite::directory_identity;

pub const FILE_EDITOR_LIMIT: usize = 2 * 1024 * 1024;
static LOCAL_WRITES: Mutex<()> = Mutex::const_new(());

#[derive(Debug, Clone, PartialEq, Eq)]
enum Revision {
    Local {
        modified: SystemTime,
        created: Option<SystemTime>,
    },
    Remote {
        modified: Option<u32>,
        mode: Option<u32>,
        uid: Option<u32>,
        gid: Option<u32>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSnapshot {
    pub bytes: Vec<u8>,
    pub read_only: bool,
    revision: Revision,
}

pub(crate) struct EditorRemoteCopyDestination {
    path: String,
    directory: DirectoryIdentity,
    connection: Arc<SftpConnection>,
    source: Option<String>,
    original: Option<FileSnapshot>,
}

#[cfg(feature = "desktop")]
pub(crate) struct EditorNewDestination(EditorRemoteCopyDestination);

#[cfg(feature = "desktop")]
impl EditorNewDestination {
    pub(crate) fn path(&self) -> &str {
        self.0.path()
    }
}

#[cfg(feature = "desktop")]
impl EditorRemoteCopyDestination {
    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    pub(crate) fn original(&self) -> Option<&FileSnapshot> {
        self.original.as_ref()
    }
}

fn check_copy_current(cancel: Option<&CancellationToken>) -> Result<(), FileError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(other("编辑器或 SSH 会话已变化，副本未提交。"));
    }
    Ok(())
}

pub async fn read_local_snapshot(path: &Path) -> Result<FileSnapshot, FileError> {
    read_confirmed_local(&local_destination(path).await?).await
}

async fn read_confirmed_local(path: &Path) -> Result<FileSnapshot, FileError> {
    let mut file = local_input(path).await?;
    let before = file
        .metadata()
        .await
        .map_err(|error| io_error("读取本机文件属性", error))?;
    ensure_size(before.len())?;
    let bytes = read_preview(&mut file, FILE_EDITOR_LIMIT).await?;
    let after = file
        .metadata()
        .await
        .map_err(|error| io_error("核对本机文件属性", error))?;
    let current = fs::symlink_metadata(path)
        .await
        .map_err(|error| io_error("核对本机文件路径", error))?;
    let revision = local_revision(&before)?;
    if local_kind(&current) != EntryKind::File
        || local_revision(&after)? != revision
        || local_revision(&current)? != revision
        || before.len() != bytes.len() as u64
        || current.len() != bytes.len() as u64
    {
        return Err(FileError::Conflict);
    }
    Ok(FileSnapshot {
        bytes,
        read_only: current.permissions().readonly(),
        revision,
    })
}

fn local_revision(metadata: &std::fs::Metadata) -> Result<Revision, FileError> {
    let modified = metadata
        .modified()
        .map_err(|error| io_error("读取文件修改时间", error))?;
    Ok(Revision::Local {
        modified,
        created: metadata.created().ok(),
    })
}

async fn check_expected_local(
    path: &Path,
    expected: Option<&FileSnapshot>,
) -> Result<Option<std::fs::Permissions>, FileError> {
    match (fs::symlink_metadata(path).await, expected) {
        (Err(error), None) if error.kind() == ErrorKind::NotFound => Ok(None),
        (Ok(metadata), Some(expected)) if local_kind(&metadata) == EntryKind::File => {
            if expected.read_only || metadata.permissions().readonly() {
                return Err(other("本机文件为只读，未写入。"));
            }
            if &read_confirmed_local(path).await? != expected {
                return Err(FileError::Conflict);
            }
            Ok(Some(metadata.permissions()))
        }
        (Ok(_), _) => Err(FileError::Conflict),
        (Err(error), Some(_)) if error.kind() == ErrorKind::NotFound => Err(FileError::Conflict),
        (Err(error), _) => Err(io_error("核对保存目标", error)),
    }
}

/// An existing destination always requires the exact snapshot shown to the user.
/// A new destination is published with a no-replace hard link. No failure path
/// unlinks the original destination.
pub async fn write_local_snapshot(
    path: &Path,
    bytes: Vec<u8>,
    expected: Option<&FileSnapshot>,
) -> Result<FileSnapshot, FileError> {
    let destination = local_destination(path).await?;
    write_local(destination, bytes, expected, None).await
}

async fn write_local(
    destination: PathBuf,
    bytes: Vec<u8>,
    expected: Option<&FileSnapshot>,
    #[cfg(feature = "desktop")] copy: Option<(&EditorLocalCopyDestination, &CancellationToken)>,
    #[cfg(not(feature = "desktop"))] _copy: Option<()>,
) -> Result<FileSnapshot, FileError> {
    ensure_size(bytes.len() as u64)?;
    let _write = LOCAL_WRITES.lock().await;
    let _reservation = super::transfer_targets::LOCAL_TARGETS
        .acquire(super::transfer_targets::Target::Local(destination.clone()))
        .await?;
    #[cfg(feature = "desktop")]
    if let Some((review, cancel)) = copy {
        review.confirm(cancel).await?;
    }
    let permissions = check_expected_local(&destination, expected).await?;
    let mut stage = LocalStage(None);
    let stage_path = destination
        .parent()
        .ok_or_else(|| other("本机保存目录无效。"))?
        .join(stage_name());
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&stage_path)
        .await
        .map_err(|error| io_error("创建本机编辑临时文件", error))?;
    stage.0 = Some(stage_path.clone());
    file.write_all(&bytes)
        .await
        .map_err(|error| io_error("写入本机编辑临时文件", error))?;
    if let Some(permissions) = permissions {
        file.set_permissions(permissions)
            .await
            .map_err(|error| io_error("保留本机文件权限", error))?;
    }
    file.sync_all()
        .await
        .map_err(|error| io_error("同步本机编辑临时文件", error))?;
    drop(file);

    // Re-read the original after staging. This protects applications sharing an
    // edit baseline and most external edits, while std/fs cannot lock arbitrary
    // external processes from renaming the path between this check and commit.
    let _ = check_expected_local(&destination, expected).await?;
    #[cfg(feature = "desktop")]
    if let Some((review, cancel)) = copy {
        review.confirm(cancel).await?;
    }
    #[cfg(feature = "desktop")]
    let cancel = copy.map(|(_, cancel)| cancel.clone());
    #[cfg(not(feature = "desktop"))]
    let cancel = None;
    let replace = expected.is_some();
    let publish_stage = stage_path.clone();
    let publish_destination = destination.clone();
    tokio::task::spawn_blocking(move || {
        check_copy_current(cancel.as_ref())?;
        if replace {
            std::fs::rename(&publish_stage, &publish_destination)
                .map_err(|error| io_error("原子替换本机文件", error))
        } else {
            std::fs::hard_link(&publish_stage, &publish_destination).map_err(|error| {
                match error.kind() {
                    ErrorKind::AlreadyExists => FileError::Conflict,
                    _ => io_error("保存本机新文件", error),
                }
            })
        }
    })
    .await
    .map_err(|_| FileError::CommitUnconfirmed("本机提交任务已中断，请核对目标文件。".into()))??;
    if replace {
        stage.0 = None;
    }
    let snapshot = read_confirmed_local(&destination).await.map_err(|_| {
        FileError::CommitUnconfirmed("保存已经提交，但无法核对写后文件。请重新加载。".into())
    })?;
    if snapshot.bytes != bytes {
        return Err(FileError::CommitUnconfirmed(
            "保存已经提交，但文件随后发生变化。请重新加载。".into(),
        ));
    }
    Ok(snapshot)
}

struct LocalStage(Option<PathBuf>);

impl Drop for LocalStage {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            // Only the uniquely created temporary file is eligible for cleanup.
            let _ = std::fs::remove_file(path);
        }
    }
}

impl FileClient {
    #[cfg(all(feature = "desktop", feature = "mcp"))]
    pub(crate) async fn verify_mcp_editor_target(
        &self,
        path: &str,
        expected: &FileSnapshot,
    ) -> Result<(), FileError> {
        let connection = self.connection().await?;
        let session = &connection.session;
        self.using_sftp(&connection, async {
            if remote_destination(session, path).await? != path || self.0.disconnect.is_cancelled()
            {
                return Err(FileError::Conflict);
            }
            let attributes = verify_remote_expected(session, path, expected).await?;
            if !attributes
                .permissions
                .is_some_and(|mode| mode & 0o7111 == 0)
            {
                return Err(FileError::Conflict);
            }
            Ok(())
        })
        .await
    }
    #[cfg(feature = "desktop")]
    pub(crate) fn same_session(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }

    pub async fn read_editor_snapshot(&self, path: &str) -> Result<FileSnapshot, FileError> {
        ensure_remote_path(path)?;
        let connection = self.connection().await?;
        self.using_sftp(&connection, snapshot_remote(&connection.session, path))
            .await
    }

    pub async fn write_editor_new(
        &self,
        path: &str,
        bytes: Vec<u8>,
    ) -> Result<FileSnapshot, FileError> {
        self.write_editor(path, bytes, None, None, None).await
    }

    #[cfg(feature = "desktop")]
    pub(crate) async fn review_editor_new_destination(
        &self,
        path: &str,
        cancel: &CancellationToken,
    ) -> Result<EditorNewDestination, FileError> {
        self.review_editor_destination(path, None, false, cancel)
            .await
            .map(EditorNewDestination)
    }

    #[cfg(feature = "desktop")]
    pub(crate) async fn review_editor_remote_copy_destination(
        &self,
        path: &str,
        source: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<EditorRemoteCopyDestination, FileError> {
        self.review_editor_destination(path, source, true, cancel)
            .await
    }

    #[cfg(feature = "desktop")]
    async fn review_editor_destination(
        &self,
        path: &str,
        source: Option<&str>,
        allow_existing: bool,
        cancel: &CancellationToken,
    ) -> Result<EditorRemoteCopyDestination, FileError> {
        ensure_remote_path(path)?;
        check_copy_current(Some(cancel))?;
        let connection = self.connection().await?;
        let session = &connection.session;
        let (path, directory, original, source) = self
            .using_sftp(&connection, async {
                check_copy_current(Some(cancel))?;
                let path = remote_destination(session, path).await?;
                ensure_remote_path(&path)?;
                let original = if let Some(attrs) = remote_metadata(session, &path).await? {
                    if !allow_existing || !attrs.file_type().is_file() {
                        return Err(FileError::Conflict);
                    }
                    if super::canonicalize(session, &path).await? != path {
                        return Err(FileError::Conflict);
                    }
                    let original = snapshot_remote(session, &path).await?;
                    validate_remote_replacement(&attrs, &original)?;
                    Some(original)
                } else {
                    None
                };
                let directory = directory_identity(session, remote_parent(&path)?).await?;
                reject_remote_copy_source(session, &path, source, original.as_ref()).await?;
                // Reject servers without the atomic replace extension before
                // inviting the user to confirm an overwrite or create a backup.
                if original.is_some() {
                    posix::PosixRename::open(self).await?;
                }
                check_copy_current(Some(cancel))?;
                Ok((path, directory, original, source.map(str::to_owned)))
            })
            .await?;
        Ok(EditorRemoteCopyDestination {
            path,
            directory,
            connection,
            source,
            original,
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) async fn write_reviewed_editor_copy(
        &self,
        review: EditorNewDestination,
        bytes: Vec<u8>,
        cancel: CancellationToken,
    ) -> Result<FileSnapshot, FileError> {
        self.write_editor(review.path(), bytes, None, Some((&review.0, &cancel)), None)
            .await
    }

    #[cfg(feature = "desktop")]
    pub(crate) async fn write_reviewed_editor_remote_copy(
        &self,
        review: EditorRemoteCopyDestination,
        bytes: Vec<u8>,
        cancel: CancellationToken,
    ) -> Result<FileSnapshot, FileError> {
        self.write_editor(
            review.path(),
            bytes,
            review.original(),
            Some((&review, &cancel)),
            None,
        )
        .await
    }

    /// Opens the separately negotiated atomic extension before staging. The
    /// caller must back up `expected` before invoking replacement.
    pub async fn replace_editor_snapshot(
        &self,
        path: &str,
        bytes: Vec<u8>,
        expected: &FileSnapshot,
    ) -> Result<FileSnapshot, FileError> {
        self.write_editor(path, bytes, Some(expected), None, None)
            .await
    }

    #[cfg(all(feature = "desktop", feature = "mcp"))]
    pub(crate) async fn replace_guarded_editor_snapshot(
        &self,
        path: &str,
        bytes: Vec<u8>,
        expected: &FileSnapshot,
        current: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<FileSnapshot, FileError> {
        self.write_editor(path, bytes, Some(expected), None, Some(current))
            .await
    }

    async fn write_editor(
        &self,
        path: &str,
        bytes: Vec<u8>,
        expected: Option<&FileSnapshot>,
        copy: Option<(&EditorRemoteCopyDestination, &CancellationToken)>,
        current: Option<&(dyn Fn() -> bool + Send + Sync)>,
    ) -> Result<FileSnapshot, FileError> {
        ensure_remote_path(path)?;
        ensure_size(bytes.len() as u64)?;
        let cancel = copy.map(|(_, cancel)| cancel);
        check_copy_current(cancel)?;
        if current.is_some_and(|check| !check()) {
            return Err(FileError::Cancelled);
        }
        let connection = self.connection().await?;
        if copy.is_some_and(|(review, _)| !Arc::ptr_eq(&review.connection, &connection)) {
            return Err(other("SFTP 通道已变化，请重新核对远程副本目标。"));
        }
        let session = &connection.session;
        let destination = self
            .using_sftp(&connection, remote_destination(session, path))
            .await?;
        if copy.is_some() && destination != path {
            return Err(FileError::Conflict);
        }
        let _reservation = if let Some(cancel) = cancel {
            self.wait_remote_target(destination.clone(), cancel).await?
        } else {
            self.connected(
                super::transfer_targets::REMOTE_TARGETS
                    .acquire(self.remote_target(destination.clone())),
            )
            .await?
        };
        let stage = join_remote_path(remote_parent(&destination)?, &stage_name())?;
        let mut commit_started = false;
        let result = self
            .using_sftp(&connection, async {
                if let Some((review, _)) = copy {
                    confirm_remote_copy(session, review).await?;
                }
                let overwrite = if let Some(expected) = expected {
                    let attrs = verify_remote_expected(session, &destination, expected).await?;
                    Some((posix::PosixRename::open(self).await?, attrs))
                } else {
                    if remote_metadata(session, &destination).await?.is_some() {
                        return Err(FileError::Conflict);
                    }
                    None
                };
                let mut attrs = FileAttributes::empty();
                attrs.permissions = Some(0o600);
                check_copy_current(cancel)?;
                if current.is_some_and(|check| !check()) {
                    return Err(FileError::Cancelled);
                }
                let mut temporary = session
                    .open_with_flags_and_attributes(
                        stage.as_str(),
                        OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                        attrs,
                    )
                    .await
                    .map_err(|error| remote_error("创建远程编辑临时文件", error))?;
                let result = async {
                    if copy.is_some() {
                        let attrs = temporary
                            .metadata()
                            .await
                            .map_err(|error| remote_error("核对远程临时文件权限", error))?;
                        if !attrs.file_type().is_file()
                            || attrs.permissions.map(|mode| mode & 0o7777) != Some(0o600)
                        {
                            return Err(other("服务端未建立仅所有者可访问的远程临时文件。"));
                        }
                    }
                    check_copy_current(cancel)?;
                    let write = temporary.write_all(&bytes);
                    let written = if let Some(cancel) = cancel {
                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => {
                            return Err(other("编辑器或 SSH 会话已变化，副本未提交。"));
                            }
                            result = write => result,
                        }
                    } else {
                        write.await
                    };
                    written.map_err(|error| io_error("写入远程编辑文件", error))?;
                    if let Some((_, attrs)) = &overwrite {
                        preserve_remote_permissions(&temporary, attrs).await?;
                    }
                    temporary
                        .sync_all()
                        .await
                        .map_err(|error| remote_error("同步远程编辑文件", error))?;
                    temporary
                        .shutdown()
                        .await
                        .map_err(|error| io_error("关闭远程编辑文件", error))?;
                    if let Some((review, _)) = copy {
                        confirm_remote_copy(session, review).await?;
                    }
                    let mut before_commit = || {
                        check_copy_current(cancel)?;
                        if current.is_some_and(|check| !check()) {
                            return Err(FileError::Cancelled);
                        }
                        if self.0.disconnect.is_cancelled() || connection.close.is_cancelled() {
                            return Err(FileError::Disconnected);
                        }
                        commit_started = true;
                        Ok(())
                    };
                    let committed = if let Some(((extension, attributes), expected)) =
                        overwrite.as_ref().zip(expected)
                    {
                        // No SFTP server-side compare-and-swap exists here. Verify
                        // raw bytes twice and check metadata again on the extension
                        // channel immediately before atomic replacement.
                        verify_remote_expected(session, &destination, expected).await?;
                        extension
                            .replace_guarded(&stage, &destination, attributes, before_commit)
                            .await
                    } else {
                        publish_remote_checked(session, &stage, &destination, &mut before_commit)
                            .await
                    };
                    if committed
                        .as_ref()
                        .is_err_and(|error| !matches!(error, FileError::CommitUnconfirmed(_)))
                    {
                        commit_started = false;
                    }
                    committed
                }
                .await;
                drop(temporary);
                let cleanup = session.remove_file(stage.as_str()).await;
                let cleaned = match cleanup {
                    Ok(()) => true,
                    Err(SftpError::Status(status)) => status.status_code == StatusCode::NoSuchFile,
                    _ => false,
                };
                if !cleaned {
                    let message = format!("请核对远程保存结果，无法确认临时文件 {stage} 已清理。");
                    return Err(match result {
                        Ok(()) | Err(FileError::CommitUnconfirmed(_)) => {
                            FileError::CommitUnconfirmed(message)
                        }
                        Err(error) => FileError::Other(format!("{error} {message}")),
                    });
                }
                result
            })
            .await;
        if commit_started
            && result
                .as_ref()
                .is_err_and(|error| !matches!(error, FileError::CommitUnconfirmed(_)))
        {
            return Err(FileError::CommitUnconfirmed(
                "提交请求可能已经到达 SFTP 服务，当前未确认回执。".into(),
            ));
        }
        result?;
        let snapshot = self
            .using_sftp(&connection, snapshot_remote(session, &destination))
            .await
            .map_err(|_| {
                FileError::CommitUnconfirmed(
                    "远程保存已经提交，但无法核对写后文件。请刷新目录。".into(),
                )
            })?;
        if snapshot.bytes != bytes {
            return Err(FileError::CommitUnconfirmed(
                "远程保存已经提交，但文件随后发生变化。请刷新目录。".into(),
            ));
        }
        Ok(snapshot)
    }
}

fn remote_parent(path: &str) -> Result<&str, FileError> {
    path.rsplit_once('/')
        .map(|(parent, _)| if parent.is_empty() { "/" } else { parent })
        .ok_or_else(|| other("远程目标目录无效。"))
}

async fn confirm_remote_copy(
    session: &SftpSession,
    review: &EditorRemoteCopyDestination,
) -> Result<(), FileError> {
    confirm_directory(session, &review.directory).await?;
    reject_remote_copy_source(
        session,
        &review.path,
        review.source.as_deref(),
        review.original.as_ref(),
    )
    .await
}

async fn reject_remote_copy_source(
    session: &SftpSession,
    destination: &str,
    source: Option<&str>,
    original: Option<&FileSnapshot>,
) -> Result<(), FileError> {
    let Some(source) = source else { return Ok(()) };
    ensure_remote_path(source)?;
    let source = remote_destination(session, source).await?;
    let same_path = || other("另存目标与当前远程文件相同，请选择其他文件。");
    if source == destination {
        return Err(same_path());
    }
    let Some(original) = original else {
        return Ok(());
    };
    let Some(attrs) = remote_metadata(session, &source).await? else {
        return Ok(());
    };
    if !attrs.file_type().is_file() || super::canonicalize(session, &source).await? != source {
        return Err(other("无法核对当前远程文件的身份，请重新加载。"));
    }
    let Revision::Remote {
        modified,
        mode,
        uid,
        gid,
    } = original.revision
    else {
        return Err(FileError::Conflict);
    };
    if attrs.size.is_none()
        || attrs.permissions.is_none()
        || attrs.uid.is_none()
        || attrs.gid.is_none()
        || (modified.is_some() && attrs.mtime.is_none())
    {
        return Err(other("SFTP 服务缺少核对来源所需的文件属性，未覆盖目标。"));
    }
    // SFTP v3 supplies neither inode nor link count. When the reported
    // revision and bytes match, the source and target could be hard links.
    // Do not treat matching evidence as proof that the paths are independent.
    if attrs.size == Some(original.bytes.len() as u64)
        && attrs.permissions == mode
        && attrs.uid == uid
        && attrs.gid == gid
        && (modified.is_none() || attrs.mtime == modified)
        && snapshot_remote(session, &source).await?.bytes == original.bytes
    {
        return Err(other(
            "无法排除另存目标与当前远程文件指向同一文件，请选择其他目标。",
        ));
    }
    Ok(())
}

async fn snapshot_remote(session: &SftpSession, path: &str) -> Result<FileSnapshot, FileError> {
    let mut file = remote_input(session, path).await?;
    let before = file
        .metadata()
        .await
        .map_err(|error| remote_error("读取远程文件属性", error))?;
    ensure_size(before.len())?;
    let result = read_preview(&mut file, FILE_EDITOR_LIMIT).await;
    let after = file.metadata().await;
    let close = file.shutdown().await;
    let bytes = result?;
    close.map_err(|error| io_error("关闭远程编辑文件", error))?;
    let after = after.map_err(|error| remote_error("核对远程文件属性", error))?;
    let Some(latest) = remote_metadata(session, path).await? else {
        return Err(FileError::Conflict);
    };
    if !same_remote_revision(&before, &after)
        || !same_remote_revision(&before, &latest)
        || before.size.is_some_and(|size| size != bytes.len() as u64)
    {
        return Err(FileError::Conflict);
    }
    Ok(FileSnapshot {
        bytes,
        read_only: latest.permissions.is_some_and(|mode| mode & 0o222 == 0),
        revision: remote_revision(&latest),
    })
}

fn remote_revision(attrs: &FileAttributes) -> Revision {
    Revision::Remote {
        modified: attrs.mtime,
        mode: attrs.permissions,
        uid: attrs.uid,
        gid: attrs.gid,
    }
}

async fn verify_remote_expected(
    session: &SftpSession,
    path: &str,
    expected: &FileSnapshot,
) -> Result<FileAttributes, FileError> {
    let Some(attrs) = remote_metadata(session, path).await? else {
        return Err(FileError::Conflict);
    };
    validate_remote_replacement(&attrs, expected)?;
    if &snapshot_remote(session, path).await? != expected {
        return Err(FileError::Conflict);
    }
    Ok(attrs)
}

fn validate_remote_replacement(
    attrs: &FileAttributes,
    expected: &FileSnapshot,
) -> Result<(), FileError> {
    if attrs.file_type() != FileType::File
        || remote_revision(attrs) != expected.revision
        || attrs.size != Some(expected.bytes.len() as u64)
    {
        return Err(FileError::Conflict);
    }
    let (Some(mode), Some(_), Some(_)) = (attrs.permissions, attrs.uid, attrs.gid) else {
        return Err(other("无法核对远程文件权限和所有者，未替换原文件。"));
    };
    if expected.read_only || mode & 0o7000 != 0 {
        return Err(other("远程文件为只读或带有特殊权限位，请另存为新文件。"));
    }
    Ok(())
}

pub(super) async fn preserve_remote_permissions(
    temporary: &russh_sftp::client::fs::File,
    source: &FileAttributes,
) -> Result<(), FileError> {
    let mut attrs = FileAttributes::empty();
    attrs.permissions = source.permissions.map(|mode| mode & 0o777);
    let staged = temporary
        .metadata()
        .await
        .map_err(|error| remote_error("读取远程临时文件属性", error))?;
    if staged.uid != source.uid || staged.gid != source.gid {
        attrs.uid = source.uid;
        attrs.gid = source.gid;
    }
    temporary
        .set_metadata(attrs)
        .await
        .map_err(|error| remote_error("保留远程文件的访问权限", error))?;
    let staged = temporary
        .metadata()
        .await
        .map_err(|error| remote_error("核对远程临时文件权限", error))?;
    if staged.permissions.map(|mode| mode & 0o7777) != source.permissions.map(|mode| mode & 0o7777)
        || staged.uid != source.uid
        || staged.gid != source.gid
    {
        return Err(other("无法保留远程文件的权限或所有者，未替换原文件。"));
    }
    Ok(())
}

pub(super) fn same_remote_revision(a: &FileAttributes, b: &FileAttributes) -> bool {
    a.file_type() == FileType::File
        && b.file_type() == FileType::File
        && a.size == b.size
        && remote_revision(a) == remote_revision(b)
}

fn ensure_remote_path(path: &str) -> Result<(), FileError> {
    if !path.starts_with('/') || myshelltool_core::is_lossy_remote_path(path) {
        Err(other("远程编辑器需要可准确表示的 SFTP 绝对路径。"))
    } else {
        super::check_remote_path(path)
    }
}

fn ensure_size(len: u64) -> Result<(), FileError> {
    if len > FILE_EDITOR_LIMIT as u64 {
        Err(other("文件超过 2 MiB 编辑器上限。"))
    } else {
        Ok(())
    }
}

fn stage_name() -> String {
    format!(".myshelltool-{:032x}.editor", rand::random::<u128>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    pub(super) struct Fixture(pub(super) PathBuf);

    impl Fixture {
        pub(super) fn new() -> Self {
            let directory = std::env::temp_dir().canonicalize().unwrap().join(format!(
                "myshelltool-editor-file-{:032x}",
                rand::random::<u128>()
            ));
            std::fs::create_dir(&directory).unwrap();
            Self(directory)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            if self.0.canonicalize().is_ok_and(|path| path == self.0) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    #[tokio::test]
    async fn local_editor_preserves_original_when_other_content_has_the_same_size() {
        let fixture = Fixture::new();
        let path = fixture.0.join("sample.txt");
        fs::write(&path, b"before").await.unwrap();
        let snapshot = read_local_snapshot(&path).await.unwrap();
        fs::write(&path, b"change").await.unwrap();
        assert_eq!(
            write_local_snapshot(&path, b"edited".to_vec(), Some(&snapshot)).await,
            Err(FileError::Conflict)
        );
        assert_eq!(fs::read(&path).await.unwrap(), b"change");
        let snapshot = read_local_snapshot(&path).await.unwrap();
        let written = write_local_snapshot(&path, b"confirmed".to_vec(), Some(&snapshot))
            .await
            .unwrap();
        assert_eq!(written.bytes, b"confirmed");
        assert_eq!(fs::read(path).await.unwrap(), b"confirmed");
        assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn local_editor_save_as_refuses_collisions_deletion_and_oversize_inputs() {
        let fixture = Fixture::new();
        let path = fixture.0.join("sample.txt");
        write_local_snapshot(&path, b"original".to_vec(), None)
            .await
            .unwrap();
        let snapshot = read_local_snapshot(&path).await.unwrap();
        assert_eq!(
            write_local_snapshot(&path, b"overwrite".to_vec(), None).await,
            Err(FileError::Conflict)
        );
        assert_eq!(fs::read(&path).await.unwrap(), b"original");
        fs::remove_file(&path).await.unwrap();
        assert_eq!(
            write_local_snapshot(&path, b"recreate".to_vec(), Some(&snapshot)).await,
            Err(FileError::Conflict)
        );
        assert!(
            write_local_snapshot(&path, vec![b'x'; FILE_EDITOR_LIMIT + 1], None)
                .await
                .is_err()
        );
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn concurrent_saves_with_the_same_expected_version_have_one_winner() {
        let fixture = Fixture::new();
        let path = fixture.0.join("sample.txt");
        let baseline = write_local_snapshot(&path, b"original".to_vec(), None)
            .await
            .unwrap();
        let (first, second) = tokio::join!(
            write_local_snapshot(&path, b"first".to_vec(), Some(&baseline)),
            write_local_snapshot(&path, b"second".to_vec(), Some(&baseline)),
        );
        assert!(matches!(
            (first, second),
            (Ok(_), Err(FileError::Conflict)) | (Err(FileError::Conflict), Ok(_))
        ));
        assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 1);
    }

    pub(super) async fn verified_loopback(
        fixture: &crate::transport::fixture::Fixture,
    ) -> crate::transport::TransportHandle {
        use crate::transport::{self, ConnectOptions, TerminalSize, TransportEvent, fixture};
        use std::time::Duration;

        let runtime = tokio::runtime::Handle::current();
        let mut transport = transport::spawn(
            &runtime,
            ConnectOptions {
                host: fixture::HOST.into(),
                port: fixture.port(),
                username: fixture::USERNAME.into(),
                password: None,
                settings: Default::default(),
                size: TerminalSize {
                    columns: 80,
                    rows: 24,
                },
            },
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match transport.try_next_event() {
                    Ok(TransportEvent::HostKey(key)) => {
                        assert_eq!(key.fingerprint, fixture.fingerprint());
                        assert!(transport.answer_host_key(true));
                    }
                    Ok(TransportEvent::Connected) => return,
                    Ok(TransportEvent::Error(error)) => panic!("fixture transport failed: {error}"),
                    _ => tokio::time::sleep(Duration::from_millis(5)).await,
                }
            }
        })
        .await
        .unwrap();
        transport
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_editor_reads_and_saves_as_via_verified_loopback_without_replacing() {
        let fixture = crate::transport::fixture::start(&tokio::runtime::Handle::current()).unwrap();
        let transport = verified_loopback(&fixture).await;
        let files = transport.file_client();
        let original = files.read_editor_snapshot("/demo/hello.txt").await.unwrap();
        let unavailable = files
            .replace_editor_snapshot("/demo/hello.txt", b"changed".to_vec(), &original)
            .await
            .unwrap_err();
        assert!(unavailable.to_string().contains("未协商"));
        assert_eq!(
            files
                .write_editor_new("/demo/hello.txt", b"changed".to_vec())
                .await,
            Err(FileError::Conflict)
        );
        let content = "另存为\r\n".as_bytes().to_vec();
        let created = files
            .write_editor_new("/demo/editor-copy.txt", content.clone())
            .await
            .unwrap();
        assert_eq!(created.bytes, content);
        assert_eq!(
            files.read_editor_snapshot("/demo/hello.txt").await.unwrap(),
            original
        );
        let entries = files.list(Some("/demo")).await.unwrap().entries;
        assert!(!entries.iter().any(|entry| entry.name.ends_with(".editor")));
    }

    #[cfg(feature = "desktop")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reviewed_editor_copy_cannot_use_another_session_or_a_revoked_review() {
        let fixture = crate::transport::fixture::start(&tokio::runtime::Handle::current()).unwrap();
        let first = verified_loopback(&fixture).await;
        let second = verified_loopback(&fixture).await;
        let writer = first.file_client();
        let other = second.file_client();
        let cancel = CancellationToken::new();
        let path = "/demo/示例/reviewed-copy.txt";
        let reviewed = writer
            .review_editor_new_destination(path, &cancel)
            .await
            .unwrap();
        assert!(
            other
                .write_reviewed_editor_copy(reviewed, b"synthetic text".to_vec(), cancel.clone())
                .await
                .unwrap_err()
                .to_string()
                .contains("SFTP 通道已变化")
        );
        let reviewed = writer
            .review_editor_new_destination(path, &cancel)
            .await
            .unwrap();
        cancel.cancel();
        assert!(
            writer
                .write_reviewed_editor_copy(reviewed, b"synthetic text".to_vec(), cancel)
                .await
                .unwrap_err()
                .to_string()
                .contains("未提交")
        );
        assert!(writer.stat(path).await.unwrap().is_none());
        assert!(
            writer
                .list(Some("/demo/示例"))
                .await
                .unwrap()
                .entries
                .iter()
                .all(|entry| !entry.name.ends_with(".editor"))
        );
    }

    #[cfg(feature = "desktop")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn file_transfer_serializes_children_across_independent_ssh_clients_and_keeps_first_upload()
     {
        use crate::files::TransferControl;
        let fixture = crate::transport::fixture::start(&tokio::runtime::Handle::current()).unwrap();
        let left_transport = verified_loopback(&fixture).await;
        let right_transport = verified_loopback(&fixture).await;
        let left = left_transport.file_client();
        let right = right_transport.file_client();
        assert!(left.bind_remote_transfer_identity(
            "127.0.0.1",
            fixture.port(),
            fixture.fingerprint()
        ));
        assert!(right.bind_remote_transfer_identity(
            "127.0.0.1",
            fixture.port(),
            fixture.fingerprint()
        ));
        let first = Fixture::new();
        let left_source = first.0.join("left.txt");
        let right_source = first.0.join("right.txt");
        fs::write(&left_source, b"left").await.unwrap();
        fs::write(&right_source, b"right").await.unwrap();
        left.create_dir("/demo/concurrent").await.unwrap();
        let stop = tokio_util::sync::CancellationToken::new();
        let reservation = left
            .wait_remote_target("/demo/concurrent".into(), &stop)
            .await
            .unwrap();
        let job = right.upload(
            &right_source,
            "/demo/concurrent/child.txt",
            TransferControl::default(),
        );
        tokio::pin!(job);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), job.as_mut())
                .await
                .is_err()
        );
        assert!(
            left.stat("/demo/concurrent/child.txt")
                .await
                .unwrap()
                .is_none()
        );
        drop(reservation);
        assert_eq!(job.await.unwrap(), 5);
        assert_eq!(
            left.upload(
                &left_source,
                "/demo/concurrent/child.txt",
                TransferControl::default()
            )
            .await,
            Err(FileError::Conflict)
        );
        assert_eq!(
            right
                .read_file("/demo/concurrent/child.txt", 32)
                .await
                .unwrap(),
            b"right"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_atomic_save_succeeds_and_rejects_an_old_expected_version() {
        let fixture = crate::transport::fixture::start_editor_fixture(
            &tokio::runtime::Handle::current(),
            false,
        )
        .unwrap();
        let transport = verified_loopback(&fixture).await;
        let files = transport.file_client();
        let path = "/demo/hello.txt";
        let before = files.read_editor_snapshot(path).await.unwrap();
        let contents = vec![b'x'; before.bytes.len()];
        let updated = files
            .replace_editor_snapshot(path, contents.clone(), &before)
            .await
            .unwrap();
        assert_eq!(updated.bytes, contents);
        assert_eq!(
            files
                .replace_editor_snapshot(path, b"stale".to_vec(), &before)
                .await,
            Err(FileError::Conflict)
        );
        assert_eq!(files.read_editor_snapshot(path).await.unwrap(), updated);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_atomic_extension_failure_keeps_original_and_cleans_the_stage() {
        let fixture = crate::transport::fixture::start_editor_fixture(
            &tokio::runtime::Handle::current(),
            true,
        )
        .unwrap();
        let transport = verified_loopback(&fixture).await;
        let files = transport.file_client();
        let path = "/demo/hello.txt";
        let before = files.read_editor_snapshot(path).await.unwrap();
        let error = files
            .replace_editor_snapshot(path, b"refused".to_vec(), &before)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("服务端拒绝原子替换"));
        assert_eq!(files.read_editor_snapshot(path).await.unwrap(), before);
        assert!(
            !files
                .list(Some("/demo"))
                .await
                .unwrap()
                .entries
                .iter()
                .any(|entry| entry.name.ends_with(".editor"))
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn file_transfer_reviewed_upload_streams_and_verifies_large_original_and_replacement() {
        use crate::files::TransferControl;
        let fixture = crate::transport::fixture::start_editor_fixture(
            &tokio::runtime::Handle::current(),
            false,
        )
        .unwrap();
        let transport = verified_loopback(&fixture).await;
        let files = transport.file_client();
        let local = Fixture::new();
        let original = vec![0x53; FILE_EDITOR_LIMIT + 65_537];
        let incoming = vec![0x3c; FILE_EDITOR_LIMIT + 18_432];
        let source = local.0.join("synthetic.bin");
        let target = "/demo/synthetic.bin";
        fs::write(&source, &original).await.unwrap();
        files
            .upload(&source, target, TransferControl::default())
            .await
            .unwrap();
        let entry = files.stat(target).await.unwrap().unwrap();
        files
            .review_remote_permissions(&entry, 0o640)
            .await
            .unwrap()
            .apply()
            .await
            .unwrap();
        fs::write(&source, &incoming).await.unwrap();
        assert_eq!(
            files
                .upload(&source, target, TransferControl::default())
                .await,
            Err(FileError::Conflict)
        );
        let review = files
            .review_remote_upload(target, "/demo", Default::default())
            .await
            .unwrap();
        assert_eq!(review.bytes(), original.len() as u64);
        assert_eq!(review.sha256().len(), 64);
        let outcome = review
            .replace(&source, TransferControl::default())
            .await
            .unwrap();
        assert_eq!(outcome.bytes, incoming.len() as u64);
        assert_eq!(
            files.stat(target).await.unwrap().unwrap().permissions,
            Some(0o640)
        );
        assert_eq!(
            files
                .stat(&outcome.backup)
                .await
                .unwrap()
                .unwrap()
                .permissions,
            Some(0o600)
        );
        for (remote, name, expected) in [
            (target, "after", incoming),
            (&outcome.backup, "saved", original),
        ] {
            let downloaded = local.0.join(name);
            files
                .download(remote, &downloaded, TransferControl::default())
                .await
                .unwrap();
            assert_eq!(fs::read(downloaded).await.unwrap(), expected);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn file_transfer_reviewed_upload_rejects_stale_same_metadata_and_cancelled_review() {
        use crate::files::TransferControl;
        let fixture = crate::transport::fixture::start_editor_fixture(
            &tokio::runtime::Handle::current(),
            false,
        )
        .unwrap();
        let transport = verified_loopback(&fixture).await;
        let files = transport.file_client();
        let local = Fixture::new();
        let source = local.0.join("synthetic.bin");
        fs::write(&source, b"new upload").await.unwrap();
        let target = "/demo/hello.txt";
        let before = files.read_editor_snapshot(target).await.unwrap();
        let stale = files
            .review_remote_upload(target, "/demo", Default::default())
            .await
            .unwrap();
        let unchanged_metadata = vec![b'w'; before.bytes.len()];
        files
            .replace_editor_snapshot(target, unchanged_metadata.clone(), &before)
            .await
            .unwrap();
        assert!(matches!(
            stale.replace(&source, TransferControl::default()).await,
            Err(FileError::Conflict)
        ));
        let reviewed = files
            .review_remote_upload(target, "/demo", Default::default())
            .await
            .unwrap();
        let cancelled = TransferControl::default();
        cancelled.cancel.cancel();
        assert!(matches!(
            reviewed.replace(&source, cancelled).await,
            Err(FileError::Cancelled)
        ));
        assert!(
            files
                .review_remote_upload("/demo/跳过的链接", "/demo", Default::default())
                .await
                .is_err()
        );
        assert!(
            files
                .review_remote_upload("/proc/stat", "/proc", Default::default())
                .await
                .is_err()
        );
        assert_eq!(
            files.read_file(target, 128).await.unwrap(),
            unchanged_metadata
        );
        assert!(
            !files
                .list(Some("/demo"))
                .await
                .unwrap()
                .entries
                .iter()
                .any(|entry| entry.name.starts_with(".myshelltool-"))
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn file_transfer_reviewed_upload_refused_commit_preserves_original_and_verified_backup() {
        use crate::files::TransferControl;
        let runtime = tokio::runtime::Handle::current();
        let plain_fixture = crate::transport::fixture::start(&runtime).unwrap();
        let plain = verified_loopback(&plain_fixture).await;
        assert!(
            plain
                .file_client()
                .review_remote_upload("/demo/hello.txt", "/demo", Default::default())
                .await
                .is_err()
        );
        let fixture = crate::transport::fixture::start_editor_fixture(&runtime, true).unwrap();
        let transport = verified_loopback(&fixture).await;
        let files = transport.file_client();
        let local = Fixture::new();
        let source = local.0.join("synthetic.bin");
        fs::write(&source, b"new upload").await.unwrap();
        let target = "/demo/hello.txt";
        let before = files.read_file(target, 128).await.unwrap();
        let review = files
            .review_remote_upload(target, "/demo", Default::default())
            .await
            .unwrap();
        let Err(error) = review.replace(&source, TransferControl::default()).await else {
            panic!("unexpected replace");
        };
        assert!(error.to_string().contains("服务端拒绝原子替换"));
        let listing = files.list(Some("/demo")).await.unwrap();
        let backup = listing
            .entries
            .iter()
            .find(|entry| entry.name.ends_with(".upload-backup"))
            .unwrap();
        assert_eq!(files.read_file(&backup.path, 128).await.unwrap(), before);
        assert_eq!(files.read_file(target, 128).await.unwrap(), before);
        assert!(
            !listing
                .entries
                .iter()
                .any(|entry| entry.name.ends_with(".transfer"))
        );
    }

    #[cfg(all(feature = "desktop", feature = "mcp"))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn scoped_mcp_file_transfer_shares_only_reviewed_text_over_real_loopback_sftp() {
        use crate::files::{
            TransferControl,
            mcp_transfer::{Direction, Pair},
        };
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("mcp-synthetic-{:032x}", rand::random::<u128>()));
        fs::create_dir(&root).await.unwrap();
        let local = Fixture(root);
        let fixture = crate::transport::fixture::start(&tokio::runtime::Handle::current()).unwrap();
        let transport = verified_loopback(&fixture).await;
        let client = transport.file_client();
        let pair = |direction, name: &str| Pair {
            direction,
            local: local.0.join(name),
            remote: format!("/demo/{name}"),
            connection: 1,
            local_generation: 1,
            remote_generation: 1,
        };
        let source = pair(Direction::Upload, "notes.txt");
        fs::write(&source.local, b"safe sample").await.unwrap();
        let reviewed = source
            .clone()
            .prepare(client.clone(), Default::default())
            .await
            .unwrap();
        fs::write(&source.local, b"other text!").await.unwrap();
        assert!(matches!(
            reviewed.execute(TransferControl::default()).await,
            Err(FileError::Conflict)
        ));
        assert!(client.stat(&source.remote).await.unwrap().is_none());
        assert!(
            !client
                .list(Some("/demo"))
                .await
                .unwrap()
                .entries
                .iter()
                .any(|entry| entry.name.ends_with(".transfer"))
        );
        fs::write(&source.local, b"safe sample").await.unwrap();
        assert_eq!(
            reviewed.execute(TransferControl::default()).await.unwrap(),
            11
        );
        assert_eq!(
            client.read_file(&source.remote, 128).await.unwrap(),
            b"safe sample"
        );
        assert!(matches!(
            source.prepare(client.clone(), Default::default()).await,
            Err(FileError::Conflict)
        ));
        let target = pair(Direction::Download, "hello.txt");
        let download = target
            .clone()
            .prepare(client.clone(), Default::default())
            .await
            .unwrap();
        let cancelled = TransferControl::default();
        cancelled.cancel.cancel();
        assert!(matches!(
            download.execute(cancelled).await,
            Err(FileError::Cancelled)
        ));
        assert!(!target.local.exists());
        assert_eq!(
            download.execute(TransferControl::default()).await.unwrap(),
            download.bytes
        );
        assert_eq!(
            fs::read(target.local).await.unwrap(),
            client.read_file(&target.remote, 128).await.unwrap()
        );
        for (name, data) in [
            ("script.txt", "#!/bin/sh\n"),
            ("sample.log", "password=demo\n"),
            ("image.exe", "ordinary text\n"),
        ] {
            let input = pair(Direction::Upload, name);
            fs::write(&input.local, data).await.unwrap();
            assert!(
                input
                    .prepare(client.clone(), Default::default())
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn file_transfer_reports_uncertain_commit_and_preserves_backup_when_status_is_missing() {
        use crate::files::TransferControl;
        let fixture = crate::transport::fixture::start_lost_rename_ack_fixture(
            &tokio::runtime::Handle::current(),
        )
        .unwrap();
        let transport = verified_loopback(&fixture).await;
        let files = transport.file_client();
        let local = Fixture::new();
        let source = local.0.join("synthetic.bin");
        fs::write(&source, b"after unknown reply").await.unwrap();
        let path = "/demo/hello.txt";
        let before = files.read_file(path, 128).await.unwrap();
        let review = files
            .review_remote_upload(path, "/demo", Default::default())
            .await
            .unwrap();
        let Err(FileError::CommitUnconfirmed(message)) =
            review.replace(&source, TransferControl::default()).await
        else {
            panic!("replacement without a success status must remain uncertain");
        };
        assert!(message.contains("未收到远程原子替换回执"));
        let listing = files.list(Some("/demo")).await.unwrap();
        let backup = listing
            .entries
            .iter()
            .find(|entry| entry.name.ends_with(".upload-backup"))
            .unwrap();
        assert!(message.contains(&backup.path));
        assert_eq!(
            files.read_file(path, 128).await.unwrap(),
            b"after unknown reply"
        );
        assert_eq!(files.read_file(&backup.path, 128).await.unwrap(), before);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn file_transfer_merges_existing_directories_and_resolves_conflicts_without_clearing_them()
     {
        use crate::files::{TransferControl, TreeMergeDecision, TreeMergeRequest};
        let fixture = crate::transport::fixture::start_editor_fixture(
            &tokio::runtime::Handle::current(),
            false,
        )
        .unwrap();
        let transport = verified_loopback(&fixture).await;
        let files = transport.file_client();
        let local = Fixture::new();
        let root = local.0.join("merge-src");
        fs::create_dir_all(root.join("示例")).await.unwrap();
        fs::create_dir(root.join("跳过的链接")).await.unwrap();
        fs::write(root.join("hello.txt"), b"replacement")
            .await
            .unwrap();
        fs::write(root.join("示例/unique.txt"), b"new child")
            .await
            .unwrap();
        fs::write(
            root.join("跳过的链接/blocked.txt"),
            b"do not traverse existing link",
        )
        .await
        .unwrap();
        files
            .write_editor_new("/demo/unrelated.txt", b"leave alone".to_vec())
            .await
            .unwrap();
        let original = files.read_file("/demo/hello.txt", 128).await.unwrap();
        let (decisions, mut requests) = tokio::sync::mpsc::channel(1);
        let worker = tokio::spawn({
            let files = files.clone();
            async move {
                files
                    .merge_upload_tree(&root, "/demo", TransferControl::default(), decisions)
                    .await
            }
        });
        let Some(TreeMergeRequest::Conflict {
            target,
            may_replace: true,
            answer,
            ..
        }) = tokio::time::timeout(Duration::from_secs(8), requests.recv())
            .await
            .unwrap()
        else {
            panic!("expected file conflict");
        };
        assert_eq!(target, "/demo/hello.txt");
        answer.send(TreeMergeDecision::Overwrite).ok().unwrap();
        let Some(TreeMergeRequest::ConfirmReplacement { answer, detail }) =
            tokio::time::timeout(Duration::from_secs(8), requests.recv())
                .await
                .unwrap()
        else {
            panic!("expected explicit confirmation");
        };
        assert!(detail.contains("SHA-256"));
        answer.send(true).unwrap();
        let summary = worker.await.unwrap().unwrap();
        assert_eq!(
            (
                summary.files_completed,
                summary.files_skipped,
                summary.files_total
            ),
            (2, 1, 3)
        );
        assert_eq!(summary.backups.len(), 1);
        assert_eq!(
            files.read_file(&summary.backups[0], 128).await.unwrap(),
            original
        );
        assert_eq!(
            files.read_file("/demo/hello.txt", 128).await.unwrap(),
            b"replacement"
        );
        assert_eq!(
            files.read_file("/demo/unrelated.txt", 128).await.unwrap(),
            b"leave alone"
        );
        assert_eq!(
            files.read_file("/demo/示例/unique.txt", 128).await.unwrap(),
            b"new child"
        );
        assert!(
            files
                .stat("/demo/跳过的链接")
                .await
                .unwrap()
                .is_some_and(|entry| entry.kind == EntryKind::Symlink)
        );

        let merge_to = local.0.join("merge-destination");
        fs::create_dir(&merge_to).await.unwrap();
        fs::write(merge_to.join("hello.txt"), b"local original")
            .await
            .unwrap();
        fs::write(merge_to.join("unrelated.txt"), b"local unrelated")
            .await
            .unwrap();
        let (decisions, mut requests) = tokio::sync::mpsc::channel(1);
        let worker = tokio::spawn({
            let merge_to = merge_to.clone();
            async move {
                files
                    .merge_download_tree("/demo", &merge_to, TransferControl::default(), decisions)
                    .await
            }
        });
        let Some(TreeMergeRequest::Conflict { answer, .. }) =
            tokio::time::timeout(Duration::from_secs(8), requests.recv())
                .await
                .unwrap()
        else {
            panic!("expected local collision");
        };
        answer
            .send(TreeMergeDecision::Rename("renamed.txt".into()))
            .ok()
            .unwrap();
        let Some(TreeMergeRequest::Conflict { answer, .. }) =
            tokio::time::timeout(Duration::from_secs(8), requests.recv())
                .await
                .unwrap()
        else {
            panic!("expected second local collision");
        };
        answer.send(TreeMergeDecision::SkipRemaining).ok().unwrap();
        assert_eq!(worker.await.unwrap().unwrap().files_skipped, 1);
        assert_eq!(
            fs::read(merge_to.join("hello.txt")).await.unwrap(),
            b"local original"
        );
        assert_eq!(
            fs::read(merge_to.join("renamed.txt")).await.unwrap(),
            b"replacement"
        );
        assert_eq!(
            fs::read(merge_to.join("unrelated.txt")).await.unwrap(),
            b"local unrelated"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_recycle_restores_directories_and_protects_collisions() {
        let fixture = crate::transport::fixture::start(&tokio::runtime::Handle::current()).unwrap();
        let transport = verified_loopback(&fixture).await;
        let files = transport.file_client();
        let source = "/demo/work";
        files.create_dir(source).await.unwrap();
        files
            .write_editor_new("/demo/work/child.txt", b"protected".to_vec())
            .await
            .unwrap();
        let reviewed = files.stat(source).await.unwrap().unwrap();
        assert_eq!(
            files.rename_entry(&reviewed, "示例").await,
            Err(FileError::Conflict)
        );
        let recovered = files.recycle_reviewed_entry(&reviewed).await.unwrap();
        assert!(files.stat(source).await.unwrap().is_none());
        assert_eq!(
            files
                .read_file(&format!("{}/child.txt", recovered.path()), 128)
                .await
                .unwrap(),
            b"protected"
        );
        files.restore_entry(&recovered).await.unwrap();
        assert_eq!(
            files.read_file("/demo/work/child.txt", 128).await.unwrap(),
            b"protected"
        );
        assert!(files.stat(recovered.path()).await.unwrap().is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_manual_move_rechecks_mode_and_rejects_unreported_file_size() {
        let fixture = crate::transport::fixture::start(&tokio::runtime::Handle::current()).unwrap();
        let transport = verified_loopback(&fixture).await;
        let files = transport.file_client();
        let source = "/demo/manual-move.txt";
        files.write_editor_new(source, Vec::new()).await.unwrap();
        let reviewed = files.stat(source).await.unwrap().unwrap();
        let mode = if reviewed.permissions == Some(0o600) {
            0o644
        } else {
            0o600
        };
        files
            .review_remote_permissions(&reviewed, mode)
            .await
            .unwrap()
            .apply()
            .await
            .unwrap();
        assert!(files.rename_entry(&reviewed, "moved.txt").await.is_err());
        assert!(files.stat("/demo/moved.txt").await.unwrap().is_none());

        let mut current = files.stat(source).await.unwrap().unwrap();
        assert_eq!(current.permissions, Some(mode));
        assert_eq!(current.size, 0);
        current.size_reported = false;
        assert!(files.recycle_reviewed_entry(&current).await.is_err());
        assert!(files.stat(source).await.unwrap().is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn replacing_a_local_download_checks_the_confirmed_bytes_and_preserves_a_backup() {
        use crate::files::{TransferControl, local_file_version};
        let fixture = crate::transport::fixture::start(&tokio::runtime::Handle::current()).unwrap();
        let transport = verified_loopback(&fixture).await;
        let files = transport.file_client();
        let local = Fixture::new();
        let path = local.0.join("download.txt");
        fs::write(&path, b"first").await.unwrap();
        let expected = local_file_version(&path).await.unwrap();
        fs::write(&path, b"other").await.unwrap();
        assert!(matches!(
            files
                .download_overwriting_local(
                    "/demo/hello.txt",
                    &path,
                    &expected,
                    TransferControl::default()
                )
                .await,
            Err(FileError::Conflict)
        ));
        assert_eq!(fs::read(&path).await.unwrap(), b"other");
        let expected = local_file_version(&path).await.unwrap();
        let result = files
            .download_overwriting_local(
                "/demo/hello.txt",
                &path,
                &expected,
                TransferControl::default(),
            )
            .await
            .unwrap();
        assert_eq!(fs::read(&result.backup).await.unwrap(), b"other");
        assert_eq!(
            fs::read(&path).await.unwrap(),
            files
                .read_file("/demo/hello.txt", FILE_EDITOR_LIMIT)
                .await
                .unwrap()
        );
        assert_eq!(std::fs::read_dir(&local.0).unwrap().count(), 2);
    }
}
