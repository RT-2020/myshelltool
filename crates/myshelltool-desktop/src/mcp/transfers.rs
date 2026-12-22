//! Short-lived GUI transfer requests and content-free receipts for one shared session.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde_json::{Map, Value, json};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

pub(crate) const MAX_BYTES: usize = 128 * 1024;
pub(crate) const PLAN_TTL: Duration = Duration::from_secs(90);
const JOB_LIMIT: usize = 12;
const RECEIPT_TTL: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub id: String,
    pub local: String,
    pub remote: String,
    pub intent: String,
}

impl Request {
    pub fn parse(args: &mut Map<String, Value>) -> Result<Self, &'static str> {
        let take = |args: &mut Map<String, Value>, key, limit| -> Result<String, &'static str> {
            args.remove(key)
                .and_then(|value| {
                    value
                        .as_str()
                        .filter(|s| {
                            !s.trim().is_empty()
                                && s.len() <= limit
                                && !s.chars().any(super::unsafe_display_char)
                        })
                        .map(str::to_owned)
                })
                .ok_or("请提供合法的路径、唯一传输编号和操作意图。")
        };
        let id = take(args, "transfer_id", 32)?;
        if !super::approval::valid_asset_id(&id) {
            return Err("传输编号需要 32 个小写十六进制字符。");
        }
        Ok(Self {
            id,
            local: take(args, "local_path", 1024)?,
            remote: take(args, "remote_path", 1024)?,
            intent: take(args, "intent", 512)?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum State {
    AwaitingApproval,
    Granted,
    Running,
    Complete { bytes: u64, sha256: String },
    Cancelled,
    Conflict,
    Unconfirmed,
    Failed,
}

impl State {
    pub fn terminal(&self) -> bool {
        !matches!(self, Self::AwaitingApproval | Self::Granted | Self::Running)
    }

    pub fn json(&self, id: &str) -> Value {
        match self {
            Self::Complete { bytes, sha256 } => {
                json!({"transfer_id":id,"status":"completed","bytes":bytes,"sha256":sha256})
            }
            state => json!({"transfer_id": id,"status":match state {
                Self::AwaitingApproval => "awaiting_approval", Self::Granted => "queued",
                Self::Running => "running", Self::Cancelled => "cancelled", Self::Conflict => "conflict",
                Self::Unconfirmed => "unconfirmed", Self::Failed => "failed", Self::Complete { .. } => unreachable!(),
            }}),
        }
    }
}

pub struct Job {
    pub cancel: CancellationToken,
    pub id: String,
    asset: String,
    state: watch::Sender<State>,
    deadline: Instant,
    created: Instant,
    scope: Option<super::approval::ScopeStamp>,
    current: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl Job {
    pub(super) fn matches_scope(&self, scope: super::approval::ScopeStamp) -> bool {
        self.scope == Some(scope)
    }
    pub(crate) fn state(&self) -> State {
        self.state.borrow().clone()
    }

    pub fn grant(&self) -> bool {
        self.state.send_if_modified(|state| {
            if self.cancel.is_cancelled()
                || self.deadline <= Instant::now()
                || *state != State::AwaitingApproval
            {
                return false;
            }
            *state = State::Granted;
            true
        })
    }

    pub async fn wait_grant(&self) -> bool {
        let mut states = self.state.subscribe();
        tokio::select! { biased;
            _ = self.cancel.cancelled() => false,
            state = states.wait_for(|state| *state != State::AwaitingApproval) => state.is_ok_and(|state| *state == State::Granted),
        }
    }

    pub fn start(&self) -> bool {
        if !self.scope_current() {
            self.stop();
            return false;
        }
        self.state.send_if_modified(|state| {
            if self.cancel.is_cancelled()
                || self.deadline <= Instant::now()
                || *state != State::Granted
            {
                return false;
            }
            *state = State::Running;
            true
        })
    }

    pub(crate) fn scope_current(&self) -> bool {
        !self.cancel.is_cancelled() && self.current.as_ref().is_none_or(|check| check())
    }

    pub fn stop(&self) {
        self.cancel.cancel();
        self.state.send_if_modified(|state| {
            if !matches!(state, State::AwaitingApproval | State::Granted) {
                return false;
            }
            *state = State::Cancelled;
            true
        });
    }

    pub(crate) fn finish(&self, outcome: State) {
        self.state.send_if_modified(|state| {
            if state.terminal() || !outcome.terminal() {
                return false;
            }
            *state = outcome;
            true
        });
    }

    pub(crate) async fn wait_done(&self) -> State {
        let mut states = self.state.subscribe();
        states
            .wait_for(State::terminal)
            .await
            .map(|state| state.clone())
            .unwrap_or(State::Unconfirmed)
    }
}

struct Lease {
    operation: super::Operation,
    asset: String,
    local: String,
    remote: String,
    deadline: Instant,
}

#[derive(Default)]
struct Registry {
    jobs: VecDeque<Arc<Job>>,
    lease: Option<Lease>,
}

#[derive(Default)]
pub(crate) struct Jobs(Mutex<Registry>);

impl Jobs {
    #[cfg(any(feature = "desktop", test))]
    pub fn arm(
        &self,
        operation: super::Operation,
        asset: String,
        local: String,
        remote: String,
        deadline: Instant,
    ) -> bool {
        let Ok(mut registry) = self.0.lock() else {
            return false;
        };
        registry.lease = Some(Lease {
            operation,
            asset,
            local,
            remote,
            deadline,
        });
        true
    }

    #[cfg(test)]
    pub fn create(
        &self,
        operation: super::Operation,
        request: Request,
        asset: String,
    ) -> Result<Arc<Job>, &'static str> {
        self.create_inner(operation, request, asset, None)
    }

    pub(super) fn create_scoped(
        &self,
        operation: super::Operation,
        request: Request,
        asset: String,
        scope: super::approval::ScopeStamp,
        current: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<Arc<Job>, &'static str> {
        self.create_inner(operation, request, asset, Some((scope, current)))
    }

    fn create_inner(
        &self,
        operation: super::Operation,
        request: Request,
        asset: String,
        scope: Option<(
            super::approval::ScopeStamp,
            Arc<dyn Fn() -> bool + Send + Sync>,
        )>,
    ) -> Result<Arc<Job>, &'static str> {
        let mut registry = self.0.lock().map_err(|_| "传输审批不可用。")?;
        let deadline = registry
            .lease
            .as_ref()
            .filter(|lease| {
                lease.deadline > Instant::now()
                    && lease.operation == operation
                    && lease.asset == asset
                    && lease.local == request.local
                    && lease.remote == request.remote
            })
            .map(|lease| lease.deadline)
            .ok_or("请在原生面板开启本机文件传输，并核对该会话唯一的来源和目的地。")?;
        if registry
            .jobs
            .iter()
            .any(|job| job.id == request.id || !job.state().terminal())
        {
            return Err("已有请求进行中，或此传输编号已使用。请使用新的编号。");
        }
        let (state, _) = watch::channel(State::AwaitingApproval);
        let job = Arc::new(Job {
            cancel: CancellationToken::new(),
            id: request.id,
            asset,
            state,
            deadline,
            created: Instant::now(),
            scope: scope.as_ref().map(|(stamp, _)| *stamp),
            current: scope.map(|(_, current)| current),
        });
        registry.lease = None;
        registry.jobs.push_back(job.clone());
        while registry.jobs.len() > JOB_LIMIT {
            registry.jobs.pop_front();
        }
        Ok(job)
    }

    pub fn get(&self, id: &str, asset: &str) -> Option<Arc<Job>> {
        self.0
            .lock()
            .ok()?
            .jobs
            .iter()
            .find(|job| job.id == id && job.asset == asset && job.created.elapsed() <= RECEIPT_TTL)
            .cloned()
    }

    pub fn revoke(&self) {
        if let Ok(mut registry) = self.0.lock() {
            registry.lease = None;
            for job in registry.jobs.iter().filter(|job| !job.state().terminal()) {
                job.stop();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::Operation;

    #[tokio::test]
    async fn scoped_mcp_file_transfer_expiry_or_revocation_prevents_late_queue_start() {
        let broker = Jobs::default();
        let request = Request {
            id: "a".repeat(32),
            local: "C:\\synthetic\\sample.txt".into(),
            remote: "/demo/sample.txt".into(),
            intent: "demo".into(),
        };
        let asset = "b".repeat(32);
        let arm = |deadline| {
            broker.arm(
                Operation::SftpUpload,
                asset.clone(),
                request.local.clone(),
                request.remote.clone(),
                deadline,
            )
        };
        assert!(arm(Instant::now()));
        assert!(
            broker
                .create(Operation::SftpUpload, request.clone(), asset.clone())
                .is_err()
        );
        assert!(arm(Instant::now() + Duration::from_secs(20)));
        let job = broker
            .create(Operation::SftpUpload, request.clone(), asset.clone())
            .unwrap();
        assert!(job.grant());
        assert!(broker.get(&request.id, &"c".repeat(32)).is_none());
        broker.revoke();
        assert!(!job.start());
        assert_eq!(job.wait_done().await, State::Cancelled);
        assert!(
            broker
                .create(Operation::SftpUpload, request, asset)
                .is_err()
        );
    }
}
