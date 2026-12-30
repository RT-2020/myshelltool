use std::{
    collections::HashSet,
    sync::atomic::{AtomicBool, Ordering},
};

use tokio::{sync::OwnedSemaphorePermit, time::timeout};

use crate::transport::{ShellEvent, ShellState};

use super::super::{Operation, approval::ShellCommand, policy::approval_required};
use super::*;

const INLINE_WAIT: Duration = Duration::from_secs(12);
const QUEUE_TIMEOUT: Duration = Duration::from_secs(120);
const JOB_TIMEOUT: Duration = Duration::from_secs(3600);
const MAX_TARGETS: usize = 64;
const MAX_BATCHES: usize = 64;
const BATCH_PARALLELISM: usize = 8;

pub(super) struct Batch {
    owner: Owner,
    created: Instant,
    entries: Vec<BatchEntry>,
}

#[derive(Clone)]
struct BatchEntry {
    target: String,
    result: BatchResult,
}

#[derive(Clone)]
enum BatchResult {
    Job(String),
    Duplicate,
    Rejected,
    AuditUnavailable,
}

impl Batch {
    pub(super) fn live(&self, jobs: &HashMap<String, Job>) -> bool {
        self.created.elapsed() < RECEIPT_TTL
            || self
                .entries
                .iter()
                .any(|entry| matches!(&entry.result, BatchResult::Job(id) if jobs.contains_key(id)))
    }
}

struct Run {
    // The request owns a workspace use until execution and receipt settle.
    context: Context,
    asset: Asset,
    key: String,
    binding: Binding,
    cancel: CancellationToken,
    batch_slot: Option<Arc<Semaphore>>,
    shell: ShellCommand,
    action: &'static str,
}

struct WorkspaceGuard<'a> {
    context: &'a Context,
    dispatched: Arc<AtomicBool>,
    settled: bool,
}

impl Drop for WorkspaceGuard<'_> {
    fn drop(&mut self) {
        if !self.settled && self.dispatched.load(Ordering::Acquire) {
            self.context.keep_workspace_for_review();
        }
    }
}

impl Jobs {
    pub(super) async fn execute(&self, ctx: Context, name: &str, mut args: Arguments) -> Reply {
        let asset_id = string(&mut args, "asset_id")?;
        let shell = parse_shell(&mut args)?;
        no_remaining(args)?;
        let asset = ctx.asset(&asset_id, false)?;
        let action = if name == "ssh_exec" {
            "ssh_exec"
        } else {
            "ssh_exec_async"
        };
        let approve = approval_required(ctx.mode(), Operation::SshExec, Some(&shell));
        if approve {
            let detail = review(&shell);
            asset.confirm("执行远端命令", &detail).await?;
        }
        asset.audit(action, if approve { "approved" } else { "auto_approved" })?;
        if !asset.current() {
            return Err(missing_reference());
        }
        let binding = Binding::new(&ctx, asset_id, &asset);
        let cancel = CancellationToken::new();
        let key = id();
        let mut change = {
            let mut store = self.store()?;
            store.prune();
            if store.jobs.len() >= MAX_JOBS {
                return Err(busy());
            }
            let job = Job::new(binding.clone(), cancel.clone());
            let change = job.change.subscribe();
            store.jobs.insert(key.clone(), job);
            change
        };
        self.spawn(Run {
            context: ctx.clone(),
            asset,
            key: key.clone(),
            binding: binding.clone(),
            cancel,
            batch_slot: None,
            shell,
            action,
        });
        if name == "ssh_exec" {
            let _ = timeout(INLINE_WAIT, change.wait_for(|finished| *finished)).await;
        }
        let current = binding.current(&ctx)?;
        current.audit(action, "delivered")?;
        let store = self.store()?;
        let job = store.jobs.get(&key).ok_or_else(missing_reference)?;
        if binding.permit.is_cancelled() {
            return Err(missing_reference());
        }
        if name == "ssh_exec" {
            Ok(job.inline(&key))
        } else {
            Ok(job.status(&key))
        }
    }

