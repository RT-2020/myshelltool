use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::component::{
    WindowExt,
    button::ButtonVariants,
    input::{Input, InputState},
};
use gpui_kit::{
    App, AppContext, Context, ParentElement, PathPromptOptions, PromptButton, PromptLevel, Styled,
    Window, div, px,
};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::{
    dialog_style::{dialog_body, dialog_footer, dialog_path, workbench_dialog},
    files::{
        EntryKind, FileClient, FileEntry, FileError, LocalFileVersion, MAX_TRANSFER_FILES,
        RemoteTransferFingerprint, RemoteUploadReview, TransferControl, TransferProgress,
        TreeMergeDecision, TreeMergeRequest, TreeSummary, join_local_path, join_remote_path,
        local_file_version, stat_local, transfer_local_fingerprint,
    },
    theme::{WorkspaceTheme, pointer_button},
};

use super::{FilePanel, remote_parent};

#[cfg(feature = "mcp")]
use crate::{files::mcp_transfer as scoped_transfer, mcp::transfers as mcp_transfer};

const MAX_TRANSFERS: usize = 128;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(80);
const RETRY_FINGERPRINT_LIMIT: u64 = 8 * 1024 * 1024;

#[derive(Clone, PartialEq, Eq)]
pub struct DropTarget {
    connection: u64,
    listing: u64,
    path: String,
}

pub(super) struct LocalUploadDrag {
    owner: gpui_kit::EntityId,
    local_generation: u64,
    remote: DropTarget,
    pub paths: Vec<PathBuf>,
}

#[derive(Clone)]
pub(super) struct RemoteDownloadDrag {
    owner: gpui_kit::EntityId,
    remote: DropTarget,
    local_generation: u64,
    directory: PathBuf,
    pub(super) entries: Vec<FileEntry>,
}

pub(super) struct RemoteDownloadDragPreview(pub usize);

impl gpui_kit::Render for RemoteDownloadDragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui_kit::IntoElement {
        let theme = crate::theme::WorkspaceTheme::read(cx);
        div()
            .px(px(8.))
            .py(px(4.))
            .bg(theme.panel)
            .text_color(theme.accent)
            .child(format!("下载 {} 项", self.0))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransferOverview {
    pub pending: usize,
    pub running: usize,
    pub attention: usize,
    pub finished: usize,
}

#[derive(Default)]
pub(super) struct DownloadNotices {
    issued_batches: BTreeSet<usize>,
    recent: VecDeque<DownloadNotice>,
    last: u64,
}

#[derive(Clone)]
pub struct DownloadNotice {
    pub transfer_id: Option<usize>,
    pub sequence: u64,
    pub count: usize,
    reveal: Option<DownloadReveal>,
}

impl DownloadNotice {
    pub fn can_reveal(&self) -> bool {
        self.reveal.is_some()
    }

    pub fn reveal_version(&self) -> Option<LocalFileVersion> {
        self.reveal.as_ref().map(|reveal| reveal.version.clone())
    }
}

#[derive(Clone)]
struct DownloadReveal {
    transfer_id: usize,
    path: PathBuf,
    version: LocalFileVersion,
}

impl DownloadNotices {
    fn settle(&mut self, batches: BTreeMap<usize, (bool, usize, Option<DownloadReveal>)>) {
        self.issued_batches
            .retain(|batch| batches.contains_key(batch));
        for (batch, (pending, count, reveal)) in batches {
            if pending || count == 0 || !self.issued_batches.insert(batch) {
                continue;
            }
            let Some(seq) = self.last.checked_add(1) else {
                return;
            };
            self.last = seq;
            if self.recent.len() == MAX_TRANSFERS {
                self.recent.pop_front();
            }
            self.recent.push_back(DownloadNotice {
                transfer_id: reveal.as_ref().map(|item| item.transfer_id),
                sequence: seq,
                count,
                reveal: (count == 1).then_some(reveal).flatten(),
            });
        }
    }
}

impl TransferOverview {
    pub fn total(self) -> usize {
        self.pending + self.running + self.attention + self.finished
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct TransferRate {
    previous: Option<(Instant, u64)>,
    pub bytes_per_second: Option<u64>,
}

impl TransferRate {
    fn observe(&mut self, now: Instant, progress: TransferProgress) {
        let Some((previous, bytes)) = self.previous else {
            self.previous = Some((now, progress.transferred));
            return;
        };
        if progress.transferred <= bytes {
            return;
        }
        let elapsed = now.saturating_duration_since(previous);
        if elapsed.as_millis() < 100 {
            return;
        }
        let measured = (u128::from(progress.transferred - bytes) * 1000 / elapsed.as_millis())
            .min(u128::from(u64::MAX)) as u64;
        self.bytes_per_second = Some(self.bytes_per_second.map_or(measured, |last| {
            ((u128::from(last) + u128::from(measured)) / 2) as u64
        }));
        self.previous = Some((now, progress.transferred));
    }

    pub fn estimate_remaining(
        &self,
        progress: TransferProgress,
        now: Instant,
    ) -> Option<(u64, u64)> {
        let (observed, _) = self.previous?;
        let rate = self.bytes_per_second.filter(|rate| *rate > 0)?;
        if now.saturating_duration_since(observed) > Duration::from_secs(3)
            || progress.transferred >= progress.total
        {
            return None;
        }
        Some((rate, (progress.total - progress.transferred).div_ceil(rate)))
    }
}

#[derive(Clone, Copy)]
pub struct InitialDropTarget {
    connection: u64,
    listing: u64,
}

pub enum InitialDropState {
    Waiting,
    Ready(DropTarget),
}

#[derive(Clone)]
pub(super) enum TransferPaths {
    Upload {
        local: PathBuf,
        remote: String,
        tree: bool,
    },
    ReplaceUpload {
        local: PathBuf,
        remote: String,
        review: Arc<RemoteUploadReview>,
        directory_scope: CancellationToken,
    },
    Download {
        remote: String,
        local: PathBuf,
        tree: bool,
    },
    ReplaceDownload {
        remote: String,
        local: PathBuf,
        expected: Arc<LocalFileVersion>,
    },
    MergeTree {
        tree: Box<TransferPaths>,
        directory_scope: CancellationToken,
    },
    #[cfg(feature = "mcp")]
    Mcp {
        plan: Arc<scoped_transfer::Plan>,
        job: Arc<mcp_transfer::Job>,
    },
}

pub(super) enum TransferBackup {
    Local(PathBuf),
    Remote(String),
}

impl TransferBackup {
    pub fn display(&self) -> String {
        match self {
            Self::Local(path) => path.to_string_lossy().into_owned(),
            Self::Remote(path) => path.clone(),
        }
    }
}

type TransferResult = Result<
    (u64, Option<TreeSummary>, Option<TransferBackup>),
    (FileError, Option<Box<TreeSummary>>),
>;

enum RetrySource {
    Local(LocalFileVersion),
    Remote(RemoteTransferFingerprint),
}

impl RetrySource {
    fn matches(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Local(a), Self::Local(b)) => a == b,
            (Self::Remote(a), Self::Remote(b)) => a.matches(b),
            _ => false,
        }
    }
}

impl TransferPaths {
    fn unapproved_replacement(&self) -> Option<Self> {
        match self {
            Self::ReplaceUpload { local, remote, .. } => Some(Self::Upload {
                local: local.clone(),
                remote: remote.clone(),
                tree: false,
            }),
            Self::ReplaceDownload { local, remote, .. } => Some(Self::Download {
                local: local.clone(),
                remote: remote.clone(),
                tree: false,
            }),
            _ => None,
        }
    }

    fn is_tree(&self) -> bool {
        matches!(
            self,
            Self::Upload { tree: true, .. }
                | Self::Download { tree: true, .. }
                | Self::MergeTree { .. }
        )
    }

    fn probes_source_for_retry(&self) -> bool {
        matches!(
            self,
            Self::Upload { tree: false, .. }
                | Self::Download { tree: false, .. }
                | Self::ReplaceUpload { .. }
                | Self::ReplaceDownload { .. }
        )
    }

    async fn retry_source(
        &self,
        client: &FileClient,
        control: &TransferControl,
    ) -> Result<Option<RetrySource>, FileError> {
        match self {
            Self::Upload {
                local, tree: false, ..
            }
            | Self::ReplaceUpload { local, .. } => {
                if !stat_local(local).await?.is_some_and(|file| {
                    file.kind == EntryKind::File && file.size <= RETRY_FINGERPRINT_LIMIT
                }) {
                    return Ok(None);
                }
                transfer_local_fingerprint(local, control)
                    .await
                    .map(|snapshot| Some(RetrySource::Local(snapshot)))
            }
            Self::Download {
                remote,
                tree: false,
                ..
            }
            | Self::ReplaceDownload { remote, .. } => {
                if !client.stat(remote).await?.is_some_and(|file| {
                    file.kind == EntryKind::File && file.size <= RETRY_FINGERPRINT_LIMIT
                }) {
                    return Ok(None);
                }
                client
                    .transfer_remote_fingerprint(remote, control)
                    .await
                    .map(|snapshot| Some(RetrySource::Remote(snapshot)))
            }
            _ => Ok(None),
        }
    }
    fn overlaps_target(&self, other: &Self) -> bool {
        use crate::files::transfer_targets::{local_targets_overlap, remote_targets_overlap};
        match (self, other) {
            #[cfg(feature = "mcp")]
            (Self::Mcp { plan, .. }, other) => Self::mcp_base(plan).overlaps_target(other),
            #[cfg(feature = "mcp")]
            (other, Self::Mcp { plan, .. }) => other.overlaps_target(&Self::mcp_base(plan)),
            (Self::MergeTree { tree, .. }, other) => tree.overlaps_target(other),
            (other, Self::MergeTree { tree, .. }) => other.overlaps_target(tree),
            (
                Self::Upload { remote: a, .. } | Self::ReplaceUpload { remote: a, .. },
                Self::Upload { remote: b, .. } | Self::ReplaceUpload { remote: b, .. },
            ) => remote_targets_overlap(a, b),
            (
                Self::Download { local: a, .. } | Self::ReplaceDownload { local: a, .. },
                Self::Download { local: b, .. } | Self::ReplaceDownload { local: b, .. },
            ) => local_targets_overlap(a, b),
            _ => false,
        }
    }

