//! Opt-in native MCP service. Only explicitly approved GUI data can cross this boundary.

#[cfg(all(windows, debug_assertions, feature = "mcp-native-acceptance"))]
mod acceptance;
mod approval;
#[cfg(feature = "desktop")]
pub(crate) mod agent;
#[cfg(feature = "desktop")]
mod agent_files;
#[cfg(feature = "desktop")]
mod agent_jobs;
#[cfg(feature = "desktop")]
pub mod policy;
mod audit;
pub mod directory;
mod file_search;
mod preview;
mod probe;
mod prompts;
mod scope;
mod session_store;
#[cfg(any(feature = "desktop", test))]
mod status;
#[cfg(all(windows, debug_assertions, feature = "mcp-native-acceptance"))]
pub(crate) use acceptance::{
    FixtureReply, FixtureRequest, is_fixture_profile, start_fixture_service,
};
use approval::ScopeStamp;
pub use approval::ScopeStamp as McpScopeStamp;
pub use approval::{ApprovalChannel, ApprovalPrompt, Operation};
use audit::Audit;
pub use audit::export as export_audit;
pub use audit::history as audit_history;
pub use audit::{McpAuditExecution, McpAuditOutcome, McpAuditRecord};
#[cfg(feature = "desktop")]
pub(crate) use audit::COMMAND_UNCONFIRMED;
pub(crate) use audit::{SUDO_CONFIRMED, SUDO_UNCONFIRMED};
pub(crate) use file_search::CACHE_LIMIT as FILE_SEARCH_CACHE_LIMIT;
pub use file_search::FileSearch;
#[cfg(any(feature = "desktop", test))]
pub use preview::TextPreview;
pub use preview::shareable_path;
#[cfg(feature = "desktop")]
pub(crate) use preview::shareable_text as shareable_transfer_text;
pub use scope::{
    AgentGrant, McpScopeAsset, McpScopeSnapshot, McpScopeState, McpScopeStore, SudoPolicy,
};
pub(crate) mod editor_write;
#[cfg(any(feature = "desktop", test))]
pub(crate) mod listing;
mod pages;
pub mod transfers;
pub(crate) use preview::unsafe_display_char;
use session_store::StoredSessions;
#[cfg(feature = "desktop")]
pub use status::DiskCapacity;
#[cfg(feature = "desktop")]
pub(crate) use status::observed_now;
pub(crate) use transfers::MAX_BYTES as MAX_TRANSFER_BYTES;

pub(crate) fn recycle_completion(
    registered: bool,
    restored: bool,
    path: &str,
    kind: crate::files::EntryKind,
    generation: u64,
) -> Result<serde_json::Value, &'static str> {
    if registered {
        return Ok(serde_json::json!({
            "status":"recycled",
            "path":path,
            "kind":if kind == crate::files::EntryKind::Directory {"directory"} else {"file"},
            "snapshotGeneration":generation
        }));
    }
    if restored {
        return Ok(serde_json::json!({
            "status":"restored",
            "path":path,
            "reason":"回收项未能登记到当前文件面板，已恢复原路径。"
        }));
    }
    Err("回收完成但恢复回执登记和补偿恢复均失败，请立即刷新目录核对回收项。")
}

#[cfg(test)]
mod recycle_completion_tests {
    use super::recycle_completion;
    use crate::files::EntryKind;

    #[test]
    fn completion_reports_only_registered_recycle_as_recycled() {
        let result = recycle_completion(true, false, "/demo/a", EntryKind::File, 4).unwrap();
        assert_eq!(result["status"], "recycled");
    }

    #[test]
    fn registration_failure_reports_compensated_restore() {
        let result = recycle_completion(false, true, "/demo/a", EntryKind::File, 4).unwrap();
        assert_eq!(result["status"], "restored");
    }

    #[test]
    fn failed_compensation_is_an_error() {
        assert!(recycle_completion(false, false, "/demo/a", EntryKind::Directory, 4).is_err());
    }
}

use std::{
    fs::{File, OpenOptions},
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::{Path, PathBuf},
    sync::Arc,
};

use axum::{
    Router,
    extract::{OriginalUri, Request, State},
    http::{StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use myshelltool_core::{
    SecretStore,
    mcp_auth::{McpAuthDecision, base64url_nopad, decide},
    write_atomic,
};
use rand::{RngCore, rngs::OsRng};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock,
        GetPromptRequestParams, GetPromptResponse, Implementation, InitializeResult, JsonObject,
        ListPromptsResult, ListResourcesResult, ListToolsResult, PaginatedRequestParams,
        ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
        ResourceContents, ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::auth::{
    DpapiCodec, read_bounded, read_dpapi_credential, verify_directory, verify_entry,
};

const TOKEN_ID: &str = "mcp-http-token";
const TOKEN_ENCODED_LENGTH: usize = 43;
const SESSION_FILE: &str = "transport-sessions.json";
const PORT_FILE: &str = "loopback-port";
const STATUS_TOOL: &str = "native_status";
const MAX_HTTP_BODY: usize = 32 * 1024;

pub struct McpInstance {
    address: SocketAddrV4,
    token: Arc<Zeroizing<String>>,
    stop: CancellationToken,
    task: JoinHandle<()>,
    audit: Arc<Audit>,
    #[cfg(all(windows, debug_assertions, feature = "mcp-native-acceptance"))]
    acceptance: bool,
}

impl McpInstance {
    pub fn endpoint(&self) -> String {
        format!("http://{}/mcp", self.address)
    }

    /// For the explicit UI copy action only.
    pub fn configuration_uri(&self) -> Zeroizing<String> {
        Zeroizing::new(format!("{}/{}", self.endpoint(), self.token.as_str()))
    }

    pub fn is_running(&self) -> bool {
        !self.task.is_finished()
    }

    pub fn audit(&self) -> Vec<McpAuditRecord> {
        self.audit.entries()
    }

    pub fn audit_issue(&self) -> Option<&'static str> {
        self.audit.issue()
    }

    #[cfg(feature = "desktop")]
    pub fn clear_audit_confirmed(
        &self,
        reviewed: Vec<McpAuditRecord>,
    ) -> impl Future<Output = Result<(), String>> + Send + 'static + use<> {
        let audit = self.audit.clone();
        async move {
            tokio::task::spawn_blocking(move || audit.clear_confirmed(&reviewed))
                .await
                .map_err(|_| "审计清理已中断。")?
        }
    }

    pub fn health_probe(&self) -> impl Future<Output = bool> + Send + 'static + use<> {
        let address = self.address;
        let token = self.token.clone();
        let stop = self.stop.clone();
        async move {
            tokio::select! {
                biased;
                _ = stop.cancelled() => false,
                result = probe::health(address, &token) => result,
            }
        }
    }

    pub async fn stop(mut self) -> Vec<McpAuditRecord> {
        self.stop.cancel();
        let _ = (&mut self.task).await;
        self.audit()
    }
}

impl Drop for McpInstance {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

pub async fn start(profile: PathBuf, rotate: bool) -> Result<McpInstance, String> {
    start_with_approval(profile, rotate, None).await
}

pub async fn start_with_approval(
    profile: PathBuf,
    rotate: bool,
    approvals: Option<ApprovalChannel>,
) -> Result<McpInstance, String> {
    let scope = McpScopeStore::for_profile(&profile);
    if let Some(channel) = &approvals {
        channel.bind_scope(scope.clone())?;
    }
    scope.read().await;
    let (token, profile_lock, directory, port) =
        tokio::task::spawn_blocking(move || open_profile(&profile, rotate))
            .await
            .map_err(|_| "无法打开原生 MCP 配置。")??;
    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|_| "无法绑定原生 MCP 的回环端口。已保留连接配置。")?;
    let SocketAddr::V4(address) = listener
        .local_addr()
        .map_err(|_| "无法核对 MCP 监听地址。")?
    else {
        return Err("MCP 监听地址无效。".into());
    };
    if port == 0 {
        write_atomic(directory.join(PORT_FILE), address.port().to_string())
            .map_err(|_| "无法保存原生 MCP 的回环端口。")?;
    }
    Ok(serve_listener(
        listener,
        address,
        token,
        approvals,
        ServiceStorage::Persistent(directory, profile_lock),
    ))
}

enum ServiceStorage {
    Persistent(PathBuf, File),
    #[cfg(all(windows, debug_assertions, feature = "mcp-native-acceptance"))]
    Acceptance,
}

fn serve_listener(
    listener: TcpListener,
    address: SocketAddrV4,
    token: Zeroizing<String>,
    approvals: Option<ApprovalChannel>,
    storage: ServiceStorage,
) -> McpInstance {
    let stop = CancellationToken::new();
    #[cfg(all(windows, debug_assertions, feature = "mcp-native-acceptance"))]
    let acceptance = matches!(storage, ServiceStorage::Acceptance);
    let (audit, sessions, profile_lock) = match storage {
        ServiceStorage::Persistent(directory, lock) => (
            Audit::new(&directory, stop.clone()),
            Some(Arc::new(StoredSessions::new(
                directory.join(SESSION_FILE),
                stop.clone(),
            ))),
            Some(lock),
        ),
        #[cfg(all(windows, debug_assertions, feature = "mcp-native-acceptance"))]
        ServiceStorage::Acceptance => (Audit::in_memory(stop.clone()), None, None),
    };
    let token = Arc::new(token);
    let audit = Arc::new(audit);
    #[cfg(feature = "desktop")]
    let agent = approvals
        .as_ref()
        .filter(|_| profile_lock.is_some())
        .and_then(|channel| agent::Runtime::new(channel.clone(), stop.clone(), audit.clone()));
    let gate = Gate {
        #[cfg(feature = "desktop")]
        agent: agent.clone(),
        token: token.clone(),
        audit: audit.clone(),
        stop: stop.clone(),
        canonical_host: format!("127.0.0.1:{}", address.port()),
        local_host: format!("localhost:{}", address.port()),
        approvals: approvals.clone(),
    };
    if let Some(channel) = &approvals {
        channel.clear();
    }
    let scope_watch = approvals
        .clone()
        .filter(|channel| channel.scope_store().is_some());
    let shutdown_approvals = approvals.clone();
    let protocol = StatusProtocol {
        #[cfg(feature = "desktop")]
        agent,
        audit: audit.clone(),
        approvals,
        stop: stop.clone(),
        page_flight: Arc::new(tokio::sync::Mutex::new(())),
    };
    let mut config = StreamableHttpServerConfig::default()
        .with_cancellation_token(stop.child_token())
        .with_max_request_body_bytes(MAX_HTTP_BODY);
    if let Some(sessions) = &sessions {
        config.session_store = Some(sessions.clone());
    }
    let service = StreamableHttpService::new(
        move || Ok(protocol.clone()),
        LocalSessionManager::default().into(),
        config,
    );
    let protocol = Router::new()
        .nest_service("/mcp", service)
        .fallback(|| async { StatusCode::UNAUTHORIZED });
    let app = Router::new()
        .fallback_service(protocol)
        .layer(middleware::from_fn_with_state(gate, authenticate));
    let shutdown = stop.clone();
    let final_audit = audit.clone();
    let task = tokio::spawn(async move {
        let _lock = profile_lock;
        tokio::select! {
            _ = shutdown.cancelled() => {}
            _ = axum::serve(listener, app) => {}
            _ = async {
                let Some(channel) = scope_watch else { std::future::pending::<()>().await; return };
                loop {
                    tokio::time::sleep(std::time::Duration::from_millis(350)).await;
                    let channel = channel.clone();
                    let _ = tokio::task::spawn_blocking(move || channel.refresh_scope()).await;
                }
            } => {}
        }
        shutdown.cancel();
        if let Some(approvals) = shutdown_approvals {
            approvals.clear();
        }
        final_audit.finish();
        if let Some(sessions) = sessions {
            sessions.finish();
        }
    });
    McpInstance {
        address,
        token,
        stop,
        task,
        audit,
        #[cfg(all(windows, debug_assertions, feature = "mcp-native-acceptance"))]
        acceptance,
    }
}

