use super::*;
use serde_json::{Value, json};
use std::net::{Ipv4Addr, TcpListener};

const SAMPLE: &str = "printf synthetic-command-output; exit 7";

fn wire_call(
    harness: &mut Harness,
    send: &impl Fn(Value) -> mpsc::Receiver<String>,
    id: u64,
    name: &str,
    args: Value,
) -> Value {
    let reply = await_reply(harness, request_tool(send, id, name, args), name);
    result_from_wire(&reply, id)
}

fn tool_call(
    harness: &mut Harness,
    send: &impl Fn(Value) -> mpsc::Receiver<String>,
    id: u64,
    name: &str,
    args: Value,
) -> Value {
    tool_data(wire_call(harness, send, id, name, args), name)
}

fn tool_data(response: Value, name: &str) -> Value {
    let data = &response["structuredContent"];
    assert_ne!(response["isError"], true, "{name} failed: {data}");
    assert!(data.is_object(), "{name} returned no structured result");
    data.clone()
}

fn check_error(response: Value, code: &str) {
    assert_eq!(response["isError"], true);
    assert_eq!(response["structuredContent"]["code"], code);
}

fn wait_job(
    harness: &mut Harness,
    send: &impl Fn(Value) -> mpsc::Receiver<String>,
    job_id: &Value,
    first_id: u64,
    expected: &str,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(6);
    for id in first_id.. {
        let result = tool_call(harness, send, id, "job_status", json!({"job_id":job_id}));
        let status = result["status"].as_str().unwrap();
        if status == expected {
            return result;
        }
        assert!(
            matches!(status, "queued" | "connecting" | "dispatching" | "running")
                && Instant::now() < deadline,
            "job expected {expected}, observed {result}"
        );
        thread::sleep(Duration::from_millis(15));
    }
    unreachable!()
}

fn second_mcp_session(harness: &Harness) -> impl Fn(Value) -> mpsc::Receiver<String> + use<> {
    let endpoint = Zeroizing::new(harness.test.read_from_clipboard().unwrap().text().unwrap());
    let (address, path_token) = endpoint
        .strip_prefix("http://")
        .unwrap()
        .split_once("/mcp/")
        .unwrap();
    let address: SocketAddrV4 = address.parse().unwrap();
    assert!(address.ip().is_loopback());
    let path = Zeroizing::new(format!("/mcp/{path_token}"));
    let initialized = post(
        address,
        &path,
        "",
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"virtual-job-peer","version":"1"}
        }}),
    );
    let sid = initialized
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.eq_ignore_ascii_case("mcp-session-id"))
        .unwrap()
        .1
        .trim();
    let headers = Zeroizing::new(format!(
        "Mcp-Session-Id: {sid}\r\nMcp-Protocol-Version: 2025-11-25\r\n"
    ));
    assert!(
        post(
            address,
            &path,
            &headers,
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        )
        .starts_with("HTTP/1.1 202")
    );
    move |body| {
        let path = path.clone();
        let headers = headers.clone();
        let (send, receive) = mpsc::channel();
        thread::spawn(move || {
            let _ = send.send(post(address, &path, &headers, body));
        });
        receive
    }
}

