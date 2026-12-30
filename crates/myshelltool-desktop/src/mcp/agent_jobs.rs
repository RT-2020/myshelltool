use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use serde_json::{Map, Value, json};
use tokio::sync::{Semaphore, watch};
use tokio_util::sync::CancellationToken;

use crate::transport::{ShellReceipt, ShellState};

use super::agent::{Asset, Context};

mod execution;
mod monitor;
mod output;
mod schema;
mod tunnel;

use output::{Output, Stream};
pub(crate) use schema::tools;

const MAX_JOBS: usize = 256;
const MAX_CACHED_BYTES: usize = 64 * 1024 * 1024;
const OUTPUT_TTL: Duration = Duration::from_secs(600);
const RECEIPT_TTL: Duration = Duration::from_secs(1800);
const INLINE_PAGE: usize = 32 * 1024;

type Owner = [u8; 32];
type Arguments = Map<String, Value>;
type Reply = Result<Value, Value>;

#[derive(Clone)]
pub(crate) struct Jobs {
    store: Arc<Mutex<Store>>,
    connections: Arc<Semaphore>,
    tunnel_slots: Arc<Semaphore>,
}

impl Default for Jobs {
    fn default() -> Self {
        Self {
            store: Arc::new(Mutex::new(Store::default())),
            connections: Arc::new(Semaphore::new(16)),
            tunnel_slots: Arc::new(Semaphore::new(8)),
        }
    }
}

#[derive(Default)]
struct Store {
    jobs: HashMap<String, Job>,
    batches: HashMap<String, execution::Batch>,
    tunnels: HashMap<String, tunnel::Tunnel>,
}

#[derive(Clone)]
struct Binding {
    owner: Owner,
    asset_id: String,
    identity: String,
    permit: CancellationToken,
}

impl Binding {
    fn new(ctx: &Context, asset_id: String, asset: &Asset) -> Self {
        Self {
            owner: ctx.owner(),
            asset_id,
            identity: asset.identity().to_owned(),
            permit: asset.cancel(),
        }
    }

    fn current(&self, ctx: &Context) -> Result<Asset, Value> {
        if self.owner != ctx.owner() || self.permit.is_cancelled() {
            return Err(missing_reference());
        }
        let asset = ctx
            .asset(&self.asset_id, false)
            .map_err(|_| missing_reference())?;
        if !asset.current() || asset.identity() != self.identity || self.permit.is_cancelled() {
            return Err(missing_reference());
        }
        Ok(asset)
    }
}

struct Job {
    binding: Binding,
    cancel: CancellationToken,
    change: watch::Sender<bool>,
    phase: &'static str,
    created_ms: Option<u64>,
    started_ms: Option<u64>,
    last_progress_ms: Option<u64>,
    finished_ms: Option<u64>,
    finished: Option<Instant>,
    receipt: Option<ShellReceipt>,
    output: Output,
}

impl Job {
    fn new(binding: Binding, cancel: CancellationToken) -> Self {
        let (change, _) = watch::channel(false);
        Self {
            binding,
            cancel,
            change,
            phase: "queued",
            created_ms: super::observed_now(),
            started_ms: None,
            last_progress_ms: None,
            finished_ms: None,
            finished: None,
            receipt: None,
            output: Output::default(),
        }
    }

    fn status(&self, id: &str) -> Value {
        let failure = self
            .receipt
            .filter(|receipt| receipt.state != ShellState::Completed)
            .map(|receipt| {
                let retryable = matches!(
                    receipt.code,
                    "ssh_connect_failed" | "ssh_channel_busy" | "job_queue_timeout"
                );
                let next_action = if receipt.state == ShellState::Unconfirmed {
                    "inspect_remote_state"
                } else if retryable {
                    "review_and_retry"
                } else {
                    "inspect_native"
                };
                error(
                    receipt.code,
                    if receipt.dispatched {
                        "execution"
                    } else {
                        "prepare"
                    },
                    receipt.message,
                    retryable,
                    next_action,
                )
            });
        json!({
            "job_id": id,
            "asset_id": self.binding.asset_id,
            "status": self.phase,
            "exit_code": self.receipt.and_then(|receipt| receipt.exit_code),
            "dispatched": self.receipt.map_or(
                matches!(self.phase, "dispatching" | "running"),
                |receipt| receipt.dispatched,
            ),
            "created_ms": self.created_ms,
            "started_ms": self.started_ms,
            "finished_ms": self.finished_ms,
            "last_progress_ms": self.last_progress_ms,
            "cancel_requested": self.cancel.is_cancelled(),
            "receipt": self.receipt,
            "error": failure,
            "stdout_range": self.output.stdout.range(),
            "stderr_range": self.output.stderr.range(),
            "output_expired": self.expired_output(),
        })
    }

