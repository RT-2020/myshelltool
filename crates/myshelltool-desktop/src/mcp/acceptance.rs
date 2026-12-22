//! A Debug-only client for the app's own isolated Windows SSH fixture.

use std::{
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::Path,
    time::Duration,
};

use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::{
    ApprovalChannel, McpInstance, OsRng, RngCore, ServiceStorage, TcpListener, base64url_nopad,
    probe::exchange, serve_listener,
};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(4);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(38);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FixtureRequest {
    KnownHosts {
        fingerprint: String,
    },
    ProcessList {
        asset_id: String,
    },
    ServiceStatus {
        asset_id: String,
    },
    ServiceControl {
        asset_id: String,
    },
    JournalQuery {
        asset_id: String,
    },
    PortListen {
        asset_id: String,
    },
    SftpRecycle {
        asset_id: String,
        path: String,
        snapshot_generation: u64,
    },
}

impl FixtureRequest {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::KnownHosts { .. } => "合成指纹",
            Self::ProcessList { .. } => "进程列表",
            Self::ServiceStatus { .. } => "服务状态",
            Self::ServiceControl { .. } => "服务控制",
            Self::JournalQuery { .. } => "日志查询",
            Self::PortListen { .. } => "监听端口",
            Self::SftpRecycle { .. } => "回收文件",
        }
    }

    fn rpc_body(&self) -> Value {
        match self {
            Self::KnownHosts { .. } => json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "resources/read",
                "params": {"uri": "myshelltool://known-hosts"}
            }),
            Self::ProcessList { asset_id } => json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "process_list",
                    "arguments": {"asset_id": asset_id, "sortBy": "cpu", "limit": 2}
                }
            }),
            Self::ServiceStatus { asset_id } => json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "service_status",
                    "arguments": {"asset_id": asset_id, "service": "sample.service"}
                }
            }),
            Self::ServiceControl { asset_id } => json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "service_control",
                    "arguments": {"asset_id": asset_id, "service": "sample.service", "action": "restart"}
                }
            }),
            Self::JournalQuery { asset_id } => json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "journal_query",
                    "arguments": {"asset_id": asset_id, "unit": "sample.service", "grep": "fixture", "limit": 5}
                }
            }),
            Self::PortListen { asset_id } => json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "port_listen",
                    "arguments": {"asset_id": asset_id, "tcpOnly": true}
                }
            }),
            Self::SftpRecycle {
                asset_id,
                path,
                snapshot_generation,
            } => json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "sftp_recycle",
                    "arguments": {
                        "asset_id": asset_id,
                        "path": path,
                        "snapshot_generation": snapshot_generation
                    }
                }
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FixtureReply {
    Approved,
    Denied,
    Expired,
    Revoked,
    Failed,
}

pub(crate) fn is_fixture_profile(path: &Path) -> bool {
    let root = std::env::temp_dir().join("myshelltool-native-tests");
    path.is_absolute()
        && path.parent() == Some(root.as_path())
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("profile-mcp-acceptance-"))
            .is_some_and(|suffix| {
                suffix.len() == 32
                    && suffix
                        .bytes()
                        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            })
}

pub(crate) async fn start_fixture_service(
    profile: &Path,
    approvals: ApprovalChannel,
) -> Result<McpInstance, String> {
    if !is_fixture_profile(profile) {
        return Err("MCP 验收需要随机命名的独立窗口配置。".into());
    }
    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|_| "无法绑定验收回环端口。")?;
    let Ok(SocketAddr::V4(address)) = listener.local_addr() else {
        return Err("无法核对验收回环地址。".into());
    };
    let mut bytes = Zeroizing::new([0u8; 32]);
    OsRng
        .try_fill_bytes(&mut *bytes)
        .map_err(|_| "无法生成独立验收凭据。")?;
    Ok(serve_listener(
        listener,
        address,
        Zeroizing::new(base64url_nopad(bytes.as_ref())),
        Some(approvals),
        ServiceStorage::Acceptance,
    ))
}