#[test]
fn mcp_async_shell_reports_real_exit_and_separate_byte_pages() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    let (fixture, send) = start_saved_asset_mcp(&mut harness, true);
    assert_native_mode(&mut harness, &send, 2, "minimal");
    let assets = listed_assets(&mut harness, &send, 3);
    assert_eq!(assets.len(), 1);
    let asset = &assets[0]["id"];
    let before = fixture.diagnostic_sample_runs_for_test();
    let started = tool_call(
        &mut harness,
        &send,
        4,
        "ssh_exec_async",
        json!({"asset_id":asset,"command":SAMPLE,"intent":"verify stream pagination"}),
    );
    let job = &started["job_id"];
    assert!(job.is_string());

    let final_status = wait_job(&mut harness, &send, job, 1000, "failed");
    assert_eq!(final_status["exit_code"], 7);
    assert_eq!(final_status["receipt"]["dispatched"], true);
    assert_eq!(final_status["receipt"]["output_complete"], true);
    assert_eq!(fixture.diagnostic_sample_runs_for_test(), before + 1);

    let stdout = tool_call(
        &mut harness,
        &send,
        5,
        "job_output",
        json!({"job_id":job,"offset":0,"limit":10}),
    );
    assert_eq!(stdout["stream"], "stdout");
    assert_eq!(stdout["offset"], 0);
    assert_eq!(stdout["text"], "synthetic-");
    assert_eq!(stdout["next_offset"], 10);
    assert_eq!(stdout["eof"], false);
    let remainder = tool_call(
        &mut harness,
        &send,
        6,
        "job_output",
        json!({"job_id":job,"stream":"stdout","offset":stdout["next_offset"]}),
    );
    assert_eq!(remainder["offset"], 10);
    assert_eq!(remainder["text"], "command-output");
    assert_eq!(remainder["eof"], true);
    let stderr = tool_call(
        &mut harness,
        &send,
        7,
        "job_output",
        json!({"job_id":job,"stream":"stderr","offset":0}),
    );
    assert_eq!(stderr["text"], "synthetic-command-warning");
    assert_eq!(stderr["eof"], true);
    assert_eq!(stderr["truncated"], false);

    let peer = second_mcp_session(&harness);
    for (id, name) in [(2, "job_status"), (3, "job_output"), (4, "job_cancel")] {
        check_error(
            wire_call(&mut harness, &peer, id, name, json!({"job_id":job})),
            "reference_unavailable",
        );
    }

    let started = tool_call(
        &mut harness,
        &send,
        8,
        "ssh_exec_async",
        json!({"asset_id":asset,"command":"fixture-no-exit","intent":"verify job cancellation"}),
    );
    let pending = &started["job_id"];
    wait_job(&mut harness, &send, pending, 2000, "running");
    let cancellation = tool_call(
        &mut harness,
        &send,
        9,
        "job_cancel",
        json!({"job_id":pending}),
    );
    assert_eq!(cancellation["cancel_requested"], true);
    let uncertain = wait_job(&mut harness, &send, pending, 3000, "unconfirmed");
    assert!(uncertain["exit_code"].is_null());
    assert_eq!(uncertain["receipt"]["dispatched"], true);
    let still_connected = tool_call(
        &mut harness,
        &send,
        10,
        "ssh_exec",
        json!({"asset_id":asset,"command":"whoami","intent":"verify shared SSH session remains usable"}),
    );
    assert_eq!(still_connected["stdout"], "sample-account");
}

