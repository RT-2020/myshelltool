//! Only exact, versioned files inside a workspace created by this task can be removed.
use super::{
    EntryKind, FileClient, FileError, TransferControl, local, remote_metadata,
    transfer_local_fingerprint,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum Directory {
    Local(u64, u64),
    Remote(u32, u32, u32),
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum Version {
    Local(u64, u64),
    Remote(u32, u32, u32, u32),
}

pub(crate) async fn local_root() -> Result<String, FileError> {
    local::path_text(&local::canonical_local(&std::env::temp_dir()).await?)
}

pub(crate) async fn directory(
    client: Option<&FileClient>,
    path: &str,
) -> Result<Directory, FileError> {
    if let Some(client) = client {
        let session = client.connection().await?;
        if client.canonicalize(path).await? != path {
            return Err(FileError::Conflict);
        }
        let attrs = client
            .using_sftp(&session, remote_metadata(&session.session, path))
            .await?
            .ok_or(FileError::Conflict)?;
        if !attrs.file_type().is_dir() || attrs.permissions.map(|p| p & 0o7777) != Some(0o700) {
            return Err(FileError::Conflict);
        }
        return Ok(Directory::Remote(
            attrs.uid.ok_or(FileError::Conflict)?,
            attrs.gid.ok_or(FileError::Conflict)?,
            attrs.permissions.ok_or(FileError::Conflict)?,
        ));
    }
    let resolved = local::canonical_local(Path::new(path)).await?;
    if local::path_text(&resolved)? != path {
        return Err(FileError::Conflict);
    }
    let (volume, index) = super::tree::local_directory_identity(&resolved).await?;
    Ok(Directory::Local(volume.into(), index))
}
pub(crate) async fn version(
    client: Option<&FileClient>,
    path: &str,
    bytes: u64,
    sha256: &str,
) -> Result<Version, FileError> {
    let control = TransferControl::default();
    if let Some(client) = client {
        let fingerprint = client.transfer_remote_fingerprint(path, &control).await?;
        if fingerprint.bytes != bytes || super::agent::hex(fingerprint.sha256) != sha256 {
            return Err(FileError::Conflict);
        }
        let a = fingerprint.attrs;
        Ok(Version::Remote(
            a.uid.ok_or(FileError::Conflict)?,
            a.gid.ok_or(FileError::Conflict)?,
            a.permissions.ok_or(FileError::Conflict)?,
            a.mtime.ok_or(FileError::Conflict)?,
        ))
    } else {
        let src = Path::new(path);
        let (volume, index) = super::agent::path_identity(src).await?;
        let fingerprint = transfer_local_fingerprint(src, &control).await?;
        if fingerprint.bytes() != bytes
            || fingerprint.sha256() != sha256
            || super::agent::path_identity(src).await? != (volume, index)
        {
            return Err(FileError::Conflict);
        }
        Ok(Version::Local(volume, index))
    }
}

const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
pub(crate) async fn mark(
    client: &FileClient,
    root: &str,
    name: &str,
) -> Result<Version, FileError> {
    let path = super::join_remote_path(root, name)?;
    let session = client.connection().await?;
    let mut file = client
        .using_sftp(
            &session,
            super::remote_overwrite::create_private(&session.session, &path),
        )
        .await?;
    super::remote_overwrite::close_remote(client, &TransferControl::default(), &mut file).await?;
    version(Some(client), &path, 0, EMPTY_SHA256).await
}
pub(crate) async fn verify_marker(
    client: Option<&FileClient>,
    root: &str,
    marker: Option<&(String, Version)>,
) -> bool {
    let (Some(client), Some((name, expected))) = (client, marker) else {
        return false;
    };
    if !name.starts_with(".myshelltool-owner-") {
        return false;
    }
    let Ok(path) = super::join_remote_path(root, name) else {
        return false;
    };
    version(Some(client), &path, 0, EMPTY_SHA256)
        .await
        .ok()
        .as_ref()
        == Some(expected)
}
pub(crate) async fn remove_marker(
    client: Option<&FileClient>,
    root: &str,
    marker: Option<&(String, Version)>,
    allowed: impl Fn() -> bool,
) -> bool {
    let (Some(client), Some((name, _))) = (client, marker) else {
        return false;
    };
    let Ok(path) = super::join_remote_path(root, name) else {
        return false;
    };
    if !verify_marker(Some(client), root, marker).await {
        return false;
    }
    remove_owned(Some(client), &path, false, allowed)
        .await
        .is_ok()
}
pub(crate) async fn missing(client: Option<&FileClient>, path: &str) -> Result<bool, FileError> {
    match client {
        Some(client) => Ok(client.stat(path).await?.is_none()),
        None => Ok(super::stat_local(Path::new(path)).await?.is_none()),
    }
}
pub(crate) async fn remove_owned(
    client: Option<&FileClient>,
    path: &str,
    dir: bool,
    allowed: impl Fn() -> bool,
) -> Result<(), FileError> {
    if let Some(client) = client {
        let connection = client.connection().await?;
        let kind = if dir {
            EntryKind::Directory
        } else {
            EntryKind::File
        };
        if client
            .stat(path)
            .await?
            .is_none_or(|entry| entry.kind != kind)
            || client.canonicalize(path).await? != path
            || !allowed()
        {
            return Err(FileError::Conflict);
        }
        client
            .using_sftp(&connection, async {
                let response = if dir {
                    connection.session.remove_dir(path).await
                } else {
                    connection.session.remove_file(path).await
                };
                response.map_err(|_| FileError::Conflict)
            })
            .await?;
    } else {
        if !allowed() {
            return Err(FileError::Cancelled);
        }
        let result = if dir {
            tokio::fs::remove_dir(path).await
        } else {
            tokio::fs::remove_file(path).await
        };
        result.map_err(|_| FileError::Conflict)?;
    }
    if !missing(client, path).await? {
        return Err(FileError::Conflict);
    }
    Ok(())
}