impl McpInstance {
    pub(crate) fn fixture_request(
        &self,
        spec: FixtureRequest,
    ) -> impl Future<Output = FixtureReply> + Send + 'static + use<> {
        let eligible = self.acceptance && self.address.ip().is_loopback();
        let address = self.address;
        let token = self.token.clone();
        let stop = self.stop.clone();
        async move {
            if !eligible {
                return FixtureReply::Failed;
            }
            tokio::select! {
                biased;
                _ = stop.cancelled() => FixtureReply::Revoked,
                result = request(address, &token, &spec) => result.unwrap_or(FixtureReply::Failed),
            }
        }
    }
}

async fn request(address: SocketAddrV4, token: &str, spec: &FixtureRequest) -> Option<FixtureReply> {
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{
            "name":"native-fixture-client","version":"1"
        }
    }});
    let header = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
        let bearer = Zeroizing::new(format!("Authorization: Bearer {token}\r\n"));
        let reply = post(address, &bearer, init).await?;
        let (header, _) = reply.split_once("\r\n\r\n")?;
        let message = rpc_message(&reply, 1)?;
        if !header.starts_with("HTTP/1.1 200 ")
            || message["result"]["serverInfo"]["name"] != "myshelltool-desktop"
            || message["result"]["protocolVersion"] != "2025-11-25"
        {
            return None;
        }
        let session = header
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(key, _)| key.eq_ignore_ascii_case("mcp-session-id"))?
            .1
            .trim();
        if session.len() != 36
            || !session
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
        {
            return None;
        }
        let session = Zeroizing::new(session.to_owned());
        let headers = Zeroizing::new(format!(
            "{bearer}Mcp-Session-Id: {session}\r\nMcp-Protocol-Version: 2025-11-25\r\n",
            bearer = bearer.as_str(),
            session = session.as_str()
        ));
        let reply = post(
            address,
            &headers,
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        )
        .await?;
        reply.starts_with("HTTP/1.1 202 ").then_some(headers)
    })
    .await
    .ok()??;
    let body = spec.rpc_body();
    let response = tokio::time::timeout(RESPONSE_TIMEOUT, post(address, &header, body)).await;
    let close = Zeroizing::new(format!(
        "DELETE /mcp HTTP/1.1\r\nHost: {address}\r\n{header}Connection: close\r\n\r\n",
        header = header.as_str()
    ));
    let _ = tokio::time::timeout(HANDSHAKE_TIMEOUT, exchange(address, &close)).await;
    let response = response.ok()??;
    let message = rpc_message(&response, 2)?;
    Some(classify_response(spec, &message))
}

fn classify_error_text(text: &str) -> FixtureReply {
    match text {
        "用户拒绝本机数据共享。"
        | "用户拒绝本次远程进程诊断。"
        | "用户拒绝本次远程操作。"
        | "用户拒绝本次远程回收操作。" => FixtureReply::Denied,
        "未在规定时间内取得本机审批。" => FixtureReply::Expired,
        "本机审批已取消。"
        | "本机共享范围已撤销。"
        | "本机未选择可共享的 SSH 会话。"
        | "MCP 请求已取消。"
        | "当前会话或共享范围已变化，未返回查询结果。"
        | "当前会话或共享范围已变化，未返回进程诊断结果。"
        | "当前会话许可已失效。"
        | "当前会话或目录许可已失效。" => FixtureReply::Revoked,
        _ => FixtureReply::Failed,
    }
}