    #[cfg(feature = "mcp")]
    fn mcp_base(plan: &scoped_transfer::Plan) -> Self {
        let local = plan.pair.local.clone();
        let remote = plan.pair.remote.clone();
        match plan.pair.direction {
            scoped_transfer::Direction::Upload => Self::Upload {
                local,
                remote,
                tree: false,
            },
            scoped_transfer::Direction::Download => Self::Download {
                local,
                remote,
                tree: false,
            },
        }
    }

    fn upload(local: PathBuf, directory: &str, tree: bool) -> Result<Self, FileError> {
        let name = local
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(|| FileError::Other("文件名无法转换为 SFTP 路径。".into()))?;
        let remote = join_remote_path(directory, name)?;
        Ok(Self::Upload {
            local,
            remote,
            tree,
        })
    }

    pub fn direction(&self) -> &'static str {
        match self {
            Self::Upload { .. } | Self::ReplaceUpload { .. } => "上传",
            Self::Download { .. } | Self::ReplaceDownload { .. } => "下载",
            Self::MergeTree { tree, .. } => tree.direction(),
            #[cfg(feature = "mcp")]
            Self::Mcp { plan, .. } => match plan.pair.direction {
                scoped_transfer::Direction::Upload => "上传",
                scoped_transfer::Direction::Download => "下载",
            },
        }
    }

    fn target_name(&self) -> Option<&str> {
        match self {
            Self::Upload { remote, .. } | Self::ReplaceUpload { remote, .. } => {
                remote.rsplit('/').next()
            }
            Self::Download { local, .. } | Self::ReplaceDownload { local, .. } => {
                local.file_name()?.to_str()
            }
            Self::MergeTree { tree, .. } => tree.target_name(),
            #[cfg(feature = "mcp")]
            Self::Mcp { plan, .. } => Some(plan.pair.name()),
        }
    }

    fn target_display(&self) -> String {
        match self {
            Self::Upload { remote, .. } | Self::ReplaceUpload { remote, .. } => remote.clone(),
            Self::Download { local, .. } | Self::ReplaceDownload { local, .. } => {
                local.display().to_string()
            }
            Self::MergeTree { tree, .. } => tree.target_display(),
            #[cfg(feature = "mcp")]
            Self::Mcp { plan, .. } => Self::mcp_base(plan).target_display(),
        }
    }

    fn change_name(&self, name: &str) -> Result<Self, FileError> {
        if self.target_name() == Some(name) {
            return Err(FileError::Conflict);
        }
        match self {
            Self::Upload {
                local,
                remote,
                tree,
            } => {
                let parent = remote_parent(remote)
                    .ok_or_else(|| FileError::Other("远程目标路径无效。".into()))?;
                Ok(Self::Upload {
                    local: local.clone(),
                    remote: join_remote_path(parent, name)?,
                    tree: *tree,
                })
            }
            Self::ReplaceUpload { local, remote, .. } => Self::Upload {
                local: local.clone(),
                remote: remote.clone(),
                tree: false,
            }
            .change_name(name),
            Self::MergeTree { tree, .. } => tree.change_name(name),
            #[cfg(feature = "mcp")]
            Self::Mcp { .. } => Err(FileError::Conflict),
            Self::Download {
                local,
                remote,
                tree,
            } => {
                let parent = local
                    .parent()
                    .ok_or_else(|| FileError::Other("本机目标路径无效。".into()))?;
                Ok(Self::Download {
                    local: join_local_path(parent, name)?,
                    remote: remote.clone(),
                    tree: *tree,
                })
            }
            Self::ReplaceDownload { local, remote, .. } => {
                let parent = local
                    .parent()
                    .ok_or_else(|| FileError::Other("本机目标路径无效。".into()))?;
                Ok(Self::Download {
                    remote: remote.clone(),
                    local: join_local_path(parent, name)?,
                    tree: false,
                })
            }
        }
    }

    async fn transfer(
        &self,
        client: &FileClient,
        control: TransferControl,
        merge: mpsc::Sender<TreeMergeRequest>,
    ) -> TransferResult {
        let result = match self {
            #[cfg(feature = "mcp")]
            Self::Mcp { plan, job } => {
                let result = plan.execute(control).await;
                let state = match &result {
                    Ok(bytes) if *bytes == plan.bytes => mcp_transfer::State::Complete {
                        bytes: *bytes,
                        sha256: plan.sha256(),
                    },
                    Ok(_) | Err(FileError::CommitUnconfirmed(_)) => {
                        mcp_transfer::State::Unconfirmed
                    }
                    Err(FileError::Cancelled) => mcp_transfer::State::Cancelled,
                    Err(FileError::Conflict) => mcp_transfer::State::Conflict,
                    Err(_) => mcp_transfer::State::Failed,
                };
                job.finish(state);
                return result
                    .map(|bytes| (bytes, None, None))
                    .map_err(|error| (error, None));
            }
            Self::Upload {
                local,
                remote,
                tree: false,
            } => {
                return client
                    .upload(local, remote, control)
                    .await
                    .map(|bytes| (bytes, None, None))
                    .map_err(|error| (error, None));
            }
            Self::ReplaceUpload { local, review, .. } => {
                return review
                    .replace(local, control)
                    .await
                    .map(|result| {
                        (
                            result.bytes,
                            None,
                            Some(TransferBackup::Remote(result.backup)),
                        )
                    })
                    .map_err(|error| (error, None));
            }
            Self::Download {
                remote,
                local,
                tree: false,
            } => {
                return client
                    .download(remote, local, control)
                    .await
                    .map(|bytes| (bytes, None, None))
                    .map_err(|error| (error, None));
            }
            Self::Upload {
                local,
                remote,
                tree: true,
            } => client.upload_tree(local, remote, control).await,
            Self::Download {
                remote,
                local,
                tree: true,
            } => client.download_tree(remote, local, control).await,
            Self::ReplaceDownload {
                remote,
                local,
                expected,
            } => {
                return client
                    .download_overwriting_local(remote, local, expected, control)
                    .await
                    .map(|result| {
                        (
                            result.bytes,
                            None,
                            Some(TransferBackup::Local(result.backup)),
                        )
                    })
                    .map_err(|error| (error, None));
            }
            Self::MergeTree { tree, .. } => match tree.as_ref() {
                Self::Upload {
                    local,
                    remote,
                    tree: true,
                } => {
                    client
                        .merge_upload_tree(local, remote, control, merge)
                        .await
                }
                Self::Download {
                    local,
                    remote,
                    tree: true,
                } => {
                    client
                        .merge_download_tree(remote, local, control, merge)
                        .await
                }
                _ => return Err((FileError::Other("目录合并的来源无效。".into()), None)),
            },
        };
        result
            .map(|summary| (summary.bytes, Some(summary), None))
            .map_err(|failure| (failure.error, Some(failure.summary)))
    }
}

pub(super) enum TransferState {
    Pending,
    WaitingForSlot(CancellationToken),
    Running(CancellationToken),
    Finished,
    Cancelled,
    Skipped,
    Conflict,
    NeedsVerification(String),
    Failed(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum QueueFilter {
    #[default]
    All,
    Running,
    Waiting,
    Finished,
    Failed,
    NeedsReview,
}

impl QueueFilter {
    pub const ALL: [Self; 6] = [
        Self::All,
        Self::Running,
        Self::Waiting,
        Self::Finished,
        Self::Failed,
        Self::NeedsReview,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Running => "传输中",
            Self::Waiting => "等待",
            Self::Finished => "已结束",
            Self::Failed => "失败",
            Self::NeedsReview => "待核对",
        }
    }

    pub fn accepts(self, state: &TransferState) -> bool {
        self == Self::All || self == state.group()
    }

    pub fn count(self, records: &[Transfer]) -> usize {
        records
            .iter()
            .filter(|record| self.accepts(&record.state))
            .count()
    }
}

impl TransferState {
    fn group(&self) -> QueueFilter {
        match self {
            Self::Pending | Self::WaitingForSlot(_) => QueueFilter::Waiting,
            Self::Running(_) => QueueFilter::Running,
            Self::Finished | Self::Cancelled | Self::Skipped => QueueFilter::Finished,
            Self::Failed(_) => QueueFilter::Failed,
            Self::Conflict | Self::NeedsVerification(_) => QueueFilter::NeedsReview,
        }
    }
    pub fn active(&self) -> bool {
        matches!(
            self,
            Self::Pending | Self::WaitingForSlot(_) | Self::Running(_)
        )
    }

    pub(super) fn worker_cancel(&self) -> Option<&CancellationToken> {
        match self {
            Self::WaitingForSlot(cancel) | Self::Running(cancel) => Some(cancel),
            _ => None,
        }
    }

    pub fn settled(&self) -> bool {
        matches!(self, Self::Finished | Self::Cancelled | Self::Skipped)
    }
}

pub(super) struct Transfer {
    pub id: usize,
    pub name: String,
    pub paths: TransferPaths,
    pub state: TransferState,
    pub progress: TransferProgress,
    pub rate: TransferRate,
    pub tree_summary: Option<TreeSummary>,
    pub backup: Option<TransferBackup>,
    download_reveal: Option<DownloadReveal>,
    generation: Option<u64>,
    batch: usize,
    skip_batch_conflicts: bool,
    retry_source: Option<Arc<RetrySource>>,
    original_identity: Option<String>,
}

impl Transfer {
    fn belongs_to_connection(&self, generation: u64) -> bool {
        self.generation == Some(generation)
    }

    pub(super) fn discard_connection_authority(&mut self) {
        self.generation = None;
        if let Some(paths) = self.paths.unapproved_replacement() {
            self.paths = paths;
        }
        #[cfg(feature = "mcp")]
        self.stop_mcp();
    }

    #[cfg(feature = "mcp")]
    pub(super) fn stop_mcp(&self) {
        if let TransferPaths::Mcp { job, .. } = &self.paths {
            job.stop();
        }
    }

    fn change_target(&mut self, target: TransferPaths) {
        self.paths = target;
        self.state = TransferState::Pending;
        self.progress = TransferProgress::default();
        self.rate = TransferRate::default();
        self.tree_summary = None;
        self.backup = None;
        self.download_reveal = None;
    }
}

impl FilePanel {
    pub fn latest_download_notice(&self) -> u64 {
        self.download_notices.last
    }

    pub fn read_download_notices_after(
        &self,
        last: u64,
    ) -> impl Iterator<Item = DownloadNotice> + '_ {
        self.download_notices
            .recent
            .iter()
            .filter(move |notice| notice.sequence > last)
            .cloned()
    }