#[test]
fn mcp_blocks_before_dispatch_in_both_modes_and_audits_minimal_maintenance() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    let (fixture, send) = start_saved_asset_mcp(&mut harness, true);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1250.), px(1820.)));
    let arguments = |name: &str, command: &str, asset: &Value| {
        let mut args = json!({"command":command,"intent":"synthetic mode check"});
        if name == "exec_many" {
            args["asset_ids"] = json!([asset]);
        } else {
            args["asset_id"] = asset.clone();
        }
        args
    };
    for (base, mode) in [(10, "minimal"), (50, "strict")] {
        if mode == "strict" {
            harness.click_button_by_id("模式设置", "mcp-mode-settings");
            await_frame(&mut harness, "保存模式");
            harness.click_button_by_id("Strict", "strict");
            harness.click_button_by_id("保存模式", "mcp-mode-confirm");
            await_frame(&mut harness, "Strict · 1 台资产获授权可按需连接");
        }
        assert_native_mode(&mut harness, &send, base, mode);
        let assets = listed_assets(&mut harness, &send, base + 1);
        let asset = &assets[0]["id"];
        let before = fixture.exec_requests_for_test();
        for (id, name, command) in [
            (2, "ssh_exec", "rm *"),
            (3, "ssh_exec_async", "rm *"),
            (4, "exec_many", "rm *"),
            (5, "ssh_exec", "wipefs --all /dev/synthetic"),
            (6, "ssh_exec_async", "Clear-Disk -Number 98765"),
            (7, "exec_many", "kubectl delete namespaces --all"),
        ] {
            let args = arguments(name, command, asset);
            check_error(
                wire_call(&mut harness, &send, base + id, name, args),
                "destructive_command",
            );
            assert!(!harness.has_accessibility_text("确认本次操作"));
        }
        assert_eq!(fixture.exec_requests_for_test(), before);
        for (id, name, command) in [
            (8, "ssh_exec", "atrm 42"),
            (9, "ssh_exec_async", "systemctl reboot"),
            (10, "exec_many", "atrm 42"),
        ] {
            let args = arguments(name, command, asset);
            if mode == "strict" {
                let pending = request_tool(&send, base + id, name, args);
                await_frame(&mut harness, "确认本次操作");
                harness.click_button_by_id("拒绝", "mcp-agent-deny");
                let rejected = await_reply(&mut harness, pending, name);
                check_error(result_from_wire(&rejected, base + id), "refused");
                continue;
            }
            let receipt = tool_call(&mut harness, &send, base + id, name, args);
            let completed = match name {
                "ssh_exec_async" => {
                    wait_job(&mut harness, &send, &receipt["job_id"], 1000, "completed")
                }
                "exec_many" => receipt["results"][0].clone(),
                _ => receipt,
            };
            assert_eq!(completed["exit_code"], 0);
            assert!(!harness.has_accessibility_text("确认本次操作"));
            let audit = fs::read_to_string(profile.path.join("mcp-secrets/audit.json")).unwrap();
            assert!(audit.contains(&format!("agent:{name}:auto_approved")));
            assert!(!audit.contains(command));
        }
        let expected = if mode == "minimal" { 3 } else { 0 };
        assert_eq!(fixture.exec_requests_for_test(), before + expected);
    }
}

#[test]
fn mcp_exec_many_keeps_order_and_skips_duplicate_and_unauthorized_targets() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    let (fixture, send) = start_saved_asset_mcp(&mut harness, true);
    let assets = listed_assets(&mut harness, &send, 2);
    let asset = &assets[0]["id"];
    let denied = "unlisted-synthetic-asset";
    let batch = tool_call(
        &mut harness,
        &send,
        3,
        "exec_many",
        json!({"asset_ids":[asset,denied,asset],"command":"whoami","intent":"verify per-target result ordering"}),
    );
    assert_eq!(batch["status"], "finished");
    assert_eq!(batch["succeeded"], 1);
    assert_eq!(batch["results"][0]["asset_id"], *asset);
    assert_eq!(batch["results"][0]["position"], 0);
    assert_eq!(batch["results"][0]["status"], "completed");
    assert_eq!(batch["results"][0]["exit_code"], 0);
    assert_eq!(batch["results"][1]["asset_id"], denied);
    assert_eq!(batch["results"][1]["position"], 1);
    assert_eq!(batch["results"][1]["status"], "denied");
    assert_eq!(batch["results"][1]["dispatched"], false);
    assert!(batch["results"][1]["job_id"].is_null());
    assert_eq!(batch["results"][2]["asset_id"], *asset);
    assert_eq!(batch["results"][2]["position"], 2);
    assert_eq!(batch["results"][2]["status"], "duplicate");
    assert_eq!(batch["results"][2]["dispatched"], false);
    assert!(batch["results"][2]["job_id"].is_null());

    let status = tool_call(
        &mut harness,
        &send,
        4,
        "batch_status",
        json!({"batch_id":batch["batch_id"]}),
    );
    assert_eq!(status["results"], batch["results"]);
    let output = tool_call(
        &mut harness,
        &send,
        5,
        "read_output",
        json!({"cursor":batch["results"][0]["cursor"]}),
    );
    assert_eq!(output["text"], "sample-account");

    let before = fixture.diagnostic_sample_runs_for_test();
    let receipt = tool_call(
        &mut harness,
        &send,
        6,
        "exec_many",
        json!({"asset_ids":[asset,asset,denied],"command":SAMPLE,"intent":"verify no duplicate execution"}),
    );
    assert_eq!(receipt["results"][0]["exit_code"], 7);
    assert_eq!(fixture.diagnostic_sample_runs_for_test(), before + 1);
}

