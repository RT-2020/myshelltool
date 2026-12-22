mod schedule;

use std::{
    fmt,
    path::{Path, PathBuf},
};

use tokio::sync::{mpsc, oneshot};

use self::schedule::{TreeFiles, target_error};
use super::{
    DirectoryListing, EntryKind, FileClient, FileError, TransferControl, create_local_dir,
    join_local_path, join_remote_path, list_local_below,
    local::{canonical_local, local_destination, path_text},
    other, remote_destination,
    remote_overwrite::{
        DirectoryIdentity, confirm_directory, directory_identity, protect_upload_target,
    },
    stat_local,
    transfer::send_progress,
};

const MAX_DEPTH: usize = 16;
const MAX_FILES: usize = 2_000;
const MAX_DIRECTORIES: usize = 2_000;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TreeSummary {
    pub files_completed: usize,
    pub files_total: usize,
    pub bytes: u64,
    pub symlinks_skipped: usize,
    pub files_skipped: usize,
    pub files_failed: usize,
    pub backups: Vec<String>,
    pub unconfirmed: Vec<String>,
}

pub enum TreeMergeDecision {
    Skip,
    SkipRemaining,
    Rename(String),
    Overwrite,
    Cancel,
}

pub enum TreeMergeRequest {
    Conflict {
        source: String,
        target: String,
        may_replace: bool,
        answer: oneshot::Sender<TreeMergeDecision>,
    },
    ConfirmReplacement {
        detail: String,
        answer: oneshot::Sender<bool>,
    },
}

#[derive(Clone)]
enum DestinationDirectory {
    Local(PathBuf, LocalDirectoryIdentity),
    Remote(DirectoryIdentity),
}

#[cfg(unix)]
pub(super) type LocalDirectoryIdentity = (u64, u64);
#[cfg(windows)]
pub(super) type LocalDirectoryIdentity = (u32, u64);

pub(super) async fn local_directory_identity(
    path: &Path,
) -> Result<LocalDirectoryIdentity, FileError> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let metadata = std::fs::symlink_metadata(&path)
            .map_err(|error| super::io_error("读取本机目录属性", error))?;
        if super::local::local_kind(&metadata) != EntryKind::Directory {
            return Err(FileError::Conflict);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            Ok((metadata.dev(), metadata.ino()))
        }
        #[cfg(windows)]
        {
            use std::os::windows::{fs::OpenOptionsExt as _, io::AsRawHandle as _};
            use windows_sys::Win32::Storage::FileSystem::{
                BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
                FILE_FLAG_OPEN_REPARSE_POINT, GetFileInformationByHandle,
            };
            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&path)
                .map_err(|error| super::io_error("打开本机目录句柄", error))?;
            let mut identity = BY_HANDLE_FILE_INFORMATION::default();
            if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut identity) } == 0 {
                return Err(super::io_error(
                    "核对本机目录身份",
                    std::io::Error::last_os_error(),
                ));
            }
            const DIRECTORY: u32 = 0x10;
            const REPARSE_POINT: u32 = 0x400;
            if identity.dwFileAttributes & (DIRECTORY | REPARSE_POINT) != DIRECTORY {
                return Err(FileError::Conflict);
            }
            Ok((
                identity.dwVolumeSerialNumber,
                (u64::from(identity.nFileIndexHigh) << 32) | u64::from(identity.nFileIndexLow),
            ))
        }
    })
    .await
    .map_err(|_| other("核对本机目录的任务已中断。"))?
}

#[derive(Debug, Eq, PartialEq)]
pub struct TreeFailure {
    pub error: FileError,
    pub summary: Box<TreeSummary>,
}

impl fmt::Display for TreeFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} 已提交 {}/{} 个文件。",
            self.error, self.summary.files_completed, self.summary.files_total,
        )
    }
}

impl std::error::Error for TreeFailure {}

#[derive(Clone, Debug)]
enum TreePath {
    Local(PathBuf),
    Remote(String),
}

impl TreePath {
    fn join(&self, name: &str) -> Result<Self, FileError> {
        match self {
            Self::Local(path) => join_local_path(path, name).map(Self::Local),
            Self::Remote(path) => join_remote_path(path, name).map(Self::Remote),
        }
    }

    fn relative(&self, parts: &[String]) -> Result<Self, FileError> {
        parts
            .iter()
            .try_fold(self.clone(), |path, name| path.join(name))
    }

