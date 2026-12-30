//! Operations on saved, verified assets. A job never inherits the active GUI selection.
mod artifacts;
mod dispatch;
mod queries;

use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::{
    ApprovalChannel, Audit, McpAuditOutcome, Operation, agent_files, agent_jobs,
    policy::{PolicyMode, PolicyStore},
};
use crate::{
    files::{FileClient, RemoteRecycle, TransferSlots},
    transport::{DiagnosticClient, RemoteForwardConfig},
};

type Reply<T> = Result<T, Value>;
fn error(code: &str, message: &str) -> Value {
    json!({"code":code, "message":message, "retryable":false})
}
fn denied() -> Value {
    error(
        "scope_denied",
        "当前资产、调用会话或授权已失效。请重新核对授权及资产列表。",
    )
}

pub(crate) enum UiRequest {
    Source {
        id: String,
        kind: SourceKind,
        reply: oneshot::Sender<Option<Source>>,
    },
    CheckPath {
        path: String,
        reply: oneshot::Sender<bool>,
    },
    Confirm(Review),
}

pub(crate) struct Review {
    pub id: u128,
    pub title: String,
    pub detail: String,
    pub reply: oneshot::Sender<bool>,
}
#[derive(Clone, Copy)]
pub(crate) enum SourceKind {
    Files,
    Diagnostics,
    Forward,
}
pub(crate) enum Source {
    Files(FileClient),
    Diagnostics(DiagnosticClient),
    Saved(Box<RemoteForwardConfig>),
}

#[derive(Clone)]
pub(crate) struct Activity {
    pub started: std::time::Instant,
    pub elapsed: Option<Duration>,
    owner: [u8; 32],
    identity: String,
    pub id: String,
    pub label: String,
    pub action: String,
    pub status: String,
    pub bytes: u64,
    pub total: u64,
    pub cancel: Option<CancellationToken>,
}
pub(crate) struct Recovery {
    pub identity: String,
    pub label: String,
    pub client: FileClient,
    pub receipt: RemoteRecycle,
}
#[derive(Clone)]
struct Target {
    identity: String,
    label: String,
    revoke: CancellationToken,
}
#[derive(Clone)]
pub(crate) struct Bridge {
    profile: PathBuf,
    tx: mpsc::Sender<UiRequest>,
    targets: Arc<Mutex<HashMap<String, Target>>>,
    slots: TransferSlots,
    journal: Arc<Mutex<Option<artifacts::Store>>>,
    pub activities: Arc<Mutex<VecDeque<Activity>>>,
    pub recovered: Arc<Mutex<Vec<Recovery>>>,
}
impl Bridge {
    pub fn new(profile: PathBuf) -> (Self, mpsc::Receiver<UiRequest>) {
        let (tx, rx) = mpsc::channel(64);
        (
            Self {
                profile,
                tx,
                targets: Default::default(),
                slots: Default::default(),
                activities: Default::default(),
                recovered: Default::default(),
                journal: Default::default(),
            },
            rx,
        )
    }
    pub fn set_limit(&self, limit: usize) {
        self.slots.set_limit(limit);
    }
    pub fn cleanup_summary(&self) -> Option<String> {
        self.journal.lock().ok()?.as_ref()?.summary()
    }
    pub fn cleanup_details(&self) -> Vec<String> {
        self.journal
            .lock()
            .ok()
            .and_then(|store| store.as_ref().map(artifacts::Store::details))
            .unwrap_or_default()
    }
    pub fn bind(&self, values: Vec<(String, String, String)>) {
        if let Ok(mut previous) = self.targets.lock() {
            let mut next = HashMap::new();
            for (id, identity, label) in values {
                let revoke = match previous.get(&id) {
                    Some(old) if old.identity == identity => previous.remove(&id).unwrap().revoke,
                    _ => CancellationToken::new(),
                };
                next.insert(
                    id,
                    Target {
                        identity,
                        label,
                        revoke,
                    },
                );
            }
            for old in previous.values() {
                old.revoke.cancel();
            }
            *previous = next;
        }
    }
    fn target(&self, id: &str) -> Reply<Target> {
        self.targets
            .lock()
            .ok()
            .and_then(|map| map.get(id).cloned())
            .ok_or_else(denied)
    }
    async fn ask<T>(
        &self,
        timeout: u64,
        request: impl FnOnce(oneshot::Sender<T>) -> UiRequest,
    ) -> Reply<T> {
        let (reply, result) = oneshot::channel();
        self.tx
            .try_send(request(reply))
            .map_err(|_| error("busy", "本机请求队列正忙或工作台已关闭。"))?;
        tokio::time::timeout(Duration::from_secs(timeout), result)
            .await
            .map_err(|_| error("timeout", "等待原生工作台响应超时，未批准操作。"))?
            .map_err(|_| denied())
    }
}

