use std::{
    future::Future,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Arc,
};

use russh_sftp::protocol::FileAttributes;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::{
    fs,
    io::{AsyncRead, sink},
};
use zeroize::Zeroizing;

use crate::files::{
    EntryKind, FileClient, FileError, LocalFileVersion, RemoteUploadReview, SftpConnection,
    TransferControl,
    editor::same_remote_revision,
    io_error, join_remote_path,
    local::{file_identity, local_destination, local_input, path_text},
    mcp_transfer::Direction,
    other, remote_input, remote_metadata,
    remote_overwrite::{
        DirectoryIdentity, Fingerprint, close_remote, confirm_directory, create_private,
        directory_identity, fingerprint, protect_upload_target, sync_remote, verify_private_handle,
    },
    stat_local,
    transfer::{is_missing, publish_remote_checked, send_progress, staging_name},
    transfer_local_fingerprint,
    transfer_targets::{LOCAL_TARGETS, Target, TargetLocks},
    tree::{LocalDirectoryIdentity, local_directory_identity},
};
use crate::transport::DiagnosticClient;

use super::{Capacity, CapacityIssue, checked_local, checked_remote_target, hex};

static CAPACITY_TARGETS: TargetLocks = TargetLocks::new();

pub(crate) enum TransferRequest {
    Paths {
        direction: Direction,
        local: PathBuf,
        remote: String,
    },
    Text {
        remote: String,
        text: Zeroizing<String>,
    },
}

pub(crate) struct TransferPlan {
    client: FileClient,
    connection: Arc<SftpConnection>,
    remote: String,
    remote_parent: String,
    remote_directory: DirectoryIdentity,
    local: Option<LocalPath>,
    source: Source,
    old: Option<Existing>,
}

struct LocalPath {
    original: PathBuf,
    canonical: PathBuf,
    parent: PathBuf,
    directory: LocalDirectoryIdentity,
}

enum Source {
    Local(LocalFileVersion),
    Remote(Fingerprint),
    Text(Zeroizing<String>),
}

enum Existing {
    Local(LocalFileVersion),
    Remote(RemoteUploadReview),
}

pub(crate) enum TransferError {
    Capacity(CapacityIssue),
    File(FileError),
}

impl From<FileError> for TransferError {
    fn from(error: FileError) -> Self {
        Self::File(error)
    }
}

impl From<CapacityIssue> for TransferError {
    fn from(error: CapacityIssue) -> Self {
        Self::Capacity(error)
    }
}

pub(crate) struct StageEvent<'a> {
    pub local: bool,
    pub path: &'a str,
    pub event: &'a str,
}

#[derive(Serialize)]
pub(crate) struct TransferReceipt {
    pub bytes: u64,
    pub sha256: String,
    pub backup: Option<String>,
    pub cleanup: &'static str,
}

impl TransferPlan {
    pub(crate) async fn prepare(
        client: FileClient,
        request: TransferRequest,
        profile: &Path,
        control: &TransferControl,
    ) -> Result<Self, FileError> {
        let (remote, local, download, text) = match request {
            TransferRequest::Paths {
                direction,
                local,
                remote,
            } => (remote, Some(local), direction == Direction::Download, None),
            TransferRequest::Text { remote, text } => (remote, None, false, Some(text)),
        };
        let connection = client.connection().await?;
        let remote = checked_remote_target(&client, &connection, &remote).await?;
        let (parent, _) = remote.rsplit_once('/').ok_or(FileError::Conflict)?;
        let remote_parent = if parent.is_empty() { "/" } else { parent }.to_owned();
        let session = &connection.session;
        let remote_directory = client
            .transfer_step(control, directory_identity(session, &remote_parent))
            .await?;
        let remote_entry = client
            .transfer_step(control, remote_metadata(session, &remote))
            .await?;
        let local = if let Some(original) = local {
            let canonical = checked_local(&original, profile).await?;
            let parent = canonical.parent().ok_or(FileError::Conflict)?.to_owned();
            let directory = local_directory_identity(&parent).await?;
            Some(LocalPath {
                original,
                canonical,
                parent,
                directory,
            })
        } else {
            None
        };
        client.check_transfer_commit(control)?;
        let (source, old) = if download {
            let local = local.as_ref().ok_or(FileError::Conflict)?;
            let attrs = remote_entry.ok_or_else(|| other("远端源文件不存在。"))?;
            if !attrs.file_type().is_file() || attrs.size.is_none() || attrs.mtime.is_none() {
                return Err(other("无法核实远端普通文件的大小与版本。"));
            }
            let source =
                Source::Remote(fingerprint(&client, session, &remote, &mut sink(), control).await?);
            let old = match stat_local(&local.canonical).await? {
                Some(item) if item.kind == EntryKind::File => Some(Existing::Local(
                    transfer_local_fingerprint(&local.canonical, control).await?,
                )),
                Some(_) => return Err(FileError::Conflict),
                None => None,
            };
            (source, old)
        } else {
            protect_upload_target(&remote)?;
            let source = if let Some(text) = text {
                Source::Text(text)
            } else {
                let local = local.as_ref().ok_or(FileError::Conflict)?;
                Source::Local(transfer_local_fingerprint(&local.canonical, control).await?)
            };
            let old = match remote_entry {
                Some(attrs) if attrs.file_type().is_file() => Some(Existing::Remote(
                    client
                        .review_remote_upload(&remote, &remote_parent, control.cancel.clone())
                        .await?,
                )),
                Some(_) => return Err(FileError::Conflict),
                None => None,
            };
            (source, old)
        };
        let plan = Self {
            client,
            connection,
            remote,
            remote_parent,
            remote_directory,
            local,
            source,
            old,
        };
        plan.confirm_locations(control).await?;
        Ok(plan)
    }

