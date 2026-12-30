use std::{future::Future, io::ErrorKind, path::Path, sync::Arc, time::Duration};

use russh_sftp::{
    client::{SftpSession, error::Error as SftpError},
    protocol::{FileAttributes, OpenFlags, StatusCode},
};
use sha2::{Digest, Sha256};
use tokio::{
    fs,
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::watch,
    time::{Instant, timeout},
};
use tokio_util::sync::CancellationToken;

use super::{
    FileClient, FileError, TransferSlots, check_remote_path, io_error, join_remote_path,
    local::{local_destination, local_input},
    other, remote_error, remote_input, remote_metadata,
    remote_overwrite::{confirm_directory, directory_identity},
    transfer_slots::TransferSlot,
    transfer_targets::{LOCAL_TARGETS, Target},
    tree::local_directory_identity,
};

const TRANSFER_CHUNK: usize = 64 * 1024;
const STEP_TIMEOUT: Duration = Duration::from_secs(30);
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Clone, Default)]
pub struct TransferControl {
    pub cancel: CancellationToken,
    pub progress: Option<watch::Sender<TransferProgress>>,
    pub(crate) slots: Option<TransferSlots>,
    pub(crate) on_start: Option<Arc<dyn Fn() -> Result<(), FileError> + Send + Sync>>,
    pub(crate) before_commit: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TransferProgress {
    pub transferred: u64,
    pub total: u64,
}

struct ReviewedBytes {
    digest: [u8; 32],
    bytes: u64,
}

impl FileClient {
    pub(crate) async fn acquire_transfer_slot(
        &self,
        control: &TransferControl,
    ) -> Result<Option<TransferSlot>, FileError> {
        self.check_transfer(control)?;
        let permit = if let Some(slots) = &control.slots {
            Some(tokio::select! { biased;
                _ = self.0.disconnect.cancelled() => return Err(FileError::Disconnected),
                _ = control.cancel.cancelled() => return Err(FileError::Cancelled),
                permit = slots.acquire() => permit,
            })
        } else {
            None
        };
        self.check_transfer(control)?;
        if let Some(start) = &control.on_start {
            start()?;
        }
        Ok(permit)
    }

    pub async fn upload(
        &self,
        local_source: &Path,
        remote_destination: &str,
        control: TransferControl,
    ) -> Result<u64, FileError> {
        self.upload_scoped(local_source, remote_destination, control, true)
            .await
    }

    pub(super) async fn upload_scoped(
        &self,
        local_source: &Path,
        remote_destination: &str,
        control: TransferControl,
        reserve_target: bool,
    ) -> Result<u64, FileError> {
        self.upload_impl(
            local_source,
            remote_destination,
            control,
            reserve_target,
            None,
        )
        .await
    }

    #[cfg(all(feature = "desktop", feature = "mcp"))]
    pub(super) async fn upload_reviewed(
        &self,
        plan: &super::mcp_transfer::Plan,
        control: TransferControl,
    ) -> Result<u64, FileError> {
        self.upload_impl(
            &plan.local_canonical,
            &plan.pair.remote,
            control,
            true,
            Some(ReviewedBytes {
                digest: plan.digest,
                bytes: plan.bytes,
            }),
        )
        .await
    }

