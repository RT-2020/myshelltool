//! Saved assets explicitly authorized in the local profile. No GUI file
//! selections or terminal input handles cross this boundary.
use super::*;
use crate::mcp::{McpScopeAsset, SudoPolicy, policy};
use crate::transport::RemoteForwardConfig;

pub struct AgentTarget {
    pub identity: String,
    pub service_credential: crate::auth::ServiceCredential,
    pub scope_asset: McpScopeAsset,
    pub metadata: McpAssetMetadata,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub gui: Snapshot<DiagnosticClient>,
    pub files: Snapshot<FileClient>,
    pub background: Option<Rc<dyn Fn() -> Result<RemoteForwardConfig, String>>>,
}

pub(super) struct Binding {
    pub id: String,
    pub index: usize,
    pub sudo: SudoPolicy,
    identity: String,
    scope_revision: u64,
}

pub(super) enum DiagnosticSource {
    Gui(DiagnosticClient),
    Background(Box<RemoteForwardConfig>),
}

impl DiagnosticSource {
    pub async fn open(
        self,
        cancellation: &tokio_util::sync::CancellationToken,
    ) -> Result<DiagnosticClient, String> {
        match self {
            Self::Gui(client) => Ok(client),
            Self::Background(config) => DiagnosticClient::background(*config, cancellation).await,
        }
    }
}

impl McpPanel {
    pub fn set_targets(&mut self, targets: Vec<AgentTarget>, cx: &mut Context<Self>) {
        self.targets = targets;
        self.bind_targets();
        cx.notify();
    }

    pub(super) fn bind_targets(&mut self) {
        let snapshot = self.policy.store.current();
        let mut next = vec![];
        let previous: std::collections::HashMap<_, _> = self
            .authorized
            .iter()
            .map(|binding| (binding.identity.as_str(), binding))
            .collect();
        for (index, target) in self.targets.iter().enumerate() {
            if !snapshot
                .state
                .permits_preview(Some(&target.scope_asset), false)
            {
                continue;
            }
            let Some(sudo) = snapshot
                .grants
                .iter()
                .find(|grant| grant.identity == target.identity)
                .map(|grant| grant.sudo)
                .or_else(|| (snapshot.all_assets == Some(true)).then_some(SudoPolicy::Disabled))
            else {
                continue;
            };
            next.push(Binding {
                id: previous
                    .get(target.identity.as_str())
                    .filter(|binding| {
                        binding.sudo == sudo && binding.scope_revision == snapshot.revision()
                    })
                    .map_or_else(
                        || format!("{:032x}", rand::random::<u128>()),
                        |binding| binding.id.clone(),
                    ),
                index,
                sudo,
                identity: target.identity.clone(),
                scope_revision: snapshot.revision(),
            });
        }
        self.approvals.set_agents(
            snapshot.revision(),
            next.iter()
                .map(|binding| {
                    (
                        binding.id.clone(),
                        self.targets[binding.index].scope_asset.clone(),
                    )
                })
                .collect(),
            snapshot.all_assets == Some(true),
        );
        self.authorized = next;
        self.bind_agent_sources();
    }

    pub(super) fn agent_target(&self, id: &str) -> Option<(&AgentTarget, SudoPolicy)> {
        let binding = self.authorized.iter().find(|binding| binding.id == id)?;
        Some((self.targets.get(binding.index)?, binding.sudo))
    }

    pub(super) fn target_label(&self, prompt: &ApprovalPrompt) -> Option<String> {
        let id = prompt.asset_id.as_deref()?;
        let (host, port, user) = if let Some((target, _)) = self.agent_target(id) {
            (&target.host, target.port, &target.username)
        } else {
            let source = &self.scope.as_ref().filter(|s| s.id == id)?.source;
            (&source.host, source.port, &source.username)
        };
        Some(format!(
            "目标主机 {}，端口 {}，登录用户 {}",
            safe_label(host),
            port,
            safe_label(user)
        ))
    }

    pub(super) fn diagnostic_allowed(&self, id: &str, cx: &App) -> bool {
        if self.agent_target(id).is_some() {
            self.approvals.agent_allowed(Some(id))
        } else {
            self.scope.as_ref().is_some_and(|scope| {
                scope.id == id
                    && (scope.source.verify_current)(cx)
                    && self.approvals.scope_allows(Some(id), false)
            })
        }
    }

