use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::files::{
    FileError, TransferProgress,
    agent::{StageEvent, TransferError, TransferPlan, TransferRequest, valid_remote},
    mcp_transfer::Direction,
};

use super::*;

const KEEP_TERMINAL: Duration = Duration::from_secs(600);
const MAX_ENTRIES: usize = 128;
const MAX_TEXT_BYTES: usize = 32 * 1024;

pub(super) struct Entry {
    asset: Asset,
    signature: [u8; 32],
    cancel: CancellationToken,
    state: watch::Sender<State>,
}

#[derive(Clone)]
struct State {
    status: &'static str,
    progress: TransferProgress,
    terminal: Option<(Instant, Reply<Value>)>,
}

fn state_failure(value: &Value) -> &'static str {
    match value
        .get("status")
        .or_else(|| value.get("code"))
        .and_then(Value::as_str)
    {
        Some("cancelled") => "cancelled",
        Some("refused") => "refused",
        Some("conflict" | "target_conflict") => "conflict",
        Some("unconfirmed" | "commit_unconfirmed") => "unconfirmed",
        _ => "failed",
    }
}

impl Entry {
    fn publish(&self, id: &str, action: &str, status: &'static str, progress: TransferProgress) {
        self.state.send_replace(State {
            status,
            progress,
            terminal: None,
        });
        self.asset.progress(
            id,
            action,
            status,
            progress.transferred,
            progress.total,
            Some(self.cancel.clone()),
        );
    }

    fn result(&self, id: &str, wait: bool) -> Reply<Value> {
        let state = self.state.borrow();
        match &state.terminal {
            Some((_, terminal)) if wait => terminal.clone(),
            Some((_, terminal)) => Ok(terminal.clone().unwrap_or_else(|value| value)),
            None => Ok(
                json!({"transfer_id":id,"status":if self.cancel.is_cancelled() {"cancel_requested"} else {state.status},"transferred":state.progress.transferred,"total":state.progress.total}),
            ),
        }
    }
}

impl Files {
    pub(super) async fn transfer(
        &self,
        ctx: &Context,
        asset: Asset,
        name: &str,
        mut args: Arguments,
    ) -> Reply<Value> {
        let (action, request, wait, id, signature) = {
            let intent = intent(&mut args)?;
            let (action, request, wait, id, local, remote, text_hash) = if name == "sftp_write_file"
            {
                if string(&mut args, "mode", 16)? != "direct" {
                    return Err(invalid("按路径写入要求 mode=direct。"));
                }
                let remote = string(&mut args, "path", 4096)?;
                let content = match args.remove("content") {
                    Some(Value::String(text)) => Zeroizing::new(text),
                    _ => return Err(invalid("缺少 UTF-8 文本 content。")),
                };
                if content.len() > MAX_TEXT_BYTES
                    || !super::super::shareable_transfer_text(&content)
                {
                    return Err(invalid(
                        "文本过大或含无法安全交换的内容。普通大型文件请使用路径上传。",
                    ));
                }
                let text_hash = Some(<[u8; 32]>::from(Sha256::digest(content.as_bytes())));
                (
                    "sftp_write_file",
                    TransferRequest::Text {
                        remote: remote.clone(),
                        text: content,
                    },
                    true,
                    None,
                    None,
                    remote,
                    text_hash,
                )
            } else {
                let local = string(&mut args, "local_path", 4096)?;
                let remote = string(&mut args, "remote_path", 4096)?;
                let (action, direction) = if name == "sftp_download" {
                    ("sftp_download", Direction::Download)
                } else {
                    ("sftp_upload", Direction::Upload)
                };
                let request = TransferRequest::Paths {
                    direction,
                    local: PathBuf::from(&local),
                    remote: remote.clone(),
                };
                (
                    action,
                    request,
                    boolean(&mut args, "wait", true)?,
                    identifier(&mut args, "transfer_id")?,
                    Some(local),
                    remote,
                    None,
                )
            };
            no_remaining(&args)?;
            if remote == "/" || !valid_remote(&remote) {
                return Err(invalid("远端文件路径不允许共享。"));
            }
            let signature = Sha256::digest(
                json!([
                    asset.identity(),
                    action,
                    local,
                    remote,
                    intent,
                    text_hash,
                    asset.temporary(),
                    asset.task_id()
                ])
                .to_string(),
            )
            .into();
            (
                action,
                (request, intent),
                wait,
                id.unwrap_or_else(|| format!("{:032x}", rand::random::<u128>())),
                signature,
            )
        };
        let (entry, start) = {
            let mut entries = self
                .transfers
                .lock()
                .map_err(|_| error("state_unavailable", "传输登记暂不可用。"))?;
            entries.retain(|_, entry| {
                entry
                    .state
                    .borrow()
                    .terminal
                    .as_ref()
                    .is_none_or(|(ended, _)| ended.elapsed() < KEEP_TERMINAL)
            });
            let key = (ctx.owner(), id.clone());
            if let Some(existing) = entries.get(&key) {
                if existing.signature != signature || !existing.asset.current() {
                    return Err(error("transfer_id_conflict", "传输编号已绑定另一个请求。"));
                }
                (existing.clone(), false)
            } else {
                if entries.len() >= MAX_ENTRIES {
                    return Err(error(
                        "transfer_limit",
                        "传输登记已满，请等待现有任务完成或终态回执到期。",
                    ));
                }
                // Keep audit and insertion in the same critical section. A
                // repeated identifier does not start another approval or write.
                asset.audit(action, "requested")?;
                let entry = Arc::new(Entry {
                    cancel: asset.cancel().child_token(),
                    asset: asset.without_task(),
                    signature,
                    state: watch::channel(State {
                        status: "checking",
                        progress: TransferProgress::default(),
                        terminal: None,
                    })
                    .0,
                });
                entries.insert(key, entry.clone());
                (entry, true)
            }
        };
        if start {
            let task = entry.clone();
            let task_id = id.clone();
            let strict = ctx.strict();
            let profile = ctx.profile().to_owned();
            tokio::spawn(async move {
                let (request, intent) = request;
                run(
                    task, asset, &task_id, action, request, &intent, strict, profile,
                )
                .await;
            });
        }
        if wait {
            let mut updates = entry.state.subscribe();
            loop {
                if updates.borrow_and_update().terminal.is_some() {
                    break;
                }
                updates
                    .changed()
                    .await
                    .map_err(|_| error("transfer_state_lost", "无法读取传输终态。"))?;
            }
        }
        current(&entry.asset)?;
        entry.result(&id, wait)
    }