    async fn upload_impl(
        &self,
        local_source: &Path,
        remote_destination: &str,
        control: TransferControl,
        reserve_target: bool,
        reviewed: Option<ReviewedBytes>,
    ) -> Result<u64, FileError> {
        let connection = self.connection().await?;
        let session = &connection.session;
        let destination = self
            .using_sftp(
                &connection,
                super::remote_destination(session, remote_destination),
            )
            .await?;
        if reviewed.is_some() && destination != remote_destination {
            return Err(FileError::Conflict);
        }
        let _permit = if reserve_target {
            Some(
                self.wait_remote_target(destination.clone(), &control.cancel)
                    .await?,
            )
        } else {
            if destination != remote_destination {
                return Err(other("远端传输目标目录已变化。"));
            }
            None
        };
        let _slot = self.acquire_transfer_slot(&control).await?;
        if self
            .using_sftp(
                &connection,
                super::remote_destination(session, remote_destination),
            )
            .await?
            != destination
        {
            return Err(FileError::Conflict);
        }
        let (parent, _) = destination
            .rsplit_once('/')
            .ok_or_else(|| other("远端父路径无效。"))?;
        let parent = if parent.is_empty() { "/" } else { parent };
        let directory_guard = self
            .transfer_step(&control, directory_identity(session, parent))
            .await?;
        let stage = join_remote_path(parent, &staging_name())?;
        if self
            .using_sftp(&connection, remote_metadata(session, &destination))
            .await?
            .is_some()
        {
            return Err(FileError::Conflict);
        }
        let mut source = local_input(local_source).await?;
        let metadata = source
            .metadata()
            .await
            .map_err(|error| io_error("读取本机文件大小", error))?;
        let total = metadata.len();
        if reviewed
            .as_ref()
            .is_some_and(|review| review.bytes != total)
        {
            return Err(FileError::Conflict);
        }
        #[cfg(unix)]
        if reviewed.is_some() {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o7111 != 0 {
                return Err(FileError::Conflict);
            }
        }
        self.check_transfer(&control)?;
        // A changed local source must never be transmitted even to a staging
        // path. Buffer only this bounded, reviewed MCP source before SFTP writes.
        let approved = self
            .read_reviewed_source(&mut source, reviewed.as_ref(), &control)
            .await?;

        let mut attrs = FileAttributes::empty();
        attrs.permissions = Some(0o600);
        let mut output = session
            .open_with_flags_and_attributes(
                stage.as_str(),
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                attrs,
            )
            .await
            .map_err(|error| {
                if confirmed_protocol_failure(&error) {
                    remote_error("创建远端临时上传文件", error)
                } else {
                    FileError::Other(format!(
                        "未收到创建回执，无法确认远端临时文件 {stage} 是否存在。"
                    ))
                }
            })?;
        let result = async {
            if reviewed.is_some() {
                let attrs = output
                    .metadata()
                    .await
                    .map_err(|error| remote_error("核对上传临时文件权限", error))?;
                if !attrs.file_type().is_file()
                    || !attrs.permissions.is_some_and(|mode| mode & 0o7777 == 0o600)
                {
                    return Err(FileError::Conflict);
                }
            }
            let bytes = if let Some(approved) = &approved {
                self.copy_file(approved.as_slice(), &mut output, total, &control, None)
                    .await?
            } else {
                self.copy_file(source, &mut output, total, &control, None)
                    .await?
            };
            output
                .sync_all()
                .await
                .map_err(|error| remote_error("同步远端上传文件", error))?;
            output
                .shutdown()
                .await
                .map_err(|error| io_error("关闭已上传文件", error))?;
            self.check_transfer(&control)?;
            if let Some(review) = &reviewed {
                let actual =
                    zeroize::Zeroizing::new(self.read_file(&stage, review.bytes as usize).await?);
                let expected_source = zeroize::Zeroizing::new(
                    super::read_local(local_source, review.bytes as usize).await?,
                );
                if !review.matches(&actual)
                    || !review.matches(&expected_source)
                    || local_destination(local_source).await? != local_source
                    || !super::stat_local(local_source).await?.is_some_and(|item| {
                        item.kind == super::EntryKind::File && item.size == review.bytes
                    })
                {
                    return Err(FileError::Conflict);
                }
            }
            self.transfer_step(&control, confirm_directory(session, &directory_guard))
                .await?;
            self.check_transfer(&control)?;
            publish_remote_checked(session, &stage, &destination, || {
                self.check_transfer_commit(&control)
            })
            .await?;
            if let Some(review) = &reviewed {
                let verified = self
                    .read_file(&destination, review.bytes as usize)
                    .await
                    .map(zeroize::Zeroizing::new);
                if !verified.is_ok_and(|contents| review.matches(&contents)) {
                    return Err(FileError::CommitUnconfirmed(
                        "远端已回复提交，但无法核对最终目标内容。".into(),
                    ));
                }
            }
            Ok(bytes)
        }
        .await;

        drop(output);
        let safe_cleanup = self
            .using_sftp(&connection, confirm_directory(session, &directory_guard))
            .await
            .is_ok();
        let clean = safe_cleanup
            && match session.remove_file(stage.as_str()).await {
                Ok(()) => true,
                Err(error) => is_missing(error),
            };
        transfer_result(result, clean, &stage, &control)
    }