    fn expired_output(&self) -> bool {
        self.finished
            .is_some_and(|time| time.elapsed() >= OUTPUT_TTL)
    }

    fn complete_output(&self) -> bool {
        self.receipt.is_some_and(|receipt| receipt.output_complete)
    }

    fn inline(&self, id: &str) -> Value {
        let mut result = self.status(id);
        let mut has_more = false;
        for (key, stream) in [("stdout", Stream::Stdout), ("stderr", Stream::Stderr)] {
            let page =
                self.output
                    .stream(stream)
                    .page(stream, 0, INLINE_PAGE, self.complete_output());
            if let Ok(page) = page {
                has_more |= !page.end_of_cache || page.truncated;
                result[format!("{key}_next_offset")] = json!(page.next_offset);
                result[key] = json!(page.text);
            }
        }
        if has_more || self.finished.is_none() {
            result["cursor"] = json!(id);
        }
        result
    }
}

impl Store {
    fn prune(&mut self) {
        self.jobs.retain(|_, job| {
            if job.binding.permit.is_cancelled() {
                job.output.discard();
            }
            let Some(finished) = job.finished else {
                return true;
            };
            if job.expired_output() {
                job.output.discard();
            }
            finished.elapsed() < RECEIPT_TTL
        });
        self.batches.retain(|_, batch| batch.live(&self.jobs));
        self.tunnels.retain(|_, tunnel| tunnel.retained());
    }

    fn limit_output(&mut self) {
        let mut retained = self
            .jobs
            .values()
            .map(|job| job.output.retained())
            .sum::<usize>();
        while retained > MAX_CACHED_BYTES {
            let evicted = self
                .jobs
                .values_mut()
                .filter(|job| job.output.has_pages())
                .min_by_key(|job| (job.finished.is_none(), job.finished, job.last_progress_ms));
            let Some(job) = evicted else { break };
            let previous = job.output.retained();
            job.output.evict_pages();
            retained -= previous - job.output.retained();
        }
    }
}

impl Jobs {
    pub(in crate::mcp) fn prune(&self) {
        if let Ok(mut store) = self.store.lock() {
            store.prune();
        }
    }

    pub(crate) async fn call(&self, ctx: Context, name: &str, args: Arguments) -> Reply {
        match name {
            "ssh_exec" | "ssh_exec_async" => self.execute(ctx, name, args).await,
            "exec_many" => self.execute_many(ctx, args).await,
            "job_status" => self.job_reference(&ctx, args, false),
            "job_cancel" => self.job_reference(&ctx, args, true),
            "job_output" | "read_output" => self.output_page(&ctx, name, args),
            "batch_status" => self.batch_reference(&ctx, args, false),
            "batch_cancel" => self.batch_reference(&ctx, args, true),
            "system_status" | "resource_monitor_snapshot" => {
                monitor::sample(ctx, name, args, self.connections.clone()).await
            }
            "tunnel_create" => self.tunnel_create(ctx, args).await,
            "tunnel_list" => self.tunnel_list(ctx, args),
            "tunnel_stop" => self.tunnel_stop(ctx, args).await,
            _ => Err(error(
                "unsupported_tool",
                "dispatch",
                "当前服务未提供此工具。",
                false,
                "list_tools",
            )),
        }
    }