    fn display_path(&self) -> Result<String, FileError> {
        match self {
            Self::Local(path) => path_text(path),
            Self::Remote(path) => Ok(path.clone()),
        }
    }
}

#[derive(Default)]
struct TreePlan {
    dirs: Vec<Vec<String>>,
    files: Vec<Vec<String>>,
    total_bytes: u64,
    symlinks: usize,
}

impl FileClient {
    pub async fn upload_tree(
        &self,
        local_source: &Path,
        remote_destination_root: &str,
        control: TransferControl,
    ) -> Result<TreeSummary, TreeFailure> {
        self.copy_tree(
            TreePath::Local(local_source.to_owned()),
            TreePath::Remote(remote_destination_root.to_owned()),
            control,
            None,
        )
        .await
    }

    pub async fn download_tree(
        &self,
        remote_source: &str,
        local_destination_root: &Path,
        control: TransferControl,
    ) -> Result<TreeSummary, TreeFailure> {
        self.copy_tree(
            TreePath::Remote(remote_source.to_owned()),
            TreePath::Local(local_destination_root.to_owned()),
            control,
            None,
        )
        .await
    }

    pub async fn merge_upload_tree(
        &self,
        local_source: &Path,
        remote_root: &str,
        control: TransferControl,
        decisions: mpsc::Sender<TreeMergeRequest>,
    ) -> Result<TreeSummary, TreeFailure> {
        self.copy_tree(
            TreePath::Local(local_source.to_owned()),
            TreePath::Remote(remote_root.to_owned()),
            control,
            Some(decisions),
        )
        .await
    }

    pub async fn merge_download_tree(
        &self,
        remote_source: &str,
        local_root: &Path,
        control: TransferControl,
        decisions: mpsc::Sender<TreeMergeRequest>,
    ) -> Result<TreeSummary, TreeFailure> {
        self.copy_tree(
            TreePath::Remote(remote_source.to_owned()),
            TreePath::Local(local_root.to_owned()),
            control,
            Some(decisions),
        )
        .await
    }

    async fn copy_tree(
        &self,
        source: TreePath,
        destination: TreePath,
        mut control: TransferControl,
        merge: Option<mpsc::Sender<TreeMergeRequest>>,
    ) -> Result<TreeSummary, TreeFailure> {
        let mut summary = TreeSummary::default();
        control.slots.get_or_insert_with(Default::default);
        let result = self
            .copy_tree_contents(source, destination, &control, &mut summary, merge.as_ref())
            .await;
        match result {
            Ok(()) => Ok(summary),
            Err(error) => Err(TreeFailure {
                error,
                summary: Box::new(summary),
            }),
        }
    }

    async fn copy_tree_contents(
        &self,
        source: TreePath,
        destination: TreePath,
        control: &TransferControl,
        summary: &mut TreeSummary,
        merge: Option<&mpsc::Sender<TreeMergeRequest>>,
    ) -> Result<(), FileError> {
        self.check_transfer(control)?;
        let source = self.directory_source(source).await?;
        let destination = match destination {
            TreePath::Local(path) => TreePath::Local(local_destination(&path).await?),
            TreePath::Remote(path) => {
                let connection = self.connection().await?;
                let resolved = self
                    .connected(remote_destination(&connection.session, &path))
                    .await?;
                if merge.is_some() && path != resolved {
                    return Err(FileError::Conflict);
                }
                TreePath::Remote(resolved)
            }
        };
        let _destination_reservation = match &destination {
            TreePath::Local(path) => {
                self.transfer_step(
                    control,
                    super::transfer_targets::LOCAL_TARGETS
                        .acquire(super::transfer_targets::Target::Local(path.clone())),
                )
                .await?
            }
            TreePath::Remote(path) => {
                self.wait_remote_target(path.clone(), &control.cancel)
                    .await?
            }
        };
        let existing = if merge.is_some() {
            Some(self.confirm_merge_root(&destination).await?)
        } else {
            None
        };
        let plan = self.plan_tree(&source, &destination, control).await?;
        summary.files_total = plan.files.len();
        summary.symlinks_skipped = plan.symlinks;
        send_progress(control, 0, plan.total_bytes);
        self.check_transfer(control)?;

        if let Some(root) = &existing {
            self.verify_merge_root(root).await?;
        } else {
            self.create_tree_dir(&destination).await?;
        }
        let mut blocked = Vec::<Vec<String>>::new();
        for relative in &plan.dirs {
            self.check_transfer(control)?;
            if blocked.iter().any(|parts| relative.starts_with(parts)) {
                continue;
            }
            self.verify_tree_parent(&destination, relative).await?;
            let path = destination.relative(relative)?;
            if let Some(root) = &existing {
                self.verify_merge_root(root).await?;
                if !self.ensure_merge_dir(&path).await? {
                    blocked.push(relative.clone());
                }
            } else {
                self.create_tree_dir(&path).await?;
            }
        }
        TreeFiles::new(
            self,
            &source,
            &destination,
            control,
            summary,
            plan.total_bytes,
        )
        .copy(&plan.files, &blocked, existing.as_ref().zip(merge))
        .await?;
        send_progress(control, summary.bytes, summary.bytes);
        Ok(())
    }