fn classify_response(spec: &FixtureRequest, message: &Value) -> FixtureReply {
    if message.get("result").is_some() == message.get("error").is_some() {
        return FixtureReply::Failed;
    }
    if let Some(error) = message.get("error") {
        return error["message"]
            .as_str()
            .map_or(FixtureReply::Failed, classify_error_text);
    }
    if let FixtureRequest::KnownHosts { fingerprint } = spec {
        let content = &message["result"]["contents"][0];
        let Some(text) = content["text"].as_str() else {
            return FixtureReply::Failed;
        };
        let Ok(data) = serde_json::from_str::<Value>(text) else {
            return FixtureReply::Failed;
        };
        return if content["uri"] == "myshelltool://known-hosts"
            && data["source"] == "verified-current-ssh-handshake"
            && data["hosts"][0]["fingerprint"] == fingerprint.as_str()
        {
            FixtureReply::Approved
        } else {
            FixtureReply::Failed
        };
    }
    let result = &message["result"];
    let Some(text) = result["content"][0]["text"].as_str() else {
        return FixtureReply::Failed;
    };
    if result["isError"].as_bool() == Some(true) {
        return classify_error_text(text);
    }
    let Ok(data) = serde_json::from_str::<Value>(text) else {
        return FixtureReply::Failed;
    };
    let valid = match spec {
        FixtureRequest::KnownHosts { .. } => false,
        FixtureRequest::ProcessList { .. } => {
            data["sort_by"] == "cpu"
                && data["limit"] == 2
                && data["rows"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|row| row["command"] == "fixture-process"))
        }
        FixtureRequest::ServiceStatus { .. } => {
            data["tool"] == "service_status"
                && data["result"]
                    .as_str()
                    .is_some_and(|body| {
                        body.contains("Id=sample.service") && body.contains("ActiveState=active")
                    })
        }
        FixtureRequest::ServiceControl { .. } => {
            data["tool"] == "service_control"
                && data["result"].as_str().is_some_and(|body| {
                    body == "服务操作已完成，远端服务状态已核实。"
                        || (body.contains("Id=sample.service")
                            && body.contains("ActiveState=active")
                            && body.contains("SubState=running"))
                })
        }
        FixtureRequest::JournalQuery { .. } => {
            data["tool"] == "journal_query"
                && data["result"]
                    .as_str()
                    .is_some_and(|body| body.contains("fixture ready"))
        }
        FixtureRequest::PortListen { .. } => {
            data["tool"] == "port_listen"
                && data["result"]
                    .as_str()
                    .is_some_and(|body| body.contains("127.0.0.1:2222"))
        }
        FixtureRequest::SftpRecycle {
            path,
            snapshot_generation,
            ..
        } => {
            data["status"] == "recycled"
                && data["path"] == path.as_str()
                && data["snapshotGeneration"] == *snapshot_generation
        }
    };
    if valid {
        FixtureReply::Approved
    } else {
        FixtureReply::Failed
    }
}