    pub(super) async fn execute_many(&self, ctx: Context, mut args: Arguments) -> Reply {
        let targets = targets(&mut args)?;
        let shell = parse_shell(&mut args)?;
        let wait = match args.remove("wait") {
            Some(Value::Bool(value)) => value,
            None => true,
            _ => return Err(invalid("wait 必须是布尔值。")),
        };
        no_remaining(args)?;

        let mut seen = HashSet::new();
        let targets = targets
            .into_iter()
            .map(|target| {
                let candidate = if seen.insert(target.clone()) {
                    ctx.asset(&target, false).map_err(|_| BatchResult::Rejected)
                } else {
                    Err(BatchResult::Duplicate)
                };
                (target, candidate)
            })
            .collect::<Vec<_>>();
        let approve = ctx.strict();
        let candidates = targets
            .iter()
            .filter_map(|(target, asset)| {
                asset
                    .as_ref()
                    .ok()
                    .map(|asset| format!("{} ({target})", asset.label()))
            })
            .collect::<Vec<_>>();
        if approve && !candidates.is_empty() {
            let detail = format!(
                "本批固定目标共 {} 台\n{}\n\n{}",
                candidates.len(),
                candidates.join("\n"),
                review(&shell),
            );
            ctx.confirm("在固定资产清单执行同一命令", &detail).await?;
        }

        let batch_id = id();
        let batch_slot = Arc::new(Semaphore::new(BATCH_PARALLELISM));
        let mut entries = Vec::with_capacity(targets.len());
        let mut runs = Vec::new();
        for (target, candidate) in targets {
            let candidate = candidate.and_then(|asset| {
                if !asset.current() {
                    return Err(BatchResult::Rejected);
                }
                asset
                    .audit(
                        "exec_many",
                        if approve { "approved" } else { "auto_approved" },
                    )
                    .map_err(|_| BatchResult::AuditUnavailable)?;
                Ok(asset)
            });
            let result = match candidate {
                Ok(asset) => {
                    let key = id();
                    let binding = Binding::new(&ctx, target.clone(), &asset);
                    runs.push(Run {
                        context: ctx.clone(),
                        asset,
                        key: key.clone(),
                        binding,
                        cancel: CancellationToken::new(),
                        batch_slot: Some(batch_slot.clone()),
                        shell: shell.clone(),
                        action: "exec_many",
                    });
                    BatchResult::Job(key)
                }
                Err(result) => result,
            };
            entries.push(BatchEntry { target, result });
        }
        let mut changes = {
            let mut store = self.store()?;
            store.prune();
            if store.jobs.len() + runs.len() > MAX_JOBS || store.batches.len() >= MAX_BATCHES {
                return Err(busy());
            }
            let changes = runs
                .iter()
                .map(|run| {
                    let job = Job::new(run.binding.clone(), run.cancel.clone());
                    let change = job.change.subscribe();
                    store.jobs.insert(run.key.clone(), job);
                    change
                })
                .collect::<Vec<_>>();
            store.batches.insert(
                batch_id.clone(),
                Batch {
                    owner: ctx.owner(),
                    created: Instant::now(),
                    entries,
                },
            );
            changes
        };
        for run in runs {
            self.spawn(run);
        }
        if wait {
            let _ = timeout(INLINE_WAIT, async {
                for change in &mut changes {
                    let _ = change.wait_for(|finished| *finished).await;
                }
            })
            .await;
        }
        let args = json!({"batch_id": batch_id})
            .as_object()
            .cloned()
            .unwrap_or_default();
        self.batch_reference(&ctx, args, false)
    }

    pub(super) fn batch_reference(
        &self,
        ctx: &Context,
        mut args: Arguments,
        cancel: bool,
    ) -> Reply {
        let batch_id = string(&mut args, "batch_id")?;
        no_remaining(args)?;
        let entries = {
            let mut store = self.store()?;
            store.prune();
            let batch = store
                .batches
                .get(&batch_id)
                .filter(|batch| batch.owner == ctx.owner())
                .ok_or_else(missing_reference)?;
            batch.entries.clone()
        };
        let mut active = 0;
        let mut succeeded = 0;
        let mut results = Vec::with_capacity(entries.len());
        for (position, entry) in entries.into_iter().enumerate() {
            let mut value = match entry.result {
                BatchResult::Job(id) => {
                    let current = self
                        .binding(ctx, &id)
                        .and_then(|binding| binding.current(ctx).map(|asset| (binding, asset)));
                    match current {
                        Ok((binding, asset)) => {
                            let audit = asset.audit(
                                if cancel {
                                    "batch_cancel"
                                } else {
                                    "batch_status"
                                },
                                if cancel { "requested" } else { "read" },
                            );
                            if let Err(failure) = audit {
                                json!({"status": "failed", "error": failure})
                            } else {
                                let store = self.store()?;
                                if let Some(job) = store
                                    .jobs
                                    .get(&id)
                                    .filter(|_| !binding.permit.is_cancelled())
                                {
                                    if cancel && job.finished.is_none() {
                                        job.cancel.cancel();
                                    }
                                    active += usize::from(job.finished.is_none());
                                    succeeded += usize::from(job.phase == "completed");
                                    let mut result = job.status(&id);
                                    if !job.expired_output() {
                                        result["cursor"] = json!(id);
                                    }
                                    result
                                } else {
                                    json!({"status": "unavailable", "error": missing_reference()})
                                }
                            }
                        }
                        Err(failure) => json!({"status": "unavailable", "error": failure}),
                    }
                }
                BatchResult::Duplicate => json!({"status": "duplicate", "dispatched": false}),
                BatchResult::Rejected => json!({"status": "denied", "dispatched": false}),
                BatchResult::AuditUnavailable => {
                    json!({"status": "audit_unavailable", "dispatched": false})
                }
            };
            value["asset_id"] = json!(entry.target);
            value["position"] = json!(position);
            results.push(value);
        }
        Ok(json!({
            "batch_id": batch_id,
            "status": if active > 0 { "running" } else { "finished" },
            "active": active,
            "succeeded": succeeded,
            "results": results,
        }))
    }