    pub(super) fn settle_download_notices(&mut self) {
        let mut batches = BTreeMap::<usize, (bool, usize, Option<DownloadReveal>)>::new();
        for item in &self.transfers {
            let batch = batches.entry(item.batch).or_default();
            batch.0 |= item.state.active() || matches!(item.state, TransferState::Conflict);
            if matches!(item.state, TransferState::Finished) && item.paths.direction() == "下载" {
                let count = item
                    .tree_summary
                    .as_ref()
                    .map_or(1, |summary| summary.files_completed);
                batch.1 = batch.1.saturating_add(count);
                if count == 1
                    && item.tree_summary.is_none()
                    && let Some(reveal) = item.download_reveal.clone()
                {
                    batch.2 = Some(reveal);
                } else {
                    batch.2 = None;
                }
            }
        }
        self.download_notices.settle(batches);
    }

    pub fn completed_download_matches(
        &self,
        transfer_id: usize,
        expected: &LocalFileVersion,
    ) -> bool {
        self.transfers.iter().any(|item| {
            item.id == transfer_id
                && matches!(item.state, TransferState::Finished)
                && item.download_reveal.as_ref().is_some_and(|reveal| {
                    reveal.transfer_id == transfer_id
                        && reveal.path == expected.path()
                        && reveal.version == *expected
                })
        })
    }

