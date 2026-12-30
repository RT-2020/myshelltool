//! No-replace file moves. Recovery moves retain the original content on its volume.

use std::path::{Path, PathBuf};

use russh_sftp::{
    client::{SftpSession, error::Error as SftpError},
    protocol::{FileType, StatusCode},
};
use tokio::{fs, sync::Mutex};

use super::{
    EntryKind, FileClient, FileEntry, FileError, io_error, join_local_path, join_remote_path,
    local::{canonical_local, entry as local_entry, local_destination, local_kind},
    other, remote_destination, remote_entry, remote_error, remote_metadata,
};

static LOCAL_MOVES: Mutex<()> = Mutex::const_new(());
const RECYCLE_PREFIX: &str = ".myshelltool-recovered-";

#[derive(Debug)]
pub struct LocalRecycle {
    original: PathBuf,
    recovered: PathBuf,
    kind: EntryKind,
}

impl LocalRecycle {
    pub fn path(&self) -> &Path {
        &self.recovered
    }
}

#[derive(Clone, Debug)]
pub struct RemoteRecycle {
    original: String,
    recovered: String,
    kind: EntryKind,
    session: std::sync::Weak<super::FileClientState>,
}

impl RemoteRecycle {
    pub fn path(&self) -> &str {
        &self.recovered
    }
}

pub async fn rename_local(root: &Path, reviewed: &FileEntry, name: &str) -> Result<(), FileError> {
    let _move = LOCAL_MOVES.lock().await;
    let source = checked_local_source(root, reviewed).await?;
    let parent = source
        .parent()
        .ok_or_else(|| other("无法确定本机父目录。"))?;
    let destination = join_local_path(parent, name)?;
    move_local_no_replace(source, destination).await
}

pub async fn create_local_below(root: &Path, parent: &Path, name: &str) -> Result<(), FileError> {
    let root = canonical_local(root).await?;
    let parent = canonical_local(parent).await?;
    if !parent.starts_with(&root) {
        return Err(other("本机目标不在当前选择的目录内。"));
    }
    super::create_local_dir(&join_local_path(&parent, name)?).await
}

pub async fn recycle_local(root: &Path, reviewed: &FileEntry) -> Result<LocalRecycle, FileError> {
    let _move = LOCAL_MOVES.lock().await;
    let original = checked_local_source(root, reviewed).await?;
    let parent = original
        .parent()
        .ok_or_else(|| other("无法确定本机父目录。"))?;
    let recovered = join_local_path(parent, &recycle_name())?;
    move_local_no_replace(original.clone(), recovered.clone()).await?;
    Ok(LocalRecycle {
        original,
        recovered,
        kind: reviewed.kind,
    })
}

pub async fn restore_local(root: &Path, receipt: &LocalRecycle) -> Result<(), FileError> {
    let _move = LOCAL_MOVES.lock().await;
    let root = canonical_local(root).await?;
    let recovered = local_destination(&receipt.recovered).await?;
    let original = local_destination(&receipt.original).await?;
    if recovered != receipt.recovered
        || original != receipt.original
        || !recovered.starts_with(&root)
        || recovered.parent() != original.parent()
    {
        return Err(other("原目录已变化，未还原回收项。"));
    }
    let kind = local_kind(
        &fs::symlink_metadata(&recovered)
            .await
            .map_err(|error| io_error("核对本机回收项", error))?,
    );
    ensure_kind(kind, receipt.kind)?;
    move_local_no_replace(recovered, original).await
}

async fn checked_local_source(root: &Path, reviewed: &FileEntry) -> Result<PathBuf, FileError> {
    let root = canonical_local(root).await?;
    let source = local_destination(Path::new(&reviewed.path)).await?;
    if source == root || !source.starts_with(&root) {
        return Err(other("本机源路径不在当前选择的目录内。"));
    }
    let attributes = fs::symlink_metadata(&source)
        .await
        .map_err(|error| io_error("核对本机源文件", error))?;
    verify_reviewed_source(reviewed, &local_entry(&source, &attributes)?, false)?;
    Ok(source)
}