    fn spawn(&self, run: Run) {
        let jobs = self.clone();
        tokio::spawn(async move {
            let dispatched = Arc::new(AtomicBool::new(false));
            let mut workspace = WorkspaceGuard {
                context: &run.context,
                dispatched: dispatched.clone(),
                settled: false,
            };
            let receipt = jobs.run(&run, dispatched).await;
            if receipt.state == ShellState::Unconfirmed {
                run.context.keep_workspace_for_review();
            }
            workspace.settled = true;
            drop(workspace);
            let status = match receipt.state {
                ShellState::Completed => "completed",
                ShellState::Failed => "failed",
                ShellState::Cancelled => "cancelled",
                ShellState::Unconfirmed => "unconfirmed",
            };
            let _ = run.asset.audit(run.action, status);
            let mut received = 0;
            if let Ok(mut store) = jobs.store()
                && let Some(job) = store.jobs.get_mut(&run.key)
            {
                job.output.finish(receipt.output_complete);
                if job.binding.permit.is_cancelled() {
                    job.output.discard();
                }
                job.phase = status;
                job.finished = Some(Instant::now());
                job.finished_ms = super::super::observed_now();
                job.receipt = Some(receipt);
                received = job
                    .output
                    .stdout
                    .range()
                    .received_bytes
                    .saturating_add(job.output.stderr.range().received_bytes);
                job.change.send_replace(true);
                store.limit_output();
            }
            run.asset
                .progress(&run.key, run.action, status, received, 0, None);
        });
    }

