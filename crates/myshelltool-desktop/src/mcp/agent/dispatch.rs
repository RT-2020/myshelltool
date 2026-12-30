use super::*;
use crate::mcp::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData, JsonObject,
    RequestContext, RoleServer, STATUS_TOOL, ScopeStamp, Tool, pages::SessionKey,
};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy)]
pub(crate) struct ModeStamp(u64);
impl Bridge {
    pub(crate) fn mode_stamp(&self) -> ModeStamp {
        ModeStamp(PolicyStore::for_profile(&self.profile).refresh().revision())
    }
}
fn reply(result: Reply<Value>, list: bool) -> CallToolResponse {
    let failed = result.is_err();
    let value = result.unwrap_or_else(|e| e);
    let text = if list {
        value.get("entries").unwrap_or(&value)
    } else {
        &value
    };
    let mut result = CallToolResult::success(vec![ContentBlock::text(text.to_string())]);
    if value.is_object() {
        result.structured_content = Some(value);
    }
    if failed {
        result.is_error = Some(true);
    }
    result.into()
}
impl Runtime {
    pub(in crate::mcp) fn end_session(&self, id: &str) {
        let tag = Sha256::digest(id.as_bytes());
        if let Ok(mut grants) = self.shared.grants.lock() {
            grants.retain(|(_, _, _, _, owner), token| {
                if owner[..16] == tag[..16] {
                    token.cancel();
                    false
                } else {
                    true
                }
            });
        }
        self.shared.artifacts.end_session(&tag[..16]);
    }
    pub(in crate::mcp) fn available(&self) -> bool {
        self.shared.policy.refresh().mode != PolicyMode::Unavailable
    }
    pub(in crate::mcp) fn check_policy(
        &self,
        request: &RequestContext<RoleServer>,
    ) -> Result<PolicyMode, ErrorData> {
        let policy = self.shared.policy.refresh();
        let stamp = request
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|parts| parts.extensions.get::<ModeStamp>());
        if policy.mode == PolicyMode::Unavailable
            || stamp.map(|s| s.0) != Some(policy.revision())
            || self.shared.stop.is_cancelled()
        {
            return Err(ErrorData::invalid_request(
                "本机授权模式已变化或无法核实，请重新连接。",
                None,
            ));
        }
        Ok(policy.mode)
    }
    pub(in crate::mcp) fn scope_info(
        &self,
        request: &RequestContext<RoleServer>,
    ) -> Result<Option<Value>, ErrorData> {
        let mode = self.check_policy(request)?;
        let approvals = &self.shared.approvals;
        if !mode.is_enabled() || !approvals.agent_allowed(None) {
            return Ok(None);
        }
        let reject = || ErrorData::invalid_request("授权范围已失效。", None);
        let current = approvals.scope_store().ok_or_else(reject)?.refresh();
        let scope = request
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|parts| parts.extensions.get::<ScopeStamp>())
            .ok_or_else(reject)?;
        if scope.0 != current.revision()
            || !approvals.agent_allowed(None)
            || !self.shared.audit.record_operation_with_summary(
                McpAuditOutcome::ApprovedRead,
                Some(Operation::ScopeResource),
                Some("agent:scope:completed".into()),
                None,
            )
        {
            return Err(reject());
        }
        Ok(Some(
            json!({"mode":mode.as_str(),"nativeScope":"authorized-assets","scopeApplied":true,
            "nativeApprovalRequired":mode==PolicyMode::Strict,"allowLocalFs":crate::mcp::scope::local_files_allowed(&current.state),
            "capacityRequired":true,"fileSearchRecursive":true,"overwriteRequiresConfirmation":true,
            "policyNote":"可用目标以 list_assets 为准。覆盖、回收和远程转发须单独批准。托管 sudo 受资产设置约束。"}),
        ))
    }
    pub(in crate::mcp) fn update_tools(&self, tools: &mut Vec<Tool>) -> Result<(), ErrorData> {
        let mode = self.shared.policy.refresh().mode;
        if mode == PolicyMode::Unavailable {
            tools.retain(|tool| tool.name == STATUS_TOOL);
            return Ok(());
        }
        if !mode.is_enabled() {
            return Ok(());
        }
        for (name, desc, mut schema) in agent_files::tools()
            .into_iter()
            .chain(agent_jobs::tools())
            .chain(artifacts::tools())
        {
            if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) {
                if matches!(
                    name,
                    "sftp_upload"
                        | "sftp_download"
                        | "sftp_write_file"
                        | "ssh_exec"
                        | "ssh_exec_async"
                        | "sftp_read_file"
                ) {
                    props.insert("task_id".into(),json!({"type":"string","description":"可选，task_begin 创建的本次工作区编号"}));
                }
                if matches!(name, "sftp_upload" | "sftp_download" | "sftp_write_file") {
                    props.insert("purpose".into(),json!({"type":"string","enum":["temporary","deliverable"],"description":"默认保留。临时文件仅限本任务工作区内的新文件。"}));
                }
            }
            let schema: JsonObject = serde_json::from_value(schema)
                .map_err(|_| ErrorData::internal_error("工具格式无效。", None))?;
            let tool = Tool::new(name, desc, Arc::new(schema));
            if let Some(index) = tools.iter().position(|item| item.name == name) {
                tools[index] = tool;
            } else {
                tools.push(tool);
            }
        }
        Ok(())
    }
    pub(in crate::mcp) async fn dispatch(
        &self,
        req: &CallToolRequestParams,
        request: &RequestContext<RoleServer>,
    ) -> Option<CallToolResponse> {
        let name = req.name.as_ref();
        let policy = self.shared.policy.refresh();
        let mut args = req.arguments.clone().unwrap_or_default();
        if name == STATUS_TOOL && args.is_empty() {
            self.shared.audit.record(McpAuditOutcome::StatusRead);
            return Some(reply(
                Ok(json!({
                    "running":true,"scope":if policy.mode.is_enabled(){"authorized-assets"}else{"gui-approved"},
                    "mode":policy.mode.as_str(),"upgradePending":policy.mode==PolicyMode::Compatibility,
                    "fileTransfer":match policy.mode { PolicyMode::Unavailable=>"unavailable", PolicyMode::Compatibility=>"explicit-gui-selection-and-single-approval", _=>"authorized-paths" },
                    "capacityRequired":policy.mode.is_enabled(),"managedTasks":policy.mode.is_enabled(),
                    "overwriteRequiresConfirmation":true
                })),
                false,
            ));
        }
        if policy.mode == PolicyMode::Unavailable {
            return Some(reply(
                Err(error(
                    "policy_unavailable",
                    "本机模式配置无法核实。请在原生 MCP 设置中检查配置。",
                )),
                false,
            ));
        }
        let parts = request.extensions.get::<axum::http::request::Parts>();
        if parts
            .and_then(|p| p.extensions.get::<ModeStamp>())
            .map(|s| s.0)
            != Some(policy.revision())
        {
            return Some(reply(Err(denied()), false));
        }
        if !policy.mode.is_enabled() {
            return None;
        }
        let file = agent_files::tools().iter().any(|(key, _, _)| *key == name);
        let job = agent_jobs::tools().iter().any(|(key, _, _)| *key == name);
        let task = artifacts::tools().iter().any(|(key, _, _)| *key == name);
        let query = queries::operation(name).is_some();
        if !file && !job && !task && !query {
            return None;
        }
        if name == "sftp_write_file" && !args.contains_key("mode") {
            if args
                .get("asset_id")
                .and_then(Value::as_str)
                .is_some_and(|id| self.shared.bridge.target(id).is_ok())
            {
                return Some(reply(
                    Err(error(
                        "editor_grant_required",
                        "编辑器建议需要当前文档的单次授权。要按路径写入已授权资产，请明确传 mode=direct。",
                    )),
                    false,
                ));
            }
            return None;
        }
        // Existing explicit session and editor grants cannot be converted into background writes.
        if let Some(id) = args.get("asset_id").and_then(Value::as_str)
            && self.shared.bridge.target(id).is_err()
            && self.shared.approvals.scope_stamp(id).is_some()
            && name != "sftp_write_file"
            && (Operation::ALL.iter().any(|op| op.name() == name)
                || matches!(
                    name,
                    "sftp_upload"
                        | "sftp_download"
                        | "sftp_transfer_status"
                        | "sftp_transfer_cancel"
                        | "sftp_write_file"
                ))
        {
            return None;
        }
        if name == "ssh_exec" {
            let mut input = args.clone();
            if let Ok(shell) = super::super::approval::ShellCommand::parse(&mut input)
                && shell.sudo
            {
                return None;
            }
        }
        let result = async {
            let parts = parts.ok_or_else(denied)?;
            let get_header = |key: &'static str| {
                let mut entries = parts.headers.get_all(key).iter();
                let value = entries.next()?.to_str().ok()?;
                entries.next().is_none().then_some(value)
            };
            let session = SessionKey::new(
                get_header("host").ok_or_else(denied)?,
                get_header("mcp-session-id").ok_or_else(denied)?,
                &request.protocol_version().ok_or_else(denied)?.to_string(),
            )
            .ok_or_else(denied)?;
            let stamp = parts.extensions.get::<ScopeStamp>().ok_or_else(denied)?;
            // A successful HTTP DELETE closes every host/version binding of that protocol session.
            let mut owner = session.0;
            owner[..16].copy_from_slice(
                &Sha256::digest(get_header("mcp-session-id").ok_or_else(denied)?.as_bytes())[..16],
            );
            let mut context = Context {
                shared: self.shared.clone(),
                owner,
                revision: stamp.0,
                policy_revision: policy.revision(),
                mode: policy.mode,
                task: None,
                temporary: false,
            };
            if !context.current() || request.ct.is_cancelled() {
                return Err(denied());
            }
            if task {
                return context.workspace(name, args).await;
            }
            context.associate(name, &mut args)?;
            let check = args
                .get("asset_id")
                .and_then(Value::as_str)
                .map(|id| {
                    context.asset(
                        id,
                        matches!(
                            name,
                            "sftp_upload"
                                | "sftp_download"
                                | "sftp_transfer_status"
                                | "sftp_transfer_cancel"
                        ),
                    )
                })
                .transpose()?;
            let outcome = if query {
                queries::call(context.clone(), name, args).await
            } else if file {
                self.files.call(context.clone(), name, args).await
            } else {
                self.jobs.call(context.clone(), name, args).await
            };
            if !context.current() || check.as_ref().is_some_and(|asset| !asset.current()) {
                return Err(denied());
            }
            if outcome.is_ok()
                && let Some(asset) = check.as_ref()
            {
                context.resume_pending(asset);
            }
            outcome
        }
        .await;
        if result.is_err() {
            self.shared.audit.record_operation_with_summary(
                McpAuditOutcome::Refused,
                None,
                Some(format!("agent:{name}:not_completed")),
                None,
            );
        }
        Some(reply(result, name == "sftp_list"))
    }
}