    async fn copy_new_tree_file(
        &self,
        source: &TreePath,
        destination: &TreePath,
        control: &TransferControl,
    ) -> Result<u64, FileError> {
        let control = quiet(control);
        match (source, destination) {
            (TreePath::Local(source), TreePath::Remote(destination)) => {
                self.upload_scoped(source, destination, control, false)
                    .await
            }
            (TreePath::Remote(source), TreePath::Local(destination)) => {
                self.download_scoped(source, destination, control, false)
                    .await
            }
            _ => Err(other("目录传输方向无效。")),
        }
    }

    async fn confirm_merge_root(&self, path: &TreePath) -> Result<DestinationDirectory, FileError> {
        match path {
            TreePath::Local(path) => {
                if canonical_local(path).await? != *path {
                    return Err(FileError::Conflict);
                }
                Ok(DestinationDirectory::Local(
                    path.clone(),
                    local_directory_identity(path).await?,
                ))
            }
            TreePath::Remote(path) => {
                protect_upload_target(path)?;
                if myshelltool_core::is_lossy_remote_path(path) {
                    return Err(FileError::Conflict);
                }
                let connection = self.connection().await?;
                self.using_sftp(&connection, directory_identity(&connection.session, path))
                    .await
                    .map(DestinationDirectory::Remote)
            }
        }
    }

    async fn verify_merge_root(&self, root: &DestinationDirectory) -> Result<(), FileError> {
        match root {
            DestinationDirectory::Local(path, expected) => {
                if canonical_local(path).await? != *path
                    || local_directory_identity(path).await? != *expected
                {
                    return Err(FileError::Conflict);
                }
                Ok(())
            }
            DestinationDirectory::Remote(expected) => {
                let connection = self.connection().await?;
                self.using_sftp(
                    &connection,
                    confirm_directory(&connection.session, expected),
                )
                .await
            }
        }
    }

    async fn ensure_merge_dir(&self, path: &TreePath) -> Result<bool, FileError> {
        match self.tree_kind(path).await? {
            Some(EntryKind::Directory) => {
                self.confirm_merge_root(path).await?;
                Ok(true)
            }
            Some(_) => Ok(false),
            None => match self.create_tree_dir(path).await {
                Ok(()) => Ok(true),
                Err(FileError::Conflict)
                    if self.tree_kind(path).await? == Some(EntryKind::Directory) =>
                {
                    self.confirm_merge_root(path).await?;
                    Ok(true)
                }
                Err(error) => Err(error),
            },
        }
    }

    async fn tree_kind(&self, path: &TreePath) -> Result<Option<EntryKind>, FileError> {
        let entry = match path {
            TreePath::Local(path) => stat_local(path).await?,
            TreePath::Remote(path) => self.stat(path).await?,
        };
        Ok(entry.map(|item| item.kind))
    }

