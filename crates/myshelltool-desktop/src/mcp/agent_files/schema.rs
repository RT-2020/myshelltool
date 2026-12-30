use serde_json::{Value, json};

pub(in crate::mcp) fn tools() -> Vec<(&'static str, &'static str, Value)> {
    let path =
        json!({"type":"string","maxLength":4096,"description":"已授权且可核实的远端绝对路径。"});
    let id = json!({"type":"string","pattern":"^[0-9a-f]{32}$"});
    let intent = json!({"type":"string","minLength":1,"maxLength":512});
    let transfer = schema(
        json!({
            "local_path":{"type":"string","maxLength":4096},"remote_path":path,
            "intent":intent,"transfer_id":id,"wait":{"type":"boolean","default":true}
        }),
        &["local_path", "remote_path", "intent"],
    );
    let status = schema(json!({"transfer_id":id}), &["transfer_id"]);
    vec![
        (
            "disk_usage",
            "即时查询目标目录所在文件系统的容量。省略路径时使用已核实的远端默认目录。",
            schema(json!({"path":path}), &[]),
        ),
        (
            "sftp_list",
            "按路径实时分页列目录。续页传回同一目录路径和 cursor。",
            schema(
                json!({"path":path,"cursor":id,"limit":{"type":"integer","minimum":1,"maximum":100}}),
                &[],
            ),
        ),
        (
            "file_search",
            "按 POSIX 文件名通配、大小和修改时间查找，支持受限递归。",
            schema(
                json!({
                    "path":path,"name":{"type":"string","maxLength":256},"minSizeMb":{"type":"integer","minimum":0},
                    "mtimeDays":{"type":"integer"},"limit":{"type":"integer","minimum":0,"maximum":1000},
                    "recursive":{"type":"boolean","default":false},"maxDepth":{"type":"integer","minimum":0,"maximum":8}
                }),
                &["path"],
            ),
        ),
        (
            "sftp_read_file",
            "按路径分页读取 UTF-8 文本。续页传回 cursor 和 next_offset。二进制请使用 sftp_download。",
            schema(
                json!({
                    "path":path,"cursor":id,"offset":{"type":"integer","minimum":0},"maxBytes":{"type":"integer","minimum":1,"maximum":16384}
                }),
                &["path"],
            ),
        ),
        (
            "sftp_write_file",
            "mode=direct 按路径提交 UTF-8 小文本，覆盖须确认并备份。省略 mode 仅用于原生编辑器单次建议，须由用户另行保存。大型内容使用路径上传。",
            schema(
                json!({
                    "path":path,"content":{"type":"string","maxLength":32768},"intent":intent,
                    "mode":{"type":"string","enum":["direct"],"description":"按规范路径直接提交。"}
                }),
                &["path", "content", "intent"],
            ),
        ),
        (
            "sftp_upload",
            "按路径流式上传文件并验证容量与摘要。大型传输建议预设 transfer_id 并使用 wait=false。",
            transfer.clone(),
        ),
        (
            "sftp_download",
            "按路径流式下载文件并验证容量与摘要。大型传输建议预设 transfer_id 并使用 wait=false。",
            transfer,
        ),
        (
            "sftp_transfer_status",
            "查询本协议会话发起的传输进度和最终回执。",
            status.clone(),
        ),
        (
            "sftp_transfer_cancel",
            "请求取消本协议会话发起的传输，最终状态通过 sftp_transfer_status 查询。",
            status,
        ),
        (
            "sftp_recycle",
            "逐项确认后将远端文件或目录移动到同目录回收项。",
            schema(json!({"path":path,"intent":intent}), &["path"]),
        ),
        (
            "sftp_remove",
            "旧版删除入口。传 mode=recycle 将使用原生回收并要求单独确认。",
            schema(
                json!({
                    "path":path,"intent":intent,"recursive":{"type":"boolean"},"mode":{"type":"string","enum":["recycle"]}
                }),
                &["path"],
            ),
        ),
    ]
}

fn schema(mut properties: Value, fields: &[&str]) -> Value {
    properties["asset_id"] =
        json!({"type":"string","description":"list_assets 返回的授权资产 ID。"});
    let mut required = vec!["asset_id"];
    required.extend_from_slice(fields);
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}