    pub async fn download(
        &self,
        remote_source: &str,
        local_destination_path: &Path,
        control: TransferControl,
    ) -> Result<u64, FileError> {
        self.download_scoped(remote_source, local_destination_path, control, true)
            .await
    }

    pub(super) async fn download_scoped(
        &self,
        remote_source: &str,
        local_destination_path: &Path,
        control: TransferControl,
        reserve_target: bool,
    ) -> Result<u64, FileError> {
        self.download_impl(
            remote_source,
            local_destination_path,
            control,
            reserve_target,
            None,
        )
        .await
    }

    #[cfg(all(feature = "desktop", feature = "mcp"))]
    pub(super) async fn download_reviewed(
        &self,
        plan: &super::mcp_transfer::Plan,
        control: TransferControl,
    ) -> Result<u64, FileError> {
        self.download_impl(
            &plan.pair.remote,
            &plan.local_canonical,
            control,
            true,
            Some(ReviewedBytes {
                digest: plan.digest,
                bytes: plan.bytes,
            }),
        )
        .await
    }

    async fn download_impl(
        &self,
        remote_source: &str,
        local_destination_path: &Path,
        control: TransferControl,
        reserve_target: bool,
        reviewed: Option<ReviewedBytes>,
    ) -> Result<u64, FileError> {
        check_remote_path(remote_source)?;
        let destination = local_destination(local_destination_path).await?;
        if reviewed.is_some() && destination != local_destination_path {
            return Err(FileError::Conflict);
        }
        let _permit = if reserve_target {
            Some(
                self.transfer_step(
                    &control,
                    LOCAL_TARGETS.acquire(Target::Local(destination.clone())),
                )
                .await?,
            )
        } else {
            if destination != local_destination_path {
                return Err(other("本机传输目标目录已变化。"));
            }
            None
        };
        let _slot = self.acquire_transfer_slot(&control).await?;
        if local_destination(local_destination_path).await? != destination {
            return Err(FileError::Conflict);
        }
        let parent = destination
            .parent()
            .ok_or_else(|| other("请指定有效的保存目录。"))?;
        let directory_guard = self
            .transfer_step(&control, local_directory_identity(parent))
            .await?;
        let stage = parent.join(staging_name());
        match fs::symlink_metadata(&destination).await {
            Ok(_) => return Err(FileError::Conflict),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(io_error("核对本机保存目标", error)),
        }
        let connection = self.connection().await?;
        if reviewed.is_some()
            && super::remote_destination(&connection.session, remote_source).await? != remote_source
        {
            return Err(FileError::Conflict);
        }
        let mut source = self
            .transfer_step(&control, remote_input(&connection.session, remote_source))
            .await?;
        let attrs = source
            .metadata()
            .await
            .map_err(|error| remote_error("读取远端文件大小", error))?;
        let total = attrs
            .size
            .ok_or_else(|| other("SFTP 服务未提供文件大小，无法核对下载完整性。"))?;
        if let Some(review) = &reviewed
            && (review.bytes != total || !attrs.permissions.is_some_and(|mode| mode & 0o7111 == 0))
        {
            return Err(FileError::Conflict);
        }
        self.check_transfer(&control)?;
        let approved = self
            .read_reviewed_source(&mut source, reviewed.as_ref(), &control)
            .await?;
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage)
            .await
            .map_err(|error| io_error("创建本机临时下载文件", error))?;
        let result = async {
            let bytes = if let Some(approved) = &approved {
                self.copy_file(approved.as_slice(), &mut output, total, &control, None)
                    .await?
            } else {
                self.copy_file(source, &mut output, total, &control, None)
                    .await?
            };
            output
                .sync_all()
                .await
                .map_err(|error| io_error("同步本机下载文件", error))?;
            drop(output);
            self.check_transfer(&control)?;
            if let Some(review) = &reviewed {
                let actual = zeroize::Zeroizing::new(
                    super::read_local(&stage, review.bytes as usize).await?,
                );
                let current = remote_metadata(&connection.session, remote_source)
                    .await?
                    .ok_or(FileError::Conflict)?;
                let expected_source = zeroize::Zeroizing::new(
                    self.read_file(remote_source, review.bytes as usize).await?,
                );
                if !review.matches(&actual)
                    || !review.matches(&expected_source)
                    || !super::editor::same_remote_revision(&current, &attrs)
                    || super::remote_destination(&connection.session, remote_source).await?
                        != remote_source
                {
                    return Err(FileError::Conflict);
                }
            }
            if local_destination(local_destination_path).await? != destination
                || local_directory_identity(parent).await? != directory_guard
            {
                return Err(FileError::Conflict);
            }
            self.check_transfer_commit(&control)?;
            // Linking to the final name is atomic and fails if that name was created
            // after the preflight check. Do not use replace-capable fs::rename.
            fs::hard_link(&stage, &destination)
                .await
                .map_err(|error| match error.kind() {
                    ErrorKind::AlreadyExists => FileError::Conflict,
                    _ => io_error("提交下载文件", error),
                })?;
            if let Some(review) = &reviewed {
                let verified = super::read_local(&destination, review.bytes as usize)
                    .await
                    .map(zeroize::Zeroizing::new);
                if !verified.is_ok_and(|contents| review.matches(&contents)) {
                    return Err(FileError::CommitUnconfirmed(
                        "本机已提交传输，但无法核对最终目标内容。".into(),
                    ));
                }
            }
            Ok(bytes)
        }
        .await;
        let safe_cleanup = local_destination(&destination)
            .await
            .is_ok_and(|current| current == destination)
            && local_directory_identity(parent)
                .await
                .is_ok_and(|current| current == directory_guard);
        let clean = safe_cleanup
            && match fs::remove_file(&stage).await {
                Ok(()) => true,
                Err(error) => error.kind() == ErrorKind::NotFound,
            };
        transfer_result(result, clean, &stage.to_string_lossy(), &control)
    }