    pub(super) fn diagnostic_source(
        &self,
        id: &str,
        cx: &App,
    ) -> Result<DiagnosticSource, &'static str> {
        if !self.diagnostic_allowed(id, cx) {
            return Err("当前会话许可已失效。");
        }
        if let Some((target, _)) = self.agent_target(id) {
            if let Some(client) = (target.gui)(cx) {
                return Ok(DiagnosticSource::Gui(client));
            }
            let resolve = target
                .background
                .as_ref()
                .ok_or("请为该资产保存非交互认证方式。")?;
            return resolve()
                .map(|config| DiagnosticSource::Background(Box::new(config)))
                .map_err(|_| "无法核对后台连接的身份或凭据。");
        }
        self.scope
            .as_ref()
            .and_then(|scope| (scope.source.diagnostic)(cx))
            .map(DiagnosticSource::Gui)
            .ok_or("当前 SSH 会话不再提供诊断通道。")
    }

    pub(super) fn sudo_policy(&self, prompt: &ApprovalPrompt) -> Option<SudoPolicy> {
        let id = prompt.asset_id.as_deref()?;
        if let Some((_, policy)) = self.agent_target(id) {
            return Some(policy);
        }
        let saved = self
            .scope
            .as_ref()
            .filter(|scope| scope.id == id)?
            .source
            .scope_asset
            .as_ref()?;
        Some(
            self.authorized
                .iter()
                .find(|binding| self.targets[binding.index].scope_asset.same_asset(saved))
                .map_or(SudoPolicy::Once, |binding| binding.sudo),
        )
    }

    pub(super) fn auto_answer(
        &mut self,
        prompt: &ApprovalPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use serde_json::json;
        let mode = self.mode_settings.store.current().mode;
        // Explicit access modes also constrain the legacy active-session route.
        if self.policy.store.current().all_assets == Some(false)
            && prompt
                .asset_id
                .as_deref()
                .and_then(|id| self.agent_target(id))
                .is_none()
            && !(prompt.operation == Operation::ListAssets && !self.authorized.is_empty())
            && !self
                .scope
                .as_ref()
                .and_then(|s| s.source.scope_asset.as_ref())
                .is_some_and(|source| {
                    self.authorized
                        .iter()
                        .any(|b| self.targets[b.index].scope_asset.same_asset(source))
                })
        {
            let _ = self.approvals.respond(
                prompt.id,
                Err("当前资产未获 MCP 授权。请在设置中检查白名单和排除规则。"),
            );
            return true;
        }
        if let Some(shell) = &prompt.shell
            && shell.sudo
            && (self.sudo_policy(prompt).is_none_or(|policy| {
                policy == SudoPolicy::Disabled
                    || policy == SudoPolicy::Once && shell.service().is_none()
            }))
        {
            let _=self.approvals.respond(prompt.id,Err("该资产未允许本次托管 sudo。单次密码仅支持 systemctl 对具名 .service 的启停、重启和重载。"));
            return true;
        }
        if prompt.operation == Operation::ListAssets && self.approvals.agent_allowed(None) {
            let mut assets = vec![];
            let mut groups = std::collections::BTreeSet::new();
            for binding in &self.authorized {
                let target = &self.targets[binding.index];
                let meta = &target.metadata;
                let group = safe_label(&meta.group);
                if !group.is_empty() {
                    groups.insert(group.clone());
                }
                assets.push(json!({"id":binding.id,"name":safe_label(&meta.name),"host":safe_label(&target.host),"port":target.port,
                    "username":safe_label(&target.username),"group":group,"tags":meta.tags.iter().take(64).map(|tag|safe_label(tag)).collect::<Vec<_>>(),
                    "status":if (target.gui)(cx).is_some() {"Connected"}else{"Idle"},"sudo":binding.sudo}));
            }
            let scope_note = if mode.is_enabled() {
                "已授权按需连接。后台文件工具按路径工作，具体操作需符合当前授权和审批规则。"
            } else {
                "已授权按需连接。文件工具仅限当前界面选择。"
            };
            let _ = self.approvals.respond(
                prompt.id,
                Ok(json!({"source":"local","count":assets.len(),"assets":assets,"groups":groups,"scopeApplied":true,"scopeNote":scope_note})),
            );
            return true;
        }
        let Some(id) = prompt.asset_id.as_deref() else {
            return false;
        };
        if self.agent_target(id).is_none() {
            return false;
        }
        if let Some((target, SudoPolicy::Saved)) = self.agent_target(id)
            && (prompt.operation == Operation::ServiceControl
                || prompt.shell.as_ref().is_some_and(|shell| shell.sudo))
        {
            let unit = prompt
                .shell
                .as_ref()
                .and_then(|shell| shell.service().map(|(_, u)| u))
                .or_else(|| {
                    prompt
                        .service
                        .as_deref()
                        .filter(|_| prompt.operation == Operation::ServiceControl)
                });
            let credential = unit
                .ok_or("本机代用仅支持指定服务的 systemctl 操作。")
                .and_then(|unit| target.service_credential.password_for(unit));
            match credential {
                Ok(password) => {
                    self.answer_diagnostic(prompt.clone(), true, Some(password), window, cx)
                }
                Err(message) => {
                    let _ = self.approvals.respond(prompt.id, Err(message));
                }
            }
            return true;
        }
        if prompt.operation == Operation::SelectAsset {
            let _ = self
                .approvals
                .respond(prompt.id, Ok(json!({"assetId":id,"selected":true})));
            return true;
        }
        if !policy::approval_required(mode, prompt.operation, prompt.shell.as_ref()) {
            self.answer_diagnostic(prompt.clone(), true, None, window, cx);
            return true;
        }
        false
    }
}