#[test]
fn mcp_remote_tunnel_requires_approval_and_releases_the_verified_listener() {
    use myshelltool_desktop::transport::fixture::start_remote_forward_fixture;

    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    let (fixture, send) =
        start_saved_asset_mcp_with(&mut harness, true, start_remote_forward_fixture);
    let assets = listed_assets(&mut harness, &send, 2);
    let asset = &assets[0]["id"];
    let destination = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    destination.set_nonblocking(true).unwrap();
    let local_port = destination.local_addr().unwrap().port();
    let baseline = fixture.accepted_connections_for_test();
    let valid = json!({
        "asset_id":asset,"kind":"remote","bindAddr":"127.0.0.1",
        "localPort":0,"remoteAddr":"127.0.0.1","remotePort":local_port,
    });
    for (id, key, value, code) in [
        (3, "kind", json!("local"), "unsupported_tunnel_kind"),
        (
            4,
            "bindAddr",
            json!("0.0.0.0"),
            "unsupported_tunnel_address",
        ),
        (
            5,
            "remoteAddr",
            json!("192.0.2.1"),
            "unsupported_tunnel_address",
        ),
        (6, "remotePort", json!(65536), "invalid_arguments"),
    ] {
        let mut invalid = valid.clone();
        invalid[key] = value;
        check_error(
            wire_call(&mut harness, &send, id, "tunnel_create", invalid),
            code,
        );
    }
    assert!(!harness.has_accessibility_text("确认本次操作"));
    assert_eq!(fixture.accepted_connections_for_test(), baseline);

    let rejected = request_tool(&send, 7, "tunnel_create", valid.clone());
    await_frame(&mut harness, "确认本次操作");
    harness.click_button_by_id("拒绝", "mcp-agent-deny");
    let reply = await_reply(&mut harness, rejected, "denying remote loopback tunnel");
    check_error(result_from_wire(&reply, 7), "refused");
    assert_eq!(fixture.accepted_connections_for_test(), baseline);
    let empty = tool_call(
        &mut harness,
        &send,
        8,
        "tunnel_list",
        json!({"asset_id":asset}),
    );
    assert_eq!(empty["count"], 0);

    harness
        .test
        .executor()
        .advance_clock(Duration::from_millis(650));
    let approved = request_tool(&send, 9, "tunnel_create", valid);
    await_frame(&mut harness, "确认本次操作");
    harness.click_button_by_id("确认本次操作", "mcp-agent-confirm");
    let reply = await_reply(&mut harness, approved, "creating remote loopback tunnel");
    let tunnel = tool_data(result_from_wire(&reply, 9), "tunnel_create");
    assert_eq!(tunnel["created"], true);
    assert_eq!(tunnel["status"], "listening");
    assert_eq!(tunnel["bindAddr"], "127.0.0.1");
    assert_eq!(tunnel["remotePort"], local_port);
    let listener: SocketAddrV4 = tunnel["listen"].as_str().unwrap().parse().unwrap();
    assert_eq!(*listener.ip(), Ipv4Addr::LOCALHOST);
    assert_ne!(listener.port(), 0);
    assert_eq!(fixture.accepted_connections_for_test(), baseline + 1);

    let current = tool_call(
        &mut harness,
        &send,
        10,
        "tunnel_list",
        json!({"asset_id":asset}),
    );
    assert_eq!(current["count"], 1);
    assert_eq!(current["tunnels"][0]["tunnel_id"], tunnel["tunnel_id"]);
    let mut client = TcpStream::connect_timeout(&listener.into(), Duration::from_secs(2)).unwrap();
    client
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    client.write_all(b"synthetic tunnel bytes").unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut local = loop {
        match destination.accept() {
            Ok((connection, peer)) => {
                assert!(peer.ip().is_loopback());
                break connection;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    Instant::now() < deadline,
                    "local fixture did not receive the forwarded connection"
                );
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("local tunnel fixture accept failed: {error}"),
        }
    };
    let mut received = [0; b"synthetic tunnel bytes".len()];
    local
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    local.read_exact(&mut received).unwrap();
    assert_eq!(&received, b"synthetic tunnel bytes");
    drop(local);
    drop(client);

    let stopped = tool_call(
        &mut harness,
        &send,
        11,
        "tunnel_stop",
        json!({"asset_id":asset,"tunnel_id":tunnel["tunnel_id"]}),
    );
    assert_eq!(stopped["release_status"], "stopped");
    assert_eq!(stopped["active"], false);
    assert!(TcpStream::connect_timeout(&listener.into(), Duration::from_secs(2)).is_err());
}