pub(super) struct Runtime {
    shared: Arc<Shared>,
    files: Arc<agent_files::Files>,
    jobs: Arc<agent_jobs::Jobs>,
}
struct Shared {
    approvals: ApprovalChannel,
    bridge: Bridge,
    stop: CancellationToken,
    audit: Arc<Audit>,
    policy: PolicyStore,
    artifacts: artifacts::Store,
    grants: Mutex<HashMap<(String, u64, u64, bool, [u8; 32]), CancellationToken>>,
}
#[derive(Clone)]
pub(super) struct Context {
    shared: Arc<Shared>,
    owner: [u8; 32],
    revision: u64,
    policy_revision: u64,
    mode: PolicyMode,
    task: Option<Arc<artifacts::Use>>,
    temporary: bool,
}
#[derive(Clone)]
pub(super) struct Asset {
    ctx: Context,
    id: String,
    local: bool,
    target: Target,
    cancel: CancellationToken,
}

impl Runtime {
    pub(super) fn new(
        approvals: ApprovalChannel,
        stop: CancellationToken,
        audit: Arc<Audit>,
    ) -> Option<Arc<Self>> {
        let bridge = approvals.bridge()?;
        let shared = Arc::new(Shared {
            artifacts: artifacts::Store::open(&bridge.profile),
            policy: PolicyStore::for_profile(&bridge.profile),
            bridge,
            approvals,
            stop: stop.clone(),
            audit,
            grants: Default::default(),
        });
        let weak = Arc::downgrade(&shared);
        if let Ok(mut view) = shared.bridge.journal.lock() {
            *view = Some(shared.artifacts.clone());
        }
        let jobs = Arc::new(agent_jobs::Jobs::default());
        let pending = Arc::downgrade(&jobs);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                }
                let Some(shared) = weak.upgrade() else { break };
                shared.recheck();
                if let Some(jobs) = pending.upgrade() {
                    jobs.prune();
                }
                shared.expire_tasks().await;
            }
        });
        Some(Arc::new(Self {
            shared,
            files: Default::default(),
            jobs,
        }))
    }
}