#[derive(Clone)]
struct Gate {
    #[cfg(feature = "desktop")]
    agent: Option<Arc<agent::Runtime>>,
    token: Arc<Zeroizing<String>>,
    audit: Arc<Audit>,
    stop: CancellationToken,
    canonical_host: String,
    local_host: String,
    approvals: Option<ApprovalChannel>,
}

async fn authenticate(State(gate): State<Gate>, mut request: Request, next: Next) -> Response {
    if gate.stop.is_cancelled() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let unauthorized = || {
        gate.audit.record(McpAuditOutcome::Unauthorized);
        StatusCode::UNAUTHORIZED.into_response()
    };
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    if !matches!(host, Some(value) if value == gate.canonical_host || value.eq_ignore_ascii_case(&gate.local_host))
        || request.headers().get_all(header::HOST).iter().count() != 1
        || request.headers().get_all(header::AUTHORIZATION).iter().count() > 1
        || request.headers().contains_key(header::ORIGIN)
        // Protocol state may be restored, but a previous SSE event can hold
        // previously approved business data. Never allow event replay.
        || request.headers().contains_key("last-event-id")
        || request.uri().authority().is_some()
        || request.uri().query().is_some()
    {
        return unauthorized();
    }
    let bearer = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|value| value.len() == TOKEN_ENCODED_LENGTH);
    let path = request.uri().path();
    if path != "/mcp"
        && path
            .strip_prefix("/mcp/")
            .is_none_or(|token| token.len() != TOKEN_ENCODED_LENGTH)
    {
        return unauthorized();
    }
    match decide(path, bearer, gate.token.as_str()) {
        McpAuthDecision::Allow if path == "/mcp" => {}
        McpAuthDecision::AllowRewrite(ref path) if path == "/mcp" => {
            *request.uri_mut() = Uri::from_static("/mcp")
        }
        _ => return unauthorized(),
    }
    request.headers_mut().remove(header::AUTHORIZATION);
    if let Some(stamp) = gate
        .approvals
        .as_ref()
        .and_then(ApprovalChannel::ingress_stamp)
    {
        // Bind incoming work before the protocol transport can queue it.
        request.extensions_mut().insert(stamp);
        #[cfg(feature = "desktop")]
        if let Some(bridge) = gate.approvals.as_ref().and_then(ApprovalChannel::bridge) {
            request.extensions_mut().insert(bridge.mode_stamp());
        }
    }
    request.extensions_mut().remove::<OriginalUri>();
    #[cfg(feature = "desktop")]
    let closing = if request.method() == axum::http::Method::DELETE
        && request.headers().get_all("mcp-session-id").iter().count() == 1
    {
        request
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    } else {
        None
    };
    let mut response = next.run(request).await;
    #[cfg(feature = "desktop")]
    if response.status().is_success()
        && let (Some(id), Some(agent)) = (closing, gate.agent)
    {
        agent.end_session(&id);
    }
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