#[test]
fn mcp_direct_write_preserves_original_on_refusal_and_asks_again_to_recycle() {
    use myshelltool_desktop::transport::fixture::start_editor_fixture;

    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    // A successful replacement requires the server's atomic rename extension.
    let (_fixture, send) =
        start_saved_asset_mcp_with(&mut h, true, |runtime| start_editor_fixture(runtime, false));
    let asset = listed_assets(&mut h, &send, 2)[0]["id"].clone();
    let path = "/demo/review.txt";
    let write = |text: &str| json!({"asset_id":asset,"path":path,"mode":"direct","content":text,"intent":"verify a reviewed write"});
    let read = |h: &mut Harness, id| {
        tool_call(
            h,
            &send,
            id,
            "sftp_read_file",
            json!({"asset_id":asset,"path":path}),
        )
    };
    assert_eq!(
        tool_call(&mut h, &send, 3, "sftp_write_file", write("original"))["status"],
        "completed"
    );
    let change = request_tool(&send, 4, "sftp_write_file", write("proposed"));
    await_frame(&mut h, "确认本次操作");
    assert_eq!(read(&mut h, 5)["text"], "original");
    h.click_button_by_id("拒绝", "mcp-agent-deny");
    let wire = await_reply(&mut h, change, "refused overwrite");
    check_error(result_from_wire(&wire, 4), "refused");
    assert_eq!(read(&mut h, 6)["text"], "original");
    let change = request_tool(&send, 7, "sftp_write_file", write("confirmed"));
    await_frame(&mut h, "确认本次操作");
    h.click_button_by_id("确认本次操作", "mcp-agent-confirm");
    let wire = await_reply(&mut h, change, "confirmed overwrite");
    let receipt = tool_data(result_from_wire(&wire, 7), "sftp_write_file");
    assert_eq!(receipt["status"], "completed");
    assert!(
        receipt["backup"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
    assert_eq!(read(&mut h, 8)["text"], "confirmed");
    let target = json!({"asset_id":asset,"path":path});
    check_error(
        wire_call(&mut h, &send, 9, "sftp_remove", target.clone()),
        "permanent_delete_unavailable",
    );
    let recycle = request_tool(&send, 10, "sftp_recycle", target);
    await_frame(&mut h, "确认本次操作");
    h.click_button_by_id("拒绝", "mcp-agent-deny");
    let wire = await_reply(&mut h, recycle, "refused recycle");
    check_error(result_from_wire(&wire, 10), "refused");
    assert_eq!(read(&mut h, 11)["text"], "confirmed");
}