    pub(super) async fn transfer_step<T>(
        &self,
        control: &TransferControl,
        task: impl Future<Output = Result<T, FileError>>,
    ) -> Result<T, FileError> {
        tokio::select! {
            biased;
            _ = self.0.disconnect.cancelled() => Err(FileError::Disconnected),
            _ = control.cancel.cancelled() => Err(FileError::Cancelled),
            result = timeout(STEP_TIMEOUT, task) => result.map_err(|_| other("文件传输等待超时。"))?,
        }
    }

    async fn read_reviewed_source(
        &self,
        source: &mut (impl AsyncRead + Unpin),
        reviewed: Option<&ReviewedBytes>,
        control: &TransferControl,
    ) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, FileError> {
        let Some(review) = reviewed else {
            return Ok(None);
        };
        let stored = zeroize::Zeroizing::new(
            self.transfer_step(control, super::read_preview(source, review.bytes as usize))
                .await?,
        );
        if !review.matches(&stored) {
            return Err(FileError::Conflict);
        }
        Ok(Some(stored))
    }

    pub(super) fn check_transfer(&self, control: &TransferControl) -> Result<(), FileError> {
        if self.0.disconnect.is_cancelled() {
            Err(FileError::Disconnected)
        } else if control.cancel.is_cancelled() {
            Err(FileError::Cancelled)
        } else {
            Ok(())
        }
    }

    pub(super) fn check_transfer_commit(&self, control: &TransferControl) -> Result<(), FileError> {
        self.check_transfer(control)?;
        if control.before_commit.as_ref().is_some_and(|check| !check()) {
            return Err(FileError::Cancelled);
        }
        self.check_transfer(control)
    }