    pub(crate) fn destination(&self) -> Result<(bool, String), FileError> {
        if self.download()
            && let Some(local) = &self.local
        {
            Ok((true, path_text(&local.canonical)?))
        } else {
            Ok((false, self.remote.clone()))
        }
    }

    pub(crate) fn source_path(&self) -> Option<&str> {
        match &self.source {
            Source::Remote(_) => Some(&self.remote),
            Source::Local(_) => self.local.as_ref()?.canonical.to_str(),
            Source::Text(_) => None,
        }
    }

    pub(crate) fn remote_path(&self) -> &str {
        &self.remote
    }

    pub(crate) fn overwrite(&self) -> Option<(u64, String)> {
        match self.old.as_ref()? {
            Existing::Remote(review) => Some((review.bytes(), review.sha256())),
            Existing::Local(review) => Some((review.bytes(), review.sha256())),
        }
    }

    pub(crate) fn bytes(&self) -> u64 {
        match &self.source {
            Source::Local(version) => version.bytes(),
            Source::Remote(version) => version.bytes,
            Source::Text(text) => text.len() as u64,
        }
    }

    pub(crate) fn sha256(&self) -> String {
        hex(self.digest())
    }

    fn digest(&self) -> [u8; 32] {
        match &self.source {
            Source::Local(version) => version.digest(),
            Source::Remote(version) => version.sha256,
            Source::Text(text) => Sha256::digest(text.as_bytes()).into(),
        }
    }

    fn download(&self) -> bool {
        matches!(self.source, Source::Remote(_))
    }

    async fn confirm_locations(&self, control: &TransferControl) -> Result<(), FileError> {
        self.client.check_transfer_commit(control)?;
        self.client
            .transfer_step(
                control,
                confirm_directory(&self.connection.session, &self.remote_directory),
            )
            .await?;
        if let Some(local) = &self.local {
            if local_destination(&local.original).await? != local.canonical
                || local_directory_identity(&local.parent).await? != local.directory
            {
                return Err(FileError::Conflict);
            }
        }
        Ok(())
    }

    pub(crate) async fn preflight(
        &self,
        control: &TransferControl,
        diagnostic: impl AsyncFnOnce() -> Option<DiagnosticClient>,
    ) -> Result<(), TransferError> {
        self.confirm_locations(control).await?;
        let (side, capacity, backup) = if self.download() {
            let local = self.local.as_ref().ok_or(FileError::Conflict)?;
            let backup = match &self.old {
                Some(Existing::Local(review)) => Some(review.bytes()),
                _ => None,
            };
            ("local", Capacity::local(&local.parent).await?, backup)
        } else {
            let backup = match &self.old {
                Some(Existing::Remote(review)) => Some(review.bytes()),
                _ => None,
            };
            (
                "remote",
                Capacity::remote_for(
                    &self.client,
                    &self.connection,
                    &self.remote_parent,
                    &self.remote_directory,
                    control,
                    diagnostic,
                )
                .await?,
                backup,
            )
        };
        capacity.verify(side, self.bytes(), backup)?;
        self.confirm_locations(control).await?;
        Ok(())
    }