    async fn run(&self, run: &Run, dispatched: Arc<AtomicBool>) -> ShellReceipt {
        let cancelled = |code, message| ShellReceipt {
            state: ShellState::Cancelled,
            ..ShellReceipt::before_dispatch(code, message)
        };
        let revoked = || cancelled("authorization_revoked", "当前授权已失效，命令未发送。");
        run.asset.progress(
            &run.key,
            run.action,
            "queued",
            0,
            0,
            Some(run.cancel.clone()),
        );
        let slots = async {
            let batch = if let Some(slot) = &run.batch_slot {
                Some(
                    slot.clone()
                        .acquire_owned()
                        .await
                        .map_err(|_| early_busy())?,
                )
            } else {
                None
            };
            let global = self
                .connections
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| early_busy())?;
            Ok::<(OwnedSemaphorePermit, _), ShellReceipt>((global, batch))
        };
        let start = async {
            let (global, batch) = timeout(QUEUE_TIMEOUT, slots).await.map_err(|_| {
                ShellReceipt::before_dispatch("job_queue_timeout", "等待执行额度超时，命令未发送。")
            })??;
            if run.binding.current(&run.context).is_err() {
                return Err(revoked());
            }
            self.update_phase(&run.key, "connecting");
            run.asset.progress(
                &run.key,
                run.action,
                "connecting",
                0,
                0,
                Some(run.cancel.clone()),
            );
            let diagnostic = run.asset.diagnostic().await.map_err(|_| {
                ShellReceipt::before_dispatch("ssh_connect_failed", "无法建立获权 SSH 诊断连接。")
            })?;
            Ok::<(_, OwnedSemaphorePermit, _), ShellReceipt>((diagnostic, global, batch))
        };
        let (diagnostic, _global, _batch) = match tokio::select! {
            biased;
            _ = run.binding.permit.cancelled() => Err(revoked()),
            _ = run.cancel.cancelled() => Err(cancelled("cancel_requested", "命令发送前已取消作业。")),
            result = start => result,
        } {
            Ok(ready) => ready,
            Err(receipt) => return receipt,
        };
        if run.binding.current(&run.context).is_err() {
            return revoked();
        }
        if run.asset.audit(run.action, "dispatching").is_err() {
            return ShellReceipt::before_dispatch(
                "audit_unavailable",
                "无法登记执行审计，命令未发送。",
            );
        }
        let asset = run.asset.clone();
        let progress = run.asset.clone();
        let bound = run.binding.clone();
        let key = run.key.clone();
        let jobs = self.clone();
        let stop = run.cancel.clone();
        let action = run.action;
        let mut bytes = 0u64;
        let mut last_update = Instant::now();
        diagnostic
            .approved_shell_stream(
                run.shell.command.clone(),
                run.binding.permit.clone(),
                run.cancel.clone(),
                JOB_TIMEOUT,
                move || asset.current(),
                move |event| {
                    if matches!(&event, ShellEvent::Dispatched) {
                        dispatched.store(true, Ordering::Release);
                    }
                    if !bound.permit.is_cancelled() {
                        if matches!(&event, ShellEvent::Started) {
                            progress.progress(&key, action, "running", 0, 0, Some(stop.clone()));
                        }
                        if let ShellEvent::Stdout(data) | ShellEvent::Stderr(data) = &event {
                            bytes = bytes.saturating_add(data.len() as u64);
                            if last_update.elapsed() >= Duration::from_millis(250) {
                                progress.progress(
                                    &key,
                                    action,
                                    "running",
                                    bytes,
                                    0,
                                    Some(stop.clone()),
                                );
                                last_update = Instant::now();
                            }
                        }
                        jobs.on_event(&key, event);
                    }
                },
            )
            .await
    }

    fn update_phase(&self, key: &str, phase: &'static str) {
        if let Ok(mut store) = self.store()
            && let Some(job) = store.jobs.get_mut(key)
        {
            job.phase = phase;
            job.last_progress_ms = super::super::observed_now();
        }
    }

    fn on_event(&self, key: &str, event: ShellEvent<'_>) {
        if let Ok(mut store) = self.store()
            && let Some(job) = store.jobs.get_mut(key)
        {
            let now = super::super::observed_now();
            job.last_progress_ms = now;
            match event {
                ShellEvent::Dispatched => job.phase = "dispatching",
                ShellEvent::Started => {
                    job.phase = "running";
                    job.started_ms = now;
                }
                ShellEvent::Stdout(data) => job.output.stdout.retain(data),
                ShellEvent::Stderr(data) => job.output.stderr.retain(data),
            }
            store.limit_output();
        }
    }
}

fn review(shell: &ShellCommand) -> String {
    format!("命令\n{}\n\n用途\n{}", shell.command, shell.intent)
}

fn parse_shell(args: &mut Arguments) -> Result<ShellCommand, Value> {
    let shell = ShellCommand::parse(args).map_err(|message| {
        if message.contains("毁灭性操作") {
            error(
                "destructive_command",
                "validate",
                message,
                false,
                "review_command",
            )
        } else {
            invalid(message)
        }
    })?;
    if shell.sudo {
        return Err(error(
            "sudo_not_supported",
            "authorize",
            "后台作业不支持托管 sudo，请使用具有现有授权的单次 ssh_exec。",
            false,
            "ssh_exec",
        ));
    }
    Ok(shell)
}

fn targets(args: &mut Arguments) -> Result<Vec<String>, Value> {
    let Some(Value::Array(items)) = args.remove("asset_ids") else {
        return Err(invalid("asset_ids 必须是资产 ID 数组。"));
    };
    if items.is_empty() || items.len() > MAX_TARGETS {
        return Err(invalid("单批必须含 1 到 64 个资产 ID。"));
    }
    items
        .into_iter()
        .map(|value| {
            string(
                &mut Map::from_iter([("asset_id".into(), value)]),
                "asset_id",
            )
        })
        .collect()
}

fn busy() -> Value {
    error(
        "job_quota",
        "queue",
        "当前服务作业记录已达上限。",
        true,
        "wait_for_expiry",
    )
}

fn early_busy() -> ShellReceipt {
    ShellReceipt::before_dispatch("job_queue_closed", "执行队列已关闭，命令未发送。")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_list_keeps_original_order_and_duplicate_ids() {
        let mut input = Map::from_iter([("asset_ids".into(), json!(["beta", "alpha", "beta"]))]);
        assert_eq!(targets(&mut input).unwrap(), ["beta", "alpha", "beta"]);
        for entries in [json!([]), json!([""]), json!([true]), json!(vec!["a"; 65])] {
            assert!(targets(&mut Map::from_iter([("asset_ids".into(), entries)])).is_err());
        }
    }
}
