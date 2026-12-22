use std::{net::SocketAddrV4, time::Duration};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};
use zeroize::Zeroizing;

pub(super) const CLIENT_NAME: &str = "myshelltool-native-health-probe";

pub(super) async fn health(address: SocketAddrV4, token: &str) -> bool {
    timeout(Duration::from_secs(3), probe_inner(address, token))
        .await
        .unwrap_or(false)
}

async fn probe_inner(address: SocketAddrV4, token: &str) -> bool {
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": CLIENT_NAME, "version": "1" }
        }
    })
    .to_string();
    let request = Zeroizing::new(format!(
        "POST /mcp HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    ));
    let Some(response) = exchange(address, &request).await else {
        return false;
    };
    let Some((headers, body)) = response.split_once("\r\n\r\n") else {
        return false;
    };
    if !headers.starts_with("HTTP/1.1 200 ") {
        return false;
    }
    let session = headers
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.eq_ignore_ascii_case("mcp-session-id"))
        .map(|(_, value)| value.trim())
        .filter(|value| {
            value.len() == 36 && value.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        });
    let Some(session) = session else { return false };
    let delete = Zeroizing::new(format!(
        "DELETE /mcp HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nMcp-Session-Id: {session}\r\nConnection: close\r\n\r\n"
    ));
    let _ = exchange(address, &delete).await;
    body.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .any(|message| {
            message["id"] == 1
                && message["result"]["serverInfo"]["name"] == "myshelltool-desktop"
                && message["result"]["protocolVersion"] == "2025-11-25"
        })
}

pub(super) async fn exchange(address: SocketAddrV4, request: &str) -> Option<String> {
    let mut connection = TcpStream::connect(address).await.ok()?;
    connection.write_all(request.as_bytes()).await.ok()?;
    let mut bytes = Vec::new();
    connection
        .take(16 * 1024 + 1)
        .read_to_end(&mut bytes)
        .await
        .ok()?;
    if bytes.len() > 16 * 1024 {
        return None;
    }
    String::from_utf8(bytes).ok()
}
