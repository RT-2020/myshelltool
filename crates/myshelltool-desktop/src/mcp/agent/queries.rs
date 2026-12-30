//! Fixed diagnostic requests for saved assets using either an existing or a background channel.

use serde_json::{Map, Value, json};

use crate::mcp::{ApprovalPrompt, Operation, policy::approval_required};
use crate::transport::{DiagnosticClient, ProcessSort};

use super::{Context, Reply, denied, error};

pub(super) fn operation(name: &str) -> Option<Operation> {
    match name {
        "process_list" => Some(Operation::ProcessList),
        "service_status" => Some(Operation::ServiceStatus),
        "journal_query" => Some(Operation::JournalQuery),
        "port_listen" => Some(Operation::PortListen),
        _ => None,
    }
}

pub(super) async fn call(ctx: Context, name: &str, args: Map<String, Value>) -> Reply<Value> {
    let operation = operation(name).ok_or_else(|| error("unknown_tool", "未找到诊断工具。"))?;
    let request = ApprovalPrompt::parse(operation, args)
        .map_err(|message| error("invalid_arguments", message))?;
    let id = request.asset_id.as_deref().ok_or_else(denied)?;
    let asset = ctx.asset(id, false)?;
    let manual = approval_required(ctx.mode(), operation, None);
    if manual {
        let detail =
            review(&request).ok_or_else(|| error("invalid_arguments", "诊断参数缺失。"))?;
        asset.confirm(operation.label(), &detail).await?;
    }
    asset.audit(name, if manual { "approved" } else { "auto_approved" })?;
    let cancel = asset.cancel();
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(denied()),
        result = async {
            let client = asset.diagnostic().await?;
            if !asset.current() {
                return Err(denied());
            }
            execute(client, &request).await
        } => result,
    };
    if !asset.current() {
        return Err(denied());
    }
    asset.audit(
        name,
        if result.is_ok() {
            "completed"
        } else {
            "failed"
        },
    )?;
    result
}

fn review(request: &ApprovalPrompt) -> Option<String> {
    let detail = match request.operation {
        Operation::ProcessList => {
            let query = request.process.as_ref()?;
            let order = match query.sort_by {
                ProcessSort::Cpu => "CPU 占用",
                ProcessSort::Mem => "内存占用",
            };
            format!("按 {order} 排序，最多查询 {} 个进程。", query.limit)
        }
        Operation::JournalQuery => {
            let query = request.journal.as_ref()?;
            format!(
                "读取 systemd journal。服务 {}，起始时间 {}，结束时间 {}，固定文本筛选 {}，最多 {} 行。",
                query.unit.as_deref().unwrap_or("全部"),
                query.since.as_deref().unwrap_or("默认"),
                query.until.as_deref().unwrap_or("默认"),
                query.grep.as_deref().unwrap_or("无"),
                query.limit,
            )
        }
        Operation::PortListen => {
            let protocols = if request.tcp_only? {
                "TCP"
            } else {
                "TCP 和 UDP"
            };
            format!("查询 {protocols} 监听端口。")
        }
        Operation::ServiceStatus => {
            format!("查询服务单元 {} 的现状。", request.service.as_deref()?)
        }
        _ => return None,
    };
    Some(detail)
}

async fn execute(client: DiagnosticClient, request: &ApprovalPrompt) -> Reply<Value> {
    let missing = || error("invalid_arguments", "诊断参数缺失。");
    let failed = |_| error("diagnostic_failed", "远端诊断查询失败或结果无法核实。");
    let result = match request.operation {
        Operation::ProcessList => {
            let query = request.process.clone().ok_or_else(missing)?;
            let snapshot = client.process_list(query).await.map_err(failed)?;
            return serde_json::to_value(snapshot)
                .map_err(|_| error("diagnostic_failed", "进程诊断结果无法编码。"));
        }
        Operation::ServiceStatus => {
            client
                .service_status(request.service.as_deref().ok_or_else(missing)?)
                .await
        }
        Operation::JournalQuery => {
            client
                .journal_query(request.journal.as_ref().ok_or_else(missing)?)
                .await
        }
        Operation::PortListen => {
            client
                .port_listen(request.tcp_only.ok_or_else(missing)?)
                .await
        }
        _ => return Err(missing()),
    }
    .map_err(failed)?;
    Ok(json!({"tool": request.operation.name(), "result": result}))
}