    pub(super) async fn copy_file(
        &self,
        mut source: impl AsyncRead + Unpin,
        destination: &mut (impl AsyncWrite + Unpin),
        total: u64,
        control: &TransferControl,
        mut digest: Option<&mut Sha256>,
    ) -> Result<u64, FileError> {
        let mut buffer = vec![0; TRANSFER_CHUNK];
        let mut transferred = 0u64;
        let mut last_update = Instant::now();
        send_progress(control, transferred, total);
        loop {
            let read = self
                .transfer_step(control, async {
                    source
                        .read(&mut buffer)
                        .await
                        .map_err(|error| io_error("读取源文件", error))
                })
                .await?;
            if read == 0 {
                break;
            }
            transferred = transferred
                .checked_add(read as u64)
                .ok_or_else(|| other("文件大小溢出。"))?;
            if transferred > total {
                return Err(other("传输期间源文件大小已变化，未提交目标文件。"));
            }
            if let Some(digest) = &mut digest {
                digest.update(&buffer[..read]);
            }
            self.transfer_step(control, async {
                destination
                    .write_all(&buffer[..read])
                    .await
                    .map_err(|error| io_error("写入临时文件", error))
            })
            .await?;
            if last_update.elapsed() >= PROGRESS_INTERVAL {
                send_progress(control, transferred, total);
                last_update = Instant::now();
            }
        }
        if transferred != total {
            return Err(other("传输期间源文件大小已变化，未提交目标文件。"));
        }
        self.transfer_step(control, async {
            destination
                .flush()
                .await
                .map_err(|error| io_error("刷新临时文件", error))
        })
        .await?;
        Ok(transferred)
    }
}

impl ReviewedBytes {
    fn matches(&self, bytes: &[u8]) -> bool {
        self.bytes == bytes.len() as u64 && <[u8; 32]>::from(Sha256::digest(bytes)) == self.digest
    }
}

pub(super) async fn publish_remote_checked(
    session: &SftpSession,
    stage: &str,
    destination: &str,
    mut before_commit: impl FnMut() -> Result<(), FileError>,
) -> Result<(), FileError> {
    if remote_metadata(session, destination).await?.is_some() {
        return Err(FileError::Conflict);
    }
    // Prefer OpenSSH's atomic hard link. The standard SFTP v3 rename has
    // no-overwrite semantics when the OpenSSH extension isn't available.
    before_commit()?;
    let result = match session.hardlink(stage, destination).await {
        Ok(true) => return Ok(()),
        Ok(false) => {
            before_commit()?;
            session.rename(stage, destination).await
        }
        Err(error) => Err(error),
    };
    if let Err(error) = result {
        if !confirmed_protocol_failure(&error) {
            return Err(FileError::CommitUnconfirmed(
                "未收到远端提交回执，目标可能已经写入。请刷新目录核对后再操作。".into(),
            ));
        }
        return if remote_metadata(session, destination).await?.is_some() {
            Err(FileError::Conflict)
        } else {
            Err(remote_error("提交远端上传文件", error))
        };
    }
    Ok(())
}

pub(super) fn confirmed_protocol_failure(error: &SftpError) -> bool {
    matches!(
        error,
        SftpError::Status(status)
            if !matches!(status.status_code, StatusCode::NoConnection | StatusCode::ConnectionLost)
    )
}

pub(super) fn is_missing(error: SftpError) -> bool {
    matches!(
        error,
        SftpError::Status(status)
            if status.status_code == StatusCode::NoSuchFile
    )
}

pub(super) fn staging_name() -> String {
    format!(".myshelltool-{:032x}.transfer", rand::random::<u128>())
}

pub(super) fn send_progress(control: &TransferControl, transferred: u64, total: u64) {
    if let Some(progress) = &control.progress {
        progress.send_replace(TransferProgress { transferred, total });
    }
}

fn transfer_result(
    result: Result<u64, FileError>,
    clean: bool,
    stage: &str,
    control: &TransferControl,
) -> Result<u64, FileError> {
    match (result, clean) {
        (Ok(bytes), true) => {
            send_progress(control, bytes, bytes);
            Ok(bytes)
        }
        (Err(error), true) => Err(error),
        (Err(FileError::CommitUnconfirmed(message)), false) => Err(FileError::CommitUnconfirmed(
            format!("{message} 无法确认临时文件 {stage} 已清理。"),
        )),
        (Ok(_), false) => Err(FileError::CommitUnconfirmed(format!(
            "传输已提交，但无法清理临时文件 {stage}。"
        ))),
        (Err(error), false) => Err(FileError::Other(format!(
            "{error} 无法确认临时文件 {stage} 已清理。"
        ))),
    }
}
