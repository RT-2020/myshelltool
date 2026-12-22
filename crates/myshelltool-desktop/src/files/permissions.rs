use std::sync::Arc;

use russh_sftp::{client::fs::File, protocol::FileAttributes};
use tokio::io::AsyncWriteExt;

use super::{
    FileClient, FileEntry, FileError, SftpConnection, canonicalize, io_error, other, remote_error,
    remote_input, remote_metadata,
};

pub fn parse_remote_permissions(value: &str) -> Result<u32, &'static str> {
    let digits = value.trim();
    let ordinary = match digits.as_bytes() {
        [a, b, c] | [b'0', a, b, c] => [*a, *b, *c],
        _ => return Err("请输入 3 位八进制，或前导为 0 的 4 位八进制。"),
    };
    ordinary.into_iter().try_fold(0_u32, |value, digit| {
        if matches!(digit, b'0'..=b'7') {
            Ok(value * 8 + u32::from(digit - b'0'))
        } else {
            Err("权限只允许 0–7 的常规读、写、执行位。")
        }
    })
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Metadata {
    mode: u32,
    size: u64,
    mtime: u32,
    uid: u32,
    gid: u32,
}

impl Metadata {
    fn verified(attrs: FileAttributes) -> Option<Self> {
        if !attrs.file_type().is_file() {
            return None;
        }
        Some(Self {
            mode: attrs.permissions? & 0o7777,
            size: attrs.size?,
            mtime: attrs.mtime?,
            uid: attrs.uid?,
            gid: attrs.gid?,
        })
    }
}

pub struct RemotePermissionChange {
    client: FileClient,
    connection: Arc<SftpConnection>,
    path: String,
    original: Metadata,
    replace: u32,
    file: File,
}

impl FileClient {
    /// Open and retain a regular file handle before asking for confirmation.
    /// Path-based mutation is never used, including on servers rejecting FSETSTAT.
    pub async fn review_remote_permissions(
        &self,
        entry: &FileEntry,
        replace: u32,
    ) -> Result<RemotePermissionChange, FileError> {
        let path = &entry.path;
        if replace > 0o777
            || entry.kind != super::EntryKind::File
            || !path.starts_with('/')
            || path.starts_with("//")
            || path.contains('\\')
            || !path.chars().all(crate::terminal::osc::printable)
            || myshelltool_core::is_lossy_remote_path(path)
            || path
                .chars()
                .any(|value| ('\u{e000}'..='\u{e0ff}').contains(&value))
            || entry.permissions.is_none_or(|mode| mode > 0o777)
        {
            return Err(other("只可调整元数据完整、没有特殊权限位的远端普通文件。"));
        }
        let connection = self.connection().await?;
        let (file, original) = self
            .using_sftp(&connection, async {
                let original = path_metadata(&connection, path).await?;
                if Some(original.mode) != entry.permissions
                    || original.size != entry.size
                    || Some(u64::from(original.mtime)) != entry.modified
                {
                    return Err(FileError::Conflict);
                }
                let file = remote_input(&connection.session, path).await?;
                if handle_metadata(&file).await? != original
                    || path_metadata(&connection, path).await? != original
                {
                    return Err(FileError::Conflict);
                }
                Ok((file, original))
            })
            .await?;
        Ok(RemotePermissionChange {
            client: self.clone(),
            connection,
            path: path.clone(),
            original,
            replace,
            file,
        })
    }
}

impl RemotePermissionChange {
    pub fn previous(&self) -> u32 {
        self.original.mode
    }

    pub async fn apply(self) -> Result<(), FileError> {
        let Self {
            client,
            connection,
            path,
            original,
            replace,
            mut file,
        } = self;
        client
            .using_sftp(&connection, async {
                if handle_metadata(&file).await? != original
                    || path_metadata(&connection, &path).await? != original
                {
                    return Err(FileError::Conflict);
                }
                if replace != original.mode {
                    let mut request = FileAttributes::empty();
                    request.permissions = Some(replace);
                    file.set_metadata(request)
                        .await
                        .map_err(|error| remote_error("服务器未确认修改权限，请刷新核对", error))?;
                }
                let expected = Metadata {
                    mode: replace,
                    ..original
                };
                if handle_metadata(&file).await.ok() != Some(expected)
                    || path_metadata(&connection, &path).await.ok() != Some(expected)
                {
                    return Err(other("修改请求已发出，但无法核对目标权限，请刷新检查。"));
                }
                file.shutdown()
                    .await
                    .map_err(|error| io_error("权限已核对，关闭远端文件句柄", error))
            })
            .await
    }
}

async fn path_metadata(connection: &SftpConnection, path: &str) -> Result<Metadata, FileError> {
    if canonicalize(&connection.session, path).await? != path {
        return Err(other("目标的规范路径发生变化或经过符号链接。"));
    }
    remote_metadata(&connection.session, path)
        .await?
        .and_then(Metadata::verified)
        .ok_or_else(|| other("无法核对远端普通文件的权限、所有者、大小和修改时间。"))
}

async fn handle_metadata(file: &File) -> Result<Metadata, FileError> {
    file.metadata()
        .await
        .ok()
        .and_then(Metadata::verified)
        .ok_or_else(|| other("无法确认已打开的远端普通文件。"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_ordinary_unix_permission_notation_is_valid() {
        assert_eq!(parse_remote_permissions(" 0755 "), Ok(0o755));
        assert_eq!(parse_remote_permissions("640"), Ok(0o640));
        for input in ["", "77", "1755", "00755", "0688", "064a", "+777", "7 77"] {
            assert!(parse_remote_permissions(input).is_err());
        }
    }
}