    fn store(&self) -> Result<MutexGuard<'_, Store>, Value> {
        self.store.lock().map_err(|_| {
            error(
                "job_store_unavailable",
                "state",
                "作业状态暂时不可用。",
                false,
                "inspect_native",
            )
        })
    }

    fn binding(&self, ctx: &Context, id: &str) -> Result<Binding, Value> {
        let mut store = self.store()?;
        store.prune();
        store
            .jobs
            .get(id)
            .filter(|job| job.binding.owner == ctx.owner())
            .map(|job| job.binding.clone())
            .ok_or_else(missing_reference)
    }

    fn job_reference(&self, ctx: &Context, mut args: Arguments, cancel: bool) -> Reply {
        let id = string(&mut args, "job_id")?;
        no_remaining(args)?;
        let binding = self.binding(ctx, &id)?;
        let asset = binding.current(ctx)?;
        if cancel {
            asset.audit("job_cancel", "requested")?;
        } else {
            asset.audit("job_status", "read")?;
        }
        let store = self.store()?;
        let job = store.jobs.get(&id).ok_or_else(missing_reference)?;
        if binding.permit.is_cancelled() {
            return Err(missing_reference());
        }
        if cancel && job.finished.is_none() {
            job.cancel.cancel();
        }
        Ok(job.status(&id))
    }

    fn output_page(&self, ctx: &Context, name: &str, mut args: Arguments) -> Reply {
        let id = string(
            &mut args,
            if name == "read_output" {
                "cursor"
            } else {
                "job_id"
            },
        )?;
        let offset = unsigned(&mut args, "offset", 0)?;
        let limit = unsigned(&mut args, "limit", output::DEFAULT_PAGE as u64)?;
        if !(1..=output::MAX_PAGE as u64).contains(&limit) {
            return Err(invalid("limit 必须是 1 到 1048576 之间的字节数。"));
        }
        let stream = match args.remove("stream") {
            None => Stream::Stdout,
            Some(Value::String(stream)) if stream == "stdout" => Stream::Stdout,
            Some(Value::String(stream)) if stream == "stderr" => Stream::Stderr,
            _ => return Err(invalid("stream 必须是 stdout 或 stderr。")),
        };
        no_remaining(args)?;
        let binding = self.binding(ctx, &id)?;
        let asset = binding.current(ctx)?;
        asset.audit(name, "read")?;
        let store = self.store()?;
        let job = store.jobs.get(&id).ok_or_else(missing_reference)?;
        if binding.permit.is_cancelled() {
            return Err(missing_reference());
        }
        let buffer = job.output.stream(stream);
        if job.expired_output() {
            let mut result = error(
                "output_expired",
                "read_output",
                "命令输出已超过保留期限。",
                false,
                "job_status",
            );
            result["range"] = json!(buffer.range());
            return Err(result);
        }
        let page = buffer
            .page(stream, offset, limit as usize, job.complete_output())
            .map_err(invalid)?;
        let mut result = json!(page);
        result["job_id"] = json!(id);
        result["status"] = json!(job.phase);
        result["output_complete"] = json!(job.complete_output());
        drop(store);
        if !asset.current() {
            return Err(missing_reference());
        }
        Ok(result)
    }
}

fn id() -> String {
    format!("{:032x}", rand::random::<u128>())
}

fn error(code: &str, phase: &str, message: &str, retryable: bool, next_action: &str) -> Value {
    json!({
        "code": code,
        "phase": phase,
        "message": message,
        "retryable": retryable,
        "next_action": next_action,
    })
}

fn invalid(message: &str) -> Value {
    error(
        "invalid_arguments",
        "validate",
        message,
        false,
        "review_arguments",
    )
}

fn missing_reference() -> Value {
    error(
        "reference_unavailable",
        "authorize",
        "记录已失效，或当前会话无权读取。",
        false,
        "inspect_native",
    )
}

fn string(args: &mut Arguments, key: &str) -> Result<String, Value> {
    match args.remove(key) {
        Some(Value::String(value))
            if !value.is_empty()
                && value.len() <= 256
                && !value.chars().any(super::unsafe_display_char) =>
        {
            Ok(value)
        }
        _ => Err(invalid(&format!("{key} 必须是有效的字符串。"))),
    }
}

fn unsigned(args: &mut Arguments, key: &str, default: u64) -> Result<u64, Value> {
    match args.remove(key) {
        Some(value) => value
            .as_u64()
            .ok_or_else(|| invalid(&format!("{key} 必须是无符号整数。"))),
        None => Ok(default),
    }
}

fn no_remaining(args: Arguments) -> Result<(), Value> {
    if args.is_empty() {
        Ok(())
    } else {
        Err(invalid("请求包含该工具不支持的参数。"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_job() -> Job {
        Job::new(
            Binding {
                owner: [1; 32],
                asset_id: "fixture".into(),
                identity: "verified-fixture".into(),
                permit: CancellationToken::new(),
            },
            CancellationToken::new(),
        )
    }

    #[test]
    fn revoked_and_expired_output_is_discarded_while_receipts_remain() {
        let mut revoked = sample_job();
        revoked.output.stdout.retain(b"revoked\n");
        revoked.binding.permit.cancel();

        let mut finished = sample_job();
        finished.output.stderr.retain(b"expired\n");
        finished.finished = Some(Instant::now() - OUTPUT_TTL);

        let mut expired = sample_job();
        expired.finished = Some(Instant::now() - RECEIPT_TTL);

        let mut store = Store {
            jobs: HashMap::from([
                ("revoked".into(), revoked),
                ("finished".into(), finished),
                ("expired".into(), expired),
            ]),
            ..Store::default()
        };
        store.prune();

        assert_eq!(store.jobs["revoked"].output.retained(), 0);
        assert_eq!(store.jobs["finished"].output.retained(), 0);
        assert!(store.jobs["finished"].expired_output());
        assert!(!store.jobs.contains_key("expired"));
    }
}