#[cfg(windows)]
async fn move_local_no_replace(source: PathBuf, destination: PathBuf) -> Result<(), FileError> {
    use std::{io::ErrorKind, os::windows::ffi::OsStrExt};
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    tokio::task::spawn_blocking(move || {
        let source: Vec<_> = source.as_os_str().encode_wide().chain([0]).collect();
        let destination_wide: Vec<_> = destination.as_os_str().encode_wide().chain([0]).collect();
        // The two validated paths share a parent/volume. Zero flags prohibit
        // replacing an existing target or falling back to copy/delete.
        let moved = unsafe { MoveFileExW(source.as_ptr(), destination_wide.as_ptr(), 0) };
        if moved != 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        Err(
            if error.kind() == ErrorKind::AlreadyExists
                || std::fs::symlink_metadata(&destination).is_ok()
            {
                FileError::Conflict
            } else {
                io_error("移动本机文件", error)
            },
        )
    })
    .await
    .map_err(|_| other("本机移动任务已中断，请先刷新目录核对结果。"))?
}

#[cfg(not(windows))]
async fn move_local_no_replace(_: PathBuf, _: PathBuf) -> Result<(), FileError> {
    Err(other("此平台尚未提供无覆盖的本机移动操作。"))
}

impl FileClient {
    pub async fn rename_entry(&self, reviewed: &FileEntry, name: &str) -> Result<(), FileError> {
        let connection = self.connection().await?;
        let session = &connection.session;
        self.using_sftp(&connection, async {
            let source = reviewed_remote_path(session, reviewed).await?;
            let destination = join_remote_path(remote_parent(&source)?, name)?;
            protect_remote_system_path(&destination)?;
            move_remote_no_replace(session, &source, &destination, Some(reviewed), || Ok(())).await
        })
        .await
    }

    pub async fn recycle_entry(
        &self,
        source: &str,
        kind: EntryKind,
    ) -> Result<RemoteRecycle, FileError> {
        let connection = self.connection().await?;
        let session = &connection.session;
        self.using_sftp(&connection, async {
            let original = checked_remote_source(session, source, kind).await?;
            self.recycle_remote_path(session, original, kind, None)
                .await
        })
        .await
    }

    pub async fn recycle_reviewed_entry(
        &self,
        reviewed: &FileEntry,
    ) -> Result<RemoteRecycle, FileError> {
        let connection = self.connection().await?;
        let session = &connection.session;
        self.using_sftp(&connection, async {
            let original = reviewed_remote_path(session, reviewed).await?;
            self.recycle_remote_path(session, original, reviewed.kind, Some(reviewed))
                .await
        })
        .await
    }

    async fn recycle_remote_path(
        &self,
        session: &SftpSession,
        original: String,
        kind: EntryKind,
        reviewed: Option<&FileEntry>,
    ) -> Result<RemoteRecycle, FileError> {
        let recovered = join_remote_path(remote_parent(&original)?, &recycle_name())?;
        move_remote_no_replace(session, &original, &recovered, reviewed, || Ok(())).await?;
        Ok(RemoteRecycle {
            original,
            recovered,
            kind,
            session: std::sync::Arc::downgrade(&self.0),
        })
    }

    pub async fn restore_entry(&self, receipt: &RemoteRecycle) -> Result<(), FileError> {
        if !std::sync::Weak::ptr_eq(&std::sync::Arc::downgrade(&self.0), &receipt.session) {
            return Err(other("回收项来自另一 SSH 会话，未还原。"));
        }
        let connection = self.connection().await?;
        let session = &connection.session;
        self.using_sftp(&connection, async {
            let original = remote_destination(session, &receipt.original).await?;
            let recovered = remote_destination(session, &receipt.recovered).await?;
            if original != receipt.original
                || recovered != receipt.recovered
                || remote_parent(&original)? != remote_parent(&recovered)?
            {
                return Err(other("原远程目录已变化，未还原回收项。"));
            }
            let kind = remote_kind(session, &recovered).await?;
            ensure_kind(kind, receipt.kind)?;
            move_remote_no_replace(session, &recovered, &original, None, || Ok(())).await
        })
        .await
    }