impl Shared {
    fn recheck(&self) {
        let entries = self
            .grants
            .lock()
            .map(|g| g.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        if entries.is_empty() {
            return;
        }
        let policy = self.policy.refresh();
        for (id, revision, version, local, owner) in entries {
            if (!policy.mode.is_enabled()
                || version != policy.revision()
                || self.approvals.agent_revision(&id, local) != Some(revision)
                || self.bridge.target(&id).is_err()
                || self.audit.issue().is_some())
                && let Ok(mut grants) = self.grants.lock()
                && let Some(token) = grants.remove(&(id, revision, version, local, owner))
            {
                token.cancel();
            }
        }
    }
}

impl Context {
    pub(super) fn owner(&self) -> [u8; 32] {
        self.owner
    }
    pub(super) fn mode(&self) -> PolicyMode {
        self.mode
    }
    pub(super) fn strict(&self) -> bool {
        self.mode == PolicyMode::Strict
    }
    pub(super) fn profile(&self) -> &Path {
        &self.shared.bridge.profile
    }
    fn current(&self) -> bool {
        if self.shared.stop.is_cancelled() || self.shared.audit.issue().is_some() {
            return false;
        }
        let policy = self.shared.policy.refresh();
        self.mode.is_enabled()
            && self.mode == policy.mode
            && policy.revision() == self.policy_revision
    }
    pub(super) fn asset(&self, id: &str, local: bool) -> Reply<Asset> {
        if !self.current() || self.shared.approvals.agent_revision(id, local) != Some(self.revision)
        {
            return Err(denied());
        }
        let target = self.shared.bridge.target(id)?;
        if target.revoke.is_cancelled()
            || self
                .task
                .as_ref()
                .is_some_and(|task| !task.matches(&target.identity))
        {
            return Err(denied());
        }
        let cancel = self
            .shared
            .grants
            .lock()
            .map_err(|_| denied())?
            .entry((
                id.to_owned(),
                self.revision,
                self.policy_revision,
                local,
                self.owner,
            ))
            .or_insert_with(|| self.shared.stop.child_token())
            .clone();
        if cancel.is_cancelled() {
            return Err(denied());
        }
        Ok(Asset {
            ctx: self.clone(),
            id: id.to_owned(),
            local,
            target,
            cancel,
        })
    }
    pub(super) async fn confirm(&self, title: &str, detail: &str) -> Reply<()> {
        if !self.current() {
            return Err(denied());
        }
        let approved = self
            .shared
            .bridge
            .ask(90, |reply| {
                UiRequest::Confirm(Review {
                    id: rand::random(),
                    title: title.to_owned(),
                    detail: detail.to_owned(),
                    reply,
                })
            })
            .await?;
        if !approved {
            return Err(error("refused", "本机未批准该操作，未执行。"));
        }
        self.current().then_some(()).ok_or_else(denied)
    }
}

impl Asset {
    pub(super) fn identity(&self) -> &str {
        &self.target.identity
    }
    pub(super) fn label(&self) -> &str {
        &self.target.label
    }
    pub(super) fn cancel(&self) -> CancellationToken {
        self.cancel.clone()
    }
    pub(super) fn slots(&self) -> TransferSlots {
        self.ctx.shared.bridge.slots.clone()
    }
    pub(super) fn current(&self) -> bool {
        !self.cancel.is_cancelled()
            && !self.target.revoke.is_cancelled()
            && self.ctx.current()
            && self
                .ctx
                .shared
                .approvals
                .agent_revision(&self.id, self.local)
                == Some(self.ctx.revision)
    }
    async fn source(&self, kind: SourceKind) -> Reply<Source> {
        if !self.current() {
            return Err(denied());
        }
        let source = self
            .ctx
            .shared
            .bridge
            .ask(10, |reply| UiRequest::Source {
                id: self.id.clone(),
                kind,
                reply,
            })
            .await?
            .ok_or_else(|| {
                error(
                    "connection_unavailable",
                    "未找到匹配的已连接会话或可用于后台连接的已保存身份。",
                )
            })?;
        if !self.current() {
            return Err(denied());
        }
        Ok(source)
    }
    pub(super) async fn files(&self) -> Reply<FileClient> {
        match self.source(SourceKind::Files).await? {
            Source::Files(client) => Ok(client),
            Source::Saved(config) => FileClient::background(*config, &self.cancel)
                .await
                .map_err(|reason| error("sftp_unavailable", &reason)),
            _ => Err(denied()),
        }
    }
    pub(super) async fn diagnostic(&self) -> Reply<DiagnosticClient> {
        match self.source(SourceKind::Diagnostics).await? {
            Source::Diagnostics(client) => Ok(client),
            Source::Saved(config) => DiagnosticClient::background(*config, &self.cancel)
                .await
                .map_err(|reason| error("ssh_unavailable", &reason)),
            _ => Err(denied()),
        }
    }
    pub(super) async fn forward_config(&self) -> Reply<RemoteForwardConfig> {
        match self.source(SourceKind::Forward).await? {
            Source::Saved(config) => Ok(*config),
            _ => Err(denied()),
        }
    }
    pub(super) async fn confirm(&self, title: &str, detail: &str) -> Reply<()> {
        if !self.current() {
            return Err(denied());
        }
        let text = format!("目标 {}\n{}", self.label(), detail);
        tokio::select! {
            biased;
            _=self.cancel.cancelled()=>return Err(denied()),
            _=self.target.revoke.cancelled()=>return Err(denied()),
            result=self.ctx.confirm(title,&text)=>result?,
        }
        self.current().then_some(()).ok_or_else(denied)
    }
    pub(super) async fn path_free(&self, path: &str) -> bool {
        self.ctx
            .shared
            .bridge
            .ask(10, |reply| UiRequest::CheckPath {
                path: path.to_owned(),
                reply,
            })
            .await
            .unwrap_or(false)
            && self.current()
    }
    pub(super) async fn recycled(&self, client: FileClient, receipt: RemoteRecycle) -> Reply<()> {
        if !self.current() {
            return Err(denied());
        }
        let mut items = self
            .ctx
            .shared
            .bridge
            .recovered
            .lock()
            .map_err(|_| denied())?;
        items.push(Recovery {
            identity: self.identity().to_owned(),
            label: self.label().to_owned(),
            client,
            receipt,
        });
        Ok(())
    }
    pub(super) fn audit(&self, action: &str, status: &str) -> Reply<()> {
        let valid = |s: &str| {
            !s.is_empty()
                && s.len() <= 64
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b":_-".contains(&b))
        };
        if !valid(action) || !valid(status) {
            return Err(error("audit_error", "审计类型无效。"));
        }
        let operation = Operation::ALL
            .into_iter()
            .chain([Operation::SftpUpload, Operation::SftpDownload])
            .find(|op| op.name() == action);
        let outcome = match status {
            "denied" | "refused" | "failed" => McpAuditOutcome::Refused,
            _ if action.contains("exec") => McpAuditOutcome::ApprovedRemoteCommand,
            _ if matches!(action, "sftp_upload" | "sftp_download") => match status {
                "completed" => McpAuditOutcome::TransferCompleted,
                "cancelled" => McpAuditOutcome::TransferCancelled,
                "unconfirmed" => McpAuditOutcome::TransferUnconfirmed,
                _ => McpAuditOutcome::ApprovedTransfer,
            },
            _ => McpAuditOutcome::ApprovedRead,
        };
        self.ctx
            .shared
            .audit
            .record_operation_with_summary(
                outcome,
                operation,
                Some(format!("agent:{action}:{status}")),
                None,
            )
            .then_some(())
            .ok_or_else(|| error("audit_error", "无法写入本机审计，已停止操作。"))
    }
    pub(super) fn progress(
        &self,
        id: &str,
        action: &str,
        status: &str,
        bytes: u64,
        total: u64,
        cancel: Option<CancellationToken>,
    ) {
        if let Ok(mut queue) = self.ctx.shared.bridge.activities.lock() {
            let key = |r: &Activity| {
                r.id == id
                    && r.identity == self.identity()
                    && r.owner == self.ctx.owner
                    && (r.action == action || (r.action == "task_begin" && action == "task_finish"))
            };
            let started = queue
                .iter()
                .position(key)
                .and_then(|index| queue.remove(index))
                .map_or_else(std::time::Instant::now, |r| r.started);
            let elapsed = (cancel.is_none() && status != "active").then(|| started.elapsed());
            queue.push_front(Activity {
                started,
                elapsed,
                id: id.to_owned(),
                owner: self.ctx.owner,
                identity: self.identity().into(),
                label: self.label().to_owned(),
                action: action.to_owned(),
                status: status.to_owned(),
                bytes,
                total,
                cancel,
            });
            while queue.len() > 100 {
                let Some(index) = queue.iter().rposition(|r| r.cancel.is_none()) else {
                    break;
                };
                queue.remove(index);
            }
        }
    }
}
