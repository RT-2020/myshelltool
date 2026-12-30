use serde_json::{Map, Value, json};

pub(crate) fn tools() -> Vec<(&'static str, &'static str, Value)> {
    let asset = json!({"type":"string","description":"list_assets 返回的已授权资产 ID"});
    let shell = json!({
        "asset_id":asset,
        "command":{"type":"string","description":"完整 Shell 命令"},
        "intent":{"type":"string","description":"本次执行的实际用途"},
    });
    let mut sync_shell = shell.clone();
    sync_shell["sudo"] = json!({"type":"boolean","description":"使用现有单次 sudo 授权"});
    let with_page = |id: &str| {
        Map::from_iter([
            (id.to_owned(), json!({"type":"string"})),
            (
                "stream".into(),
                json!({"type":"string","enum":["stdout","stderr"],"default":"stdout"}),
            ),
            (
                "offset".into(),
                json!({"type":"integer","minimum":0,"default":0,"description":"脱敏输出的 UTF-8 字节偏移，请用上一页的 next_offset"}),
            ),
            (
                "limit".into(),
                json!({"type":"integer","minimum":1,"maximum":1048576,"default":65536}),
            ),
        ])
    };
    let job = json!({"job_id":{"type":"string"}});
    let batch = json!({"batch_id":{"type":"string"}});
    let scope = json!({"asset_id":asset});
    vec![
        (
            "ssh_exec",
            "在获权资产执行 Shell，短命令直接返回退出码与分流输出，长命令返回作业编号",
            schema(sync_shell, &["asset_id", "command", "intent"]),
        ),
        (
            "ssh_exec_async",
            "后台执行已授权命令并返回作业编号，可查状态、读取分流输出和取消",
            schema(shell, &["asset_id", "command", "intent"]),
        ),
        (
            "job_status",
            "核对当前会话所属作业的阶段、退出回执和缓存范围",
            schema(job.clone(), &["job_id"]),
        ),
        (
            "job_output",
            "分页读取作业的 stdout 或 stderr",
            schema(json!(with_page("job_id")), &["job_id"]),
        ),
        (
            "job_cancel",
            "请求取消作业并关闭其执行通道，用 job_status 核对远端退出",
            schema(job, &["job_id"]),
        ),
        (
            "read_output",
            "使用命令回执中的游标继续分流读取输出",
            schema(json!(with_page("cursor")), &["cursor"]),
        ),
        (
            "exec_many",
            "由固定清单逐台执行同一已授权命令，返回原输入顺序和批次编号",
            schema(
                json!({
                    "asset_ids":{"type":"array","minItems":1,"maxItems":64,"items":{"type":"string"}},
                    "command":{"type":"string"},
                    "intent":{"type":"string"},
                    "wait":{"type":"boolean","default":true,"description":"短暂等待终态，超时后可用 batch_status 核对"}
                }),
                &["asset_ids", "command", "intent"],
            ),
        ),
        (
            "batch_status",
            "查看批次的逐台状态和输出游标",
            schema(batch.clone(), &["batch_id"]),
        ),
        (
            "batch_cancel",
            "按原固定清单请求取消尚未得到终态的子任务",
            schema(batch, &["batch_id"]),
        ),
        (
            "system_status",
            "后台采集指定资产的运行时间、负载、资源和进程，返回来源以及缺测原因",
            schema(scope.clone(), &["asset_id"]),
        ),
        (
            "resource_monitor_snapshot",
            "后台采集指定资产的 CPU、内存、网络、磁盘和进程指标",
            schema(scope.clone(), &["asset_id"]),
        ),
        (
            "tunnel_create",
            "单独确认后建立有时限的双回环 remote 转发",
            schema(
                json!({
                    "asset_id":asset,
                    "kind":{"type":"string","enum":["remote"]},
                    "bindAddr":{"type":"string","enum":["127.0.0.1"],"default":"127.0.0.1"},
                    "localPort":{"type":"integer","minimum":0,"maximum":65535,"description":"服务器回环监听端口，0 由服务器分配"},
                    "remoteAddr":{"type":"string","enum":["127.0.0.1"],"description":"本机回环目标地址"},
                    "remotePort":{"type":"integer","minimum":1,"maximum":65535,"description":"本机回环目标端口"},
                    "duration_secs":{"type":"integer","minimum":1,"maximum":3600,"default":600}
                }),
                &["asset_id", "kind", "localPort", "remoteAddr", "remotePort"],
            ),
        ),
        (
            "tunnel_list",
            "列出指定资产在本 MCP 会话的远程转发及释放状态",
            schema(scope, &["asset_id"]),
        ),
        (
            "tunnel_stop",
            "停止当前会话在指定资产建立的远程转发并核对服务器回执",
            schema(
                json!({
                    "asset_id":asset,
                    "tunnel_id":{"type":"string"}
                }),
                &["asset_id", "tunnel_id"],
            ),
        ),
    ]
}

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}
