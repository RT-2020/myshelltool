//! Explicit, guarded replacement for ordinary local download targets.

use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

use sha2::{Digest, Sha256};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncWriteExt},
    sync::Mutex,
};

use super::{
    EntryKind, FileClient, FileError, TransferControl, io_error,
    local::{local_destination, local_input, local_kind},
    other,
};

const CHUNK_BYTES: usize = 128 * 1024;
static LOCAL_REPLACEMENTS: Mutex<()> = Mutex::const_new(());

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalFileVersion {
    path: PathBuf,
    modified: SystemTime,
    created: Option<SystemTime>,
    length: u64,
    content: [u8; 32],
}

pub struct DownloadReplacement {
    pub bytes: u64,
    pub backup: PathBuf,
}

impl LocalFileVersion {
    #[cfg(feature = "desktop")]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub fn bytes(&self) -> u64 {
        self.length
    }

    pub fn sha256(&self) -> String {
        self.content
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

pub async fn local_file_version(path: &Path) -> Result<LocalFileVersion, FileError> {
    transfer_local_fingerprint(path, &TransferControl::default()).await
}

pub(crate) async fn transfer_local_fingerprint(
    path: &Path,
    control: &TransferControl,
) -> Result<LocalFileVersion, FileError> {
    fingerprint(&local_destination(path).await?, None, control).await
}

impl FileClient {
    pub async fn download_overwriting_local(
        &self,
        remote: &str,
        destination: &Path,
        expected: &LocalFileVersion,
        control: TransferControl,
    ) -> Result<DownloadReplacement, FileError> {
        self.download_overwriting_local_scoped(remote, destination, expected, control, true)
            .await
    }

    pub(super) async fn download_overwriting_local_scoped(
        &self,
        remote: &str,
        destination: &Path,
        expected: &LocalFileVersion,
        control: TransferControl,
        reserve_target: bool,
    ) -> Result<DownloadReplacement, FileError> {
        let destination = local_destination(destination).await?;
        if expected.path != destination {
            return Err(FileError::Conflict);
        }
        let _reservation = if reserve_target {
            Some(
                self.transfer_step(
                    &control,
                    super::transfer_targets::LOCAL_TARGETS
                        .acquire(super::transfer_targets::Target::Local(destination.clone())),
                )
                .await?,
            )
        } else {
            None
        };
        let _slot = self.acquire_transfer_slot(&control).await?;
        if &fingerprint(&destination, None, &control).await? != expected {
            return Err(FileError::Conflict);
        }
        let parent = destination
            .parent()
            .ok_or_else(|| other("无法确定下载目标的父目录。"))?;
        let stage_path = parent.join(format!(
            ".myshelltool-{:032x}.download",
            rand::random::<u128>()
        ));
        let bytes = self
            .download_scoped(
                remote,
                &stage_path,
                TransferControl {
                    cancel: control.cancel.clone(),
                    progress: control.progress.clone(),
                    // The replacement holds the slot through staging and commit.
                    slots: None,
                    on_start: None,
                    before_commit: None,
                },
                reserve_target,
            )
            .await?;
        let mut stage = OwnedFile(Some(stage_path.clone()));
        let _lock = LOCAL_REPLACEMENTS.lock().await;
        let backup_path = parent.join(format!(
            ".myshelltool-{:032x}.original",
            rand::random::<u128>()
        ));
        let mut backup = OwnedFile(None);
        let mut backup_file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&backup_path)
            .await
            .map_err(|error| io_error("创建原文件备份", error))?;
        backup.0 = Some(backup_path.clone());
        let saved = fingerprint(&destination, Some(&mut backup_file), &control).await?;
        if &saved != expected {
            return Err(FileError::Conflict);
        }
        backup_file
            .sync_all()
            .await
            .map_err(|error| io_error("同步原文件备份", error))?;
        drop(backup_file);
        let verified = fingerprint(&backup_path, None, &control).await?;
        if verified.length != expected.length || verified.content != expected.content {
            return Err(other("本机原件备份未通过内容校验，未替换目标。"));
        }
        let permissions = fs::symlink_metadata(&destination)
            .await
            .map_err(|error| io_error("核对下载目标权限", error))?
            .permissions();
        if permissions.readonly() {
            return Err(other("下载目标是只读文件。"));
        }
        fs::set_permissions(&stage_path, permissions)
            .await
            .map_err(|error| io_error("保留下载目标权限", error))?;
        if &fingerprint(&destination, None, &control).await? != expected {
            return Err(FileError::Conflict);
        }
        if control.cancel.is_cancelled() {
            return Err(FileError::Cancelled);
        }
        fs::rename(&stage_path, &destination)
            .await
            .map_err(|error| io_error("原子替换下载目标", error))?;
        stage.0 = None;
        backup.0 = None;
        Ok(DownloadReplacement {
            bytes,
            backup: backup_path,
        })
    }
}

async fn fingerprint(
    path: &Path,
    mut backup: Option<&mut fs::File>,
    control: &TransferControl,
) -> Result<LocalFileVersion, FileError> {
    let mut file = local_input(path).await?;
    let original = file
        .metadata()
        .await
        .map_err(|error| io_error("读取下载目标属性", error))?;
    let mut buffer = vec![0; CHUNK_BYTES];
    let mut content = Sha256::new();
    let mut length = 0u64;
    loop {
        if control.cancel.is_cancelled() {
            return Err(FileError::Cancelled);
        }
        let count = file
            .read(&mut buffer)
            .await
            .map_err(|error| io_error("读取待覆盖文件", error))?;
        if count == 0 {
            break;
        }
        length = length.saturating_add(count as u64);
        if length > original.len() {
            return Err(FileError::Conflict);
        }
        content.update(&buffer[..count]);
        if let Some(backup) = &mut backup {
            backup
                .write_all(&buffer[..count])
                .await
                .map_err(|error| io_error("写入原文件备份", error))?;
        }
    }
    let current = fs::symlink_metadata(path)
        .await
        .map_err(|error| io_error("核对待覆盖文件", error))?;
    let modified = original
        .modified()
        .map_err(|error| io_error("读取待覆盖文件修改时间", error))?;
    if current.len() != length
        || original.len() != length
        || current.modified().ok() != Some(modified)
        || local_kind(&current) != EntryKind::File
        || current.created().ok() != original.created().ok()
    {
        return Err(FileError::Conflict);
    }
    Ok(LocalFileVersion {
        path: path.to_path_buf(),
        modified,
        created: original.created().ok(),
        length,
        content: content.finalize().into(),
    })
}

struct OwnedFile(Option<PathBuf>);

impl Drop for OwnedFile {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}
