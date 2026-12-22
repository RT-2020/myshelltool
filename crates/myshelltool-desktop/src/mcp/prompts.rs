//! Read-only guidance for a single GUI-approved scope.

use rmcp::model::{
    ContentBlock, GetPromptRequestParams, GetPromptResult, Prompt, PromptArgument, PromptMessage,
    Role,
};
use serde_json::{Map, Value};

use super::{Operation, approval::valid_asset_id};

pub(super) const PROMPTS: [(Operation, &str); 3] = [
    (
        Operation::DiagnosePrompt,
        "当前连接的 CPU、内存和文件系统容量排查",
    ),
    (
        Operation::SecurityPrompt,
        "核对当前连接的主机指纹和已有转发范围",
    ),
    (Operation::DiskPrompt, "当前目录所在文件系统的容量核对"),
];

pub(super) fn list() -> Vec<Prompt> {
    PROMPTS
        .into_iter()
        .map(|(operation, description)| {
            Prompt::new(
                operation.name(),
                Some(description),
                Some(vec![PromptArgument::new("asset_ids")]),
            )
        })
        .collect()
}

pub(super) fn params(request: GetPromptRequestParams) -> Result<(Operation, String), &'static str> {
    let (operation, _) = PROMPTS
        .into_iter()
        .find(|(operation, _)| operation.name() == request.name)
        .ok_or("不支持此排查提示。")?;
    let args = request.arguments.unwrap_or_default();
    let id = match (args.len(), args.get("asset_id"), args.get("asset_ids")) {
        (1, Some(Value::String(id)), None) => id.trim().to_owned(),
        (1, None, Some(Value::String(id))) => {
            if let Ok([item]) = serde_json::from_str::<[String; 1]>(id) {
                item
            } else {
                id.trim().to_owned()
            }
        }
        (1, None, Some(Value::Array(ids))) => match ids.as_slice() {
            [Value::String(id)] => id.to_owned(),
            _ => return Err("只支持一个已批准范围内的资产。"),
        },
        _ => return Err("请提供一个由 list_assets 返回的资产标识。"),
    };
    if !valid_asset_id(&id) {
        return Err("只支持一个已批准范围内的资产。");
    }
    Ok((operation, id))
}

pub(super) fn approval_args(id: &str) -> Map<String, Value> {
    Map::from_iter([("asset_id".into(), Value::String(id.to_owned()))])
}

pub(super) fn result(operation: Operation, id: &str) -> GetPromptResult {
    let steps = match operation {
        Operation::DiagnosePrompt => {
            "向用户说明当前会话的排查范围。先查 system_status 读取已采集的 CPU 与内存，再查 disk_usage 读取用户已采集的文件系统容量。列出已取得的值、采样时间和仍缺的值。必要时请用户在界面手动采集。"
        }
        Operation::SecurityPrompt => {
            "请用户对照可信渠道提供的服务器指纹核对 myshelltool://known-hosts。使用 tunnel_list 查看本界面已存在的转发状态，并请用户核对是否仍需要这些转发。仅汇报实际可见设置，不检查其他主机或监听端口。"
        }
        _ => {
            "使用 disk_usage 核对当前已选目录所属文件系统的总量、已用和当前账号可用空间。说明保留空间可能让已用加可用不等于总量。若缺样本，请用户在文件栏选定目录并手动采集。不遍历文件、不生成删除操作。"
        }
    };
    let text = format!(
        "只针对当前会话范围内的资产 {id}。{steps}\n每次真实检查仍需本机用户逐次批准。未取得的数据要明确标注，不能据此判断无异常。不要执行命令，也不要修改设置、文件或凭据。"
    );
    GetPromptResult::new(vec![PromptMessage::new(
        Role::User,
        ContentBlock::text(text),
    )])
}