    #[cfg(all(feature = "desktop", feature = "mcp"))]
    pub(super) async fn recycle_agent_entry(
        &self,
        reviewed: &FileEntry,
        control: &super::TransferControl,
    ) -> Result<RemoteRecycle, FileError> {
        let connection = self.connection().await?;
        let session = &connection.session;
        let original = reviewed_remote_path(session, reviewed).await?;
        let recovered = join_remote_path(remote_parent(&original)?, &recycle_name())?;
        move_remote_no_replace(session, &original, &recovered, Some(reviewed), || {
            self.check_transfer_commit(control)
        })
        .await?;
        Ok(RemoteRecycle {
            original,
            recovered,
            kind: reviewed.kind,
            session: std::sync::Arc::downgrade(&self.0),
        })
    }
}

async fn checked_remote_source(
    session: &SftpSession,
    source: &str,
    expected: EntryKind,
) -> Result<String, FileError> {
    let source = checked_remote_path(session, source).await?;
    ensure_kind(remote_kind(session, &source).await?, expected)?;
    Ok(source)
}

async fn checked_remote_path(session: &SftpSession, source: &str) -> Result<String, FileError> {
    if myshelltool_core::is_lossy_remote_path(source) {
        return Err(other("远程源路径无法准确表示。"));
    }
    let source = remote_destination(session, source).await?;
    protect_remote_system_path(&source)?;
    Ok(source)
}

async fn reviewed_remote_path(
    session: &SftpSession,
    reviewed: &FileEntry,
) -> Result<String, FileError> {
    let source = checked_remote_path(session, &reviewed.path).await?;
    if source != reviewed.path {
        return Err(other("远端源的规范路径已变化。请刷新目录后重新确认。"));
    }
    Ok(source)
}

pub(super) fn protect_remote_system_path(path: &str) -> Result<(), FileError> {
    let mut parts = path.split('/').filter(|part| !part.is_empty());
    let Some(root) = parts.next() else {
        return Err(other("远程根目录不能移动。"));
    };
    let critical_root = matches!(
        root,
        "etc" | "usr" | "var" | "root" | "bin" | "sbin" | "lib" | "lib64" | "opt" | "home"
    );
    let virtual_filesystem = matches!(root, "boot" | "dev" | "proc" | "run" | "sys");
    if virtual_filesystem || critical_root && parts.next().is_none() {
        return Err(other("远程系统目录不能用文件面板移动或回收。"));
    }
    Ok(())
}

async fn remote_kind(session: &SftpSession, path: &str) -> Result<EntryKind, FileError> {
    let Some(attributes) = remote_metadata(session, path).await? else {
        return Err(other("远程源已不存在。"));
    };
    Ok(match attributes.file_type() {
        FileType::File => EntryKind::File,
        FileType::Dir => EntryKind::Directory,
        FileType::Symlink => EntryKind::Symlink,
        FileType::Other => EntryKind::Other,
    })
}

async fn move_remote_no_replace(
    session: &SftpSession,
    source: &str,
    destination: &str,
    reviewed: Option<&FileEntry>,
    before_move: impl FnOnce() -> Result<(), FileError>,
) -> Result<(), FileError> {
    if remote_metadata(session, destination).await?.is_some() {
        return Err(FileError::Conflict);
    }
    if let Some(reviewed) = reviewed {
        let path = reviewed_remote_path(session, reviewed).await?;
        let attrs = remote_metadata(session, &path)
            .await?
            .ok_or_else(|| other("远端源已不存在。请刷新目录后重新确认。"))?;
        verify_reviewed_source(
            reviewed,
            &remote_entry(reviewed.name.clone(), path, &attrs),
            true,
        )?;
    }
    // SFTP v3 RENAME refuses an occupied destination. Never emulate it by
    // deleting an existing item or by using the POSIX overwrite extension.
    // The protocol cannot atomically compare the source and rename it. Metadata
    // cannot distinguish replacements with the same size, mode and timestamp.
    before_move()?;
    match session.rename(source, destination).await {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(&error, SftpError::Status(status) if !matches!(
                status.status_code,
                StatusCode::NoConnection | StatusCode::ConnectionLost
            )) =>
        {
            if remote_metadata(session, destination).await?.is_some() {
                Err(FileError::Conflict)
            } else {
                Err(remote_error("移动远程文件", error))
            }
        }
        Err(_) => Err(FileError::CommitUnconfirmed(
            "未收到远程移动回执，请刷新目录核对原路径及目标。".into(),
        )),
    }
}

