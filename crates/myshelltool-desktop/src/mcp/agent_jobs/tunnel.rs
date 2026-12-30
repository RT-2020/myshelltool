use std::net::Ipv4Addr;

use crate::transport::{
    RemoteForwardOptions, TunnelHandle, TunnelState, start_remote_forward_checked,
};

use super::*;

const LOOPBACK: &str = "127.0.0.1";
const DEFAULT_LEASE_SECS: u64 = 600;
const MAX_LEASE_SECS: u64 = 3600;
const MAX_TUNNEL_RECEIPTS: usize = 64;

pub(super) struct Tunnel {
    binding: Binding,
    handle: Arc<TunnelHandle>,
    stop: CancellationToken,
    started: Instant,
    expires_at_ms: Option<u64>,
    local_port: u16,
}

impl Tunnel {
    pub(super) fn retained(&self) -> bool {
        self.handle.state() == TunnelState::Listening
            || self.started.elapsed() < Duration::from_secs(MAX_LEASE_SECS) + RECEIPT_TTL
    }

    fn value(&self, key: &str) -> Value {
        let state = self.handle.state();
        let status = if self.stop.is_cancelled() && state == TunnelState::Listening {
            "stopping"
        } else {
            status(&state)
        };
        let message = match state {
            TunnelState::Failed(message) => Some(message),
            _ => None,
        };
        json!({
            "tunnel_id": key,
            "tunnelId": key,
            "kind": "remote",
            "source": "mcp",
            "status": status,
            "active": status == "listening",
            "bindAddr": Ipv4Addr::LOCALHOST,
            "localPort": self.handle.bound_address().port(),
            "remoteAddr": Ipv4Addr::LOCALHOST,
            "remotePort": self.local_port,
            "listen": self.handle.bound_address().to_string(),
            "target": format!("{LOOPBACK}:{}", self.local_port),
            "expires_at_ms": self.expires_at_ms,
            "error": message,
        })
    }
}

impl Jobs {
    pub(super) async fn tunnel_create(&self, ctx: Context, mut args: Arguments) -> Reply {
        let asset_id = string(&mut args, "asset_id")?;
        let request = parse(&mut args)?;
        no_remaining(args)?;
        let asset = ctx.asset(&asset_id, false)?;
        let listen = if request.listen == 0 {
            format!("{LOOPBACK}（服务器分配端口）")
        } else {
            format!("{LOOPBACK}:{}", request.listen)
        };
        let detail = format!(
            "服务器回环监听端口 {listen}\n本机回环目标端口 {LOOPBACK}:{}\n最长持续 {} 秒",
            request.target,
            request.duration.as_secs(),
        );
        asset.confirm("建立服务器到本机的回环隧道", &detail).await?;
        let slot = self.tunnel_slots.clone().try_acquire_owned().map_err(|_| {
            error(
                "tunnel_quota",
                "queue",
                "当前服务远程回环隧道已达上限。",
                true,
                "tunnel_stop",
            )
        })?;
        let connection = self.connections.clone().try_acquire_owned().map_err(|_| {
            error(
                "connection_quota",
                "queue",
                "当前服务 SSH 连接预算已用完。",
                true,
                "retry",
            )
        })?;
        let binding = Binding::new(&ctx, asset_id, &asset);
        let config = asset.forward_config().await?;
        if !asset.current() {
            return Err(missing_reference());
        }
        asset.audit("tunnel_create", "dispatching")?;
        let stop = asset.cancel().child_token();
        let key = id();
        let handle = Arc::new(
            start_remote_forward_checked(
                config,
                RemoteForwardOptions {
                    remote_listen_port: request.listen,
                    local_destination_port: request.target,
                },
                stop.clone(),
                || asset.current(),
            )
            .await
            .map_err(|failure| {
                let state = if failure.is_unconfirmed() {
                    "unconfirmed"
                } else {
                    "failed"
                };
                let _ = asset.audit("tunnel_create", state);
                asset.progress(&key, "tunnel_create", state, 0, 0, None);
                error(
                    if failure.is_unconfirmed() {
                        "tunnel_start_unconfirmed"
                    } else {
                        "tunnel_start_failed"
                    },
                    "start_forward",
                    &failure.to_string(),
                    false,
                    "inspect_native",
                )
            })?,
        );
        let tunnel = Tunnel {
            binding,
            handle: handle.clone(),
            stop: stop.clone(),
            started: Instant::now(),
            expires_at_ms: super::super::observed_now()
                .and_then(|now| now.checked_add(request.duration.as_secs() * 1000)),
            local_port: request.target,
        };
        let registered = (|| {
            if !asset.current() {
                return Err(missing_reference());
            }
            asset.audit("tunnel_create", "listening")?;
            let mut store = self.store()?;
            store.prune();
            if store.tunnels.len() >= MAX_TUNNEL_RECEIPTS {
                return Err(error(
                    "tunnel_record_quota",
                    "register",
                    "远程隧道回执已达上限。",
                    true,
                    "wait_for_expiry",
                ));
            }
            let mut value = tunnel.value(&key);
            value["created"] = json!(true);
            store.tunnels.insert(key.clone(), tunnel);
            Ok(value)
        })();
        let result = match registered {
            Ok(result) => result,
            Err(mut failure) => {
                let state = handle.stop_confirmed().await;
                failure["release_status"] = json!(status(&state));
                asset.progress(&key, "tunnel_create", status(&state), 0, 0, None);
                let _ = asset.audit("tunnel_create", status(&state));
                return Err(failure);
            }
        };

        asset.progress(&key, "tunnel_create", "listening", 0, 0, Some(stop.clone()));
        tokio::spawn(async move {
            let (_slot, _connection) = (slot, connection);
            let state = tokio::select! {
                state = handle.wait_stopped() => state,
                _ = tokio::time::sleep(request.duration) => {
                    stop.cancel();
                    handle.stop_confirmed().await
                }
            };
            asset.progress(&key, "tunnel_create", status(&state), 0, 0, None);
            let _ = asset.audit("tunnel_create", status(&state));
        });
        Ok(result)
    }