    #[allow(clippy::too_many_arguments)]
    async fn merge_tree_file(
        &self,
        source: TreePath,
        initial: TreePath,
        parent: &TreePath,
        root: &DestinationDirectory,
        control: &TransferControl,
        decisions: &mpsc::Sender<TreeMergeRequest>,
        skip_remaining: &mut bool,
    ) -> Result<Option<(u64, Option<String>)>, FileError> {
        let mut destination = initial;
        loop {
            self.check_transfer(control)?;
            self.verify_merge_root(root).await?;
            self.confirm_merge_root(parent).await?;
            let mut kind = self.tree_kind(&destination).await?;
            if kind.is_none() {
                match self
                    .copy_new_tree_file(&source, &destination, control)
                    .await
                {
                    Ok(bytes) => return Ok(Some((bytes, None))),
                    Err(FileError::Conflict) => kind = self.tree_kind(&destination).await?,
                    Err(error) => return Err(target_error(&destination, error)),
                }
            }
            if *skip_remaining {
                return Ok(None);
            }
            let (answer, reply) = oneshot::channel();
            let request = TreeMergeRequest::Conflict {
                source: source.display_path()?,
                target: destination.display_path()?,
                may_replace: kind == Some(EntryKind::File),
                answer,
            };
            match wait_decision(self, control, decisions, request, reply).await? {
                TreeMergeDecision::Skip => return Ok(None),
                TreeMergeDecision::SkipRemaining => {
                    *skip_remaining = true;
                    return Ok(None);
                }
                TreeMergeDecision::Cancel => return Err(FileError::Cancelled),
                TreeMergeDecision::Rename(name) => {
                    destination = parent.join(&name)?;
                }
                TreeMergeDecision::Overwrite if kind == Some(EntryKind::File) => {
                    self.verify_merge_root(root).await?;
                    return self
                        .confirm_tree_replacement(
                            &source,
                            &destination,
                            parent,
                            root,
                            control,
                            decisions,
                        )
                        .await
                        .map_err(|error| target_error(&destination, error));
                }
                TreeMergeDecision::Overwrite => return Err(FileError::Conflict),
            }
        }
    }

    async fn confirm_tree_replacement(
        &self,
        source: &TreePath,
        destination: &TreePath,
        parent: &TreePath,
        root: &DestinationDirectory,
        control: &TransferControl,
        decisions: &mpsc::Sender<TreeMergeRequest>,
    ) -> Result<Option<(u64, Option<String>)>, FileError> {
        let source_name = source.display_path()?;
        let target_name = destination.display_path()?;
        let confirm = |bytes, hash| {
            format!(
                "来源 {source_name}\n目标 {target_name}\n当前原件 {bytes} 字节\nSHA-256 {hash}\n确认后在同一目录保留备份并覆盖这一项。取消将跳过此文件。"
            )
        };
        match (source, destination, parent) {
            (TreePath::Local(local), TreePath::Remote(remote), TreePath::Remote(parent)) => {
                let review = {
                    let _slot = self.acquire_transfer_slot(control).await?;
                    self.review_remote_upload(remote, parent, control.cancel.clone())
                        .await?
                };
                if !confirm_replacement(
                    self,
                    control,
                    decisions,
                    confirm(review.bytes(), review.sha256()),
                )
                .await?
                {
                    return Ok(None);
                }
                self.verify_merge_root(root).await?;
                let result = review.replace_scoped(local, quiet(control), false).await?;
                Ok(Some((result.bytes, Some(result.backup))))
            }
            (TreePath::Remote(remote), TreePath::Local(local), TreePath::Local(_)) => {
                let review = {
                    let _slot = self.acquire_transfer_slot(control).await?;
                    super::overwrite::transfer_local_fingerprint(local, control).await?
                };
                if !confirm_replacement(
                    self,
                    control,
                    decisions,
                    confirm(review.bytes(), review.sha256()),
                )
                .await?
                {
                    return Ok(None);
                }
                self.verify_merge_root(root).await?;
                let result = self
                    .download_overwriting_local_scoped(
                        remote,
                        local,
                        &review,
                        quiet(control),
                        false,
                    )
                    .await?;
                Ok(Some((result.bytes, Some(path_text(&result.backup)?))))
            }
            _ => Err(other("目录传输方向无效。")),
        }
    }

    async fn directory_source(&self, source: TreePath) -> Result<TreePath, FileError> {
        let entry = match &source {
            TreePath::Local(path) => stat_local(path).await?,
            TreePath::Remote(path) => self.stat(path).await?,
        };
        if entry.is_none_or(|item| item.kind != EntryKind::Directory) {
            return Err(other("源路径必须是实际目录，目录符号链接不可整传。"));
        }
        match source {
            TreePath::Local(path) => canonical_local(&path).await.map(TreePath::Local),
            TreePath::Remote(path) => self.canonicalize(&path).await.map(TreePath::Remote),
        }
    }

