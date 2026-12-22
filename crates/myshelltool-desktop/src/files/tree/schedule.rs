use std::{collections::HashMap, sync::Arc};

use tokio::{
    sync::mpsc,
    task::{Id, JoinError, JoinSet},
};

use super::{
    DestinationDirectory, FileClient, FileError, TransferControl, TreeMergeRequest, TreePath,
    TreeSummary, other, quiet, send_progress,
};
use crate::files::transfer_targets::{Target, TargetLocks};

struct TreeFile {
    index: usize,
    relative: Vec<String>,
    source: TreePath,
    destination: TreePath,
    parent: TreePath,
}

type Settled = Result<(Id, Result<u64, FileError>), JoinError>;
type Merge<'a> = (&'a DestinationDirectory, &'a mpsc::Sender<TreeMergeRequest>);

pub(super) struct TreeFiles<'a> {
    client: &'a FileClient,
    source: &'a TreePath,
    destination: &'a TreePath,
    control: &'a TransferControl,
    worker: TransferControl,
    summary: &'a mut TreeSummary,
    total: u64,
    // The tree already owns the process-wide reservation. A separate lock
    // prevents its children from racing for case aliases under that reservation.
    targets: Arc<TargetLocks>,
    tasks: JoinSet<Result<u64, FileError>>,
    running: HashMap<Id, TreeFile>,
    conflicts: Vec<TreeFile>,
    failure: Option<FileError>,
}

impl<'a> TreeFiles<'a> {
    pub(super) fn new(
        client: &'a FileClient,
        source: &'a TreePath,
        destination: &'a TreePath,
        control: &'a TransferControl,
        summary: &'a mut TreeSummary,
        total: u64,
    ) -> Self {
        Self {
            client,
            source,
            destination,
            control,
            summary,
            total,
            worker: TransferControl {
                cancel: control.cancel.child_token(),
                ..quiet(control)
            },
            targets: Arc::new(TargetLocks::new()),
            tasks: JoinSet::new(),
            running: HashMap::new(),
            conflicts: Vec::new(),
            failure: None,
        }
    }

    pub(super) async fn copy(
        mut self,
        files: &[Vec<String>],
        blocked: &[Vec<String>],
        merge: Option<Merge<'_>>,
    ) -> Result<(), FileError> {
        let mut pending = files.iter().enumerate().peekable();
        let mut skip_remaining = false;
        loop {
            while let Some(done) = self.tasks.try_join_next_with_id() {
                self.settle(done, merge.is_some());
            }
            if self.failure.is_some()
                || (self.tasks.is_empty() && self.conflicts.is_empty() && pending.peek().is_none())
            {
                break;
            }
            if let Err(error) = self.client.check_transfer(self.control) {
                self.stop(error);
                break;
            }
            if !self.conflicts.is_empty() {
                // Settle every launched file before presenting any decision.
                // Launch nothing further until all known conflicts are resolved.
                while let Some(done) = self.tasks.join_next_with_id().await {
                    self.settle(done, true);
                }
                if self.failure.is_some() {
                    break;
                }
                let Some(merge) = merge else {
                    self.stop(FileError::Conflict);
                    break;
                };
                let mut conflicts = std::mem::take(&mut self.conflicts);
                conflicts.sort_by_key(|file| file.index);
                for file in conflicts {
                    if let Err(error) = self.resolve(file, merge, &mut skip_remaining).await {
                        self.stop_file(error);
                        break;
                    }
                }
                continue;
            }
            let limit = self.worker.slots.as_ref().map_or(1, |slots| slots.limit());
            if self.tasks.len() >= limit || pending.peek().is_none() {
                if let Some(done) = self.tasks.join_next_with_id().await {
                    self.settle(done, merge.is_some());
                }
                continue;
            }
            if let Some((index, relative)) = pending.next() {
                if blocked.iter().any(|parts| relative.starts_with(parts)) {
                    self.summary.files_skipped += 1;
                    continue;
                }
                if let Err(error) = self.schedule(index, relative, merge).await {
                    self.stop_file(error);
                }
            }
        }
        while let Some(done) = self.tasks.join_next_with_id().await {
            self.settle(done, false);
        }
        if !self.summary.unconfirmed.is_empty() {
            return Err(FileError::CommitUnconfirmed(format!(
                "请逐项核对以下目标后再操作。\n{}",
                self.summary.unconfirmed.join("\n")
            )));
        }
        self.failure.map_or(Ok(()), Err)
    }