    pub(super) fn tunnel_list(&self, ctx: Context, mut args: Arguments) -> Reply {
        let asset_id = string(&mut args, "asset_id")?;
        no_remaining(args)?;
        let asset = ctx.asset(&asset_id, false)?;
        asset.audit("tunnel_list", "read")?;
        let mut store = self.store()?;
        store.prune();
        let mut tunnels = store
            .tunnels
            .iter()
            .filter(|(_, tunnel)| {
                tunnel.binding.owner == ctx.owner()
                    && tunnel.binding.asset_id == asset_id
                    && tunnel.binding.identity == asset.identity()
                    && !tunnel.binding.permit.is_cancelled()
            })
            .map(|(key, tunnel)| tunnel.value(key))
            .collect::<Vec<_>>();
        tunnels.sort_by(|a, b| a["tunnel_id"].as_str().cmp(&b["tunnel_id"].as_str()));
        if !asset.current() {
            return Err(missing_reference());
        }
        Ok(
            json!({"source": "mcp", "count": tunnels.len(), "tunnels": tunnels, "observedAtMs": super::super::observed_now()}),
        )
    }

    pub(super) async fn tunnel_stop(&self, ctx: Context, mut args: Arguments) -> Reply {
        let asset_id = string(&mut args, "asset_id")?;
        let key = string(&mut args, "tunnel_id")?;
        no_remaining(args)?;
        let (binding, handle, stop) = {
            let mut store = self.store()?;
            store.prune();
            let tunnel = store
                .tunnels
                .get(&key)
                .filter(|tunnel| {
                    tunnel.binding.owner == ctx.owner() && tunnel.binding.asset_id == asset_id
                })
                .ok_or_else(missing_reference)?;
            (
                tunnel.binding.clone(),
                tunnel.handle.clone(),
                tunnel.stop.clone(),
            )
        };
        let asset = binding.current(&ctx)?;
        asset.audit("tunnel_stop", "requested")?;
        stop.cancel();
        let state = handle.stop_confirmed().await;
        asset.audit("tunnel_stop", status(&state))?;
        binding.current(&ctx)?;
        let store = self.store()?;
        let tunnel = store.tunnels.get(&key).ok_or_else(missing_reference)?;
        let mut value = tunnel.value(&key);
        value["release_status"] = json!(status(&state));
        if let TunnelState::Failed(message) = state {
            value["error"] = json!(message);
        }
        Ok(value)
    }
}

fn status(state: &TunnelState) -> &'static str {
    match state {
        TunnelState::Listening => "listening",
        TunnelState::Stopped => "stopped",
        TunnelState::Failed(_) => "unconfirmed",
    }
}

struct Request {
    listen: u16,
    target: u16,
    duration: Duration,
}

fn parse(args: &mut Arguments) -> Result<Request, Value> {
    if string(args, "kind")? != "remote" {
        return Err(error(
            "unsupported_tunnel_kind",
            "validate",
            "此工具只接受 remote。其他类型可在原生隧道面板建立。",
            false,
            "use_native",
        ));
    }
    let bind = args.remove("bindAddr");
    if bind
        .as_ref()
        .is_some_and(|value| value.as_str() != Some(LOOPBACK))
        || string(args, "remoteAddr")? != LOOPBACK
    {
        return Err(error(
            "unsupported_tunnel_address",
            "validate",
            "服务器监听和本机目标均须使用 127.0.0.1。",
            false,
            "review_arguments",
        ));
    }
    let port = |args: &mut Arguments, key: &str, minimum| {
        let raw = unsigned(args, key, u64::MAX)?;
        u16::try_from(raw)
            .ok()
            .filter(|port| *port >= minimum)
            .ok_or_else(|| invalid(&format!("{key} 必须是 {minimum} 到 65535 之间的端口。")))
    };
    let listen = port(args, "localPort", 0)?;
    let target = port(args, "remotePort", 1)?;
    let seconds = unsigned(args, "duration_secs", DEFAULT_LEASE_SECS)?;
    if !(1..=MAX_LEASE_SECS).contains(&seconds) {
        return Err(invalid("duration_secs 必须在 1 到 3600 之间。"));
    }
    Ok(Request {
        listen,
        target,
        duration: Duration::from_secs(seconds),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports_map_to_legacy_remote_direction_without_wrapping() {
        let args =
            json!({"kind":"remote","localPort":2000,"remoteAddr":"127.0.0.1","remotePort":3000});
        let good = parse(&mut args.as_object().unwrap().clone()).unwrap();
        assert_eq!((good.listen, good.target), (2000, 3000));
        let mut dynamic = args.as_object().unwrap().clone();
        dynamic.insert("localPort".into(), json!(0));
        assert_eq!(parse(&mut dynamic).unwrap().listen, 0);
        for (key, value) in [
            ("localPort", json!(65536)),
            ("remotePort", json!(-1)),
            ("remotePort", json!(0)),
            ("bindAddr", json!("0.0.0.0")),
            ("remoteAddr", json!("::1")),
            ("kind", json!("local")),
        ] {
            let mut candidate = args.as_object().unwrap().clone();
            candidate.insert(key.into(), value);
            assert!(parse(&mut candidate).is_err());
        }
    }
}
