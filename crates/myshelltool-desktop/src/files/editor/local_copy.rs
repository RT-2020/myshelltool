use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
};

use tokio::fs;
use tokio_util::sync::CancellationToken;

use super::{FileSnapshot, read_confirmed_local, write_local};
use crate::files::{
    EntryKind, FileError, io_error,
    local::{canonical_local, local_destination, local_kind},
    other,
    tree::{LocalDirectoryIdentity, local_directory_identity},
};

#[cfg(unix)]
type FileIdentity = (u64, u64);
#[cfg(windows)]
type FileIdentity = (u64, [u8; 16]);

pub(crate) struct EditorLocalCopyDestination {
    path: PathBuf,
    directory: LocalDirectoryIdentity,
    source: Option<PathBuf>,
    identity: Option<FileIdentity>,
    original: Option<FileSnapshot>,
}

impl EditorLocalCopyDestination {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn original(&self) -> Option<&FileSnapshot> {
        self.original.as_ref()
    }

    pub(super) async fn confirm(&self, cancel: &CancellationToken) -> Result<(), FileError> {
        super::check_copy_current(Some(cancel))?;
        if local_directory_identity(parent(&self.path)?).await? != self.directory
            || local_destination(&self.path).await? != self.path
            || file_identity(&self.path).await? != self.identity
        {
            return Err(FileError::Conflict);
        }
        reject_source(&self.path, self.source.as_deref(), self.identity).await?;
        super::check_copy_current(Some(cancel))
    }
}

pub(crate) async fn review_editor_local_copy_destination(
    path: &Path,
    source: Option<&Path>,
    cancel: &CancellationToken,
) -> Result<EditorLocalCopyDestination, FileError> {
    super::check_copy_current(Some(cancel))?;
    let path = local_destination(path).await?;
    let directory = local_directory_identity(parent(&path)?).await?;
    let identity = file_identity(&path).await?;
    let path = if identity.is_some() {
        canonical_local(&path).await?
    } else {
        path
    };
    reject_source(&path, source, identity).await?;
    let original = if identity.is_some() {
        let original = read_confirmed_local(&path).await?;
        if original.read_only {
            return Err(other("本机文件为只读，未写入。"));
        }
        Some(original)
    } else {
        None
    };
    let review = EditorLocalCopyDestination {
        path,
        directory,
        identity,
        original,
        source: source.map(Path::to_owned),
    };
    review.confirm(cancel).await?;
    Ok(review)
}

pub(crate) async fn write_reviewed_editor_local_copy(
    review: EditorLocalCopyDestination,
    bytes: Vec<u8>,
    cancel: CancellationToken,
) -> Result<FileSnapshot, FileError> {
    write_local(
        review.path.clone(),
        bytes,
        review.original(),
        Some((&review, &cancel)),
    )
    .await
}

fn parent(path: &Path) -> Result<&Path, FileError> {
    path.parent().ok_or_else(|| other("本机保存目录无效。"))
}

async fn reject_source(
    path: &Path,
    source: Option<&Path>,
    identity: Option<FileIdentity>,
) -> Result<(), FileError> {
    if let Some(source) = source {
        if !source.is_absolute() {
            return Err(other("无法确认当前本机文件的绝对路径。"));
        }
        if path == source || (identity.is_some() && file_identity(source).await? == identity) {
            return Err(other("另存目标与当前本机文件相同，请选择其他文件。"));
        }
    }
    Ok(())
}

async fn file_identity(path: &Path) -> Result<Option<FileIdentity>, FileError> {
    let metadata = match fs::symlink_metadata(path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error("核对本机另存目标", error)),
    };
    if local_kind(&metadata) != EntryKind::File {
        return Err(other("本机另存只支持普通文件。"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        Ok(Some((metadata.dev(), metadata.ino())))
    }
    #[cfg(windows)]
    {
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || {
            use std::os::windows::{fs::OpenOptionsExt as _, io::AsRawHandle as _};
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FileIdInfo,
                GetFileInformationByHandleEx,
            };
            let file = std::fs::OpenOptions::new()
                .access_mode(FILE_READ_ATTRIBUTES)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)
                .map_err(|error| io_error("打开本机文件属性句柄", error))?;
            let attrs = file
                .metadata()
                .map_err(|error| io_error("读取本机文件句柄属性", error))?;
            if local_kind(&attrs) != EntryKind::File {
                return Err(FileError::Conflict);
            }
            let mut info = FILE_ID_INFO::default();
            // FileIdInfo returns the full 128-bit identifier, including on ReFS.
            if unsafe {
                GetFileInformationByHandleEx(
                    file.as_raw_handle(),
                    FileIdInfo,
                    (&raw mut info).cast(),
                    std::mem::size_of::<FILE_ID_INFO>() as u32,
                )
            } == 0
            {
                return Err(io_error(
                    "核对本机文件身份",
                    std::io::Error::last_os_error(),
                ));
            }
            let index = info.FileId.Identifier;
            if index == [0; 16] {
                return Err(other("无法确认本机另存目标是可识别的普通文件。"));
            }
            Ok(Some((info.VolumeSerialNumber, index)))
        })
        .await
        .map_err(|_| other("核对本机文件身份的任务已中断。"))?
    }
}