#[cfg(all(windows, test))]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
        time::{Duration, timeout},
    };

    struct TestProfile(PathBuf);

    impl TestProfile {
        fn new() -> Self {
            let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
                "myshelltool-native-mcp-test-{:032x}",
                rand::random::<u128>()
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestProfile {
        fn drop(&mut self) {
            let secrets = self.0.join("mcp-secrets");
            for name in [
                "mcp-http-token.cred",
                "mcp.lock",
                PORT_FILE,
                SESSION_FILE,
                "audit.json",
            ] {
                let _ = std::fs::remove_file(secrets.join(name));
            }
            let _ = std::fs::remove_dir(&secrets);
            for name in [
                "native-mcp-scope.json",
                "native-mcp-scope.initialized",
                "native-mcp-scope.lock",
                "native-mcp-policy.json",
                "native-mcp-policy.initialized",
                "native-mcp-policy.lock",
                "native-mcp-temp.dpapi",
            ] {
                let _ = std::fs::remove_file(self.0.join(name));
            }
            let _ = std::fs::remove_dir(&self.0);
        }
    }

    async fn post(
        address: SocketAddrV4,
        path: &str,
        extra: &str,
        body: &serde_json::Value,
    ) -> String {
        timeout(Duration::from_secs(5), async {
            let mut socket = TcpStream::connect(address).await.unwrap();
            let body = body.to_string();
            let encoded = format!(
                "POST {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\n{extra}\r\n{body}",
                body.len()
            );
            socket.write_all(encoded.as_bytes()).await.unwrap();
            let mut result = Vec::new();
            socket.read_to_end(&mut result).await.unwrap();
            String::from_utf8(result).unwrap()
        }).await.unwrap()
    }

    async fn open_session(service: &McpInstance) -> (Zeroizing<String>, String) {
        let bearer = Zeroizing::new(format!(
            "Authorization: Bearer {}\r\n",
            service.token.as_str()
        ));
        let initialize = serde_json::json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{
            "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"synthetic-client-private-marker","version":"0"}
        }});
        let init = post(service.address, "/mcp", &bearer, &initialize).await;
        assert!(
            init.starts_with("HTTP/1.1 200")
                && init.contains("myshelltool-desktop")
                && init.contains("2025-11-25")
        );
        let session = init
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(key, _)| key.eq_ignore_ascii_case("mcp-session-id"))
            .unwrap()
            .1
            .trim()
            .to_owned();
        let auth = Zeroizing::new(format!(
            "{bearer}Mcp-Session-Id: {session}\r\nMCP-Protocol-Version: 2025-11-25\r\n",
            bearer = bearer.as_str()
        ));
        let notification =
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        assert!(
            post(service.address, "/mcp", &auth, &notification)
                .await
                .starts_with("HTTP/1.1 202")
        );
        (auth, session)
    }

    #[tokio::test]
    async fn native_mcp_scope_loopback_denies_removed_file_and_revokes_pending_on_external_edit() {
        use myshelltool_core::mcp_scope::McpScope;
        let profile = TestProfile::new();
        let store = McpScopeStore::for_profile(&profile.0);
        let approvals = ApprovalChannel::with_scope(store.clone());
        let id = "9".repeat(32);
        approvals.set_scope_source(Some(&id), None);
        let service = start_with_approval(profile.0.clone(), false, Some(approvals.clone()))
            .await
            .unwrap();
        let address = service.address;
        let (auth, _) = open_session(&service).await;
        let request = serde_json::json!({
            "jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"list_assets","arguments":{}}
        });
        let worker = tokio::spawn({
            let auth = auth.clone();
            let request = request.clone();
            async move { post(address, "/mcp", &auth, &request).await }
        });
        let pending = timeout(Duration::from_secs(3), async {
            loop {
                if let Some(prompt) = approvals.pending() {
                    break prompt;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let save = store
            .save(
                &store.current(),
                McpScope {
                    allowed_groups: vec!["synthetic".into()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(!approvals.respond(pending.id, Ok(serde_json::json!("restricted old payload"))));
        assert!(!worker.await.unwrap().contains("restricted old payload"));
        let blocked = post(address, "/mcp", &auth, &request).await;
        assert!(blocked.contains("\"isError\":true"));
        assert!(approvals.pending().is_none());
        assert!(matches!(save.state, McpScopeState::Configured(_)));
        std::fs::remove_file(profile.0.join("native-mcp-scope.json")).unwrap();
        let blocked = post(address, "/mcp", &auth, &request).await;
        assert!(blocked.contains("\"isError\":true"));
        assert_eq!(store.current().state, McpScopeState::Invalid);
        assert!(approvals.pending().is_none());
        service.stop().await;
    }

    #[tokio::test]
    async fn native_mcp_scope_loopback_authorizes_only_saved_match_after_each_approval() {
        use myshelltool_core::{ConnectionAsset, mcp_scope::McpScope};
        use std::sync::atomic::{AtomicBool, Ordering};
        let profile = TestProfile::new();
        let store = McpScopeStore::for_profile(&profile.0);
        let initial = store.read().await;
        store
            .save(
                &initial,
                McpScope {
                    allowed_groups: vec!["synthetic-group".into()],
                    denied_asset_ids: vec!["synthetic-denied-id".into()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let approvals = ApprovalChannel::with_scope(store);
        let current = Arc::new(AtomicBool::new(true));
        let asset = |id, group| {
            let asset: ConnectionAsset = serde_json::from_value(serde_json::json!({
                "id": id, "name": "synthetic-saved-name", "host": "synthetic-private-host",
                "port": 2222, "username": "synthetic-private-user", "auth_method": "Password",
                "group": group, "tags": [], "status": "Idle", "last_connected": ""
            }))
            .unwrap();
            let proof = current.clone();
            McpScopeAsset::from_asset(&asset)
                .with_validation(Arc::new(move || proof.load(Ordering::Acquire)))
        };
        let ephemeral = "9".repeat(32);
        let service = start_with_approval(profile.0.clone(), false, Some(approvals.clone()))
            .await
            .unwrap();
        let address = service.address;
        let (auth, _) = open_session(&service).await;
        let call = |id, asset_id: &str| {
            serde_json::json!({
                "jsonrpc":"2.0","id":id,"method":"tools/call",
                "params":{"name":"select_asset","arguments":{"asset_id":asset_id}}
            })
        };
        for candidate in [
            None,
            Some(asset("synthetic-private-id", "synthetic-group-like")),
            Some(asset("synthetic-denied-id", "synthetic-group/child")),
        ] {
            approvals.set_scope_source(Some(&ephemeral), candidate);
            let rejected = post(address, "/mcp", &auth, &call(1, &ephemeral)).await;
            assert!(rejected.contains("\"isError\":true"));
            assert!(approvals.pending().is_none());
        }
        approvals.set_scope_source(
            Some(&ephemeral),
            Some(asset("synthetic-private-id", "synthetic-group/child")),
        );
        let alias = post(address, "/mcp", &auth, &call(2, &"8".repeat(32))).await;
        assert!(alias.contains("\"isError\":true"));
        assert!(approvals.pending().is_none());
        for id in 3..=4 {
            let worker = tokio::spawn({
                let auth = auth.clone();
                let request = call(id, &ephemeral);
                async move { post(address, "/mcp", &auth, &request).await }
            });
            let pending = timeout(Duration::from_secs(3), async {
                loop {
                    if let Some(prompt) = approvals.pending() {
                        break prompt;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            assert!(!worker.is_finished());
            assert!(approvals.respond(pending.id, Ok(serde_json::json!({"selected":ephemeral}))));
            let result = worker.await.unwrap();
            assert!(result.contains(&ephemeral));
            for marker in [
                "synthetic-private-host",
                "synthetic-private-user",
                "synthetic-private-id",
                "synthetic-group/child",
            ] {
                assert!(!result.contains(marker));
            }
        }
        current.store(false, Ordering::Release);
        let stale = post(address, "/mcp", &auth, &call(5, &ephemeral)).await;
        assert!(stale.contains("\"isError\":true"));
        assert!(approvals.pending().is_none());
        service.stop().await;
    }

    #[tokio::test]
    async fn loopback_service_requires_auth_and_has_no_remote_or_privileged_tools() {
        let profile = TestProfile::new();
        let service = start(profile.0.clone(), false).await.unwrap();
        assert!(service.address.ip().is_loopback());
        assert_ne!(service.address.port(), 0);
        assert!(start(profile.0.clone(), false).await.is_err());
        let call = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
        assert!(
            post(service.address, "/mcp", "", &call)
                .await
                .starts_with("HTTP/1.1 401")
        );

        assert!(service.health_probe().await);
        let (mut auth, session) = open_session(&service).await;
        let saved_sessions =
            std::fs::read_to_string(profile.0.join("mcp-secrets").join(SESSION_FILE)).unwrap();
        assert!(saved_sessions.contains(&session));
        assert!(!saved_sessions.contains("synthetic-client-private-marker"));
        let foreign_origin =
            Zeroizing::new(format!("{}Origin: https://example.invalid\r\n", *auth));
        assert!(
            post(service.address, "/mcp", &foreign_origin, &call)
                .await
                .starts_with("HTTP/1.1 401")
        );
        let replay = Zeroizing::new(format!("{}Last-Event-ID: prior-approved-event\r\n", *auth));
        assert!(
            post(service.address, "/mcp", &replay, &call)
                .await
                .starts_with("HTTP/1.1 401")
        );
        let tools = post(service.address, "/mcp", &auth, &call).await;
        assert!(tools.starts_with("HTTP/1.1 200"));
        assert!(tools.contains(STATUS_TOOL));
        assert!(!tools.contains("ssh_exec"));
        let status = serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"native_status","arguments":{}}});
        let path_token = Zeroizing::new(format!("/mcp/{}", service.token.as_str()));
        let session_headers =
            format!("Mcp-Session-Id: {session}\r\nMCP-Protocol-Version: 2025-11-25\r\n");
        let answer = post(service.address, &path_token, &session_headers, &status).await;
        assert!(answer.starts_with("HTTP/1.1 200"));
        assert!(answer.contains("local-status-only"));
        let restricted = serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ssh_exec","arguments":{"command":"ignored-synthetic-marker"}}});
        let rejection = post(service.address, "/mcp", &auth, &restricted).await;
        assert!(rejection.contains("\"isError\":true"));
        assert!(!rejection.contains("ignored-synthetic-marker"));
        assert!(
            service
                .audit()
                .iter()
                .any(|entry| entry.outcome == McpAuditOutcome::Refused)
        );
        assert!(
            service
                .audit()
                .iter()
                .any(|entry| entry.outcome == McpAuditOutcome::StatusRead)
        );
        let old_address = service.address;
        service.stop().await;
        assert!(TcpStream::connect(old_address).await.is_err());
        let restarted = start(profile.0.clone(), false).await.unwrap();
        assert_eq!(restarted.address, old_address);
        assert!(
            restarted
                .audit()
                .iter()
                .any(|event| event.outcome == McpAuditOutcome::StatusRead)
        );
        assert!(
            post(restarted.address, "/mcp", &auth, &call)
                .await
                .starts_with("HTTP/1.1 200")
        );
        restarted.stop().await;
        let rotated = start(profile.0.clone(), true).await.unwrap();
        assert!(
            post(rotated.address, "/mcp", &auth, &call)
                .await
                .starts_with("HTTP/1.1 401")
        );
        let fresh_auth = Zeroizing::new(format!(
            "Authorization: Bearer {}\r\n{session_headers}",
            rotated.token.as_str()
        ));
        assert!(
            post(rotated.address, "/mcp", &fresh_auth, &call)
                .await
                .starts_with("HTTP/1.1 404")
        );
        auth.clear();
        rotated.stop().await;
    }

    #[tokio::test]
    async fn corrupted_token_does_not_fall_back_or_get_overwritten() {
        let profile = TestProfile::new();
        let service = start(profile.0.clone(), false).await.unwrap();
        service.stop().await;
        let file = profile.0.join("mcp-secrets/mcp-http-token.cred");
        let raw = std::fs::read(&file).unwrap();
        assert!(raw.starts_with(b"DPAPI1"));
        std::fs::write(&file, b"damaged").unwrap();
        assert!(start(profile.0.clone(), false).await.is_err());
        assert!(start(profile.0.clone(), true).await.is_err());
        assert_eq!(std::fs::read(file).unwrap(), b"damaged");
    }

    #[tokio::test]
    async fn file_search_uses_the_exact_approved_snapshot_and_rejects_path_injection() {
        use crate::files::{DirectoryListing, EntryKind, FileEntry};
        let profile = TestProfile::new();
        let approvals = ApprovalChannel::default();
        approvals.set_source_ready(true);
        let service = start_with_approval(profile.0.clone(), false, Some(approvals.clone()))
            .await
            .unwrap();
        let address = service.address;
        let (auth, _) = open_session(&service).await;
        let request = |id, path| {
            serde_json::json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
                "name":"file_search","arguments":{"asset_id":"1234567890abcdef1234567890abcdef","path":path,"name":"audit*.log","limit":1}
            }})
        };
        let blocked = post(address, "/mcp", &auth, &request(21, "/sandbox/../.ssh")).await;
        assert!(blocked.contains("\"isError\":true"));
        assert!(!blocked.contains("/sandbox/../.ssh"));
        assert!(approvals.pending().is_none());
        let call = request(22, "/sandbox");
        let response = tokio::spawn(async move { post(address, "/mcp", &auth, &call).await });
        let prompt = timeout(Duration::from_secs(3), async {
            loop {
                if let Some(prompt) = approvals.pending() {
                    break prompt;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(prompt.operation, Operation::FileSearch);
        assert_eq!(prompt.path.as_deref(), Some("/sandbox"));
        assert!(!response.is_finished());
        let rows = ["audit-local-fixture.log", "outside.txt"];
        let listing = DirectoryListing {
            path: "/sandbox".into(),
            entries: rows
                .into_iter()
                .map(|name| FileEntry {
                    name: name.into(),
                    path: format!("/sandbox/{name}"),
                    kind: EntryKind::File,
                    size: 10,
                    size_reported: true,
                    modified: Some(10),
                    permissions: Some(0o644),
                })
                .collect(),
        };
        let result = prompt.search.unwrap().filter(&listing, Some(20));
        assert!(approvals.respond(prompt.id, result));
        let response = response.await.unwrap();
        assert!(response.contains("audit-local-fixture.log"));
        assert!(!response.contains("outside.txt"));
        assert!(response.contains("gui-loaded-sftp-directory"));
        service.stop().await;
    }

    #[tokio::test]
    async fn gui_tools_wait_for_single_approval_and_cancel_when_scope_changes() {
        let profile = TestProfile::new();
        let channel = ApprovalChannel::default();
        let service = start_with_approval(profile.0.clone(), false, Some(channel.clone()))
            .await
            .unwrap();
        let address = service.address;
        let (auth, _) = open_session(&service).await;
        let tool = |id, name, arguments| serde_json::json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":arguments}});
        let none = serde_json::json!({});
        let call = tool(1, "list_assets", none.clone());
        let reply = post(address, "/mcp", &auth, &call).await;
        assert!(reply.contains("\"isError\":true"));
        assert!(channel.pending().is_none());
        channel.set_source_ready(true);
        let request = tokio::spawn({
            let auth = auth.clone();
            async move { post(address, "/mcp", &auth, &call).await }
        });
        let first = timeout(Duration::from_secs(3), async {
            loop {
                if let Some(prompt) = channel.pending() {
                    break prompt;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(first.operation, Operation::ListAssets);
        assert!(!request.is_finished());
        let injected = tool(
            2,
            "sftp_list",
            serde_json::json!({"path":"synthetic-unapproved-path"}),
        );
        let reply = post(address, "/mcp", &auth, &injected).await;
        assert!(reply.contains("\"isError\":true"));
        assert!(!reply.contains("synthetic-unapproved-path"));
        assert_eq!(channel.pending(), Some(first.clone()));
        let concurrent = tool(3, "list_sessions", none.clone());
        assert!(
            post(address, "/mcp", &auth, &concurrent)
                .await
                .contains("\"isError\":true")
        );
        assert!(!channel.respond(first.id + 1, Ok(serde_json::Value::Null)));
        assert!(channel.respond(
            first.id,
            Ok(serde_json::json!({"assets":[{"name":"synthetic-fixture-name"}]}))
        ));
        assert!(request.await.unwrap().contains("synthetic-fixture-name"));

        let resource_list = serde_json::json!({"jsonrpc":"2.0","id":4,"method":"resources/list"});
        let reply = post(address, "/mcp", &auth, &resource_list).await;
        assert!(reply.contains("myshelltool://assets"));
        assert!(reply.contains("myshelltool://known-hosts"));
        let call = serde_json::json!({"jsonrpc":"2.0","id":5,"method":"resources/read","params":{"uri":"myshelltool://assets"}});
        let request = tokio::spawn(async move { post(address, "/mcp", &auth, &call).await });
        let second = timeout(Duration::from_secs(3), async {
            loop {
                if let Some(prompt) = channel.pending() {
                    break prompt;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        channel.set_source_ready(false);
        assert!(!channel.respond(second.id, Ok(serde_json::Value::Null)));
        assert!(request.await.unwrap().contains("\"error\""));
        let audit = service.stop().await;
        assert_eq!(
            audit
                .iter()
                .filter(|record| record.outcome == McpAuditOutcome::ApprovedRead)
                .count(),
            1
        );
        assert!(!format!("{audit:?}").contains("synthetic-fixture-name"));
        let saved = std::fs::read_to_string(profile.0.join("mcp-secrets/audit.json")).unwrap();
        assert!(!saved.contains("synthetic-fixture-name"));
        assert!(!saved.contains("synthetic-unapproved-path"));
        assert!(!saved.contains("Bearer"));
    }

    #[tokio::test]
    async fn restored_transport_cannot_reuse_authority_or_persist_private_request_data() {
        let profile = TestProfile::new();
        let approvals = ApprovalChannel::default();
        approvals.set_source_ready(true);
        let service = start_with_approval(profile.0.clone(), false, Some(approvals.clone()))
            .await
            .unwrap();
        let (auth, _) = open_session(&service).await;
        let address = service.address;
        let query = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"resources/read","params":{"uri":"myshelltool://sessions"}});
        let first = tokio::spawn({
            let auth = auth.clone();
            let query = query.clone();
            async move { post(address, "/mcp", &auth, &query).await }
        });
        let prompt = timeout(Duration::from_secs(3), async {
            loop {
                if let Some(prompt) = approvals.pending() {
                    break prompt;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(prompt.operation, Operation::SessionsResource);
        assert!(approvals.respond(
            prompt.id,
            Ok(serde_json::json!({"sessions":[{"session_id":"synthetic-approved-session"}]}))
        ));
        assert!(first.await.unwrap().contains("synthetic-approved-session"));
        service.stop().await;

        let empty = ApprovalChannel::default();
        let current = start_with_approval(profile.0.clone(), false, Some(empty.clone()))
            .await
            .unwrap();
        assert_eq!(current.address, address);
        let result = post(address, "/mcp", &auth, &query).await;
        assert!(result.starts_with("HTTP/1.1 200"));
        assert!(result.contains("\"error\"") && !result.contains("synthetic-approved-session"));
        assert!(empty.pending().is_none());
        let saved = current.stop().await;
        let destination = profile.0.join("audit-export.json");
        export_audit(destination.clone(), saved).await.unwrap();
        let bytes = std::fs::read(&destination).unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("sessions_resource"));
        assert!(!String::from_utf8_lossy(&bytes).contains("synthetic-approved-session"));
        assert!(export_audit(destination.clone(), vec![]).await.is_err());
        assert_eq!(std::fs::read(&destination).unwrap(), bytes);
        std::fs::remove_file(destination).unwrap();
    }

    #[tokio::test]
    async fn malformed_audit_and_session_storage_survive_startup_and_rotation() {
        let profile = TestProfile::new();
        let first = start(profile.0.clone(), false).await.unwrap();
        first.stop().await;
        let directory = profile.0.join("mcp-secrets");
        let audit = directory.join("audit.json");
        let sessions = directory.join(SESSION_FILE);
        std::fs::write(&audit, b"invalid synthetic audit").unwrap();
        std::fs::write(&sessions, b"invalid synthetic session index").unwrap();
        let approvals = ApprovalChannel::default();
        approvals.set_source_ready(true);
        let service = start_with_approval(profile.0.clone(), true, Some(approvals.clone()))
            .await
            .unwrap();
        assert!(service.audit_issue().is_some());
        let (auth, _) = open_session(&service).await;
        let call = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_assets","arguments":{}}});
        assert!(
            post(service.address, "/mcp", &auth, &call)
                .await
                .contains("\"isError\":true")
        );
        assert!(approvals.pending().is_none());
        service.stop().await;
        assert_eq!(std::fs::read(&audit).unwrap(), b"invalid synthetic audit");
        assert_eq!(
            std::fs::read(&sessions).unwrap(),
            b"invalid synthetic session index"
        );
    }

    #[tokio::test]
    async fn native_health_tools_and_prompt_names_are_exact_and_authorizations_are_distinct() {
        let profile = TestProfile::new();
        let approvals = ApprovalChannel::default();
        approvals.set_source_ready(true);
        let service = start_with_approval(profile.0.clone(), false, Some(approvals.clone()))
            .await
            .unwrap();
        let (auth, _) = open_session(&service).await;
        let address = service.address;
        let list = |method| serde_json::json!({"jsonrpc":"2.0","id":2,"method":method});
        let advertised = post(address, "/mcp", &auth, &list("tools/list")).await;
        for name in [
            "disk_usage",
            "system_status",
            "process_list",
            "service_status",
            "journal_query",
            "port_listen",
            "service_control",
            "ssh_exec",
            "tunnel_list",
            "sftp_read_file",
            "file_search",
            "sftp_upload",
            "sftp_download",
            "sftp_transfer_status",
            "sftp_transfer_cancel",
        ] {
            assert!(advertised.contains(&format!("\"name\":\"{name}\"")));
        }
        for missing in ["ssh_exec_async", "exec_many"] {
            assert!(!advertised.contains(&format!("\"name\":\"{missing}\"")));
        }
        let prompts = post(address, "/mcp", &auth, &list("prompts/list")).await;
        for name in ["diagnose_server", "audit_security", "cleanup_disk"] {
            assert!(prompts.contains(name));
        }
        let id = "1234567890abcdef1234567890abcdef";
        let unsafe_ids = serde_json::json!({"jsonrpc":"2.0","id":3,"method":"prompts/get","params":{
            "name":"audit_security","arguments":{"asset_ids":[id,id]}}});
        assert!(
            post(address, "/mcp", &auth, &unsafe_ids)
                .await
                .contains("\"error\"")
        );
        assert!(approvals.pending().is_none());
        let valid = serde_json::json!({"jsonrpc":"2.0","id":4,"method":"prompts/get","params":{
            "name":"audit_security","arguments":{"asset_ids":[id]}}});
        let request = tokio::spawn({
            let auth = auth.clone();
            async move { post(address, "/mcp", &auth, &valid).await }
        });
        let approval = timeout(Duration::from_secs(3), async {
            loop {
                if let Some(prompt) = approvals.pending() {
                    break prompt;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(approval.operation, Operation::SecurityPrompt);
        assert_eq!(approval.asset_id.as_deref(), Some(id));
        assert!(approvals.respond(approval.id, Ok(serde_json::Value::Null)));
        let text = request.await.unwrap();
        assert!(text.contains("myshelltool://known-hosts") && text.contains("tunnel_list"));
        assert!(!text.contains("ssh_exec"));
        approvals.set_source_ready(false);
        for (method, params) in [
            (
                "resources/read",
                serde_json::json!({"uri":"myshelltool://known-hosts"}),
            ),
            (
                "tools/call",
                serde_json::json!({"name":"disk_usage","arguments":{"asset_id":id}}),
            ),
            (
                "tools/call",
                serde_json::json!({"name":"system_status","arguments":{"asset_id":id}}),
            ),
            (
                "tools/call",
                serde_json::json!({"name":"tunnel_list","arguments":{}}),
            ),
        ] {
            let query = serde_json::json!({"jsonrpc":"2.0","id":5,"method":method,"params":params});
            let reply = post(address, "/mcp", &auth, &query).await;
            assert!(reply.contains("\"error\"") || reply.contains("\"isError\":true"));
            assert!(approvals.pending().is_none());
        }
        service.stop().await;
    }

    #[tokio::test]
    async fn native_process_list_waits_for_approval_and_returns_only_approved_snapshot() {
        let profile = TestProfile::new();
        let approvals = ApprovalChannel::default();
        approvals.set_source_ready(true);
        let service = start_with_approval(profile.0.clone(), false, Some(approvals.clone()))
            .await
            .unwrap();
        let (auth, _) = open_session(&service).await;
        let address = service.address;
        let call = serde_json::json!({"jsonrpc":"2.0","id":71,"method":"tools/call","params":{"name":"process_list","arguments":{
            "asset_id":"1234567890abcdef1234567890abcdef","sortBy":"cpu","limit":2
        }}});
        let pending = tokio::spawn({
            let auth = auth.clone();
            let call = call.clone();
            async move { post(address, "/mcp", &auth, &call).await }
        });
        let prompt = timeout(Duration::from_secs(3), async {
            loop {
                if let Some(prompt) = approvals.pending() {
                    break prompt;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(prompt.operation, Operation::ProcessList);
        assert_eq!(prompt.process.unwrap().limit, 2);
        let approved =
            serde_json::json!({"rows":[{"pid":71,"command":"fixture"}],"sortBy":"cpu","limit":2});
        assert!(approvals.respond(prompt.id, Ok(approved)));
        let response = pending.await.unwrap();
        assert!(
            response.contains("fixture") && response.contains("\"isError\":false"),
            "{response}"
        );
        assert!(service.audit().iter().any(|entry| {
            entry.operation == Some(Operation::ProcessList)
                && entry.parameter_summary.as_deref() == Some("sort=cpu,limit=2")
        }));

        let rejected = tokio::spawn({
            let auth = auth.clone();
            let call = call.clone();
            async move { post(address, "/mcp", &auth, &call).await }
        });
        let prompt = timeout(Duration::from_secs(3), async {
            loop {
                if let Some(prompt) = approvals.pending() {
                    break prompt;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(approvals.respond(prompt.id, Err("用户拒绝本次远程进程诊断。")));
        assert!(rejected.await.unwrap().contains("isError"));

        let revoked = tokio::spawn({
            let auth = auth.clone();
            let call = call.clone();
            async move { post(address, "/mcp", &auth, &call).await }
        });
        timeout(Duration::from_secs(3), async {
            loop {
                if approvals.pending().is_some() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        approvals.set_scope_source(Some("fedcba0987654321fedcba0987654321"), None);
        let revoked = revoked.await.unwrap();
        assert!(
            revoked.contains("\"error\"") || revoked.contains("\"isError\":true"),
            "{revoked}"
        );
        service.stop().await;
    }

    #[tokio::test]
    async fn native_service_control_rejects_client_supplied_elevation_and_credentials() {
        const MARKER: &str = "synthetic-client-sudo-marker";
        let profile = TestProfile::new();
        let approvals = ApprovalChannel::default();
        approvals.set_source_ready(true);
        let service = start_with_approval(profile.0.clone(), false, Some(approvals.clone()))
            .await
            .unwrap();
        let (auth, _) = open_session(&service).await;
        let list = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
        let reply = post(service.address, "/mcp", &auth, &list).await;
        let listed = reply
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter_map(|data| serde_json::from_str::<serde_json::Value>(data).ok())
            .find(|message| message["jsonrpc"] == "2.0" && message["id"] == 1)
            .expect("tools/list result event");
        let tool = listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "service_control")
            .unwrap();
        let schema = &tool["inputSchema"];
        let properties = schema["properties"].as_object().unwrap();
        assert_eq!(properties.len(), 3);
        for field in ["asset_id", "service", "action"] {
            assert!(properties.contains_key(field));
        }
        assert_eq!(schema["additionalProperties"], false);
        assert!(
            tool["description"]
                .as_str()
                .unwrap()
                .contains("请勿索要或传递密码")
        );

        let attempts = [
            ("sudo", serde_json::json!(true)),
            ("password", serde_json::json!(MARKER)),
            ("sudo_password", serde_json::json!(MARKER)),
            ("sudoPassword", serde_json::json!(MARKER)),
        ];
        for (index, (field, value)) in attempts.into_iter().enumerate() {
            let mut arguments = serde_json::json!({
                "asset_id":"1234567890abcdef1234567890abcdef",
                "service":"sample.service","action":"restart"
            });
            arguments[field] = value;
            let request = serde_json::json!({"jsonrpc":"2.0","id":index+2,"method":"tools/call",
                "params":{"name":"service_control","arguments":arguments}});
            let reply = post(service.address, "/mcp", &auth, &request).await;
            assert!(reply.contains("\"isError\":true"));
            assert!(reply.contains("工具参数不匹配。"));
            assert!(!reply.contains(MARKER));
            assert!(approvals.pending().is_none());
        }
        let audit = std::fs::read_to_string(profile.0.join("mcp-secrets/audit.json")).unwrap();
        assert!(!audit.contains(MARKER));
        let records = service.audit();
        let service_attempts: Vec<_> = records
            .iter()
            .filter(|record| record.operation == Some(Operation::ServiceControl))
            .collect();
        assert_eq!(service_attempts.len(), 4);
        assert!(service_attempts.iter().all(|record| {
            record.outcome == McpAuditOutcome::Refused && record.parameter_summary.is_none()
        }));
        service.stop().await;
    }

    #[tokio::test]
    async fn native_diagnostic_and_service_tools_require_exact_approval() {
        let profile = TestProfile::new();
        let approvals = ApprovalChannel::default();
        approvals.set_source_ready(true);
        let service = start_with_approval(profile.0.clone(), false, Some(approvals.clone()))
            .await
            .unwrap();
        let (auth, _) = open_session(&service).await;
        let address = service.address;
        let asset = "1234567890abcdef1234567890abcdef";
        let command = "printf synthetic-command";
        let intent = "synthetic approval test";
        let invoke_shell = |id, arguments| serde_json::json!({
            "jsonrpc":"2.0", "id":id, "method":"tools/call",
            "params":{"name":"ssh_exec", "arguments":arguments}
        });
        let shell_args = serde_json::json!({"asset_id":asset,"command":command,"intent":intent});
        assert!(
            post(address, "/mcp", &auth, &invoke_shell(100, shell_args.clone()))
                .await
                .contains("已保存资产")
        );
        assert!(approvals.pending().is_none());
        let saved = serde_json::from_value(serde_json::json!({
            "id":"saved-test", "name":"saved-test", "host":"fixture.invalid",
            "port":22, "username":"fixture", "auth_method":"Password",
            "group":"", "tags":[], "status":"Idle", "last_connected":""
        })).unwrap();
        approvals.set_scope_source(
            Some(asset),
            Some(McpScopeAsset::from_asset(&saved).with_validation(Arc::new(|| true))),
        );
        for arguments in [
            serde_json::json!({"asset_id":asset,"command":command}),
            serde_json::json!({"asset_id":asset,"command":"rm -rf /","intent":intent}),
            serde_json::json!({"asset_id":"ffffffffffffffffffffffffffffffff","command":command,"intent":intent}),
        ] {
            let rejected = post(address, "/mcp", &auth, &invoke_shell(101, arguments)).await;
            assert!(rejected.contains("\"isError\":true"));
            assert!(approvals.pending().is_none());
        }
        let cases = [
            (
                "service_status",
                serde_json::json!({"asset_id":asset,"service":"sshd.service"}),
                Operation::ServiceStatus,
            ),
            (
                "journal_query",
                serde_json::json!({"asset_id":asset,"unit":"sshd.service","since":"-1h","until":"now","grep":"started","limit":10}),
                Operation::JournalQuery,
            ),
            (
                "port_listen",
                serde_json::json!({"asset_id":asset,"tcpOnly":true}),
                Operation::PortListen,
            ),
            (
                "service_control",
                serde_json::json!({"asset_id":asset,"service":"sshd.service","action":"restart"}),
                Operation::ServiceControl,
            ),
            ("ssh_exec", shell_args, Operation::SshExec),
        ];
        for (index, (tool, arguments, expected)) in cases.into_iter().enumerate() {
            let request = serde_json::json!({"jsonrpc":"2.0","id":index+1,"method":"tools/call","params":{"name":tool,"arguments":arguments}});
            let worker = tokio::spawn({
                let auth = auth.clone();
                async move { post(address, "/mcp", &auth, &request).await }
            });
            let prompt = timeout(Duration::from_secs(3), async {
                loop {
                    if let Some(prompt) = approvals.pending() {
                        break prompt;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            assert_eq!(prompt.operation, expected);
            match expected {
                Operation::ServiceStatus | Operation::ServiceControl => {
                    assert_eq!(prompt.service.as_deref(), Some("sshd.service"))
                }
                Operation::JournalQuery => assert_eq!(prompt.journal.as_ref().unwrap().limit, 10),
                Operation::PortListen => assert_eq!(prompt.tcp_only, Some(true)),
                Operation::SshExec => {
                    let shell = prompt.shell.as_ref().unwrap();
                    assert_eq!(shell.command, command);
                    assert_eq!(shell.intent, intent);
                }
                _ => unreachable!(),
            }
            let cancellation = approvals.claim_diagnostic(prompt.id, false).unwrap();
            assert!(approvals.claim_diagnostic(prompt.id, false).is_none());
            assert!(approvals.pending().is_none());
            assert!(approvals.respond(prompt.id, Ok(serde_json::json!({"synthetic":"approved","exit_code":7}))));
            assert!(worker.await.unwrap().contains("synthetic"));
            assert!(cancellation.is_cancelled());
        }
        let audit = service.audit();
        assert!(audit.iter().any(|entry| {
            entry.operation == Some(Operation::SshExec)
                && entry.outcome == McpAuditOutcome::ApprovedRemoteCommand
                && entry.parameter_summary.is_none()
                && entry.execution.as_ref().is_some_and(|execution| {
                    execution.command == command && execution.intent == intent
                        && execution.exit_code == Some(7)
                })
        }));
        assert!(
            audit
                .iter()
                .filter(|entry| matches!(
                    entry.operation,
                    Some(
                        Operation::ServiceStatus
                            | Operation::JournalQuery
                            | Operation::PortListen
                            | Operation::ServiceControl
                    )
                ))
                .all(|entry| entry.parameter_summary.is_none())
        );
        let serialized = serde_json::to_string(&audit).unwrap();
        assert!(!serialized.contains("rm -rf /"));
        service.stop().await;
    }

    #[tokio::test]
    async fn sftp_read_file_paginates_real_loopback_and_does_not_restore_old_scope() {
        use serde_json::json;
        let profile = TestProfile::new();
        let approvals = ApprovalChannel::default();
        approvals.set_source_ready(true);
        let service = start_with_approval(profile.0.clone(), false, Some(approvals.clone()))
            .await
            .unwrap();
        let address = service.address;
        let (auth, _) = open_session(&service).await;
        let (second_auth, _) = open_session(&service).await;
        let request = |offset, limit| {
            json!({"jsonrpc":"2.0","id":22,"method":"tools/call","params":{"name":"sftp_read_file","arguments":{
            "asset_id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","path":"/demo/notes.txt","offset":offset,"maxBytes":limit}}})
        };
        let read = |offset, limit| {
            let auth = auth.clone();
            let query = request(offset, limit);
            tokio::spawn(async move { post(address, "/mcp", &auth, &query).await })
        };
        let prompt = || async {
            timeout(Duration::from_secs(3), async {
                loop {
                    if let Some(prompt) = approvals.pending() {
                        break prompt;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap()
        };
        assert!(
            post(address, "/mcp", &auth, &request(3, 3))
                .await
                .contains("\"isError\":true")
        );
        assert!(approvals.pending().is_none());
        let first = read(0, 4);
        let first_prompt = prompt().await;
        assert!(!first.is_finished());
        let preview =
            TextPreview::new("/demo/notes.txt".into(), "/demo/notes.txt", "中文".into()).unwrap();
        assert!(approvals.respond(first_prompt.id, preview.approved_page(0, 4)));
        let initial = first.await.unwrap();
        assert!(
            initial.contains("offset=3")
                && initial.contains("\\n中\"")
                && !initial.contains("\\n中文")
        );
        assert!(
            post(address, "/mcp", &second_auth, &request(3, 3))
                .await
                .contains("\"isError\":true")
        );
        let second = read(3, 3);
        let second_prompt = prompt().await;
        assert!(!second.is_finished());
        assert!(approvals.respond(second_prompt.id, preview.approved_page(3, 3)));
        let second = second.await.unwrap();
        assert!(second.contains("EOF") && second.contains('文'));
        assert!(
            post(address, "/mcp", &auth, &request(3, 3))
                .await
                .contains("\"isError\":true")
        );
        let changed = read(0, 4);
        let changed_prompt = prompt().await;
        assert!(approvals.respond(changed_prompt.id, preview.approved_page(0, 4)));
        let _ = changed.await.unwrap();
        approvals.set_source_ready(false);
        approvals.set_source_ready(true);
        assert!(
            post(address, "/mcp", &auth, &request(3, 3))
                .await
                .contains("\"isError\":true")
        );
        let audit = service.audit();
        assert!(
            audit
                .iter()
                .filter(|entry| entry.operation == Some(Operation::SftpRead)
                    && entry.outcome == McpAuditOutcome::Refused)
                .count()
                >= 4
        );
        assert!(
            !std::fs::read_to_string(profile.0.join("mcp-secrets/audit.json"))
                .unwrap()
                .contains("notes.txt")
        );
        let pre_restart = read(0, 4);
        let restart_prompt = prompt().await;
        assert!(approvals.respond(restart_prompt.id, preview.approved_page(0, 4)));
        assert!(pre_restart.await.unwrap().contains("offset=3"));
        service.stop().await;
        let new = start_with_approval(profile.0.clone(), false, Some(approvals))
            .await
            .unwrap();
        assert!(
            post(new.address, "/mcp", &auth, &request(3, 3))
                .await
                .contains("\"isError\":true")
        );
        assert!(
            post(
                new.address,
                "/mcp",
                &auth,
                &json!({"jsonrpc":"2.0","id":23,"method":"tools/list"})
            )
            .await
            .contains("sftp_read_file")
        );
        new.stop().await;
    }

    #[tokio::test]
    async fn scoped_mcp_file_transfer_waits_for_a_terminal_queue_receipt_and_preserves_audit_privacy()
     {
        use std::time::Instant;
        use transfers::State;
        let profile = TestProfile::new();
        let approvals = ApprovalChannel::default();
        approvals.set_source_ready(true);
        let service = start_with_approval(profile.0.clone(), false, Some(approvals.clone()))
            .await
            .unwrap();
        let (auth, _) = open_session(&service).await;
        let address = service.address;
        let asset = "1234567890abcdef1234567890abcdef";
        let id = "abcdef1234567890abcdef1234567890";
        let local = "C:\\synthetic\\sample.txt";
        let remote = "/demo/sample.txt";
        let intent = "synthetic human review marker";
        let call = serde_json::json!({"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"sftp_upload","arguments":{
            "asset_id":asset,"transfer_id":id,"local_path":local,"remote_path":remote,"intent":intent
        }}});
        assert!(
            post(address, "/mcp", &auth, &call)
                .await
                .contains("\"isError\":true")
        );
        assert!(approvals.pending().is_none());
        let arm = || {
            approvals.transfer_jobs().arm(
                Operation::SftpUpload,
                asset.into(),
                local.into(),
                remote.into(),
                Instant::now() + Duration::from_secs(40),
            )
        };
        assert!(arm());
        let mut tampered = call.clone();
        tampered["params"]["arguments"]["remote_path"] = serde_json::json!("/demo/other.txt");
        assert!(
            post(address, "/mcp", &auth, &tampered)
                .await
                .contains("\"isError\":true")
        );
        assert!(approvals.pending().is_none());
        let worker = tokio::spawn({
            let auth = auth.clone();
            let call = call.clone();
            async move { post(address, "/mcp", &auth, &call).await }
        });
        let prompt = timeout(Duration::from_secs(3), async {
            loop {
                if let Some(prompt) = approvals.pending() {
                    break prompt;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(prompt.operation, Operation::SftpUpload);
        let job = approvals.transfer_jobs().get(id, asset).unwrap();
        assert!(!job.start());
        assert!(approvals.respond(prompt.id, Ok(serde_json::Value::Null)));
        assert!(job.wait_grant().await && job.start());
        assert!(!worker.is_finished());
        let status = |name| serde_json::json!({"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"name":name,"arguments":{"asset_id":asset,"transfer_id":id}}});
        assert!(
            post(address, "/mcp", &auth, &status("sftp_transfer_status"))
                .await
                .contains("running")
        );
        job.finish(State::Complete {
            bytes: 7,
            sha256: "a".repeat(64),
        });
        let result = worker.await.unwrap();
        assert!(result.contains("completed") && !result.contains("\"isError\":true"));
        for raw in ["synthetic", "sample.txt", intent] {
            assert!(!result.contains(raw));
        }
        assert!(
            post(address, "/mcp", &auth, &call)
                .await
                .contains("\"isError\":true")
        );
        timeout(Duration::from_secs(3), async {
            while !service
                .audit()
                .iter()
                .any(|event| event.outcome == McpAuditOutcome::TransferCompleted)
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let audit = std::fs::read_to_string(profile.0.join("mcp-secrets/audit.json")).unwrap();
        assert!(audit.contains("approved_transfer") && audit.contains("transfer_completed"));
        for raw in ["synthetic", "sample.txt", intent, id] {
            assert!(!audit.contains(raw));
        }
        service.stop().await;
    }

    #[tokio::test]
    async fn audit_clear_checks_the_exact_reviewed_history_and_preserves_external_changes() {
        let profile = TestProfile::new();
        let service = start(profile.0.clone(), false).await.unwrap();
        service.audit.record(McpAuditOutcome::StatusRead);
        let reviewed = service.audit();
        service.audit.record(McpAuditOutcome::Refused);
        assert!(service.audit.clear_confirmed(&reviewed).is_err());
        let reviewed = service.audit();
        assert_eq!(reviewed.len(), 2);
        service.audit.clear_confirmed(&reviewed).unwrap();
        assert!(service.audit().is_empty());
        service.audit.record(McpAuditOutcome::StatusRead);
        let reviewed = service.audit();
        let path = profile.0.join("mcp-secrets/audit.json");
        let mut reformatted = std::fs::read(&path).unwrap();
        reformatted.push(b'\n');
        std::fs::write(&path, &reformatted).unwrap();
        assert!(service.audit.clear_confirmed(&reviewed).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), reformatted);
        std::fs::write(&path, b"invalid external change").unwrap();
        assert!(service.audit.clear_confirmed(&reviewed).is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"invalid external change");
        service.stop().await;
    }
}

#[derive(Clone)]
struct StatusProtocol {
    #[cfg(feature = "desktop")]
    agent: Option<Arc<agent::Runtime>>,
    audit: Arc<Audit>,
    approvals: Option<ApprovalChannel>,
    stop: CancellationToken,
    page_flight: Arc<tokio::sync::Mutex<()>>,
}

const RESOURCES: [(&str, &str, Operation); 4] = [
    ("myshelltool://assets", "assets", Operation::ListAssets),
    (
        "myshelltool://sessions",
        "sessions",
        Operation::SessionsResource,
    ),
    (
        "myshelltool://known-hosts",
        "known-hosts",
        Operation::HostKeyResource,
    ),
    (
        "myshelltool://mcp/scope",
        "mcp-scope",
        Operation::ScopeResource,
    ),
];

impl StatusProtocol {
    fn sharing_available(&self) -> bool {
        #[cfg(feature = "desktop")]
        if self.agent.as_ref().is_some_and(|agent| !agent.available()) {
            return false;
        }
        self.approvals.is_some()
    }
    fn ingress_scope(context: &RequestContext<RoleServer>) -> Result<ScopeStamp, &'static str> {
        context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|parts| parts.extensions.get::<ScopeStamp>())
            .copied()
            .ok_or(scope::DENIED)
    }

    async fn approved_text_page(
        &self,
        args: Option<serde_json::Map<String, serde_json::Value>>,
        context: &RequestContext<RoleServer>,
    ) -> Result<serde_json::Value, &'static str> {
        let operation = Operation::SftpRead;
        let result = async {
            let _flight = self
                .page_flight
                .try_lock()
                .map_err(|_| "已有文本页面正在等待确认。")?;
            let approvals = self
                .approvals
                .as_ref()
                .ok_or("当前本机 MCP 服务未启用共享。")?;
            if self.audit.issue().is_some() {
                return Err("审计不可用，未共享数据。");
            }
            let parts = context
                .extensions
                .get::<axum::http::request::Parts>()
                .ok_or("无法核实 MCP HTTP 会话。")?;
            let read_header = |name| {
                let values = parts.headers.get_all(name);
                let mut values = values.iter();
                let value = values.next()?.to_str().ok()?;
                values.next().is_none().then_some(value)
            };
            let version = context
                .protocol_version()
                .ok_or("无法核实 MCP 协议版本。")?
                .to_string();
            let session = pages::SessionKey::new(
                read_header("host").unwrap_or_default(),
                read_header("mcp-session-id").unwrap_or_default(),
                &version,
            )
            .ok_or("无法核实 MCP HTTP 会话。")?;
            let mut prompt = ApprovalPrompt::parse(operation, args.unwrap_or_default())?;
            let stamp = Self::ingress_scope(context)?;
            let approved = tokio::select! { biased;
                _ = self.stop.cancelled() => Err("本机 MCP 服务已停止。"),
                _ = context.ct.cancelled() => Err("本次请求已取消。"),
                result = approvals.request_parsed(&mut prompt, Some(session), Some(stamp), None) => result,
            }?;
            if self.stop.is_cancelled() || context.ct.is_cancelled() {
                return Err("本次请求已取消。");
            }
            approvals.finalize_text_page(approved, session, prompt.offset, prompt.max_bytes, || {
                self.audit
                    .record_operation(McpAuditOutcome::ApprovedRead, Some(operation))
            })
        }
        .await;
        if result.is_err() {
            self.audit
                .record_operation(McpAuditOutcome::Refused, Some(operation));
        }
        result
    }
    async fn editor_write(
        &self,
        args: serde_json::Map<String, serde_json::Value>,
        context: &RequestContext<RoleServer>,
    ) -> Result<String, &'static str> {
        use editor_write::State;
        let approvals = self.approvals.as_ref().ok_or("未启用原生编辑器授权。")?;
        if self.audit.issue().is_some() {
            return Err("审计不可用，未接收文件建议。");
        }
        let asset = transfer_asset(&args)?;
        let ingress = Self::ingress_scope(context)?;
        let (stamp, job) = approvals.scoped(Some(&asset), false, Some(ingress), |stamp| {
            approvals
                .editor_writes()
                .submit_guarded(args, Some(approvals.job_guard(asset.clone(), false, stamp)))
                .map(|job| (stamp, job))
        })?;
        let result = tokio::select! { biased;
            state = job.wait() => state,
            _ = self.stop.cancelled() => { job.transition(State::Stale); job.state() },
            _ = context.ct.cancelled() => { job.transition(State::Stale); job.state() },
        };
        self.audit.record_operation(
            if matches!(result, State::Saved(_)) {
                McpAuditOutcome::EditorSaved
            } else {
                McpAuditOutcome::EditorNotConfirmed
            },
            None,
        );
        match result {
            State::Saved(bytes) => approvals.scoped(Some(&asset), false, Some(stamp), |_| {
                Ok(format!(
                    "已由用户在普通编辑器保存原文件（写入 {bytes} 字节）。"
                ))
            }),
            State::DraftOnly | State::DraftNotSaved => {
                Err("建议已应用到未保存草稿，授权已经失效。未确认相同内容写入。")
            }
            State::Stale => Err("建议已过期、被撤销或文档已改变。未确认写入。"),
            State::Refused => Err("建议被拒绝。未写入。"),
            State::Failed => Err("普通编辑器保存失败。未确认写入。"),
            State::Unconfirmed => Err("保存结果无法核对，请在原生编辑器核实。"),
            State::Waiting => Err("尚未完成用户审阅。未写入。"),
        }
    }
    async fn request_file_transfer(
        &self,
        operation: Operation,
        mut args: serde_json::Map<String, serde_json::Value>,
        context: &RequestContext<RoleServer>,
    ) -> Result<serde_json::Value, &'static str> {
        use transfers::State;
        let approvals = self
            .approvals
            .as_ref()
            .ok_or("当前服务未启用本机文件传输。")?;
        if self.audit.issue().is_some() {
            return Err("审计不可用，未开始文件传输。");
        }
        let asset = transfer_asset(&args)?;
        if !args.contains_key("transfer_id") {
            args.insert(
                "transfer_id".into(),
                serde_json::json!(format!("{:032x}", rand::random::<u128>())),
            );
        }
        let request = transfers::Request::parse(&mut args.clone())?;
        let ingress = Self::ingress_scope(context)?;
        let (stamp, job) = approvals.scoped(Some(&asset), true, Some(ingress), |stamp| {
            approvals
                .transfer_jobs()
                .create_scoped(
                    operation,
                    request,
                    asset.clone(),
                    stamp,
                    approvals.job_guard(asset.clone(), true, stamp),
                )
                .map(|job| (stamp, job))
        })?;
        let approved = tokio::select! { biased;
            _ = self.stop.cancelled() => Err("本机 MCP 服务已停止。"),
            _ = context.ct.cancelled() => Err("本次传输请求已取消。"),
            _ = job.cancel.cancelled() => Err("本次传输请求已撤销。"),
            decision = approvals.request_scoped(operation, Some(args), Some(stamp)) => decision,
        };
        let approved = approved.and_then(|decision| {
            if self.stop.is_cancelled() || context.ct.is_cancelled() {
                return Err("本次传输请求已取消。");
            }
            approvals.finalize(decision, || {
                self.audit
                    .record_operation(McpAuditOutcome::ApprovedTransfer, Some(operation))
            })
        });
        if let Err(error) = approved {
            job.stop();
            self.audit
                .record_operation(McpAuditOutcome::Refused, Some(operation));
            return Err(error);
        }
        if self.stop.is_cancelled()
            || context.ct.is_cancelled()
            || approvals
                .scoped(Some(&asset), true, Some(stamp), |_| {
                    job.grant().then_some(()).ok_or(scope::DENIED)
                })
                .is_err()
        {
            job.stop();
            return Err("本次传输批准已撤销，未启动。");
        }
        let audit = self.audit.clone();
        let audit_job = job.clone();
        tokio::spawn(async move {
            let outcome = match audit_job.wait_done().await {
                State::Complete { .. } => McpAuditOutcome::TransferCompleted,
                State::Cancelled => McpAuditOutcome::TransferCancelled,
                State::Unconfirmed => McpAuditOutcome::TransferUnconfirmed,
                _ => McpAuditOutcome::TransferFailed,
            };
            audit.record_operation(outcome, Some(operation));
        });
        let state = tokio::select! { biased;
            state = job.wait_done() => state,
            _ = self.stop.cancelled() => { job.stop(); return Err("MCP 服务已停止，请在文件队列核对结果。"); },
            _ = context.ct.cancelled() => { job.stop(); return Err("已请求取消，请以文件队列中的终态为准。"); },
            _ = tokio::time::sleep(std::time::Duration::from_secs(150)) => { job.stop(); return Err("未收到传输终态。请在文件队列核对后再操作。"); },
        };
        approvals.scoped(Some(&asset), true, Some(stamp), |_| Ok(state.json(&job.id)))
    }

    fn file_transfer_status(
        &self,
        name: &str,
        args: serde_json::Map<String, serde_json::Value>,
        context: &RequestContext<RoleServer>,
    ) -> Result<serde_json::Value, &'static str> {
        let asset = transfer_asset(&args)?;
        let id = args
            .get("transfer_id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| approval::valid_asset_id(id))
            .ok_or("需要一个有效的传输编号。")?;
        if args.len() != 2 {
            return Err("只接受 asset_id 和 transfer_id。");
        }
        let channel = self.approvals.as_ref().ok_or(scope::DENIED)?;
        channel.scoped(
            Some(&asset),
            true,
            Some(Self::ingress_scope(context)?),
            |stamp| {
                let job = channel
                    .transfer_jobs()
                    .get(id, &asset)
                    .filter(|job| job.matches_scope(stamp))
                    .ok_or("当前范围没有可核对的这项传输。")?;
                if name == "sftp_transfer_cancel" {
                    job.stop();
                }
                let mut result = job.state().json(id);
                if name == "sftp_transfer_cancel" && !job.state().terminal() {
                    result["cancellation_requested"] = serde_json::Value::Bool(true);
                }
                Ok(result)
            },
        )
    }

    async fn approved(
        &self,
        operation: Operation,
        args: Option<serde_json::Map<String, serde_json::Value>>,
        context: &RequestContext<RoleServer>,
    ) -> Result<serde_json::Value, &'static str> {
        let parameter_summary = (operation == Operation::ProcessList)
            .then(|| args.as_ref().and_then(process_list_audit_summary))
            .flatten();
        let Some(approvals) = &self.approvals else {
            if operation == Operation::SshExec {
                self.audit.record_operation(McpAuditOutcome::Refused, Some(operation));
            }
            return Err("当前本机 MCP 服务未启用共享。");
        };
        if self.audit.issue().is_some() {
            return Err("审计不可用，未共享数据。");
        }
        let stamp = Self::ingress_scope(context)?;
        let execution = match (operation, args.as_ref()) {
            (Operation::SshExec | Operation::ServiceControl | Operation::ServiceStatus, Some(args)) => {
                approval::ApprovalPrompt::parse(operation, args.clone()).ok().and_then(|prompt| {
                    if let Some(shell) = prompt.shell {
                        let command = if shell.sudo {
                            format!("sudo {}", shell.program().join(" "))
                        } else {
                            shell.command
                        };
                        return Some(McpAuditExecution::new(&shell.intent, &command));
                    }
                    let unit = prompt.service?;
                    let command = if let Some(action) = prompt.service_action {
                        format!("systemctl {} -- {unit}", action.as_str())
                    } else {
                        format!("systemctl show -- {unit}")
                    };
                    Some(McpAuditExecution::new(operation.label(), &command))
                })
            }
            _ => None,
        };
        let remote_approval = matches!(operation, Operation::ServiceControl | Operation::SshExec)
            .then(approval::RemoteApproval::default);
        let result = tokio::select! {
            biased;
            _ = self.stop.cancelled() => Err("本机 MCP 服务已停止。"),
            _ = context.ct.cancelled() => Err("本次请求已取消。"),
            result = approvals.request_tracked(operation, args, Some(stamp), remote_approval.as_ref()) => result,
        };
        let claimed = remote_approval
            .as_ref()
            .is_some_and(|approval| approvals.remote_was_claimed(approval));
        let using_sudo = claimed && operation == Operation::ServiceControl;
        let result = result.and_then(|approval| {
            if self.stop.is_cancelled() || context.ct.is_cancelled() {
                return Err("本次请求已取消。");
            }
            let mut execution = execution.clone();
            if let Some(execution) = &mut execution {
                execution.exit_code = approval.value.get("exit_code").and_then(serde_json::Value::as_i64);
            }
            approvals.finalize(approval, || {
                let outcome = match operation {
                    Operation::ServiceControl => McpAuditOutcome::ApprovedServiceMutation,
                    Operation::SshExec => McpAuditOutcome::ApprovedRemoteCommand,
                    _ => McpAuditOutcome::ApprovedRead,
                };
                self.audit.record_operation_with_summary(
                    outcome,
                    Some(operation),
                    if using_sudo {
                        Some(audit::SUDO_CONFIRMED.to_owned())
                    } else {
                        parameter_summary.clone()
                    },
                    execution,
                )
            })
        });
        if result.is_err() {
            let (outcome, summary) = if using_sudo {
                (
                    McpAuditOutcome::ApprovedServiceMutation,
                    Some(audit::SUDO_UNCONFIRMED.to_owned()),
                )
            } else if claimed && operation == Operation::SshExec {
                (
                    McpAuditOutcome::ApprovedRemoteCommand,
                    Some(audit::COMMAND_UNCONFIRMED.to_owned()),
                )
            } else {
                (McpAuditOutcome::Refused, parameter_summary)
            };
            self.audit
                .record_operation_with_summary(
                    outcome,
                    Some(operation),
                    summary,
                    if claimed { execution } else { None },
                );
            if claimed && operation == Operation::SshExec {
                return Err("命令已获批准，但未取得可核实的结果。请核对远端状态后再决定是否重试。");
            }
        }
        result
    }
}

fn process_list_audit_summary(args: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    let sort = match args.get("sortBy").and_then(serde_json::Value::as_str) {
        Some("cpu") => "cpu",
        Some("mem") | None => "mem",
        Some(_) => return None,
    };
    let limit = match args.get("limit") {
        None => 20,
        Some(value) => {
            let limit = value.as_u64()?;
            if !(1..=200).contains(&limit) {
                return None;
            }
            limit
        }
    };
    // Persist only the fixed enum and bounded count. Avoid asset IDs, commands,
    // process names, output, and arbitrary caller-supplied strings.
    Some(format!("sort={sort},limit={limit}"))
}

fn transfer_asset(
    args: &serde_json::Map<String, serde_json::Value>,
) -> Result<String, &'static str> {
    args.get("asset_id")
        .and_then(serde_json::Value::as_str)
        .filter(|id| approval::valid_asset_id(id))
        .map(str::to_owned)
        .ok_or("请使用本次 GUI 共享范围的资产编号。")
}

impl ServerHandler for StatusProtocol {
    fn get_info(&self) -> ServerConfig {
        let capabilities = if self.approvals.is_some() {
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_prompts()
                .build()
        } else {
            ServerCapabilities::builder().enable_tools().build()
        };
        InitializeResult::new(capabilities).with_server_info(Implementation::new(
            "myshelltool-desktop",
            env!("CARGO_PKG_VERSION"),
        ))
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let schema: JsonObject = serde_json::from_value(
            serde_json::json!({"type":"object","properties":{},"additionalProperties":false}),
        )
        .map_err(|_| ErrorData::internal_error("无法生成工具说明。", None))?;
        let mut tools = vec![Tool::new(
            STATUS_TOOL,
            "查看原生 MCP 服务自身的只读状态。",
            Arc::new(schema),
        )];
        if self.approvals.is_some() {
            let editor_schema = serde_json::from_value(serde_json::json!({"type":"object","properties":{
                "asset_id":{"type":"string"},"path":{"type":"string"},"content":{"type":"string","maxLength":32768},"intent":{"type":"string","maxLength":512}
            },"required":["asset_id","path","content","intent"],"additionalProperties":false})).map_err(|_| ErrorData::internal_error("无法生成编辑器建议说明。",None))?;
            tools.push(Tool::new("sftp_write_file", "为原生编辑器中已主动授权的单个普通文本提出建议。只在用户应用草稿并另行在原编辑器确认同内容保存后报告成功。", Arc::new(editor_schema)));
            for operation in Operation::ALL
                .into_iter()
                .chain([Operation::SftpUpload, Operation::SftpDownload])
            {
                let schema: JsonObject = serde_json::from_value(operation.schema())
                    .map_err(|_| ErrorData::internal_error("无法生成工具说明。", None))?;
                let mut description =
                    format!("{}。按本机授权范围执行，需要确认时会自动提示。", operation.label());
                if operation == Operation::SshExec {
                    description.push_str("使用 list_assets 返回的 id，可按需连接。sudo=true 按资产策略执行，禁止索要或传递密码，失败或超时请勿自动重试。");
                }
                if operation == Operation::ServiceControl {
                    description.push_str("用户可在本机为本次操作选择 sudo。请勿索要或传递密码。");
                }
                tools.push(Tool::new(operation.name(), description, Arc::new(schema)));
            }
            for (name, label) in [
                ("sftp_transfer_status", "查询指定 GUI 传输状态"),
                ("sftp_transfer_cancel", "请求取消指定 GUI 传输"),
            ] {
                let schema: JsonObject = serde_json::from_value(serde_json::json!({"type":"object","properties":{
                    "asset_id":{"type":"string"},"transfer_id":{"type":"string","pattern":"^[0-9a-f]{32}$"}
                },"required":["asset_id","transfer_id"],"additionalProperties":false})).map_err(|_| ErrorData::internal_error("无法生成传输状态说明。", None))?;
                tools.push(Tool::new(name, label, Arc::new(schema)));
            }
        }
        #[cfg(feature = "desktop")]
        if let Some(agent) = &self.agent {
            agent.update_tools(&mut tools)?;
        }
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        let resources = if self.sharing_available() {
            RESOURCES
                .into_iter()
                .map(|(uri, name, _)| Resource::new(uri, name))
                .collect()
        } else {
            Vec::new()
        };
        Ok(ListResourcesResult::with_all_items(resources))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let (uri, _, operation) = RESOURCES
            .into_iter()
            .find(|(uri, _, _)| *uri == request.uri)
            .ok_or_else(|| ErrorData::invalid_params("当前 MCP 不提供此资源。", None))?;
        #[cfg(feature = "desktop")]
        if let Some(agent) = &self.agent {
            agent.check_policy(&context)?;
            if operation == Operation::ScopeResource
                && let Some(value) = agent.scope_info(&context)?
            {
                return Ok(ReadResourceResult::new(vec![ResourceContents::text(
                    value.to_string(),
                    uri,
                )])
                .into());
            }
        }
        let value = self
            .approved(operation, None, &context)
            .await
            .map_err(|message| ErrorData::invalid_request(message, None))?;
        #[cfg(feature = "desktop")]
        if let Some(agent) = &self.agent {
            agent.check_policy(&context)?;
        }
        Ok(ReadResourceResult::new(vec![ResourceContents::text(value.to_string(), uri)]).into())
    }

    async fn list_prompts(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        let list = if self.sharing_available() {
            prompts::list()
        } else {
            Vec::new()
        };
        Ok(ListPromptsResult::with_all_items(list))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        let (operation, id) =
            prompts::params(request).map_err(|message| ErrorData::invalid_params(message, None))?;
        #[cfg(feature = "desktop")]
        if let Some(agent) = &self.agent {
            agent.check_policy(&context)?;
        }
        self.approved(operation, Some(prompts::approval_args(&id)), &context)
            .await
            .map_err(|message| ErrorData::invalid_request(message, None))?;
        #[cfg(feature = "desktop")]
        if let Some(agent) = &self.agent {
            agent.check_policy(&context)?;
        }
        Ok(prompts::result(operation, &id).into())
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        #[cfg(feature = "desktop")]
        if let Some(agent) = &self.agent
            && let Some(reply) = agent.dispatch(&request, &context).await
        {
            return Ok(reply);
        }
        if request.name == "sftp_read_file" {
            return Ok(
                match self.approved_text_page(request.arguments, &context).await {
                    Ok(serde_json::Value::String(text)) => {
                        CallToolResult::success(vec![ContentBlock::text(text)]).into()
                    }
                    Err(message) => CallToolResult::error(vec![ContentBlock::text(message)]).into(),
                    _ => CallToolResult::error(vec![ContentBlock::text("无法核实本次文本页面。")])
                        .into(),
                },
            );
        }
        if request.name == "sftp_write_file" {
            return Ok(transfer_tool_result(
                self.editor_write(request.arguments.unwrap_or_default(), &context)
                    .await
                    .map(serde_json::Value::String),
                false,
            ));
        }
        if request.name.as_ref() == "process_list" {
            let response = self
                .approved(Operation::ProcessList, request.arguments, &context)
                .await;
            return Ok(match response {
                Ok(value) => CallToolResult::success(vec![ContentBlock::text(value.to_string())]),
                Err(message) => CallToolResult::error(vec![ContentBlock::text(message)]),
            }
            .into());
        }
        let transfer = match request.name.as_ref() {
            "sftp_upload" => Some(Operation::SftpUpload),
            "sftp_download" => Some(Operation::SftpDownload),
            _ => None,
        };
        if let Some(operation) = transfer {
            let reply = self
                .request_file_transfer(operation, request.arguments.unwrap_or_default(), &context)
                .await;
            return Ok(transfer_tool_result(reply, true));
        }
        if matches!(
            request.name.as_ref(),
            "sftp_transfer_status" | "sftp_transfer_cancel"
        ) {
            let reply = self.file_transfer_status(
                &request.name,
                request.arguments.unwrap_or_default(),
                &context,
            );
            return Ok(transfer_tool_result(reply, false));
        }
        if request.name == STATUS_TOOL
            && request
                .arguments
                .as_ref()
                .is_none_or(|args| args.is_empty())
        {
            self.audit.record(McpAuditOutcome::StatusRead);
            let (scope, file_transfer) = if self.approvals.is_some() {
                ("gui-approved", "explicit-gui-selection-and-single-approval")
            } else {
                ("local-status-only", "unavailable")
            };
            return Ok(CallToolResult::success(vec![ContentBlock::text(
                serde_json::json!({"running":true,"scope":scope,"fileTransfer":file_transfer})
                    .to_string(),
            )])
            .into());
        }
        let operation = Operation::ALL
            .into_iter()
            .find(|op| op.name() == request.name);
        let response = match operation {
            Some(operation) => self.approved(operation, request.arguments, &context).await,
            None => {
                self.audit.record(McpAuditOutcome::Refused);
                Err("该工具不可用。未执行任何操作。")
            }
        };
        match response {
            Ok(value) if operation == Some(Operation::SftpList) => {
                let entries = value
                    .get("entries")
                    .filter(|entries| entries.is_array())
                    .ok_or_else(|| ErrorData::internal_error("无法核实目录快照。", None))?;
                let truncated = value["snapshot"]["truncated"].as_bool().unwrap_or(true);
                let mut blocks = vec![ContentBlock::text(entries.to_string())];
                if truncated {
                    blocks.push(ContentBlock::text(
                        "结果受目录快照或返回条数限制，可能仍有可共享条目。未递归。",
                    ));
                } else if value["snapshot"]["someEntriesOmitted"].as_bool() == Some(true) {
                    blocks.push(ContentBlock::text(
                        "已按共享规则略去不适合公开的条目。未递归。",
                    ));
                }
                let mut result = CallToolResult::success(blocks);
                result.structured_content = Some(value);
                Ok(result.into())
            }
            Ok(value) if operation == Some(Operation::SshExec) => {
                let mut result = CallToolResult::success(vec![ContentBlock::text(value.to_string())]);
                result.structured_content = Some(value);
                Ok(result.into())
            }
            Ok(value) => {
                let text = value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned);
                Ok(CallToolResult::success(vec![ContentBlock::text(text)]).into())
            }
            Err(message) => {
                let mut result = CallToolResult::success(vec![ContentBlock::text(message)]);
                result.is_error = Some(true);
                Ok(result.into())
            }
        }
    }
}

fn transfer_tool_result(
    reply: Result<serde_json::Value, &'static str>,
    requires_completion: bool,
) -> CallToolResponse {
    let (message, failed) = match reply {
        Ok(value) => (
            value.to_string(),
            requires_completion && value["status"] != "completed",
        ),
        Err(message) => (message.to_owned(), true),
    };
    let mut result = CallToolResult::success(vec![ContentBlock::text(message)]);
    if failed {
        result.is_error = Some(true);
    }
    result.into()
}

fn open_profile(
    profile: &Path,
    rotate: bool,
) -> Result<(Zeroizing<String>, File, PathBuf, u16), String> {
    if !profile.is_absolute() {
        return Err("MCP 配置需要独立的本机绝对目录。".into());
    }
    let directory = profile.join("mcp-secrets");
    verify_directory(&directory)?;
    std::fs::create_dir_all(&directory).map_err(|_| "无法创建原生 MCP 配置目录。")?;
    verify_directory(&directory)?;
    let lock = directory.join("mcp.lock");
    let service_lock_existed = verify_entry(&lock, false)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock)
        .map_err(|_| "无法打开原生 MCP 配置锁。")?;
    lock.try_lock()
        .map_err(|_| "此配置已有原生 MCP 服务正在运行。")?;
    #[cfg(feature = "desktop")]
    let _ = policy::PolicyStore::for_profile(profile).initialize(service_lock_existed);
    #[cfg(not(feature = "desktop"))]
    let _ = service_lock_existed;
    let port = match read_bounded(&directory.join(PORT_FILE), 8)? {
        None => 0,
        Some(bytes) => std::str::from_utf8(&bytes)
            .ok()
            .and_then(|text| text.parse::<u16>().ok())
            .filter(|port| *port != 0)
            .ok_or("MCP 回环端口配置损坏，原始文件已保留。")?,
    };
    let path = directory.join(format!("{TOKEN_ID}.cred"));
    let existing = read_dpapi_credential(&path, 16 * 1024)
        .map_err(|_| "无法读取原生 MCP 凭据，原始文件已保留。")?;
    if let Some(decoded) = &existing
        && (decoded.len() != TOKEN_ENCODED_LENGTH
            || !decoded
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')))
    {
        return Err("MCP 凭据格式无效，原始文件已保留。".into());
    }
    if !rotate && let Some(token) = existing {
        return Ok((token, lock, directory, port));
    }
    let mut bytes = Zeroizing::new([0u8; 32]);
    OsRng
        .try_fill_bytes(&mut *bytes)
        .map_err(|_| "无法生成 MCP 认证凭据。")?;
    let token = Zeroizing::new(base64url_nopad(bytes.as_ref()));
    if rotate {
        StoredSessions::reset(&directory.join(SESSION_FILE))?;
    }
    SecretStore::new(&directory, Box::new(DpapiCodec))
        .save(TOKEN_ID, &token)
        .map_err(|_| "无法保护 MCP 认证凭据。")?;
    Ok((token, lock, directory, port))
}