async fn post(address: SocketAddrV4, headers: &str, value: Value) -> Option<Zeroizing<String>> {
    let body = value.to_string();
    let request = Zeroizing::new(format!(
        "POST /mcp HTTP/1.1\r\nHost: {address}\r\n{headers}Connection: close\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    ));
    exchange(address, &request).await.map(Zeroizing::new)
}

fn rpc_message(response: &str, id: u64) -> Option<Value> {
    let (_, body) = response.split_once("\r\n\r\n")?;
    body.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|message| message["jsonrpc"] == "2.0" && message["id"] == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fixture_service_requires_the_dedicated_profile_and_persists_no_state() {
        let name = format!("profile-mcp-acceptance-{:032x}", rand::random::<u128>());
        let base = std::env::temp_dir().join("myshelltool-native-tests");
        let profile = base.join(&name);
        assert!(is_fixture_profile(&profile));
        assert!(!profile.exists());
        assert!(!is_fixture_profile(
            &base.join("profile-headless-workbench-abc")
        ));
        assert!(!is_fixture_profile(
            &base.join("profile-mcp-acceptance-123")
        ));
        assert!(!is_fixture_profile(&base.join("unrelated").join(&name)));
        assert!(
            start_fixture_service(&base, ApprovalChannel::default())
                .await
                .is_err()
        );
        let instance = start_fixture_service(&profile, ApprovalChannel::default())
            .await
            .unwrap();
        assert!(instance.health_probe().await);
        instance.stop().await;
        assert!(
            !profile.exists(),
            "testing created no credential, audit or transport file"
        );
    }

    #[test]
    fn classify_response_checks_each_fixture_tool_strictly() {
        let asset_id = "0123456789abcdef0123456789abcdef".to_owned();
        let tool_ok = |payload: Value| {
            json!({"jsonrpc":"2.0","id":2,"result":{"isError":false,"content":[{"type":"text","text":payload.to_string()}]}})
        };
        let tool_err = |text: &str| {
            json!({"jsonrpc":"2.0","id":2,"result":{"isError":true,"content":[{"type":"text","text":text}]}})
        };

        assert_eq!(
            classify_response(
                &FixtureRequest::ProcessList {
                    asset_id: asset_id.clone()
                },
                &tool_ok(json!({"sort_by":"cpu","limit":2,"rows":[{"command":"fixture-process"}]}))
            ),
            FixtureReply::Approved
        );
        assert_eq!(
            classify_response(
                &FixtureRequest::ProcessList {
                    asset_id: asset_id.clone()
                },
                &tool_err("用户拒绝本次远程进程诊断。")
            ),
            FixtureReply::Denied
        );
        assert_eq!(
            classify_response(
                &FixtureRequest::ServiceStatus {
                    asset_id: asset_id.clone()
                },
                &tool_ok(json!({"tool":"service_status","result":"Id=sample.service\nActiveState=active"}))
            ),
            FixtureReply::Approved
        );
        assert_eq!(
            classify_response(
                &FixtureRequest::ServiceControl {
                    asset_id: asset_id.clone()
                },
                &tool_ok(json!({"tool":"service_control","result":"Id=sample.service\nActiveState=active\nSubState=running"}))
            ),
            FixtureReply::Approved
        );
        assert_eq!(
            classify_response(
                &FixtureRequest::ServiceControl {
                    asset_id: asset_id.clone()
                },
                &tool_ok(
                    json!({"tool":"service_control","result":"服务操作已完成，远端服务状态已核实。"})
                )
            ),
            FixtureReply::Approved
        );
        assert_eq!(
            classify_response(
                &FixtureRequest::ServiceControl {
                    asset_id: asset_id.clone()
                },
                &tool_ok(
                    json!({"tool":"service_control","result":"服务操作已完成，远端服务状态已核实。\n额外输出"})
                )
            ),
            FixtureReply::Failed
        );
        assert_eq!(
            classify_response(
                &FixtureRequest::ServiceControl {
                    asset_id: asset_id.clone()
                },
                &tool_err("用户拒绝本次远程操作。")
            ),
            FixtureReply::Denied
        );
        assert_eq!(
            classify_response(
                &FixtureRequest::JournalQuery {
                    asset_id: asset_id.clone()
                },
                &tool_ok(json!({"tool":"journal_query","result":"2026-12-21T11:00:00+0800 loopback sample[1]: fixture ready"}))
            ),
            FixtureReply::Approved
        );
        assert_eq!(
            classify_response(
                &FixtureRequest::PortListen {
                    asset_id: asset_id.clone()
                },
                &tool_ok(json!({"tool":"port_listen","result":"LISTEN 0 128 127.0.0.1:2222 0.0.0.0:*"}))
            ),
            FixtureReply::Approved
        );
        assert_eq!(
            classify_response(
                &FixtureRequest::SftpRecycle {
                    asset_id: asset_id.clone(),
                    path: "/demo/hello.txt".into(),
                    snapshot_generation: 3,
                },
                &tool_ok(json!({"status":"recycled","path":"/demo/hello.txt","snapshotGeneration":3}))
            ),
            FixtureReply::Approved
        );
        assert_eq!(
            classify_response(
                &FixtureRequest::SftpRecycle {
                    asset_id: asset_id.clone(),
                    path: "/demo/hello.txt".into(),
                    snapshot_generation: 3,
                },
                &tool_err("用户拒绝本次远程回收操作。")
            ),
            FixtureReply::Denied
        );
        assert_eq!(
            classify_response(
                &FixtureRequest::PortListen {
                    asset_id: asset_id.clone()
                },
                &tool_err("未在规定时间内取得本机审批。")
            ),
            FixtureReply::Expired
        );
        assert_eq!(
            classify_response(
                &FixtureRequest::JournalQuery { asset_id },
                &tool_err("本机共享范围已撤销。")
            ),
            FixtureReply::Revoked
        );
    }
}
