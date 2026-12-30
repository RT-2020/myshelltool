//! Reviewed replacement of one ordinary remote file. File contents are streamed.

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use russh_sftp::{
    client::{SftpSession, fs::File as RemoteFile},
    protocol::{FileAttributes, OpenFlags},
};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, sink};
use tokio_util::sync::CancellationToken;

use super::{
    FileClient, FileError, SftpConnection, TransferControl, canonicalize, check_remote_path,
    editor::{posix::PosixRename, preserve_remote_permissions, same_remote_revision},
    io_error, join_remote_path,
    local::local_input,
    mutations::protect_remote_system_path,
    other, remote_error, remote_input, remote_metadata,
    transfer::{confirmed_protocol_failure, is_missing, send_progress, staging_name},
};

pub struct RemoteUploadReview {
    client: FileClient,
    connection: Arc<SftpConnection>,
    destination: String,
    directory: DirectoryIdentity,
    existing: Fingerprint,
    consumed: AtomicBool,
}

pub struct UploadReplacement {
    pub bytes: u64,
    pub backup: String,
}

#[derive(PartialEq, Eq, Clone)]
pub(super) struct DirectoryIdentity {
    path: String,
    mode: Option<u32>,
    uid: Option<u32>,
    gid: Option<u32>,
}

pub(crate) struct Fingerprint {
    pub(super) attrs: FileAttributes,
    pub(super) bytes: u64,
    pub(super) sha256: [u8; 32],
}

impl Fingerprint {
    pub(crate) fn matches(&self, other: &Self) -> bool {
        self.bytes == other.bytes
            && self.sha256 == other.sha256
            && same_remote_revision(&self.attrs, &other.attrs)
    }
}

impl FileClient {
    #[cfg(feature = "desktop")]
    pub(crate) async fn transfer_remote_fingerprint(
        &self,
        path: &str,
        control: &TransferControl,
    ) -> Result<Fingerprint, FileError> {
        let connection = self.connection().await?;
        let session = &connection.session;
        if self
            .transfer_step(control, super::remote_destination(session, path))
            .await?
            != path
        {
            return Err(FileError::Conflict);
        }
        fingerprint(self, session, path, &mut sink(), control).await
    }

    pub async fn review_remote_upload(
        &self,
        destination: &str,
        directory: &str,
        cancel: CancellationToken,
    ) -> Result<RemoteUploadReview, FileError> {
        check_replacement_path(destination, directory)?;
        let control = TransferControl {
            cancel,
            ..Default::default()
        };
        self.check_transfer(&control)?;
        let connection = self.connection().await?;
        let session = &connection.session;
        let directory = self
            .transfer_step(&control, directory_identity(session, directory))
            .await?;
        let attrs = self
            .transfer_step(&control, remote_metadata(session, destination))
            .await?
            .ok_or(FileError::Conflict)?;
        check_replaceable(&attrs)?;
        // Negotiate before reading old content. The replacement also negotiates
        // again immediately before staging in case capabilities have changed.
        let _extension = self
            .transfer_step(&control, PosixRename::open(self))
            .await?;
        let existing = fingerprint(self, session, destination, &mut sink(), &control).await?;
        if !same_remote_revision(&attrs, &existing.attrs) {
            return Err(FileError::Conflict);
        }
        self.transfer_step(&control, confirm_directory(session, &directory))
            .await?;
        Ok(RemoteUploadReview {
            client: self.clone(),
            connection,
            destination: destination.to_owned(),
            directory,
            existing,
            consumed: AtomicBool::new(false),
        })
    }
}

impl RemoteUploadReview {
    pub fn bytes(&self) -> u64 {
        self.existing.bytes
    }