    async fn schedule(
        &mut self,
        index: usize,
        relative: &[String],
        merge: Option<Merge<'_>>,
    ) -> Result<(), FileError> {
        let (_, parent) = relative
            .split_last()
            .ok_or_else(|| other("目录路径无效。"))?;
        let file = TreeFile {
            index,
            relative: relative.to_owned(),
            source: self.source.relative(relative)?,
            destination: self.destination.relative(relative)?,
            parent: self.destination.relative(parent)?,
        };
        if let Some((root, _)) = merge {
            self.client.verify_merge_root(root).await?;
            if self.client.tree_kind(&file.destination).await?.is_some() {
                self.conflicts.push(file);
                return Ok(());
            }
        }
        self.client.check_transfer(&self.worker)?;
        let client = self.client.clone();
        let control = self.worker.clone();
        let source = self.source.clone();
        let destination = self.destination.clone();
        let relative = file.relative.clone();
        let source_file = file.source.clone();
        let target_file = file.destination.clone();
        let targets = self.targets.clone();
        let merge_root = merge.map(|(root, _)| root.clone());
        let can_merge = merge.is_some();
        let id = self
            .tasks
            .spawn(async move {
                let result = async {
                    let target = match &target_file {
                        TreePath::Local(path) => Target::Local(path.clone()),
                        TreePath::Remote(path) => client.remote_target(path.clone()),
                    };
                    let _reservation = client
                        .wait_transfer_target(targets.acquire(target), &control.cancel)
                        .await?;
                    client.verify_tree_parent(&source, &relative).await?;
                    client.verify_tree_parent(&destination, &relative).await?;
                    if let Some(root) = &merge_root {
                        client.verify_merge_root(root).await?;
                    }
                    client
                        .copy_new_tree_file(&source_file, &target_file, &control)
                        .await
                }
                .await;
                if result
                    .as_ref()
                    .is_err_and(|error| !can_merge || *error != FileError::Conflict)
                {
                    control.cancel.cancel();
                }
                result
            })
            .id();
        self.running.insert(id, file);
        Ok(())
    }

    async fn resolve(
        &mut self,
        file: TreeFile,
        (root, decisions): Merge<'_>,
        skip_remaining: &mut bool,
    ) -> Result<(), FileError> {
        self.client
            .verify_tree_parent(self.source, &file.relative)
            .await?;
        self.client
            .verify_tree_parent(self.destination, &file.relative)
            .await?;
        match self
            .client
            .merge_tree_file(
                file.source,
                file.destination,
                &file.parent,
                root,
                &self.worker,
                decisions,
                skip_remaining,
            )
            .await?
        {
            Some((bytes, backup)) => self.completed(bytes, backup),
            None => self.summary.files_skipped += 1,
        }
        Ok(())
    }

    fn settle(&mut self, settled: Settled, can_merge: bool) {
        let (id, result) = match settled {
            Ok(outcome) => outcome,
            Err(error) => (
                error.id(),
                Err(FileError::CommitUnconfirmed(
                    "子任务未返回结果，无法确认目标是否已提交。".into(),
                )),
            ),
        };
        let Some(file) = self.running.remove(&id) else {
            self.stop_file(FileError::CommitUnconfirmed(
                "目录子任务的目标记录缺失。".into(),
            ));
            return;
        };
        match result {
            Ok(bytes) => self.completed(bytes, None),
            Err(FileError::Conflict) if can_merge && self.failure.is_none() => {
                self.conflicts.push(file);
            }
            Err(error) => self.stop_file(target_error(&file.destination, error)),
        }
    }

    fn completed(&mut self, bytes: u64, backup: Option<String>) {
        self.summary.files_completed += 1;
        if let Some(backup) = backup {
            self.summary.backups.push(backup);
        }
        self.summary.bytes = self.summary.bytes.saturating_add(bytes);
        send_progress(self.control, self.summary.bytes, self.total);
    }

    fn stop_file(&mut self, error: FileError) {
        match &error {
            FileError::CommitUnconfirmed(detail) => self.summary.unconfirmed.push(detail.clone()),
            FileError::Cancelled => {}
            _ => self.summary.files_failed += 1,
        }
        self.stop(error);
    }

    fn stop(&mut self, error: FileError) {
        if self.failure.is_none()
            || (self.failure == Some(FileError::Cancelled) && error != FileError::Cancelled)
        {
            self.failure = Some(error);
            self.worker.cancel.cancel();
        }
    }
}

pub(super) fn target_error(target: &TreePath, error: FileError) -> FileError {
    match error {
        FileError::CommitUnconfirmed(detail) => FileError::CommitUnconfirmed(format!(
            "{} · {detail}",
            target
                .display_path()
                .unwrap_or_else(|_| format!("{target:?}"))
        )),
        error => error,
    }
}