    pub(super) fn transfer_status(
        &self,
        ctx: &Context,
        asset: &Asset,
        name: &str,
        mut args: Arguments,
    ) -> Reply<Value> {
        let id = identifier(&mut args, "transfer_id")?.ok_or_else(|| invalid("缺少传输编号。"))?;
        no_remaining(&args)?;
        let entry = self
            .transfers
            .lock()
            .map_err(|_| error("state_unavailable", "传输登记暂不可用。"))?
            .get(&(ctx.owner(), id.clone()))
            .filter(|entry| {
                entry.asset.identity() == asset.identity()
                    && entry.asset.current()
                    && entry
                        .state
                        .borrow()
                        .terminal
                        .as_ref()
                        .is_none_or(|(ended, _)| ended.elapsed() < KEEP_TERMINAL)
            })
            .cloned()
            .ok_or_else(|| error("transfer_unknown", "当前会话没有该有效传输。"))?;
        if name == "sftp_transfer_cancel" && entry.state.borrow().terminal.is_none() {
            asset.audit("sftp_transfer_cancel", "cancel_requested")?;
            entry.cancel.cancel();
        }
        entry.result(&id, false)
    }
}

async fn run(
    entry: Arc<Entry>,
    asset: Asset,
    id: &str,
    action: &'static str,
    request: TransferRequest,
    intent: &str,
    strict: bool,
    profile: PathBuf,
) {
    let asset = &asset;
    let mut control = control(asset);
    control.cancel = entry.cancel.clone();
    let write_started = AtomicBool::new(false);
    let cleaning_pending = AtomicBool::new(false);
    let outcome = async {
        entry.publish(id, action, "checking", TransferProgress::default());
        let files = tokio::select! { biased;
            _ = control.cancel.cancelled() => return Err(file_error(FileError::Cancelled, "connect", false)),
            result = asset.files() => result?,
        };
        if let TransferRequest::Text { remote, .. } | TransferRequest::Paths { remote, direction: Direction::Upload, .. } = &request
            && !asset.path_free(remote).await
        {
            return Err(error("target_in_use", "远端目标正被原生编辑器占用。"));
        }
        let plan = TransferPlan::prepare(files, request, &profile, &control).await.map_err(|issue| file_error(issue, "preflight", false))?;
        let overwritten = plan.overwrite();
        if asset.temporary() && overwritten.is_some() {
            return Err(error("target_conflict", "临时用途只允许独占创建新文件。"));
        }
        plan.preflight(&control, async || asset.diagnostic().await.ok()).await.map_err(|issue| transfer_error(issue, false))?;
        let (local, destination) = plan.destination().map_err(|issue| file_error(issue, "preflight", false))?;
        let source = plan.source_path().unwrap_or("本次请求中的 UTF-8 文本");
        let bytes = plan.bytes();
        let mut detail = format!("源文件 {source}\n目标 {destination}\n字节数 {bytes}\nSHA-256 {}\n用途 {intent}", plan.sha256());
        if let Some((old_bytes, digest)) = &overwritten {
            detail.push_str(&format!("\n已有目标 {old_bytes} 字节\n原件 SHA-256 {digest}\n提交前在目标目录保留一份通过核验的原件备份。"));
        }
        let progress = TransferProgress { transferred: 0, total: bytes };
        let manual = strict || overwritten.is_some();
        if manual { entry.publish(id, action, "waiting_for_approval", progress); }
        tokio::select! { biased;
            _ = control.cancel.cancelled() => return Err(file_error(FileError::Cancelled, "approval", false)),
            result = approval(asset, action, manual, if overwritten.is_some() { "确认覆盖文件" } else { "批准文件传输" }, &detail) => result?,
        }
        asset.temporary_start(local, &destination)?;
        entry.publish(id, action, "queued", progress);
        let (progress_tx, mut progress_rx) = watch::channel(progress);
        control.progress = Some(progress_tx);
        control.slots = Some(asset.slots());
        let running = entry.clone();
        let tracked_id = id.to_owned();
        control.on_start = Some(Arc::new(move || {
            running.asset.audit(action, "started").map_err(|_| crate::files::other("无法登记传输执行审计。"))?;
            running.publish(&tracked_id, action, "running", progress);
            Ok(())
        }));
        let execute = plan.execute(control, async || asset.diagnostic().await.ok(), || async {
            if !local && !asset.path_free(plan.remote_path()).await {
                return Err(crate::files::other("远端目标正被原生编辑器占用。"));
            }
            Ok(())
        }, |StageEvent { local, path, event }| {
            if event == "created" { write_started.store(true, Ordering::Release); }
            if event == "pending" { cleaning_pending.store(true, Ordering::Release); }
            asset.staged(local, path, event).map_err(|_| crate::files::other("无法登记文件暂存状态。"))
        });
        tokio::pin!(execute);
        let receipt = loop {
            tokio::select! { biased;
                result = &mut execute => break result,
                updated = progress_rx.changed() => {
                    if updated.is_ok() {
                        entry.publish(id, action, "running", *progress_rx.borrow_and_update());
                    }
                }
            }
        }.map_err(|issue| transfer_error(issue, write_started.load(Ordering::Acquire)))?;
        let temporary = asset.temporary_done(local, &destination, receipt.bytes, &receipt.sha256).await.is_ok();
        let mut result = serde_json::to_value(receipt).map_err(|_| error("receipt_unavailable", "无法编码传输回执。"))?;
        result["status"] = json!("completed");
        result["transfer_id"] = json!(id);
        if !temporary { result["workspace_cleanup"] = json!("pending"); }
        Ok(result)
    }.await;
    let mut outcome = outcome;
    if let Err(value) = &mut outcome {
        if value.get("status").is_none() {
            value["status"] = json!(state_failure(value));
        }
        value["transfer_id"] = json!(id);
        if cleaning_pending.load(Ordering::Acquire) {
            value["cleanup"] = json!("pending");
            value["retryable"] = json!(false);
            if !write_started.load(Ordering::Acquire) {
                value["write_may_have_started"] = json!(true);
            }
        }
    }
    let status = outcome.as_ref().map_or_else(state_failure, |_| "completed");
    let mut progress = entry.state.borrow().progress;
    if let Ok(value) = &outcome {
        progress.transferred = value["bytes"].as_u64().unwrap_or(progress.transferred);
    }
    let _ = asset.audit(action, status);
    asset.progress(
        id,
        action,
        status,
        progress.transferred,
        progress.total,
        None,
    );
    entry.state.send_replace(State {
        status,
        progress,
        terminal: Some((Instant::now(), outcome)),
    });
}

fn transfer_error(issue: TransferError, write_started: bool) -> Value {
    match issue {
        TransferError::Capacity(mut capacity) => {
            capacity.write_started = write_started;
            serde_json::to_value(capacity)
                .unwrap_or_else(|_| error("capacity_unknown", "无法确认目标容量。"))
        }
        TransferError::File(issue) => file_error(
            issue,
            if write_started {
                "transfer"
            } else {
                "preflight"
            },
            write_started,
        ),
    }
}