    async fn plan_tree(
        &self,
        source: &TreePath,
        destination: &TreePath,
        control: &TransferControl,
    ) -> Result<TreePlan, FileError> {
        let mut plan = TreePlan::default();
        let mut pending = vec![Vec::<String>::new()];
        while let Some(relative) = pending.pop() {
            self.check_transfer(control)?;
            let current = source.relative(&relative)?;
            let listed = self
                .transfer_step(control, self.list_tree_dir(source, &current))
                .await?;
            if listed.path != current.display_path()? {
                return Err(other("源目录发生变化，停止目录传输。"));
            }
            for entry in listed.entries {
                if entry.kind == EntryKind::Symlink {
                    plan.symlinks += 1;
                    continue;
                }
                let mut child = relative.clone();
                child.push(entry.name);
                source.relative(&child)?;
                destination.relative(&child)?;
                match entry.kind {
                    EntryKind::Directory => {
                        if child.len() > MAX_DEPTH || plan.dirs.len() == MAX_DIRECTORIES {
                            return Err(other("目录传输超过目录数量或深度上限。"));
                        }
                        plan.dirs.push(child.clone());
                        pending.push(child);
                    }
                    EntryKind::File => {
                        if plan.files.len() == MAX_FILES {
                            return Err(other("目录传输超过 2000 个文件的上限。"));
                        }
                        plan.total_bytes = plan
                            .total_bytes
                            .checked_add(entry.size)
                            .ok_or_else(|| other("目录文件总大小溢出。"))?;
                        plan.files.push(child);
                    }
                    _ => return Err(other("目录包含不可传输的文件类型。")),
                }
            }
        }
        Ok(plan)
    }

    async fn list_tree_dir(
        &self,
        root: &TreePath,
        path: &TreePath,
    ) -> Result<DirectoryListing, FileError> {
        match (root, path) {
            (TreePath::Local(root), TreePath::Local(path)) => list_local_below(root, path).await,
            (TreePath::Remote(root), TreePath::Remote(path)) => {
                let resolved = self.canonicalize(path).await?;
                if resolved != *path || !below_remote(root, &resolved) {
                    return Err(other("远端路径在所选目录之外或已被替换。"));
                }
                self.list(Some(path)).await
            }
            _ => Err(other("目录传输方向无效。")),
        }
    }

    async fn create_tree_dir(&self, path: &TreePath) -> Result<(), FileError> {
        match path {
            TreePath::Local(path) => create_local_dir(path).await,
            TreePath::Remote(path) => self.create_dir(path).await,
        }
    }

    async fn verify_tree_parent(
        &self,
        root: &TreePath,
        relative: &[String],
    ) -> Result<(), FileError> {
        let (_, parent) = relative
            .split_last()
            .ok_or_else(|| other("目录路径无效。"))?;
        let parent = root.relative(parent)?;
        let matches = match (&parent, root) {
            (TreePath::Local(parent), TreePath::Local(root)) => {
                let canonical = canonical_local(parent).await?;
                canonical == *parent && canonical.starts_with(root)
            }
            (TreePath::Remote(parent), TreePath::Remote(root)) => {
                let canonical = self.canonicalize(parent).await?;
                canonical == *parent && below_remote(root, &canonical)
            }
            _ => false,
        };
        if !matches {
            return Err(other("目录父路径已变化，停止写入。"));
        }
        Ok(())
    }
}

fn quiet(control: &TransferControl) -> TransferControl {
    TransferControl {
        progress: None,
        ..control.clone()
    }
}

async fn wait_decision<T>(
    client: &FileClient,
    control: &TransferControl,
    decisions: &mpsc::Sender<TreeMergeRequest>,
    request: TreeMergeRequest,
    reply: oneshot::Receiver<T>,
) -> Result<T, FileError> {
    tokio::select! { biased;
        _ = client.0.disconnect.cancelled() => Err(FileError::Disconnected),
        _ = control.cancel.cancelled() => Err(FileError::Cancelled),
        result = async {
            decisions.send(request).await.map_err(|_| FileError::Cancelled)?;
            reply.await.map_err(|_| FileError::Cancelled)
        } => result,
    }
}

async fn confirm_replacement(
    client: &FileClient,
    control: &TransferControl,
    decisions: &mpsc::Sender<TreeMergeRequest>,
    detail: String,
) -> Result<bool, FileError> {
    let (answer, reply) = oneshot::channel();
    wait_decision(
        client,
        control,
        decisions,
        TreeMergeRequest::ConfirmReplacement { detail, answer },
        reply,
    )
    .await
}

fn below_remote(root: &str, path: &str) -> bool {
    root == path
        || path
            .strip_prefix(root.trim_end_matches('/'))
            .is_some_and(|remainder| remainder.starts_with('/'))
}