    pub(crate) async fn execute<F: Future<Output = Result<(), FileError>> + Send>(
        &self,
        control: TransferControl,
        diagnostic: impl AsyncFnOnce() -> Option<DiagnosticClient>,
        check_path: impl Fn() -> F + Send + Sync,
        record: impl Fn(StageEvent<'_>) -> Result<(), FileError>,
    ) -> Result<TransferReceipt, TransferError> {
        let client = &self.client;
        let cancel = &control.cancel;
        // Capacity reservations serialize per verified SSH host and across local
        // targets, including mount aliases without a reliable volume identity.
        let (capacity_target, destination) = if self.download() {
            let local = self.local.as_ref().ok_or(FileError::Conflict)?;
            (
                Target::Local(PathBuf::new()),
                LOCAL_TARGETS.acquire(Target::Local(local.canonical.clone())),
            )
        } else {
            (
                client.remote_target("/".to_owned()),
                super::super::transfer_targets::REMOTE_TARGETS
                    .acquire(client.remote_target(self.remote.clone())),
            )
        };
        let _destination = client.wait_transfer_target(destination, cancel).await?;
        let _capacity = client
            .wait_transfer_target(CAPACITY_TARGETS.acquire(capacity_target), cancel)
            .await?;
        let _slot = client.acquire_transfer_slot(&control).await?;
        check_path().await?;
        self.preflight(&control, diagnostic).await?;
        self.confirm_source(&control).await?;
        let result = match &self.source {
            Source::Local(_) => {
                self.upload(
                    local_input(&self.local.as_ref().ok_or(FileError::Conflict)?.canonical).await?,
                    &control,
                    &check_path,
                    &record,
                )
                .await
            }
            Source::Text(text) => {
                self.upload(text.as_bytes(), &control, &check_path, &record)
                    .await
            }
            Source::Remote(source) => {
                self.download_to_local(source, &control, &check_path, &record)
                    .await
            }
        }?;
        Ok(result)
    }

    async fn confirm_source(&self, control: &TransferControl) -> Result<(), FileError> {
        self.confirm_locations(control).await?;
        let quiet = TransferControl {
            cancel: control.cancel.clone(),
            ..Default::default()
        };
        match &self.source {
            Source::Local(expected) => {
                let local = self.local.as_ref().ok_or(FileError::Conflict)?;
                if transfer_local_fingerprint(&local.canonical, &quiet).await? != *expected {
                    return Err(FileError::Conflict);
                }
            }
            Source::Remote(expected) => {
                let actual = fingerprint(
                    &self.client,
                    &self.connection.session,
                    &self.remote,
                    &mut sink(),
                    &quiet,
                )
                .await?;
                if !actual.matches(expected) {
                    return Err(FileError::Conflict);
                }
            }
            Source::Text(_) => {}
        }
        self.confirm_locations(control).await
    }

    async fn upload<R: AsyncRead + Unpin, F: Future<Output = Result<(), FileError>> + Send>(
        &self,
        input: R,
        control: &TransferControl,
        check_path: &(impl Fn() -> F + Send + Sync),
        record: &impl Fn(StageEvent<'_>) -> Result<(), FileError>,
    ) -> Result<TransferReceipt, FileError> {
        let client = &self.client;
        let quiet = TransferControl {
            cancel: control.cancel.clone(),
            ..Default::default()
        };
        let bytes = self.bytes();
        let expected = self.digest();
        let record = |path: &str, event: &str| {
            record(StageEvent {
                local: false,
                path,
                event,
            })
        };
        if let Some(Existing::Remote(review)) = &self.old {
            let result = review
                .replace_from(
                    control_without_slot(control),
                    false,
                    async || Ok((input, bytes)),
                    async |digest| {
                        if digest != expected {
                            return Err(FileError::Conflict);
                        }
                        self.confirm_source(control).await?;
                        check_path().await
                    },
                    record,
                )
                .await?;
            return Ok(self.receipt(Some(result.backup), true));
        }
        let session = &self.connection.session;
        if client
            .transfer_step(control, remote_metadata(session, &self.remote))
            .await?
            .is_some()
        {
            return Err(FileError::Conflict);
        }
        let stage = join_remote_path(&self.remote_parent, &staging_name())?;
        record(&stage, "intent")?;
        client.check_transfer_commit(control)?;
        let mut output = match create_private(session, &stage).await {
            Ok(output) => output,
            Err(error) => {
                let _ = record(&stage, "pending");
                return Err(error);
            }
        };
        let mut owned = None;
        let mut owned_digest = None;
        let mut stage_matches_handle = true;
        let result = async {
            record(&stage, "created")?;
            verify_private_handle(client, control, &output).await?;
            let mut digest = Sha256::new();
            client
                .copy_file(input, &mut output, bytes, control, Some(&mut digest))
                .await?;
            let actual: [u8; 32] = digest.finalize().into();
            owned_digest = Some(actual);
            if actual != expected {
                return Err(FileError::Conflict);
            }
            sync_remote(client, control, &output).await?;
            owned = Some(stage_attributes(&output).await?);
            close_remote(client, control, &mut output).await?;
            let stage_version = fingerprint(client, session, &stage, &mut sink(), &quiet).await?;
            if stage_version.bytes != bytes
                || stage_version.sha256 != expected
                || !same_remote_revision(
                    owned.as_ref().ok_or(FileError::Conflict)?,
                    &stage_version.attrs,
                )
            {
                stage_matches_handle = false;
                return Err(FileError::Conflict);
            }
            self.confirm_source(control).await?;
            check_path().await?;
            publish_remote_checked(session, &stage, &self.remote, || {
                client.check_transfer_commit(control)
            })
            .await?;
            let actual = fingerprint(
                client,
                session,
                &self.remote,
                &mut sink(),
                &TransferControl::default(),
            )
            .await;
            if !actual.is_ok_and(|actual| stage_version.matches(&actual)) {
                return Err(FileError::CommitUnconfirmed(
                    "远端服务回复提交成功，但最终内容未通过核验。".into(),
                ));
            }
            Ok(())
        }
        .await;
        if owned.is_none() && stage_matches_handle {
            owned = stage_attributes(&output).await.ok();
        }
        if owned.as_ref().is_some_and(|attrs| attrs.size == Some(0)) {
            owned_digest = Some(Sha256::digest([]).into());
        }
        drop(output);
        let cleaned = if !stage_matches_handle
            || matches!(result, Err(FileError::CommitUnconfirmed(_)))
            || client
                .check_transfer_commit(&TransferControl {
                    before_commit: control.before_commit.clone(),
                    ..Default::default()
                })
                .is_err()
        {
            false
        } else {
            client
                .connected(async {
                    confirm_directory(session, &self.remote_directory).await?;
                    match remote_metadata(session, &stage).await? {
                        None => Ok(true),
                        Some(visible)
                            if owned
                                .as_ref()
                                .is_some_and(|initial| same_remote_revision(initial, &visible)) =>
                        {
                            let Some(digest) = owned_digest else {
                                return Ok(false);
                            };
                            let cleaned = fingerprint(
                                client,
                                session,
                                &stage,
                                &mut sink(),
                                &TransferControl::default(),
                            )
                            .await?;
                            if !same_remote_revision(&visible, &cleaned.attrs)
                                || digest != cleaned.sha256
                                || control.before_commit.as_ref().is_some_and(|check| !check())
                            {
                                return Ok(false);
                            }
                            Ok(match session.remove_file(stage.as_str()).await {
                                Ok(()) => true,
                                Err(error) => is_missing(error),
                            })
                        }
                        _ => Ok(false),
                    }
                })
                .await
                .unwrap_or(false)
        };
        let recorded = record(&stage, if cleaned { "cleaned" } else { "pending" }).is_ok();
        result?;
        send_progress(control, bytes, bytes);
        Ok(self.receipt(None, cleaned && recorded))
    }

    async fn download_to_local<F: Future<Output = Result<(), FileError>> + Send>(
        &self,
        expected: &Fingerprint,
        control: &TransferControl,
        check_path: &(impl Fn() -> F + Send + Sync),
        record: &impl Fn(StageEvent<'_>) -> Result<(), FileError>,
    ) -> Result<TransferReceipt, FileError> {
        let client = &self.client;
        let local = self.local.as_ref().ok_or(FileError::Conflict)?;
        let session = &self.connection.session;
        let mut input = client
            .transfer_step(control, remote_input(session, &self.remote))
            .await?;
        if !same_remote_revision(&expected.attrs, &stage_attributes(&input).await?) {
            return Err(FileError::Conflict);
        }
        let stage = local.parent.join(staging_name());
        let record = |path: &Path, event: &str| {
            let path = path_text(path)?;
            record(StageEvent {
                local: true,
                path: &path,
                event,
            })
        };
        record(&stage, "intent")?;
        client.check_transfer_commit(control)?;
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage)
            .await
            .map_err(|error| io_error("创建本机独占临时文件", error))?;
        let quiet = TransferControl {
            cancel: control.cancel.clone(),
            ..Default::default()
        };
        let mut identity = None;
        let result = async {
            identity = Some(file_identity(&output).await?);
            record(&stage, "created")?;
            let mut digest = Sha256::new();
            client
                .copy_file(
                    &mut input,
                    &mut output,
                    expected.bytes,
                    control,
                    Some(&mut digest),
                )
                .await?;
            if <[u8; 32]>::from(digest.finalize()) != expected.sha256 {
                return Err(FileError::Conflict);
            }
            output
                .sync_all()
                .await
                .map_err(|error| io_error("同步本机临时文件", error))?;
            drop(output);
            close_remote(client, control, &mut input).await?;
            let staged = transfer_local_fingerprint(&stage, &quiet).await?;
            if staged.bytes() != expected.bytes
                || staged.digest() != expected.sha256
                || path_identity(&stage).await.ok() != identity
            {
                return Err(FileError::Conflict);
            }
            let confirm = async || {
                self.confirm_source(control).await?;
                if transfer_local_fingerprint(&stage, &quiet).await? != staged
                    || path_identity(&stage).await.ok() != identity
                {
                    return Err(FileError::Conflict);
                }
                check_path().await
            };
            let backup = if let Some(Existing::Local(review)) = &self.old {
                let backup = client
                    .replace_local_stage(&local.canonical, review, &stage, control, record, confirm)
                    .await?;
                Some(path_text(&backup)?)
            } else {
                confirm().await?;
                client.check_transfer_commit(control)?;
                fs::hard_link(&stage, &local.canonical)
                    .await
                    .map_err(|error| match error.kind() {
                        ErrorKind::AlreadyExists => FileError::Conflict,
                        _ => io_error("提交本机下载文件", error),
                    })?;
                None
            };
            let final_version =
                transfer_local_fingerprint(&local.canonical, &TransferControl::default()).await;
            if !final_version.is_ok_and(|version| {
                version.bytes() == expected.bytes && version.digest() == expected.sha256
            }) {
                return Err(FileError::CommitUnconfirmed(
                    "本机提交已返回成功，但最终内容未通过核验。".into(),
                ));
            }
            Ok(backup)
        }
        .await;
        let cleaned = !matches!(result, Err(FileError::CommitUnconfirmed(_)))
            && client
                .check_transfer_commit(&TransferControl {
                    before_commit: control.before_commit.clone(),
                    ..Default::default()
                })
                .is_ok()
            && local_directory_identity(&local.parent)
                .await
                .is_ok_and(|actual| actual == local.directory)
            && match fs::symlink_metadata(&stage).await {
                Err(error) if error.kind() == ErrorKind::NotFound => true,
                Ok(_) if identity.is_some() && path_identity(&stage).await.ok() == identity => {
                    fs::remove_file(&stage).await.is_ok()
                }
                _ => false,
            };
        let recorded = record(&stage, if cleaned { "cleaned" } else { "pending" }).is_ok();
        let backup = result?;
        send_progress(control, expected.bytes, expected.bytes);
        Ok(self.receipt(backup, cleaned && recorded))
    }

    fn receipt(&self, backup: Option<String>, cleanup: bool) -> TransferReceipt {
        TransferReceipt {
            bytes: self.bytes(),
            sha256: self.sha256(),
            backup,
            cleanup: if cleanup { "cleaned" } else { "pending" },
        }
    }
}

fn control_without_slot(control: &TransferControl) -> TransferControl {
    TransferControl {
        slots: None,
        on_start: None,
        ..control.clone()
    }
}

async fn stage_attributes(
    file: &russh_sftp::client::fs::File,
) -> Result<FileAttributes, FileError> {
    file.metadata()
        .await
        .map_err(|_| other("无法复核远端文件句柄。"))
}

pub(crate) async fn path_identity(path: &Path) -> Result<(u64, u64), FileError> {
    file_identity(&local_input(path).await?).await
}