fn remote_parent(path: &str) -> Result<&str, FileError> {
    let (parent, _) = path
        .rsplit_once('/')
        .ok_or_else(|| other("无法确定远程父目录。"))?;
    Ok(if parent.is_empty() { "/" } else { parent })
}

fn ensure_kind(actual: EntryKind, expected: EntryKind) -> Result<(), FileError> {
    if matches!(actual, EntryKind::File | EntryKind::Directory) && actual == expected {
        Ok(())
    } else {
        Err(other("文件类型已变化或不是普通文件和目录，未移动。"))
    }
}

fn verify_reviewed_source(
    reviewed: &FileEntry,
    current: &FileEntry,
    remote: bool,
) -> Result<(), FileError> {
    ensure_kind(current.kind, reviewed.kind)?;
    if reviewed.modified.is_none()
        || current.modified.is_none()
        || remote && (reviewed.permissions.is_none() || current.permissions.is_none())
        || reviewed.kind == EntryKind::File && !(reviewed.size_reported && current.size_reported)
    {
        return Err(other("源文件元数据不足，未移动。请刷新目录后重新确认。"));
    }
    if current.path != reviewed.path
        || current.modified != reviewed.modified
        || current.permissions != reviewed.permissions
        || current.size_reported != reviewed.size_reported
        || current.size_reported && current.size != reviewed.size
    {
        return Err(other("源文件已变化，未移动。请刷新目录后重新确认。"));
    }
    Ok(())
}

fn recycle_name() -> String {
    format!("{RECYCLE_PREFIX}{:032x}", rand::random::<u128>())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
                "myshelltool-mutation-test-{:032x}",
                rand::random::<u128>()
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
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
    async fn local_recycle_preserves_subtree_and_restore_will_not_replace() {
        let root = Fixture::new();
        let source = root.0.join("folder");
        let occupied = root.0.join("occupied");
        fs::create_dir(&source).await.unwrap();
        fs::create_dir(&occupied).await.unwrap();
        fs::write(source.join("example.txt"), b"original")
            .await
            .unwrap();
        let reviewed = super::super::stat_local(&source).await.unwrap().unwrap();
        assert_eq!(
            rename_local(&root.0, &reviewed, "occupied").await,
            Err(FileError::Conflict)
        );
        let receipt = recycle_local(&root.0, &reviewed).await.unwrap();
        assert!(!source.exists());
        assert_eq!(
            fs::read(receipt.path().join("example.txt")).await.unwrap(),
            b"original"
        );
        fs::create_dir(&source).await.unwrap();
        assert_eq!(
            restore_local(&root.0, &receipt).await,
            Err(FileError::Conflict)
        );
        fs::remove_dir(&source).await.unwrap();
        restore_local(&root.0, &receipt).await.unwrap();
        assert_eq!(
            fs::read(source.join("example.txt")).await.unwrap(),
            b"original"
        );
        assert!(!receipt.path().exists());
    }

    #[tokio::test]
    async fn local_move_rechecks_approved_source_and_rejects_missing_metadata() {
        let root = Fixture::new();
        let source = root.0.join("reviewed.txt");
        let target = root.0.join("moved.txt");
        fs::write(&source, b"reviewed version").await.unwrap();
        let mut reviewed = super::super::stat_local(&source).await.unwrap().unwrap();
        fs::write(&source, b"updated synthetic source")
            .await
            .unwrap();
        assert!(rename_local(&root.0, &reviewed, "moved.txt").await.is_err());
        assert!(!target.exists());
        assert_eq!(
            fs::read(&source).await.unwrap(),
            b"updated synthetic source"
        );

        reviewed = super::super::stat_local(&source).await.unwrap().unwrap();
        reviewed.modified = None;
        assert!(recycle_local(&root.0, &reviewed).await.is_err());
        assert_eq!(
            fs::read(&source).await.unwrap(),
            b"updated synthetic source"
        );
    }

    #[test]
    fn remote_mutations_protect_whole_system_roots_by_component() {
        assert!(protect_remote_system_path("/").is_err());
        assert!(protect_remote_system_path("/etc").is_err());
        assert!(protect_remote_system_path("/proc/net/dev").is_err());
        assert!(protect_remote_system_path("/home/demo/work").is_ok());
        assert!(protect_remote_system_path("/proc-backup").is_ok());
    }
}