    pub fn reveal_completed_download(
        &mut self,
        transfer_id: usize,
        expected: LocalFileVersion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.picker.is_some() || !self.completed_download_matches(transfer_id, &expected) {
            return;
        }
        let reveal_version = expected.clone();
        let job = tokio_util::task::AbortOnDropHandle::new(self.runtime.spawn(async move {
            crate::files::reveal_download_if_current(reveal_version.path(), &reveal_version).await
        }));
        self.picker = Some(cx.spawn_in(window, async move |panel, cx| {
            let result = job.await;
            let _ = panel.update_in(cx, |panel, _, cx| {
                panel.picker = None;
                if !panel.completed_download_matches(transfer_id, &expected) {
                    return;
                }
                if result.is_err() {
                    panel.queue_notice("下载文件已变化或无法在文件夹中显示。", cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
    pub fn transfer_overview(&self) -> TransferOverview {
        let mut overview = TransferOverview::default();
        for transfer in &self.transfers {
            match transfer.state.group() {
                QueueFilter::Waiting => overview.pending += 1,
                QueueFilter::Running => overview.running += 1,
                QueueFilter::Failed | QueueFilter::NeedsReview => overview.attention += 1,
                QueueFilter::Finished => overview.finished += 1,
                QueueFilter::All => unreachable!("a transfer belongs to one category"),
            }
        }
        overview
    }

    #[cfg(feature = "test-support")]
    pub fn has_actionable_conflict_for_test(&self) -> bool {
        self.transfers.iter().any(|transfer| {
            matches!(transfer.state, TransferState::Conflict) && self.can_retry(transfer)
        })
    }

    pub fn show_transfer_queue(&mut self, cx: &mut Context<Self>) {
        self.queue_visible = true;
        self.queue_filter = QueueFilter::All;
        cx.notify();
    }

    pub(super) fn downloadable_text(&self, transfer: &Transfer) -> Option<PathBuf> {
        if !matches!(transfer.state, TransferState::Finished)
            || transfer.progress.transferred > crate::files::FILE_EDITOR_LIMIT as u64
        {
            return None;
        }
        let path = match &transfer.paths {
            TransferPaths::Download {
                local, tree: false, ..
            }
            | TransferPaths::ReplaceDownload { local, .. } => local,
            #[cfg(feature = "mcp")]
            TransferPaths::Mcp { plan, .. }
                if plan.pair.direction == scoped_transfer::Direction::Download =>
            {
                &plan.pair.local
            }
            _ => return None,
        };
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        (path.is_absolute()
            && matches!(
                extension.as_str(),
                "txt" | "md" | "markdown" | "csv" | "tsv"
            ))
        .then(|| path.to_owned())
    }

    pub(super) fn open_downloaded_text(
        &mut self,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.picker.is_some() {
            return;
        }
        let Some(path) = self
            .transfers
            .iter()
            .find(|item| item.id == id)
            .and_then(|item| self.downloadable_text(item))
        else {
            return;
        };
        let target = path.clone();
        let job = tokio_util::task::AbortOnDropHandle::new(self.runtime.spawn(async move {
            let entry = stat_local(&target)
                .await?
                .filter(|entry| {
                    entry.kind == EntryKind::File
                        && entry.size <= crate::files::FILE_EDITOR_LIMIT as u64
                })
                .ok_or(FileError::Conflict)?;
            let contents = crate::files::read_local_snapshot(&target).await?;
            let content = zeroize::Zeroizing::new(contents.bytes);
            let text = std::str::from_utf8(&content)
                .map_err(|_| FileError::Other("下载项无法按 UTF-8 文本打开。".into()))?;
            if text
                .chars()
                .any(|ch| ch.is_control() && !matches!(ch, '\t' | '\n' | '\r'))
                || text
                    .trim_start_matches(['\u{feff}', '\t', '\n', '\r', ' '])
                    .starts_with("#!")
            {
                return Err(FileError::Other(
                    "下载项包含二进制内容或可执行脚本。".into(),
                ));
            }
            Ok(entry)
        }));
        self.picker = Some(cx.spawn_in(window, async move |panel, cx| {
            let result = job.await;
            let _ = panel.update_in(cx, |panel, window, cx| {
                panel.picker = None;
                if !panel
                    .transfers
                    .iter()
                    .find(|item| item.id == id)
                    .and_then(|item| panel.downloadable_text(item))
                    .is_some_and(|current| current == path)
                {
                    return;
                }
                match result {
                    Ok(Ok(entry)) => panel.edit_local(&entry, window, cx),
                    _ => panel.queue_notice("下载项已变化或不是可打开的普通 UTF-8 文本。", cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn reveal_transfer_destination(
        &mut self,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(transfer) = self
            .transfers
            .iter()
            .find(|item| item.id == id && matches!(item.state, TransferState::Finished))
        else {
            return;
        };
        let paths = match &transfer.paths {
            TransferPaths::MergeTree { tree, .. } => tree.as_ref(),
            paths => paths,
        };
        let paths = match paths {
            #[cfg(feature = "mcp")]
            TransferPaths::Mcp { plan, .. } => TransferPaths::mcp_base(plan),
            paths => paths.clone(),
        };
        match paths {
            TransferPaths::Upload { remote, .. } | TransferPaths::ReplaceUpload { remote, .. }
                if self.client.is_some()
                    && transfer.belongs_to_connection(self.connection_generation) =>
            {
                let Some(parent) = remote_parent(&remote) else {
                    return;
                };
                self.load_directory(Some(parent.to_owned()), window, cx);
            }
            TransferPaths::Download { local, .. }
            | TransferPaths::ReplaceDownload { local, .. } => {
                let Some(parent) = local.parent().filter(|path| path.is_absolute()) else {
                    return;
                };
                let choose_root = !self
                    .local
                    .root
                    .as_ref()
                    .is_some_and(|root| parent.starts_with(root));
                self.local.open = true;
                self.load_local(parent.to_owned(), choose_root, window, cx);
            }
            _ => self.queue_notice("原远端会话已断开。未在另一服务器打开目标目录。", cx),
        }
    }

    pub(super) fn cancel_active_batches(&mut self, cx: &mut Context<Self>) {
        let active: Vec<_> = self
            .transfers
            .iter()
            .filter(|item| item.state.active())
            .map(|item| item.id)
            .collect();
        for id in active {
            self.cancel_transfer(id, cx);
        }
    }

    pub(super) fn can_cancel_batch(&self, transfer: &Transfer) -> bool {
        transfer.state.active()
            && self.transfers.iter().any(|item| {
                item.id != transfer.id && item.batch == transfer.batch && item.state.active()
            })
    }

    pub(super) fn cancel_transfer_batch(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(batch) = self
            .transfers
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.batch)
        else {
            return;
        };
        let active: Vec<_> = self
            .transfers
            .iter()
            .filter(|item| item.batch == batch && item.state.active())
            .map(|item| item.id)
            .collect();
        for id in active {
            self.cancel_transfer(id, cx);
        }
    }

    pub(super) fn remote_download_drag(
        &self,
        path: &str,
        cx: &Context<Self>,
    ) -> Option<RemoteDownloadDrag> {
        let remote = self.drop_target()?;
        let directory = self.download_drop_directory()?;
        let listing = self.listing.as_ref()?;
        let entries: Vec<_> = listing
            .entries
            .iter()
            .filter(|entry| {
                if self.selected.contains(path) {
                    self.selected.contains(&entry.path)
                } else {
                    entry.path == path
                }
            })
            .cloned()
            .collect();
        if entries.is_empty()
            || entries.len() > MAX_TRANSFERS
            || entries
                .iter()
                .any(|entry| !matches!(entry.kind, EntryKind::File | EntryKind::Directory))
        {
            return None;
        }
        Some(RemoteDownloadDrag {
            owner: cx.entity().entity_id(),
            remote,
            local_generation: self.local.generation,
            directory,
            entries,
        })
    }

    fn download_drop_directory(&self) -> Option<PathBuf> {
        (self.local.open
            && self.local.request.is_none()
            && self.local.error.is_none()
            && !self.local.picker_open())
        .then(|| self.local.current_path().map(Path::to_path_buf))
        .flatten()
    }

    pub(super) fn drop_remote_download(
        &mut self,
        drag: &RemoteDownloadDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if drag.owner != cx.entity().entity_id()
            || drag.local_generation != self.local.generation
            || self.drop_target().as_ref() != Some(&drag.remote)
            || self.download_drop_directory().as_deref() != Some(drag.directory.as_path())
        {
            return;
        }
        self.enqueue_downloads(drag.entries.clone(), &drag.directory, window, cx);
    }
    #[cfg(feature = "mcp")]
    pub fn mcp_transfer_pair(
        &self,
        direction: scoped_transfer::Direction,
    ) -> Option<(scoped_transfer::Pair, FileClient)> {
        use scoped_transfer::Direction;
        let client = self.client.clone()?;
        let remote_root = self.loaded_remote_directory()?;
        if !self.local.open
            || !self.local.root_selected
            || self.local.request.is_some()
            || self.local.error.is_some()
            || self.local.picker_open()
        {
            return None;
        }
        let local_root = self.local.current_path()?;
        let (local, remote) = match direction {
            Direction::Upload => {
                if self.local.selected.len() != 1 {
                    return None;
                }
                let entry = self.local.listing.as_ref()?.entries.iter().find(|entry| {
                    entry.kind == EntryKind::File && self.local.selected.contains(&entry.path)
                })?;
                (
                    PathBuf::from(&entry.path),
                    scoped_transfer::upload_target(remote_root, &entry.name)?,
                )
            }
            Direction::Download => {
                if self.selected.len() != 1 {
                    return None;
                }
                let entry = self.listing.as_ref()?.entries.iter().find(|entry| {
                    entry.kind == EntryKind::File && self.selected.contains(&entry.path)
                })?;
                (
                    scoped_transfer::download_target(local_root, &entry.name)?,
                    entry.path.clone(),
                )
            }
        };
        let pair = scoped_transfer::Pair {
            direction,
            local,
            remote,
            connection: self.connection_generation,
            local_generation: self.local.generation,
            remote_generation: self.directory_generation,
        };
        pair.checked().then_some((pair, client))
    }

    #[cfg(feature = "mcp")]
    pub fn enqueue_mcp_transfer(
        &mut self,
        plan: Arc<scoped_transfer::Plan>,
        job: Arc<mcp_transfer::Job>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.transfers.len() >= MAX_TRANSFERS
            || job.cancel.is_cancelled()
            || !self
                .mcp_transfer_pair(plan.pair.direction)
                .is_some_and(|(pair, client)| {
                    pair == plan.pair && client.same_session(&plan.client)
                })
        {
            return false;
        }
        self.enqueue(
            vec![(
                plan.pair.name().to_owned(),
                TransferPaths::Mcp { plan, job },
            )],
            window,
            cx,
        );
        true
    }

    pub(super) fn local_upload_drag(
        &self,
        path: &str,
        cx: &Context<Self>,
    ) -> Option<LocalUploadDrag> {
        if self.local.request.is_some() || self.local.error.is_some() {
            return None;
        }
        let listing = self.local.listing.as_ref()?;
        let selected: Vec<_> = if self.local.selected.contains(path) {
            listing
                .entries
                .iter()
                .filter(|entry| self.local.selected.contains(&entry.path))
                .collect()
        } else {
            vec![listing.entries.iter().find(|entry| entry.path == path)?]
        };
        let root = self.local.root.as_ref()?;
        if selected.len() > MAX_TRANSFERS
            || selected.iter().any(|entry| {
                !matches!(entry.kind, EntryKind::File | EntryKind::Directory)
                    || !Path::new(&entry.path).starts_with(root)
            })
        {
            return None;
        }
        Some(LocalUploadDrag {
            owner: cx.entity().entity_id(),
            local_generation: self.local.generation,
            remote: self.drop_target()?,
            paths: selected
                .into_iter()
                .map(|entry| PathBuf::from(&entry.path))
                .collect(),
        })
    }

    pub(super) fn drop_local_upload(
        &mut self,
        drag: &LocalUploadDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if drag.owner != cx.entity().entity_id()
            || drag.local_generation != self.local.generation
            || self.local.request.is_some()
            || self.drop_target().as_ref() != Some(&drag.remote)
            || window.has_active_prompt()
            || window.has_active_dialog(cx)
        {
            return;
        }
        cx.stop_propagation();
        let Some(root) = self.local.root.clone() else {
            return;
        };
        self.prepare_dropped_upload(drag.remote.clone(), &drag.paths, Some(root), window, cx);
    }

    pub fn initial_drop_target(&self) -> Option<InitialDropTarget> {
        self.loading_initial_directory()
            .then_some(InitialDropTarget {
                connection: self.connection_generation,
                listing: self.directory_generation,
            })
    }

    pub fn resolve_initial_drop(&self, ticket: InitialDropTarget) -> Option<InitialDropState> {
        if ticket.connection != self.connection_generation
            || ticket.listing != self.directory_generation
        {
            return None;
        }
        if self.loading_initial_directory() {
            Some(InitialDropState::Waiting)
        } else {
            self.drop_target().map(InitialDropState::Ready)
        }
    }

    pub fn drop_target(&self) -> Option<DropTarget> {
        if self.client.is_none()
            || self.picker.is_some()
            || self.drop_preparation.is_some()
            || self.directory_task.is_some()
            || self.directory_error.is_some()
            || self.mutation_busy
        {
            return None;
        }
        Some(DropTarget {
            connection: self.connection_generation,
            listing: self.directory_generation,
            path: self.current_path()?.to_owned(),
        })
    }

    pub fn upload_dropped_paths_when_home_loaded(
        &mut self,
        paths: &[PathBuf],
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty()
            || self.client.is_none()
            || self.directory_task.is_none()
            || self.initial_listing != Some(self.directory_generation)
            || self.initial_drop.is_some()
        {
            return;
        }
        if paths.len() > MAX_TRANSFERS {
            self.queue_notice("一次最多拖入 128 个文件或目录。", cx);
            return;
        }
        self.initial_drop = Some(paths.to_vec());
        cx.notify();
    }

    pub fn upload_dropped_paths(
        &mut self,
        target: DropTarget,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prepare_dropped_upload(target, paths, None, window, cx);
    }

    fn prepare_dropped_upload(
        &mut self,
        target: DropTarget,
        paths: &[PathBuf],
        root: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() || self.drop_target().as_ref() != Some(&target) {
            return;
        }
        if paths.len() > MAX_TRANSFERS {
            self.queue_notice("一次最多拖入 128 个文件或目录。", cx);
            return;
        }
        let paths = paths.to_vec();
        let directory = target.path.clone();
        let request = self
            .runtime
            .spawn(async move { prepare_drop_jobs(paths, &directory, root.as_deref()).await });
        self.drop_preparation = Some(cx.spawn_in(window, async move |panel, cx| {
            let result = request.await;
            let _ = panel.update_in(cx, |panel, window, cx| {
                if panel.connection_generation != target.connection {
                    return;
                }
                panel.drop_preparation = None;
                if panel.drop_target().as_ref() != Some(&target) {
                    panel.queue_notice("拖入时选定的远程目录已变化，未开始上传。", cx);
                    return;
                }
                match result {
                    Ok(Ok(jobs)) => panel.enqueue(jobs, window, cx),
                    Ok(Err(error)) => panel.queue_notice(error.to_string(), cx),
                    Err(_) => panel.queue_notice("核对拖入文件的任务已中断。", cx),
                }
            });
        }));
        cx.notify();
    }

    pub fn set_transfer_concurrency(
        &mut self,
        limit: u8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.transfer_slots.set_limit(usize::from(limit));
        self.run_next_transfer(window, cx);
        cx.notify();
    }

    pub(super) fn choose_upload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(directory) = self.current_path().map(str::to_owned) else {
            return;
        };
        if self.client.is_none() || self.picker.is_some() || self.directory_task.is_some() {
            return;
        }
        let reply = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("选择要上传的文件".into()),
        });
        let generation = self.connection_generation;
        self.picker = Some(cx.spawn_in(window, async move |panel, cx| {
            let result = reply.await;
            let _ = panel.update_in(cx, |panel, window, cx| {
                if panel.connection_generation != generation {
                    return;
                }
                panel.picker = None;
                let paths = match result {
                    Ok(Ok(Some(paths))) => paths,
                    Ok(Ok(None)) => {
                        cx.notify();
                        return;
                    }
                    _ => {
                        panel.queue_notice("无法打开文件选择窗口。", cx);
                        return;
                    }
                };
                let mut jobs = Vec::new();
                for local in paths {
                    let name = local
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let paths = match TransferPaths::upload(local, &directory, false) {
                        Ok(paths) => paths,
                        Err(error) => {
                            panel.queue_notice(error.to_string(), cx);
                            return;
                        }
                    };
                    jobs.push((name, paths));
                }
                panel.enqueue(jobs, window, cx);
            });
        }));
        cx.notify();
    }

    pub(super) fn upload_local_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.local.open || self.local.request.is_some() || self.directory_task.is_some() {
            return;
        }
        let Some((local, directory)) = self.local.listing.as_ref().zip(self.current_path()) else {
            return;
        };
        let mut jobs = Vec::new();
        for entry in local
            .entries
            .iter()
            .filter(|entry| self.local.selected.contains(&entry.path))
        {
            let paths = match entry.kind {
                EntryKind::File | EntryKind::Directory => TransferPaths::upload(
                    PathBuf::from(&entry.path),
                    directory,
                    entry.kind == EntryKind::Directory,
                ),
                _ => Err(FileError::Other("请选择普通文件或目录进行上传。".into())),
            };
            match paths {
                Ok(paths) => jobs.push((entry.name.clone(), paths)),
                Err(error) => {
                    self.queue_notice(error.to_string(), cx);
                    return;
                }
            }
        }
        self.enqueue(jobs, window, cx);
    }

    pub(super) fn choose_download(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.client.is_none() || self.picker.is_some() || self.directory_task.is_some() {
            return;
        }
        let Some(listing) = &self.listing else {
            return;
        };
        let files: Vec<_> = listing
            .entries
            .iter()
            .filter(|entry| self.selected.contains(&entry.path))
            .cloned()
            .collect();
        if files.is_empty()
            || files
                .iter()
                .any(|entry| !matches!(entry.kind, EntryKind::File | EntryKind::Directory))
        {
            return;
        }
        if self.local.open
            && let Some(folder) = self.local.current_path().map(Path::to_path_buf)
        {
            if self.local.request.is_none() {
                self.enqueue_downloads(files, &folder, window, cx);
            }
            return;
        }
        if let [entry] = files.as_slice()
            && entry.kind == EntryKind::File
        {
            self.choose_download_target(entry.clone(), None, window, cx);
            return;
        }
        let reply = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择下载目录".into()),
        });
        let generation = self.connection_generation;
        self.picker = Some(cx.spawn_in(window, async move |panel, cx| {
            let result = reply.await;
            let _ = panel.update_in(cx, |panel, window, cx| {
                if panel.connection_generation != generation {
                    return;
                }
                panel.picker = None;
                let folder = match result {
                    Ok(Ok(Some(paths))) => paths.into_iter().next(),
                    Ok(Ok(None)) => None,
                    _ => {
                        panel.queue_notice("无法打开下载目录选择窗口。", cx);
                        return;
                    }
                };
                let Some(folder) = folder else {
                    cx.notify();
                    return;
                };
                panel.last_download_directory = folder.clone();
                panel.enqueue_downloads(files, &folder, window, cx);
            });
        }));
        cx.notify();
    }

    fn enqueue_downloads(
        &mut self,
        files: Vec<FileEntry>,
        folder: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut jobs = Vec::new();
        for entry in files {
            let local = match join_local_path(folder, &entry.name) {
                Ok(local) => local,
                Err(error) => {
                    self.queue_notice(format!("{} · {error}", entry.name), cx);
                    return;
                }
            };
            jobs.push((
                entry.name,
                TransferPaths::Download {
                    remote: entry.path,
                    local,
                    tree: entry.kind == EntryKind::Directory,
                },
            ));
        }
        self.enqueue(jobs, window, cx);
    }

    fn choose_download_target(
        &mut self,
        entry: FileEntry,
        conflict: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let suggested = safe_suggested_name(&entry.name);
        let reply = cx.prompt_for_new_path(&self.last_download_directory, suggested);
        let generation = self.connection_generation;
        self.picker = Some(cx.spawn_in(window, async move |panel, cx| {
            let result = reply.await;
            let _ = panel.update_in(cx, |panel, window, cx| {
                if panel.connection_generation != generation {
                    return;
                }
                panel.picker = None;
                let local = match result {
                    Ok(Ok(Some(path))) => path,
                    Ok(Ok(None)) => {
                        cx.notify();
                        return;
                    }
                    _ => {
                        panel.queue_notice("无法打开保存窗口。", cx);
                        return;
                    }
                };
                if let Some(parent) = local.parent().filter(|path| path.is_absolute()) {
                    panel.last_download_directory = parent.to_path_buf();
                }
                let target = TransferPaths::Download {
                    remote: entry.path,
                    local,
                    tree: false,
                };
                if let Some(id) = conflict {
                    panel.replace_conflict_target(id, target, window, cx);
                } else {
                    panel.enqueue(vec![(entry.name, target)], window, cx);
                }
            });
        }));
        cx.notify();
    }

    fn enqueue(
        &mut self,
        jobs: Vec<(String, TransferPaths)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if jobs.is_empty() || self.client.is_none() {
            return;
        }
        let total = self.transfers.len() + jobs.len();
        if total > MAX_TRANSFERS {
            self.queue_notice("传输队列最多保留 128 条记录，请先清理已结束的项目。", cx);
            return;
        }
        let batch = self.next_transfer_id;
        for (name, paths) in jobs {
            let id = self.next_transfer_id;
            self.next_transfer_id += 1;
            self.transfers.push(Transfer {
                id,
                name,
                paths,
                state: TransferState::Pending,
                progress: TransferProgress::default(),
                rate: TransferRate::default(),
                tree_summary: None,
                backup: None,
                download_reveal: None,
                generation: Some(self.connection_generation),
                batch,
                skip_batch_conflicts: false,
                retry_source: None,
                original_identity: self.remote_identity.clone(),
            });
        }
        self.queue_visible = true;
        self.queue_error = None;
        self.queue_notice_is_info = false;
        self.run_next_transfer(window, cx);
        cx.notify();
    }

    fn run_next_transfer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        loop {
            let (mut files, mut trees) = (0, 0);
            for transfer in &self.transfers {
                if transfer.state.worker_cancel().is_some() {
                    if transfer.paths.is_tree() {
                        trees += 1
                    } else {
                        files += 1
                    }
                }
            }
            let Some(index) = self.transfers.iter().position(|candidate| {
                matches!(candidate.state, TransferState::Pending)
                    && (if candidate.paths.is_tree() {
                        trees
                    } else {
                        files
                    }) < MAX_TRANSFER_FILES
                    && self.transfers.iter().all(|worker| {
                        worker.state.worker_cancel().is_none()
                            || !worker.paths.overlaps_target(&candidate.paths)
                    })
            }) else {
                break;
            };
            self.start_transfer(index, client.clone(), window, cx);
        }
    }

    fn start_transfer(
        &mut self,
        index: usize,
        client: FileClient,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(feature = "mcp")]
        if let TransferPaths::Mcp { plan, job } = &self.transfers[index].paths
            && !self
                .mcp_transfer_pair(plan.pair.direction)
                .is_some_and(|(pair, client)| {
                    pair == plan.pair && client.same_session(&plan.client)
                })
        {
            job.stop();
            self.transfers[index].state = TransferState::Cancelled;
            cx.notify();
            return;
        }
        let transfer = &mut self.transfers[index];
        let id = transfer.id;
        let reveal_path = match &transfer.paths {
            TransferPaths::Download {
                local, tree: false, ..
            }
            | TransferPaths::ReplaceDownload { local, .. } => Some(local.clone()),
            _ => None,
        };
        let cancel = match &transfer.paths {
            #[cfg(feature = "mcp")]
            TransferPaths::Mcp { job, .. } => job.cancel.clone(),
            TransferPaths::ReplaceUpload {
                directory_scope, ..
            }
            | TransferPaths::MergeTree {
                directory_scope, ..
            } => directory_scope.child_token(),
            _ => CancellationToken::new(),
        };
        let (progress, mut updates) = watch::channel(TransferProgress::default());
        let tree = transfer.paths.is_tree();
        let (started, active) = watch::channel(tree);
        #[cfg(feature = "mcp")]
        let mcp_job = match &transfer.paths {
            TransferPaths::Mcp { job, .. } => Some(job.clone()),
            _ => None,
        };
        #[cfg(feature = "mcp")]
        let before_commit = mcp_job
            .clone()
            .map(|job| Arc::new(move || job.scope_current()) as _);
        #[cfg(not(feature = "mcp"))]
        let before_commit = None;
        let control_start = move || {
            #[cfg(feature = "mcp")]
            if let Some(job) = &mcp_job
                && !job.start()
            {
                return Err(FileError::Cancelled);
            }
            started.send_replace(true);
            Ok(())
        };
        let control = TransferControl {
            cancel: cancel.clone(),
            progress: Some(progress),
            slots: Some(self.transfer_slots.clone()),
            on_start: (!tree).then(|| Arc::new(control_start) as _),
            before_commit,
        };
        let paths = transfer.paths.clone();
        transfer.state = if tree {
            TransferState::Running(cancel.clone())
        } else {
            TransferState::WaitingForSlot(cancel.clone())
        };
        let (merge, mut merge_requests) = mpsc::channel(1);
        let baseline = transfer.retry_source.clone();
        let worker = self.runtime.spawn(async move {
            let probe = TransferControl {
                cancel: control.cancel.clone(),
                slots: control.slots.clone(),
                ..Default::default()
            };
            let current = if paths.probes_source_for_retry() {
                match client.acquire_transfer_slot(&probe).await {
                    Ok(_slot) => paths.retry_source(&client, &probe).await,
                    Err(error) => Err(error),
                }
            } else {
                Ok(None)
            };
            let fresh = match current {
                Ok(Some(current))
                    if baseline
                        .as_ref()
                        .is_none_or(|expected| expected.matches(&current)) =>
                {
                    Some(Arc::new(current))
                }
                Ok(None) if baseline.is_none() => None,
                Err(error) => return (baseline, Err((error, None)), None),
                _ => {
                    return (
                        baseline,
                        Err((
                            FileError::Other("源文件与原传输时不同，请重新选择源文件。".into()),
                            None,
                        )),
                        None,
                    );
                }
            };
            let result = paths.transfer(&client, control, merge).await;
            let reveal = if result.is_ok() {
                match reveal_path {
                    Some(path) => {
                        crate::files::local_file_version(&path)
                            .await
                            .ok()
                            .map(|version| {
                                let path = version.path().to_owned();
                                DownloadReveal {
                                    transfer_id: id,
                                    path,
                                    version,
                                }
                            })
                    }
                    None => None,
                }
            } else {
                None
            };
            (fresh, result, reveal)
        });
        let timer = cx.background_executor().clone();
        cx.spawn_in(window, async move |panel, cx| {
            let mut next_request = None;
            let mut marked_running = tree;
            while !worker.is_finished() {
                timer.timer(PROGRESS_INTERVAL).await;
                if !marked_running && *active.borrow() {
                    marked_running = true;
                    let _ = panel.update_in(cx, |panel, _, cx| {
                        if let Some(transfer) = panel
                            .transfers
                            .iter_mut()
                            .find(|transfer| transfer.id == id)
                            && let TransferState::WaitingForSlot(cancel) = &transfer.state
                        {
                            transfer.state = TransferState::Running(cancel.clone());
                            cx.notify();
                        }
                    });
                }
                if next_request.is_none() {
                    next_request = merge_requests.try_recv().ok();
                }
                if next_request.is_some() && !cancel.is_cancelled() {
                    let _ = panel.update_in(cx, |panel, window, cx| {
                        if panel.picker.is_none()
                            && let Some(request) = next_request.take()
                        {
                            panel.prompt_merge_conflict(request, window, cx);
                        }
                    });
                }
                if updates.has_changed().unwrap_or(false) {
                    let progress = *updates.borrow_and_update();
                    if panel
                        .update_in(cx, |panel, _, cx| {
                            if let Some(transfer) = panel
                                .transfers
                                .iter_mut()
                                .find(|transfer| transfer.id == id)
                            {
                                transfer.progress = progress;
                                transfer.rate.observe(Instant::now(), progress);
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        return;
                    }
                }
            }
            let (source, result, reveal) = worker.await.unwrap_or_else(|_| {
                (
                    None,
                    Err((FileError::Other("文件传输任务已中断。".into()), None)),
                    None,
                )
            });
            let progress = *updates.borrow();
            let _ = panel.update_in(cx, |panel, window, cx| {
                if let Some(transfer) = panel
                    .transfers
                    .iter_mut()
                    .find(|transfer| transfer.id == id)
                {
                    transfer.retry_source = source;
                }
                panel.finish_transfer(id, progress, result, reveal, window, cx)
            });
        })
        .detach();
    }

    fn finish_transfer(
        &mut self,
        id: usize,
        progress: TransferProgress,
        result: TransferResult,
        reveal: Option<DownloadReveal>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(transfer) = self.transfers.iter_mut().find(|transfer| transfer.id == id) else {
            return;
        };
        transfer.progress = progress;
        let refresh_listing = result.is_ok()
            || matches!(
                &result,
                Err((_, Some(_)) | (FileError::Conflict | FileError::CommitUnconfirmed(_), _))
            );
        match result {
            Ok((bytes, summary, backup)) => {
                transfer.progress = TransferProgress {
                    transferred: bytes,
                    total: bytes,
                };
                transfer.state = TransferState::Finished;
                transfer.tree_summary = summary;
                transfer.backup = backup;
                transfer.download_reveal = reveal;
            }
            Err((error, summary)) => {
                #[cfg(feature = "mcp")]
                let error = if matches!(&transfer.paths, TransferPaths::Mcp { .. })
                    && error == FileError::Conflict
                {
                    FileError::Other("MCP 源或目标发生变化，未覆盖现有文件。".into())
                } else {
                    error
                };
                transfer.state = match error {
                    FileError::Cancelled => TransferState::Cancelled,
                    FileError::Conflict if transfer.skip_batch_conflicts => TransferState::Skipped,
                    FileError::Conflict => TransferState::Conflict,
                    FileError::CommitUnconfirmed(message) => {
                        TransferState::NeedsVerification(message)
                    }
                    _ => TransferState::Failed(error.to_string()),
                };
                transfer.tree_summary = summary.map(|summary| *summary);
            }
        }
        if refresh_listing && transfer.belongs_to_connection(self.connection_generation) {
            let paths = match &transfer.paths {
                TransferPaths::MergeTree { tree, .. } => tree.as_ref(),
                paths => paths,
            };
            match paths {
                #[cfg(feature = "mcp")]
                TransferPaths::Mcp { plan, .. } => match plan.pair.direction {
                    scoped_transfer::Direction::Upload if self.directory_task.is_none() => {
                        self.refresh(window, cx)
                    }
                    scoped_transfer::Direction::Download
                        if self.local.open && self.local.request.is_none() =>
                    {
                        self.refresh_local(window, cx)
                    }
                    _ => {}
                },
                TransferPaths::Upload { remote, .. }
                | TransferPaths::ReplaceUpload { remote, .. }
                    if self.directory_task.is_none() =>
                {
                    if remote_parent(remote)
                        == self.listing.as_ref().map(|listing| listing.path.as_str())
                    {
                        self.refresh(window, cx);
                    }
                }
                TransferPaths::Download { local, .. }
                | TransferPaths::ReplaceDownload { local, .. }
                    if self.local.open
                        && self.local.request.is_none()
                        && local.parent() == self.local.current_path() =>
                {
                    self.refresh_local(window, cx);
                }
                _ => {}
            }
        }
        self.run_next_transfer(window, cx);
        self.settle_download_notices();
        cx.notify();
    }

    pub(super) fn cancel_transfer(&mut self, id: usize, cx: &mut Context<Self>) {
        if let Some(transfer) = self.transfers.iter_mut().find(|transfer| transfer.id == id) {
            #[cfg(feature = "mcp")]
            if let TransferPaths::Mcp { job, .. } = &transfer.paths {
                job.stop();
            }
            match &transfer.state {
                TransferState::Pending => transfer.state = TransferState::Cancelled,
                TransferState::Running(cancel) | TransferState::WaitingForSlot(cancel) => {
                    cancel.cancel()
                }
                _ => return,
            }
            self.settle_download_notices();
            cx.notify();
        }
    }

    pub(super) fn retry_transfer(
        &mut self,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.client.is_none() {
            return;
        }
        if let Some(index) = self
            .transfers
            .iter()
            .position(|item| item.id == id && self.can_retry(item))
            && matches!(
                self.transfers[index].state,
                TransferState::Failed(_) | TransferState::Cancelled
            )
        {
            let transfer = &mut self.transfers[index];
            transfer.generation = Some(self.connection_generation);
            if let Some(paths) = transfer.paths.unapproved_replacement() {
                transfer.change_target(paths);
            } else {
                transfer.state = TransferState::Pending;
                transfer.progress = TransferProgress::default();
                transfer.rate = TransferRate::default();
                transfer.tree_summary = None;
            }
            self.run_next_transfer(window, cx);
            cx.notify();
        }
    }

    pub(super) fn resolve_conflict(
        &mut self,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.client.is_none() || self.picker.is_some() {
            return;
        }
        let Some(transfer) = self.transfers.iter().find(|transfer| {
            transfer.id == id
                && transfer.belongs_to_connection(self.connection_generation)
                && matches!(transfer.state, TransferState::Conflict)
        }) else {
            return;
        };
        let local_file = match &transfer.paths {
            TransferPaths::Download {
                remote,
                local,
                tree: false,
            }
            | TransferPaths::ReplaceDownload { local, remote, .. } => {
                Some((remote.clone(), local.clone()))
            }
            _ => None,
        };
        let batch = transfer.batch;
        let may_skip_batch = self.transfers.iter().any(|item| {
            item.id != id
                && item.batch == batch
                && (item.state.active() || matches!(item.state, TransferState::Conflict))
        });
        let remote_file = match &transfer.paths {
            TransferPaths::Upload {
                remote,
                local,
                tree: false,
            }
            | TransferPaths::ReplaceUpload { remote, local, .. }
                if remote_parent(remote) == self.loaded_remote_directory()
                    && self.listing.as_ref().is_some_and(|listing| {
                        listing
                            .entries
                            .iter()
                            .any(|entry| entry.path == *remote && entry.kind == EntryKind::File)
                    }) =>
            {
                Some((local.clone(), remote.clone()))
            }
            _ => None,
        };
        let merge_tree = match &transfer.paths {
            TransferPaths::Upload {
                remote, tree: true, ..
            } if remote_parent(remote) == self.loaded_remote_directory()
                && self.listing.as_ref().is_some_and(|listing| {
                    listing
                        .entries
                        .iter()
                        .any(|entry| entry.path == *remote && entry.kind == EntryKind::Directory)
                }) =>
            {
                Some(transfer.paths.clone())
            }
            TransferPaths::Download { tree: true, .. } => Some(transfer.paths.clone()),
            TransferPaths::MergeTree { tree, .. } => Some(tree.as_ref().clone()),
            _ => None,
        };
        let mut options = vec![
            PromptButton::Cancel("取消".into()),
            PromptButton::Other("跳过".into()),
            PromptButton::Other("另存为".into()),
        ];
        if local_file.is_some() || remote_file.is_some() {
            options.push(PromptButton::Other("备份并覆盖…".into()));
        } else if merge_tree.is_some() {
            options.push(PromptButton::Other("合并目录".into()));
        }
        let skip_batch = may_skip_batch.then_some(options.len());
        if may_skip_batch {
            options.push(PromptButton::Other("跳过本批剩余冲突".into()));
        }
        let detail = if remote_file.is_some() {
            "可另存为新文件。覆盖普通文件前须核对远程原件，并在同一远程目录保留已校验的备份。"
        } else if local_file.is_some() {
            "可选新文件名，也可核对并备份本机现有文件后覆盖。"
        } else if merge_tree.is_some() {
            "合并会保留现有目录和无关文件。遇到同名文件时逐项确认，目录不会整体替换。"
        } else {
            "此目标不能安全覆盖。可以选择新名称或跳过。"
        };
        let target = transfer.paths.target_display();
        let (send, response) = oneshot::channel();
        let choice = Rc::new(RefCell::new(Some(send)));
        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = WorkspaceTheme::read(cx);
            let cancel = choice.clone();
            workbench_dialog(dialog, px(580.), theme)
                .title("传输目标已存在")
                .child(
                    dialog_body(theme)
                        .child(detail)
                        .child(dialog_path(target.clone(), theme)),
                )
                .footer(
                    dialog_footer(theme).children(options.iter().enumerate().map(
                        |(index, option)| {
                            let choice = choice.clone();
                            let button = pointer_button(("transfer-conflict-choice", index))
                                .label(option.label().clone());
                            let button = if index == 3 && skip_batch != Some(index) {
                                button.primary()
                            } else {
                                button
                            };
                            button.on_click(move |_, window, cx| {
                                if let Some(send) = choice.borrow_mut().take() {
                                    let _ = send.send(index);
                                }
                                window.close_dialog(cx);
                            })
                        },
                    )),
                )
                .on_close(move |_, _, _| {
                    if let Some(send) = cancel.borrow_mut().take() {
                        let _ = send.send(0);
                    }
                })
        });
        let generation = self.connection_generation;
        self.picker = Some(cx.spawn_in(window, async move |panel, cx| {
            let answer = response.await;
            let _ = panel.update_in(cx, |panel, window, cx| {
                if generation != panel.connection_generation { return; }
                panel.picker = None;
                if answer.as_ref().ok().copied().is_some_and(|answer| skip_batch == Some(answer)) {
                    for item in panel.transfers.iter_mut().filter(|item| item.batch == batch) {
                        item.skip_batch_conflicts = true;
                        if matches!(item.state, TransferState::Conflict) { item.state = TransferState::Skipped; }
                    }
                    panel.settle_download_notices();
                    cx.notify();
                    return;
                }
                match answer {
                Ok(1) => {
                    if let Some(transfer) = panel.transfers.iter_mut().find(|transfer| {
                        transfer.id == id && matches!(transfer.state, TransferState::Conflict)
                    }) {
                        transfer.state = TransferState::Skipped;
                        panel.settle_download_notices();
                        cx.notify();
                    }
                }
                Ok(2) => panel.save_conflict_under_new_name(id, window, cx),
                Ok(3) => {
                    if let Some((remote, local)) = local_file {
                        panel.prepare_local_overwrite(id, remote, local, window, cx);
                    } else if let Some((local, remote)) = remote_file {
                        panel.prepare_remote_overwrite(id, local, remote, window, cx);
                    } else if let Some(tree) = merge_tree {
                        if panel.transfers.iter().any(|item| item.state.active() && matches!(item.paths, TransferPaths::MergeTree { .. })) {
                            panel.queue_notice("当前已有目录合并在等待或进行中，请完成后再开始下一批。", cx);
                            return;
                        }
                        if matches!(&tree, TransferPaths::Upload { remote, .. } if remote_parent(remote) != panel.loaded_remote_directory()) {
                            panel.queue_notice("远程目录已变化，请重新核对合并目标。", cx);
                            return;
                        }
                        let target = TransferPaths::MergeTree { tree: Box::new(tree), directory_scope: panel.upload_review_scope.child_token() };
                        panel.replace_conflict_target(id, target, window, cx);
                    }
                }
                _ => {}
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn prompt_merge_conflict(
        &mut self,
        request: TreeMergeRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (options, title, detail, answer) = match request {
            TreeMergeRequest::Conflict {
                source,
                target,
                may_replace,
                answer,
            } => {
                let mut options = vec![
                    PromptButton::Cancel("取消整个目录传输".into()),
                    PromptButton::Other("跳过此文件".into()),
                    PromptButton::Other("跳过本批剩余冲突".into()),
                    PromptButton::Other("以新名称传输".into()),
                ];
                if may_replace {
                    options.push(PromptButton::Other("备份并覆盖…".into()));
                }
                (
                    options,
                    "目录合并发现同名目标",
                    format!("来源 {source}\n现有目标 {target}"),
                    MergePromptAnswer::Conflict(answer),
                )
            }
            TreeMergeRequest::ConfirmReplacement { detail, answer } => (
                vec![
                    PromptButton::Cancel("跳过此文件".into()),
                    PromptButton::Other("备份并覆盖".into()),
                ],
                "确认替换目录中的同名文件？",
                detail,
                MergePromptAnswer::Confirm(answer),
            ),
        };
        let reply = window.prompt(PromptLevel::Warning, title, Some(&detail), &options, cx);
        let generation = self.connection_generation;
        self.picker = Some(cx.spawn_in(window, async move |panel, cx| {
            let reply = reply.await.ok();
            let _ = panel.update_in(cx, |panel, window, cx| {
                if generation != panel.connection_generation {
                    return;
                }
                panel.picker = None;
                match answer {
                    MergePromptAnswer::Confirm(answer) => {
                        let _ = answer.send(reply == Some(1));
                    }
                    MergePromptAnswer::Conflict(answer) => {
                        if reply == Some(3) {
                            prompt_merge_rename(answer, window, cx);
                        } else {
                            let decision = match reply {
                                Some(1) => TreeMergeDecision::Skip,
                                Some(2) => TreeMergeDecision::SkipRemaining,
                                Some(4) => TreeMergeDecision::Overwrite,
                                _ => TreeMergeDecision::Cancel,
                            };
                            let _ = answer.send(decision);
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn prepare_remote_overwrite(
        &mut self,
        id: usize,
        local: PathBuf,
        remote: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((client, directory)) = self
            .client
            .clone()
            .zip(self.loaded_remote_directory().map(str::to_owned))
        else {
            return;
        };
        if self.picker.is_some() || remote_parent(&remote) != Some(directory.as_str()) {
            return;
        }
        let scope = self.upload_review_scope.child_token();
        let probe_scope = scope.clone();
        let probe_path = remote.clone();
        let generation = self.connection_generation;
        let probe = tokio_util::task::AbortOnDropHandle::new(self.runtime.spawn(async move {
            client
                .review_remote_upload(&probe_path, &directory, probe_scope)
                .await
        }));
        self.picker = Some(cx.spawn_in(window, async move |panel, cx| {
            let review = probe.await.unwrap_or_else(|_| Err(FileError::Other("远程文件核对任务已中断。".into())));
            let reply = panel.update_in(cx, |panel, window, cx| {
                if generation != panel.connection_generation || scope.is_cancelled() {
                    return None;
                }
                match review {
                    Ok(review) => {
                        let detail = format!(
                            "本机来源 {}\n远程目标 {remote}\n当前原件 {} 字节\nSHA-256 {}\n旧字节备份保留在同一远程目录，提交前复核目标。",
                            local.display(), review.bytes(), review.sha256()
                        );
                        let response = window.prompt(
                            PromptLevel::Warning,
                            "确认覆盖远程上传目标？",
                            Some(&detail),
                            &[PromptButton::Cancel("取消".into()), PromptButton::Other("备份并覆盖".into())],
                            cx,
                        );
                        Some((review, response))
                    }
                    Err(error) => {
                        panel.queue_notice(error.to_string(), cx);
                        None
                    }
                }
            }).ok().flatten();
            let accepted = if let Some((review, response)) = reply {
                matches!(response.await, Ok(1)).then_some(review)
            } else { None };
            let _ = panel.update_in(cx, |panel, window, cx| {
                if generation != panel.connection_generation { return; }
                panel.picker = None;
                if let Some(review) = accepted {
                    if scope.is_cancelled() || remote_parent(&remote) != panel.loaded_remote_directory() {
                        panel.queue_notice("远程目录已变化，请重新核对上传目标。", cx);
                    } else {
                        panel.replace_conflict_target(id, TransferPaths::ReplaceUpload {
                            local, remote, review: Arc::new(review), directory_scope: scope,
                        }, window, cx);
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn prepare_local_overwrite(
        &mut self,
        id: usize,
        remote: String,
        local: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.picker.is_some() {
            return;
        }
        let probe_path = local.clone();
        let generation = self.connection_generation;
        let probe = tokio_util::task::AbortOnDropHandle::new(
            self.runtime
                .spawn(async move { local_file_version(&probe_path).await }),
        );
        self.picker = Some(cx.spawn_in(window, async move |panel, cx| {
            let result = probe
                .await
                .unwrap_or_else(|_| Err(FileError::Other("本机文件核对任务已中断。".into())));
            let _ = panel.update_in(cx, |panel, window, cx| {
                if panel.connection_generation != generation {
                    return;
                }
                panel.picker = None;
                match result {
                    Ok(expected) => {
                        let detail = format!(
                            "目标 {}。原文件备份放在同一目录，传输完成前保留原目标。",
                            local.display()
                        );
                        let response = window.prompt(
                            PromptLevel::Warning,
                            "确认覆盖本机下载目标？",
                            Some(&detail),
                            &[
                                PromptButton::Cancel("取消".into()),
                                PromptButton::Other("备份并覆盖".into()),
                            ],
                            cx,
                        );
                        cx.spawn_in(window, async move |panel, cx| {
                            if matches!(response.await, Ok(1)) {
                                let _ = panel.update_in(cx, |panel, window, cx| {
                                    panel.replace_conflict_target(
                                        id,
                                        TransferPaths::ReplaceDownload {
                                            remote,
                                            local,
                                            expected: Arc::new(expected),
                                        },
                                        window,
                                        cx,
                                    );
                                });
                            }
                        })
                        .detach();
                    }
                    Err(error) => panel.queue_notice(error.to_string(), cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn save_conflict_under_new_name(
        &mut self,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(transfer) = self.transfers.iter().find(|transfer| {
            transfer.id == id
                && transfer.belongs_to_connection(self.connection_generation)
                && matches!(transfer.state, TransferState::Conflict)
        }) else {
            return;
        };
        match &transfer.paths {
            TransferPaths::Download {
                remote,
                tree: false,
                ..
            }
            | TransferPaths::ReplaceDownload { remote, .. } => {
                let entry = FileEntry {
                    name: transfer.name.clone(),
                    path: remote.clone(),
                    kind: EntryKind::File,
                    permissions: None,
                    modified: None,
                    size: transfer.progress.total,
                    size_reported: false,
                };
                self.choose_download_target(entry, Some(id), window, cx);
            }
            paths => Self::rename_destination_dialog(id, paths.clone(), window, cx),
        }
    }

    fn rename_destination_dialog(
        id: usize,
        paths: TransferPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(current_name) = paths.target_name().map(str::to_owned) else {
            return;
        };
        let action = paths.direction();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(current_name));
        let panel = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = WorkspaceTheme::read(cx);
            let rename_input = input.clone();
            let panel = panel.clone();
            let paths = paths.clone();
            let confirm = move |window: &mut Window, cx: &mut App| {
                let value = rename_input.read(cx).value();
                let target = match paths.change_name(&value) {
                    Ok(target) => target,
                    Err(error) => {
                        let _ =
                            panel.update(cx, |panel, cx| panel.queue_notice(error.to_string(), cx));
                        return false;
                    }
                };
                let _ = panel.update(cx, |panel, cx| {
                    panel.replace_conflict_target(id, target, window, cx)
                });
                true
            };
            let click = confirm.clone();
            workbench_dialog(dialog, px(580.), theme)
                .title(format!("以新名称{action}"))
                .child(
                    dialog_body(theme)
                        .child("现有目标已保留，请输入同一目录内的新名称。")
                        .child(crate::dialog_style::labeled_field(
                            "新名称",
                            Input::new(&input).aria_label("新名称"),
                        )),
                )
                .footer(
                    dialog_footer(theme)
                        .child(
                            pointer_button("cancel-transfer-rename")
                                .label("取消")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            pointer_button("confirm-transfer-rename")
                                .label(action)
                                .primary()
                                .on_click(move |_, window, cx| {
                                    if click(window, cx) {
                                        window.close_dialog(cx);
                                    }
                                }),
                        ),
                )
                .on_ok(move |_, window, cx| confirm(window, cx))
        });
    }

    fn replace_conflict_target(
        &mut self,
        id: usize,
        target: TransferPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.client.is_none() {
            return;
        }
        if let Some(transfer) = self.transfers.iter_mut().find(|transfer| {
            transfer.id == id
                && transfer.belongs_to_connection(self.connection_generation)
                && matches!(transfer.state, TransferState::Conflict)
        }) {
            transfer.change_target(target);
            self.queue_error = None;
            self.queue_notice_is_info = false;
            self.run_next_transfer(window, cx);
            cx.notify();
        }
    }

    pub(super) fn queue_notice(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.queue_error = Some(message.into());
        self.queue_notice_is_info = false;
        self.queue_visible = true;
        cx.notify();
    }

    pub(super) fn clear_finished(&mut self, cx: &mut Context<Self>) {
        let waiting: BTreeSet<_> = self
            .transfers
            .iter()
            .filter(|item| item.state.active() || matches!(item.state, TransferState::Conflict))
            .map(|item| item.batch)
            .collect();
        self.transfers
            .retain(|transfer| !transfer.state.settled() || waiting.contains(&transfer.batch));
        self.queue_error = None;
        self.queue_notice_is_info = false;
        self.settle_download_notices();
        cx.notify();
    }

    pub(super) fn dismiss_transfer_issue(&mut self, id: usize, cx: &mut Context<Self>) {
        self.transfers
            .retain(|transfer| transfer.id != id || transfer.state.active());
        self.settle_download_notices();
        cx.notify();
    }

    pub(super) fn can_retry(&self, transfer: &Transfer) -> bool {
        #[cfg(feature = "mcp")]
        if matches!(transfer.paths, TransferPaths::Mcp { .. }) {
            return false;
        }
        if self.client.is_none() {
            return false;
        }
        if matches!(transfer.state, TransferState::Conflict) {
            return transfer.belongs_to_connection(self.connection_generation);
        }
        transfer.retry_source.is_some()
            && (transfer.belongs_to_connection(self.connection_generation)
                || transfer
                    .original_identity
                    .as_ref()
                    .zip(self.remote_identity.as_ref())
                    .is_some_and(|(a, b)| a == b))
    }
}

enum MergePromptAnswer {
    Conflict(oneshot::Sender<TreeMergeDecision>),
    Confirm(oneshot::Sender<bool>),
}

fn prompt_merge_rename(
    answer: oneshot::Sender<TreeMergeDecision>,
    window: &mut Window,
    cx: &mut Context<FilePanel>,
) {
    let name = cx.new(|cx| InputState::new(window, cx).placeholder("新的文件名"));
    let answer = Rc::new(RefCell::new(Some(answer)));
    let panel = cx.weak_entity();
    window.open_dialog(cx, move |dialog, _, cx| {
        let theme = WorkspaceTheme::read(cx);
        let submit = {
            let answer = answer.clone();
            let name = name.clone();
            let panel = panel.clone();
            move |cx: &mut App| {
                let value = name.read(cx).value();
                if let Err(error) = join_remote_path("/", &value) {
                    let _ = panel.update(cx, |panel, cx| panel.queue_notice(error.to_string(), cx));
                    return false;
                }
                if let Some(answer) = answer.borrow_mut().take() {
                    let _ = answer.send(TreeMergeDecision::Rename(value.to_string()));
                }
                true
            }
        };
        let click = submit.clone();
        let cancel = answer.clone();
        workbench_dialog(dialog, px(580.), theme)
            .title("以新名称传输此文件")
            .child(dialog_body(theme).child(crate::dialog_style::labeled_field(
                "新的文件名",
                Input::new(&name).aria_label("新的文件名"),
            )))
            .footer(
                dialog_footer(theme)
                    .child(
                        pointer_button("merge-rename-cancel")
                            .label("跳过此文件")
                            .on_click(move |_, window, cx| {
                                if let Some(answer) = cancel.borrow_mut().take() {
                                    let _ = answer.send(TreeMergeDecision::Skip);
                                }
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        pointer_button("merge-rename-submit")
                            .label("以新名称传输")
                            .primary()
                            .on_click(move |_, window, cx| {
                                if click(cx) {
                                    window.close_dialog(cx);
                                }
                            }),
                    ),
            )
            .on_ok(move |_, _, cx| submit(cx))
    });
}

async fn prepare_drop_jobs(
    paths: Vec<PathBuf>,
    directory: &str,
    allowed_root: Option<&Path>,
) -> Result<Vec<(String, TransferPaths)>, FileError> {
    let root = match allowed_root {
        Some(root) => Some(
            tokio::fs::canonicalize(root)
                .await
                .map_err(|_| FileError::Other("无法核实本机选定目录，未开始上传。".into()))?,
        ),
        None => None,
    };
    let mut jobs = Vec::with_capacity(paths.len());
    for path in paths {
        let entry = stat_local(&path)
            .await?
            .ok_or_else(|| FileError::Other("拖入的本机文件或目录已不存在。".into()))?;
        if !matches!(entry.kind, EntryKind::File | EntryKind::Directory) {
            return Err(FileError::Other(
                "只能拖入普通文件或目录，链接不会上传。".into(),
            ));
        }
        if let Some(root) = &root {
            let resolved = tokio::fs::canonicalize(&path)
                .await
                .map_err(|_| FileError::Other("无法核实拖入的本机路径，未开始上传。".into()))?;
            if !resolved.starts_with(root) {
                return Err(FileError::Other(
                    "拖入项目已离开本机选定目录，未开始上传。".into(),
                ));
            }
        }
        let transfer = TransferPaths::upload(path, directory, entry.kind == EntryKind::Directory)?;
        jobs.push((entry.name, transfer));
    }
    Ok(jobs)
}

fn safe_suggested_name(name: &str) -> Option<&str> {
    // A remote basename may contain path separators or reserved device names on Windows.
    join_local_path(Path::new("."), name).ok().map(|_| name)
}

#[cfg(test)]
mod tests {
    #[test]
    fn download_notices_wait_for_batch_and_emit_only_one_nonzero_count() {
        let mut notices = super::DownloadNotices::default();
        notices.settle([(7, (true, 1, None)), (8, (false, 0, None))].into());
        assert!(notices.recent.is_empty());
        notices.settle([(7, (false, 2, None)), (8, (false, 0, None))].into());
        assert_eq!(
            notices
                .recent
                .iter()
                .map(|notice| (notice.sequence, notice.count))
                .collect::<Vec<_>>(),
            [(1, 2)]
        );
        notices.settle(
            [
                (7, (false, 2, None)),
                (8, (false, 0, None)),
                (9, (false, 1, None)),
            ]
            .into(),
        );
        assert_eq!(
            notices
                .recent
                .iter()
                .map(|notice| (notice.sequence, notice.count))
                .collect::<Vec<_>>(),
            [(1, 2), (2, 1)]
        );
    }
    use super::{QueueFilter, TransferState};

    #[test]
    fn transfer_categories_keep_cancelled_done_and_review_distinct_from_failure() {
        let states = [
            TransferState::Pending,
            TransferState::Running(Default::default()),
            TransferState::Finished,
            TransferState::Cancelled,
            TransferState::Skipped,
            TransferState::Failed("fixture fail".into()),
            TransferState::Conflict,
            TransferState::NeedsVerification("fixture needs verification".into()),
        ];
        let counts = QueueFilter::ALL
            .map(|filter| states.iter().filter(|state| filter.accepts(state)).count());
        assert_eq!(counts, [8, 1, 1, 3, 1, 2]);
        let preserved = states
            .iter()
            .filter(|state| !state.settled())
            .map(TransferState::group)
            .collect::<Vec<_>>();
        assert_eq!(
            preserved,
            [
                QueueFilter::Waiting,
                QueueFilter::Running,
                QueueFilter::Failed,
                QueueFilter::NeedsReview,
                QueueFilter::NeedsReview
            ]
        );
    }
    use std::{fs, path::PathBuf};

    use super::{
        Duration, Instant, TransferPaths, TransferProgress, TransferRate, prepare_drop_jobs,
        safe_suggested_name,
    };

    #[test]
    fn transfer_speed_uses_positive_samples_and_hides_stale_or_finished_estimates() {
        let started = Instant::now();
        let mut rate = TransferRate::default();
        let progress = |transferred| TransferProgress {
            transferred,
            total: 4096,
        };
        rate.observe(started, progress(0));
        rate.observe(started + Duration::from_millis(500), progress(1024));
        assert_eq!(
            rate.estimate_remaining(progress(1024), started + Duration::from_secs(1)),
            Some((2048, 2))
        );
        assert_eq!(
            rate.estimate_remaining(progress(4096), started + Duration::from_secs(1)),
            None
        );
        assert_eq!(
            rate.estimate_remaining(progress(1024), started + Duration::from_secs(4)),
            None
        );
    }

    struct DropFixture(PathBuf);
    impl DropFixture {
        fn new() -> Self {
            let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
                "myshelltool-drop-test-{:032x}",
                rand::random::<u128>()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for DropFixture {
        fn drop(&mut self) {
            let _ = fs::remove_file(self.0.join("fixture.txt"));
            let _ = fs::remove_dir(self.0.join("fixture-directory"));
            let _ = fs::remove_dir(&self.0);
        }
    }

    #[tokio::test]
    async fn dropped_files_and_directories_keep_the_reviewed_remote_target() {
        let fixture = DropFixture::new();
        let file = fixture.0.join("fixture.txt");
        let folder = fixture.0.join("fixture-directory");
        fs::write(&file, b"fixture").unwrap();
        fs::create_dir(&folder).unwrap();
        let remote = "/received";
        let jobs = prepare_drop_jobs(vec![file.clone(), folder.clone()], remote, Some(&fixture.0))
            .await
            .unwrap();
        assert!(
            matches!(&jobs[0].1, TransferPaths::Upload { local, remote, tree: false }
            if local == &file && remote == "/received/fixture.txt")
        );
        assert!(
            matches!(&jobs[1].1, TransferPaths::Upload { local, remote, tree: true }
            if local == &folder && remote == "/received/fixture-directory")
        );
        assert!(
            prepare_drop_jobs(vec![file.clone()], remote, Some(&folder))
                .await
                .is_err()
        );
        assert!(
            prepare_drop_jobs(vec![file, fixture.0.join("missing.txt")], remote, None)
                .await
                .is_err()
        );
        assert!(
            prepare_drop_jobs(vec![PathBuf::from("relative.txt")], remote, None)
                .await
                .is_err()
        );
    }

    #[test]
    fn conflict_retry_keeps_the_source_and_directory_and_only_changes_the_target_name() {
        let upload = TransferPaths::Upload {
            local: PathBuf::from("fixture/original"),
            remote: "/fixture/original".into(),
            tree: true,
        };
        assert!(upload.change_name("original").is_err());
        assert!(upload.change_name("../outside").is_err());
        let TransferPaths::Upload {
            local,
            remote,
            tree,
        } = upload.change_name("alternative").unwrap()
        else {
            panic!("updating a destination must preserve the transfer direction");
        };
        assert_eq!(local, PathBuf::from("fixture/original"));
        assert_eq!(remote, "/fixture/alternative");
        assert!(tree);

        let download = TransferPaths::Download {
            remote: "/fixture/original".into(),
            local: PathBuf::from("fixture/original"),
            tree: true,
        };
        assert!(download.change_name("../outside").is_err());
        let TransferPaths::Download {
            local,
            remote,
            tree,
        } = download.change_name("alternative").unwrap()
        else {
            panic!("updating a destination must preserve the transfer direction");
        };
        assert_eq!(local, PathBuf::from("fixture/alternative"));
        assert_eq!(remote, "/fixture/original");
        assert!(tree);
    }

    #[test]
    fn local_save_suggestion_refuses_a_remote_name_with_path_components() {
        assert_eq!(safe_suggested_name("sample.txt"), Some("sample.txt"));
        assert_eq!(safe_suggested_name("../sample.txt"), None);
        assert_eq!(safe_suggested_name("directory/sample.txt"), None);
    }
}