    pub fn sha256(&self) -> String {
        self.existing
            .sha256
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    pub async fn replace(
        &self,
        local_source: &Path,
        control: TransferControl,
    ) -> Result<UploadReplacement, FileError> {
        self.replace_scoped(local_source, control, true).await
    }

    pub(super) async fn replace_scoped(
        &self,
        local_source: &Path,
        control: TransferControl,
        reserve_target: bool,
    ) -> Result<UploadReplacement, FileError> {
        self.replace_from(
            control,
            reserve_target,
            async || {
                let source = local_input(local_source).await?;
                let total = source
                    .metadata()
                    .await
                    .map_err(|error| io_error("读取本机文件大小", error))?
                    .len();
                Ok((source, total))
            },
            async |_| Ok(()),
            |_, _| Ok(()),
        )
        .await
    }

    pub(super) async fn replace_from<R: AsyncRead + Unpin>(
        &self,
        control: TransferControl,
        reserve_target: bool,
        open_source: impl AsyncFnOnce() -> Result<(R, u64), FileError>,
        confirm_source: impl AsyncFnOnce([u8; 32]) -> Result<(), FileError>,
        record: impl Fn(&str, &str) -> Result<(), FileError>,
    ) -> Result<UploadReplacement, FileError> {
        let client = &self.client;
        let session = &self.connection.session;
        let quiet = TransferControl {
            cancel: control.cancel.clone(),
            ..Default::default()
        };
        let destination = self.destination.as_str();
        if self.consumed.swap(true, Ordering::AcqRel) {
            return Err(other("此覆盖确认已使用，请重新核对远程目标。"));
        }
        let _reservation = if reserve_target {
            Some(
                client
                    .wait_remote_target(self.destination.clone(), &control.cancel)
                    .await?,
            )
        } else {
            None
        };
        let _slot = client.acquire_transfer_slot(&control).await?;
        self.ensure_current(&control)?;
        client
            .transfer_step(&control, confirm_directory(session, &self.directory))
            .await?;
        let attrs = client
            .transfer_step(&control, remote_metadata(session, destination))
            .await?
            .ok_or(FileError::Conflict)?;
        if !same_remote_revision(&attrs, &self.existing.attrs) {
            return Err(FileError::Conflict);
        }
        // Reject a same-size replacement with the same SFTP v3 timestamps
        // before opening either the temporary upload or the backup.
        let current = fingerprint(client, session, destination, &mut sink(), &quiet).await?;
        if !self.existing.matches(&current) {
            return Err(FileError::Conflict);
        }
        let extension = client
            .transfer_step(&control, PosixRename::open(client))
            .await?;
        let (source, total) = open_source().await?;
        let stage = join_remote_path(&self.directory.path, &staging_name())?;
        let backup = join_remote_path(
            &self.directory.path,
            &format!(".myshelltool-{:032x}.upload-backup", rand::random::<u128>()),
        )?;
        record(&stage, "intent")?;
        client.check_transfer_commit(&control)?;
        self.ensure_current(&control)?;
        let mut staged = match create_private(session, &stage).await {
            Ok(file) => file,
            Err(error) => {
                let _ = record(&stage, "pending");
                return Err(error);
            }
        };
        let mut stage_version = None;
        let mut backup_version = None;
        let mut backup_attempted = false;
        let mut backup_verified = false;
        let result = async {
            record(&stage, "created")?;
            verify_private_handle(client, &control, &staged).await?;
            let mut digest = Sha256::new();
            let bytes = client
                .copy_file(source, &mut staged, total, &control, Some(&mut digest))
                .await?;
            let digest: [u8; 32] = digest.finalize().into();
            sync_remote(client, &control, &staged).await?;
            let uploaded = fingerprint(client, session, &stage, &mut sink(), &quiet).await?;
            if uploaded.bytes != bytes || uploaded.sha256 != digest {
                return Err(other("远程临时文件校验失败，未替换原文件。"));
            }
            client
                .transfer_step(
                    &control,
                    preserve_remote_permissions(&staged, &self.existing.attrs),
                )
                .await?;
            let stage_attrs = client
                .transfer_step(&control, async {
                    staged
                        .metadata()
                        .await
                        .map_err(|error| remote_error("复核上传临时文件属性", error))
                })
                .await?;
            stage_version = Some((stage_attrs.clone(), digest));
            sync_remote(client, &control, &staged).await?;
            close_remote(client, &control, &mut staged).await?;

            client
                .transfer_step(&control, confirm_directory(session, &self.directory))
                .await?;
            record(&backup, "intent")?;
            client.check_transfer_commit(&control)?;
            self.ensure_current(&control)?;
            backup_attempted = true;
            let mut output = create_private(session, &backup).await?;
            record(&backup, "created")?;
            verify_private_handle(client, &control, &output).await?;
            let copied = fingerprint(client, session, destination, &mut output, &quiet).await?;
            backup_version = Some((
                output
                    .metadata()
                    .await
                    .map_err(|error| remote_error("复核原文件备份句柄", error))?,
                copied.sha256,
            ));
            if !self.existing.matches(&copied) {
                return Err(FileError::Conflict);
            }
            sync_remote(client, &control, &output).await?;
            close_remote(client, &control, &mut output).await?;
            let verified = fingerprint(client, session, &backup, &mut sink(), &quiet).await?;
            if verified.sha256 != self.existing.sha256
                || verified.bytes != self.existing.bytes
                || verified.attrs.permissions.map(|mode| mode & 0o7777) != Some(0o600)
            {
                return Err(other("远程原文件备份未通过内容或权限校验，未替换原文件。"));
            }
            backup_verified = true;
            record(&backup, "retained")?;

            confirm_source(digest).await?;
            let current = fingerprint(client, session, destination, &mut sink(), &quiet).await?;
            if !self.existing.matches(&current) {
                return Err(FileError::Conflict);
            }
            client
                .transfer_step(&control, confirm_directory(session, &self.directory))
                .await?;
            for (path, attrs) in [(&stage, &stage_attrs), (&backup, &verified.attrs)] {
                let current = client
                    .transfer_step(&control, remote_metadata(session, path))
                    .await?
                    .ok_or(FileError::Conflict)?;
                if !same_remote_revision(&current, attrs) {
                    return Err(FileError::Conflict);
                }
            }
            // Do not cancel or time out the caller once the atomic request is sent.
            // The protocol parser distinguishes a rejection from a lost reply.
            // SFTP v3 has no server-side conditional rename. These checks narrow
            // the race against independent server-side writers; they cannot remove it.
            extension
                .replace_guarded(&stage, destination, &current.attrs, || {
                    self.ensure_current(&control)?;
                    client.check_transfer_commit(&control)
                })
                .await?;

            let post_commit = TransferControl::default();
            let current =
                fingerprint(client, session, destination, &mut sink(), &post_commit).await;
            if !current.is_ok_and(|current| {
                current.bytes == bytes
                    && current.sha256 == digest
                    && same_remote_revision(&current.attrs, &stage_attrs)
            }) {
                return Err(FileError::CommitUnconfirmed(
                    "远程服务已确认提交，但无法核对目前的目标内容。请刷新目录核查。".into(),
                ));
            }
            send_progress(&control, bytes, bytes);
            Ok(UploadReplacement {
                bytes,
                backup: backup.clone(),
            })
        }
        .await;
        if stage_version.is_none()
            && let Ok(attrs) = staged.metadata().await
            && attrs.size == Some(0)
        {
            stage_version = Some((attrs, Sha256::digest([]).into()));
        }
        drop(staged);
        match result {
            Err(FileError::CommitUnconfirmed(message)) => Err(FileError::CommitUnconfirmed({
                let _ = record(&stage, "pending");
                format!("{message} 已核验的原文件备份为 {backup}。请同时核对临时路径 {stage}。")
            })),
            Err(error) => {
                let stage_cleaned = cleanup_owned(
                    client,
                    session,
                    &self.directory,
                    &stage,
                    stage_version.as_ref(),
                    &control,
                )
                .await;
                let backup_cleaned = !backup_attempted
                    || backup_verified
                    || cleanup_owned(
                        client,
                        session,
                        &self.directory,
                        &backup,
                        backup_version.as_ref(),
                        &control,
                    )
                    .await;
                let _ = record(&stage, if stage_cleaned { "cleaned" } else { "pending" });
                if backup_attempted && !backup_verified {
                    let _ = record(&backup, if backup_cleaned { "cleaned" } else { "pending" });
                }
                if stage_cleaned && backup_cleaned && !backup_verified {
                    return Err(error);
                }
                let mut notice = error.to_string();
                if !stage_cleaned {
                    notice.push_str(&format!(" 无法确认上传临时文件 {stage} 已清理。"));
                }
                if !backup_cleaned {
                    notice.push_str(&format!(" 无法确认未完成的备份 {backup} 已清理。"));
                }
                if backup_verified {
                    notice.push_str(&format!(" 已核验的原文件备份为 {backup}。"));
                }
                Err(FileError::Other(notice))
            }
            ok => {
                let _ = record(&stage, "cleaned");
                ok
            }
        }
    }

    fn ensure_current(&self, control: &TransferControl) -> Result<(), FileError> {
        self.client.check_transfer(control)?;
        if self.connection.close.is_cancelled() {
            return Err(other("已审阅的 SFTP 通道已关闭，请重新核对目标。"));
        }
        Ok(())
    }
}

fn check_replacement_path(destination: &str, directory: &str) -> Result<(), FileError> {
    check_remote_path(destination)?;
    check_remote_path(directory)?;
    let Some((parent, name)) = destination.rsplit_once('/') else {
        return Err(FileError::Conflict);
    };
    if directory == "/"
        || parent != directory
        || !directory.starts_with('/')
        || directory[1..]
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."))
        || myshelltool_core::is_lossy_remote_path(destination)
        || myshelltool_core::mcp_file_policy::is_sensitive_remote_path(destination)
        || directory
            .split('/')
            .any(|part| matches!(part, ".ssh" | ".gnupg"))
        || join_remote_path(directory, name)? != destination
    {
        return Err(other("无法在此路径核对并备份目标，请另存为新文件。"));
    }
    protect_upload_target(destination)
}

pub(super) fn protect_upload_target(path: &str) -> Result<(), FileError> {
    protect_remote_system_path(path)?;
    if path
        .split('/')
        .find(|part| !part.is_empty())
        .is_some_and(|part| matches!(part, "etc" | "usr" | "bin" | "sbin" | "lib" | "lib64"))
        || path
            .split('/')
            .any(|part| matches!(part, ".ssh" | ".gnupg"))
    {
        Err(other("受保护的远程路径不支持覆盖或合并。"))
    } else {
        Ok(())
    }
}

fn check_replaceable(attrs: &FileAttributes) -> Result<(), FileError> {
    if !attrs.file_type().is_file()
        || attrs.size.is_none()
        || attrs.mtime.is_none()
        || attrs.uid.is_none()
        || attrs.gid.is_none()
        || !attrs
            .permissions
            .is_some_and(|mode| mode & 0o7000 == 0 && mode & 0o222 != 0)
    {
        return Err(other("远程目标不具备普通可写文件的完整属性，未覆盖原件。"));
    }
    Ok(())
}

pub(super) async fn directory_identity(
    session: &SftpSession,
    path: &str,
) -> Result<DirectoryIdentity, FileError> {
    if canonicalize(session, path).await? != path {
        return Err(FileError::Conflict);
    }
    let attrs = remote_metadata(session, path)
        .await?
        .filter(|attrs| attrs.file_type().is_dir())
        .ok_or(FileError::Conflict)?;
    Ok(DirectoryIdentity {
        path: path.to_owned(),
        mode: attrs.permissions,
        uid: attrs.uid,
        gid: attrs.gid,
    })
}

pub(super) async fn confirm_directory(
    session: &SftpSession,
    expected: &DirectoryIdentity,
) -> Result<(), FileError> {
    if directory_identity(session, &expected.path).await? != *expected {
        return Err(FileError::Conflict);
    }
    Ok(())
}

pub(super) async fn create_private(
    session: &SftpSession,
    path: &str,
) -> Result<RemoteFile, FileError> {
    let mut attrs = FileAttributes::empty();
    attrs.permissions = Some(0o600);
    session
        .open_with_flags_and_attributes(
            path,
            OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
            attrs,
        )
        .await
        .map_err(|error| {
            if confirmed_protocol_failure(&error) {
                remote_error("创建远程独占临时文件", error)
            } else {
                FileError::Other(format!("未收到创建回执，请核对远程临时路径 {path}。"))
            }
        })
}

pub(super) async fn verify_private_handle(
    client: &FileClient,
    control: &TransferControl,
    handle: &RemoteFile,
) -> Result<(), FileError> {
    let attrs = client
        .transfer_step(control, async {
            handle
                .metadata()
                .await
                .map_err(|error| remote_error("核对远程临时文件权限", error))
        })
        .await?;
    if !attrs.file_type().is_file() || attrs.permissions.map(|mode| mode & 0o7777) != Some(0o600) {
        return Err(other(
            "服务端未建立仅所有者可访问的普通临时文件，未传输内容。",
        ));
    }
    Ok(())
}

pub(super) async fn fingerprint(
    client: &FileClient,
    session: &SftpSession,
    path: &str,
    copy: &mut (impl AsyncWrite + Unpin),
    control: &TransferControl,
) -> Result<Fingerprint, FileError> {
    let mut input = client
        .transfer_step(control, remote_input(session, path))
        .await?;
    let before = client
        .transfer_step(control, async {
            input
                .metadata()
                .await
                .map_err(|error| remote_error("读取远程文件属性", error))
        })
        .await?;
    let total = before
        .size
        .ok_or_else(|| other("远程服务未提供完整的文件大小。"))?;
    let mut digest = Sha256::new();
    let bytes = client
        .copy_file(&mut input, copy, total, control, Some(&mut digest))
        .await?;
    let after = client
        .transfer_step(control, async {
            input
                .metadata()
                .await
                .map_err(|error| remote_error("复核远程文件属性", error))
        })
        .await?;
    close_remote(client, control, &mut input).await?;
    let visible = client
        .transfer_step(control, remote_metadata(session, path))
        .await?
        .ok_or(FileError::Conflict)?;
    if !same_remote_revision(&before, &after) || !same_remote_revision(&before, &visible) {
        return Err(FileError::Conflict);
    }
    Ok(Fingerprint {
        attrs: visible,
        bytes,
        sha256: digest.finalize().into(),
    })
}

pub(super) async fn sync_remote(
    client: &FileClient,
    control: &TransferControl,
    handle: &RemoteFile,
) -> Result<(), FileError> {
    client
        .transfer_step(control, async {
            handle
                .sync_all()
                .await
                .map_err(|error| remote_error("同步远程文件", error))
        })
        .await
}

pub(super) async fn close_remote(
    client: &FileClient,
    control: &TransferControl,
    handle: &mut RemoteFile,
) -> Result<(), FileError> {
    client
        .transfer_step(control, async {
            handle
                .shutdown()
                .await
                .map_err(|error| io_error("关闭远程文件", error))
        })
        .await
}

async fn cleanup_owned(
    client: &FileClient,
    session: &SftpSession,
    directory: &DirectoryIdentity,
    path: &str,
    version: Option<&(FileAttributes, [u8; 32])>,
    control: &TransferControl,
) -> bool {
    if control.before_commit.as_ref().is_some_and(|check| !check()) {
        return false;
    }
    client
        .connected(async {
            confirm_directory(session, directory).await?;
            let Some(visible) = remote_metadata(session, path).await? else {
                return Ok(true);
            };
            let Some((attrs, digest)) = version else {
                return Ok(false);
            };
            if !same_remote_revision(attrs, &visible) {
                return Ok(false);
            }
            let current = fingerprint(
                client,
                session,
                path,
                &mut sink(),
                &TransferControl::default(),
            )
            .await?;
            if !same_remote_revision(attrs, &current.attrs)
                || *digest != current.sha256
                || control.before_commit.as_ref().is_some_and(|check| !check())
            {
                return Ok(false);
            }
            Ok(match session.remove_file(path).await {
                Ok(()) => true,
                Err(error) => is_missing(error),
            })
        })
        .await
        .unwrap_or(false)
}
