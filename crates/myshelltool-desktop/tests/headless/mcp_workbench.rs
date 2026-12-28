use super::*;
use std::{
    io::{Read, Write},
    net::{SocketAddrV4, TcpStream},
    sync::mpsc,
};
use zeroize::Zeroizing;

// Existing profiles without the access-mode field retain per-session approval.
fn legacy_approval_profile() -> Profile {
    let profile = Profile::new();
    std::fs::create_dir_all(&profile.path).unwrap();
    std::fs::write(profile.path.join("native-mcp-scope.json"), serde_json::to_vec(&serde_json::json!({
        "schema":1,"revision":"a".repeat(32),"allowedGroups":[],"allowedTags":[],
        "deniedAssetIds":[],"allowLocalFs":false,"denyAll":false
    })).unwrap()).unwrap();
    profile
}

fn await_frame(harness: &mut Harness, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        harness
            .test
            .executor()
            .advance_clock(Duration::from_millis(650));
        if harness.has_accessibility_text(label) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "missing virtual MCP control state {label}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn await_reply(harness: &mut Harness, response: mpsc::Receiver<String>, stage: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        harness
            .test
            .executor()
            .advance_clock(Duration::from_millis(160));
        harness.draw();
        match response.try_recv() {
            Ok(reply) => return reply,
            Err(mpsc::TryRecvError::Disconnected) => {
                panic!("loopback MCP request failed at {stage}")
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
        assert!(
            Instant::now() < deadline,
            "missing loopback MCP reply at {stage}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn mcp_settings_cancels_an_unsaved_scope_edit_and_reuses_the_toolbar_panel() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(950.)));
    harness.update(|view, window, cx| view.open_settings(window, cx));
    harness.click_button_by_id("MCP", "settings-mcp");
    await_frame(&mut harness, "编辑附加授权范围");
    let panel = harness.read(|view, _| view.mcp_panel.as_ref().unwrap().clone());
    assert!(harness.read(|_, cx| panel.read(cx).is_embedded()));
    assert!(!harness.has_accessibility_text("关闭 MCP 面板"));

    harness.click("编辑附加授权范围");
    await_frame(&mut harness, "保存授权范围");
    harness.click_button_by_id("外观", "settings-appearance");
    assert!(!harness.read(|_, cx| panel.read(cx).is_presented()));
    harness.click_button_by_id("MCP", "settings-mcp");
    await_frame(&mut harness, "编辑附加授权范围");
    assert!(!harness.has_accessibility_text("保存授权范围"));
    harness.keys("escape");
    assert!(!harness.read(|_, cx| panel.read(cx).is_presented()));

    harness.update(|view, window, cx| view.open_mcp(window, cx));
    await_frame(&mut harness, "关闭 MCP 面板");
    assert!(harness.read(|view, cx| {
        view.mcp_panel.as_ref() == Some(&panel)
            && panel.read(cx).is_presented()
            && !panel.read(cx).is_embedded()
    }));
    harness.click("关闭 MCP 面板");
    assert!(!harness.read(|_, cx| panel.read(cx).is_presented()));
}

#[test]
fn mcp_scope_panel_filters_catalog_keeps_removed_exclusions_and_confirms_reset() {
    use myshelltool_core::{ConnectionAsset, ConnectionAssetStore, mcp_scope::McpScope};
    use myshelltool_desktop::mcp::{McpScopeState, McpScopeStore};
    use myshelltool_desktop::mcp_panel::McpPolicyCatalog;
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(950.)));
    let template: ConnectionAsset = serde_json::from_value(serde_json::json!({
        "id": "synthetic-template", "name": "合成资产", "host": "fixture.invalid",
        "port": 22, "username": "fixture", "auth_method": "password", "group": "",
        "tags": ["合成标签"], "status": "idle", "last_connected": "",
    }))
    .unwrap();
    let catalog = ConnectionAssetStore {
        groups: (1..=206).map(|i| format!("测试分组 {i:03}")).collect(),
        assets: vec![template],
    };
    let store = McpScopeStore::for_profile(&profile.path);
    harness.read(|view, _| {
        view.runtime.block_on(async {
            let before = store.read().await;
            store
                .save(
                    &before,
                    McpScope {
                        denied_asset_ids: vec!["synthetic-removed-asset-id".into()],
                        ..McpScope::default()
                    },
                )
                .await
                .unwrap();
        })
    });
    harness.update(|view, window, cx| {
        view.open_mcp(window, cx);
        view.mcp_panel.as_ref().unwrap().update(cx, |panel, cx| {
            panel.set_policy_catalog(McpPolicyCatalog::from_store(&catalog), cx);
        });
    });
    await_frame(&mut harness, "显式排除 1 项");
    harness.click("编辑附加授权范围");
    await_frame(&mut harness, "符合筛选 207 项");
    let search = harness
        .window
        .update(&mut harness.test, |_, window, _| {
            window
                .harness_input_center("筛选授权范围")
                .expect("policy filter")
        })
        .unwrap();
    VisualTestContext::from_window(harness.window, &harness.test)
        .simulate_click(search, Modifiers::default());
    harness.keys("2 0 1");
    assert!(harness.has_accessibility_text("符合筛选 1 项，共 207 项"));
    harness.click("测试分组 201");
    harness.click("排除的资产");
    assert!(harness.has_accessibility_text("已删除或无法显示的排除项 1"));
    assert!(!harness.has_accessibility_text("synthetic-removed-asset-id"));
    harness.click("保存授权范围");
    await_frame(&mut harness, "允许分组 1 个");
    await_frame(&mut harness, "已保存范围");
    let current = store.current();
    let McpScopeState::Configured(saved) = current.state else {
        panic!("expected saved restriction")
    };
    assert_eq!(saved.allowed_groups, ["测试分组 201"]);
    assert_eq!(saved.denied_asset_ids, ["synthetic-removed-asset-id"]);
    assert!(!saved.allow_local_fs);

    harness.click("编辑附加授权范围");
    await_frame(&mut harness, "保存授权范围");
    let search = harness
        .window
        .update(&mut harness.test, |_, window, _| {
            window
                .harness_input_center("筛选授权范围")
                .expect("policy filter")
        })
        .unwrap();
    VisualTestContext::from_window(harness.window, &harness.test)
        .simulate_click(search, Modifiers::default());
    harness.keys("2 0 1");
    harness.click("测试分组 201");
    harness.click("保存授权范围");
    assert!(harness.has_accessibility_text("除明确排除项外"));
    assert!(
        matches!(store.current().state, McpScopeState::Configured(ref policy) if policy.allowed_groups == ["测试分组 201"])
    );
    harness.click("取消本次确认");
    harness.click("取消范围编辑");

    harness.click("编辑附加授权范围");
    await_frame(&mut harness, "清空附加限制");
    harness.click("清空附加限制");
    await_frame(&mut harness, "确认清空附加限制");
    harness.click("取消本次确认");
    assert!(
        matches!(store.current().state, McpScopeState::Configured(ref policy) if policy.is_restricted())
    );
    harness.click("清空附加限制");
    harness.click("确认清空附加限制");
    await_frame(&mut harness, "显式排除 0 项");
    await_frame(&mut harness, "已保存范围");
    assert!(
        matches!(store.current().state, McpScopeState::Configured(ref policy) if !policy.is_restricted() && !policy.allow_local_fs)
    );
}

#[test]
fn mcp_scope_panel_rejects_stale_edit_and_preserves_corrupt_bytes_during_recovery() {
    use myshelltool_core::{ConnectionAssetStore, mcp_scope::McpScope};
    use myshelltool_desktop::mcp::{McpScopeState, McpScopeStore};
    use myshelltool_desktop::mcp_panel::McpPolicyCatalog;
    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    let broken = b"{broken synthetic scope";
    let path = profile.path.join("native-mcp-scope.json");
    fs::write(&path, broken).unwrap();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(950.)));
    let catalog = McpPolicyCatalog::from_store(&ConnectionAssetStore {
        assets: vec![],
        groups: vec!["合成恢复组".into()],
    });
    harness.update(|view, window, cx| {
        view.open_mcp(window, cx);
        view.mcp_panel.as_ref().unwrap().update(cx, |panel, cx| {
            panel.set_policy_catalog(catalog.clone(), cx);
        });
    });
    await_frame(&mut harness, "已拒绝全部共享");
    harness.click("编辑附加授权范围");
    await_frame(&mut harness, "审阅恢复授权范围");
    harness.click("合成恢复组");
    harness.click("审阅恢复授权范围");
    assert_eq!(fs::read(&path).unwrap(), broken);
    harness.click("确认恢复授权范围");
    await_frame(&mut harness, "允许分组 1 个");
    await_frame(&mut harness, "已保存范围");
    assert!(
        fs::read_dir(&profile.path)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains("corrupt"))
            .any(|entry| fs::read(entry.path()).is_ok_and(|bytes| bytes == broken))
    );
    harness.click("编辑附加授权范围");
    await_frame(&mut harness, "保存授权范围");
    let store = McpScopeStore::for_profile(&profile.path);
    harness.read(|view, _| {
        view.runtime.block_on(async {
            let snapshot = store.read().await;
            store
                .save(
                    &snapshot,
                    McpScope {
                        allowed_groups: vec!["第二窗口改动".into()],
                        ..McpScope::default()
                    },
                )
                .await
                .unwrap();
        })
    });
    await_frame(&mut harness, "本次修改不能保存");
    assert!(
        matches!(store.current().state, McpScopeState::Configured(ref policy)
        if policy.allowed_groups == ["第二窗口改动"])
    );
}

fn post(address: SocketAddrV4, path: &str, headers: &str, body: serde_json::Value) -> String {
    let mut socket = TcpStream::connect_timeout(&address.into(), Duration::from_secs(3)).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    let body = body.to_string();
    let request = Zeroizing::new(format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\n{headers}Connection: close\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    ));
    socket.write_all(request.as_bytes()).unwrap();
    let mut reply = String::new();
    socket.read_to_string(&mut reply).unwrap();
    reply
}

fn start_saved_asset_mcp(
    harness: &mut Harness,
    remember: bool,
) -> (
    myshelltool_desktop::transport::fixture::Fixture,
    impl Fn(serde_json::Value) -> mpsc::Receiver<String> + use<>,
) {
    use myshelltool_desktop::transport::fixture;
    use serde_json::json;

    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(744.)));
    let fixture = harness.update(|view, window, cx| {
        let server = fixture::start_reconnect_test(view.runtime.handle()).unwrap();
        assert_eq!(fixture::HOST, "127.0.0.1");
        let id = "saved-maintenance-loopback";
        let credential = format!("{id}:password");
        view.identity_store
            .as_ref()
            .unwrap()
            .secret_store_for_asset_edit()
            .unwrap()
            .save(&credential, "synthetic-loopback-password")
            .unwrap();
        let mut asset = crate::assets::asset_metadata(
            id.into(),
            "合成服务维护资产".into(),
            fixture::HOST.into(),
            server.port(),
            fixture::USERNAME.into(),
            String::new(),
        );
        asset.credential_id = Some(credential);
        view.asset_book
            .change(|store| {
                store.assets.push(asset);
                Ok(())
            })
            .unwrap();
        view.allow_remote = true; // The saved target is the fixture's loopback listener.
        view.select_asset(id, window, cx);
        server
    });
    let id = harness.dial();
    if remember {
        harness.click("信任并记住");
        harness.until("remembered fixture host", |view, _| {
            view.sessions
                .iter()
                .any(|tab| tab.id == id && matches!(tab.state, SessionState::Connected))
        });
    } else {
        harness.accept(id);
    }

    harness.update(|view, window, cx| view.open_mcp(window, cx));
    harness.click("启动 MCP");
    await_frame(harness, "回环协议握手正常");
    harness.click("复制含令牌的连接地址");
    let endpoint = Zeroizing::new(harness.test.read_from_clipboard().unwrap().text().unwrap());
    let (address, token) = endpoint
        .strip_prefix("http://")
        .unwrap()
        .split_once("/mcp/")
        .unwrap();
    let address: SocketAddrV4 = address.parse().unwrap();
    assert!(address.ip().is_loopback());
    let path = Zeroizing::new(format!("/mcp/{token}"));
    let init = post(
        address,
        &path,
        "",
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"virtual-service-test","version":"1"}
        }}),
    );
    let sid = init
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.eq_ignore_ascii_case("mcp-session-id"))
        .unwrap()
        .1
        .trim();
    let headers = format!("Mcp-Session-Id: {sid}\r\nMcp-Protocol-Version: 2025-11-25\r\n");
    assert!(
        post(
            address,
            &path,
            &headers,
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        )
        .starts_with("HTTP/1.1 202")
    );
    let send = move |body| {
        let path = path.clone();
        let headers = headers.clone();
        let (send, receive) = mpsc::channel();
        thread::spawn(move || {
            let _ = send.send(post(address, &path, &headers, body));
        });
        receive
    };
    (fixture, send)
}

fn current_asset(harness: &mut Harness, send: &impl Fn(serde_json::Value) -> mpsc::Receiver<String>, id: u64) -> String {
    use serde_json::json;

    let response = send(json!({"jsonrpc":"2.0","id":id,"method":"resources/read",
        "params":{"uri":"myshelltool://sessions"}}));
    await_frame(harness, "共享当前已连接的会话元数据");
    harness.click("允许本次共享");
    let reply = await_reply(harness, response, "sharing session metadata");
    let message = reply
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|data| serde_json::from_str::<serde_json::Value>(data).ok())
        .find(|message| message["id"] == id)
        .expect("session resource result");
    let sessions: serde_json::Value = serde_json::from_str(
        message["result"]["contents"][0]["text"]
            .as_str()
            .expect("session resource text"),
    )
    .unwrap();
    sessions["sessions"][0]["session_id"]
        .as_str()
        .expect("shared session ID")
        .to_owned()
}

#[test]
fn mcp_ssh_exec_reviews_target_and_command_before_running_on_the_saved_asset() {
    use myshelltool_desktop::transport::fixture;
    use serde_json::json;

    let profile = legacy_approval_profile();
    let mut harness = Harness::open(&profile);
    let (fixture, send) = start_saved_asset_mcp(&mut harness, false);
    let asset = current_asset(&mut harness, &send, 2);
    let command = "printf synthetic-command-output; exit 7";
    let intent = "synthetic command review";
    let request = |id| send(json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
        "name":"ssh_exec","arguments":{"asset_id":asset,"command":command,"intent":intent}
    }}));

    let denied = request(3);
    await_frame(&mut harness, command);
    assert!(harness.has_accessibility_text(&format!(
        "目标主机 {}，端口 {}，登录用户 {}", fixture::HOST, fixture.port(), fixture::USERNAME,
    )));
    assert!(harness.has_accessibility_text(&format!("用途 · {intent}")));
    assert!(matches!(denied.try_recv(), Err(mpsc::TryRecvError::Empty)));
    harness.click("拒绝");
    let denied = await_reply(&mut harness, denied, "refusing shell execution");
    assert!(denied.contains("\"isError\":true"));
    assert!(!denied.contains("synthetic-command-output"));

    let approved = request(4);
    await_frame(&mut harness, "批准并执行命令");
    assert!(matches!(approved.try_recv(), Err(mpsc::TryRecvError::Empty)));
    harness.click("批准并执行命令");
    let reply = await_reply(&mut harness, approved, "running approved shell command");
    let message = reply.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|message| message["id"] == 4)
        .expect("structured shell response");
    assert_eq!(message["result"]["structuredContent"], json!({
        "exit_code":7, "stdout":"synthetic-command-output", "stderr":"synthetic-command-warning"
    }));
    let audit = fs::read_to_string(profile.path.join("mcp-secrets/audit.json")).unwrap();
    assert!(audit.contains("approved_remote_command"));
    assert!(!audit.contains(command) && !audit.contains(intent));
}

#[test]
fn mcp_service_control_requires_local_opt_in_and_discards_each_sudo_input() {
    use myshelltool_desktop::transport::fixture;
    use serde_json::json;

    const REFUSED_UNIT: &str = "synthetic-maintenance@sample.service";
    const UNIT: &str = "sample.service";
    const ACTION: &str = "restart";
    const SUDO_INPUT: &str = "本次 sudo 密码";
    const PASSWORD: &str = "fixturesudopassword";
    const WRONG_PASSWORD: &str = "syntheticwrongpassword";
    let profile = legacy_approval_profile();
    let mut harness = Harness::open(&profile);
    let (fixture, send) = start_saved_asset_mcp(&mut harness, false);
    let asset = current_asset(&mut harness, &send, 2);

    let request_service_control = |id, asset: &str, unit: &str| {
        send(
            json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
                "name":"service_control","arguments":{"asset_id":asset,"service":unit,"action":ACTION}
            }}),
        )
    };
    let response = request_service_control(3, &asset, REFUSED_UNIT);
    let refused_detail = format!("将对服务单元 {REFUSED_UNIT} 执行 {ACTION}，随后查询活动状态");
    await_frame(&mut harness, &refused_detail);
    assert!(matches!(
        response.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    harness.click("拒绝");
    let reply = await_reply(&mut harness, response, "refusing service control");
    assert!(reply.contains("\"isError\":true"));
    assert!(reply.contains("用户拒绝本次远程操作。"));
    assert!(!harness.has_accessibility_text(&refused_detail));

    let detail = format!("将对服务单元 {UNIT} 执行 {ACTION}，随后查询活动状态");
    let ordinary = request_service_control(4, &asset, UNIT);
    await_frame(&mut harness, &detail);
    assert!(!harness.has_accessibility_text(SUDO_INPUT));
    harness.click("允许本次共享");
    let reply = await_reply(
        &mut harness,
        ordinary,
        "approving service control without sudo",
    );
    assert!(reply.contains("Id=sample.service"));
    assert!(!reply.contains("\"isError\":true"));
    assert_eq!(fixture.sudo_requests_for_test(), 0);

    let enter_password = |harness: &mut Harness, password: &str| {
        harness.click("使用 sudo");
        await_frame(harness, SUDO_INPUT);
        let input = harness
            .window
            .update(&mut harness.test, |_, window, _| {
                window.harness_input_center(SUDO_INPUT)
            })
            .unwrap()
            .expect("protected sudo input is painted");
        VisualTestContext::from_window(harness.window, &harness.test)
            .simulate_click(input, Modifiers::default());
        harness.test.simulate_input(harness.window, password);
        harness.draw();
        let tree = harness
            .window
            .update(&mut harness.test, |_, window, _| {
                window.debug_a11y_tree_json()
            })
            .unwrap()
            .unwrap();
        assert!(!tree.contains(password));
        let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
        let input = tree["nodes"]
            .as_object()
            .unwrap()
            .values()
            .map(|node| &node["aria"])
            .find(|aria| aria["role"] == "PasswordInput" && aria["label"] == SUDO_INPUT)
            .expect("an accessible password input");
        assert!(input.get("value").is_none());
    };

    let cancelled = request_service_control(5, &asset, UNIT);
    await_frame(&mut harness, &detail);
    assert!(harness.has_accessibility_text(&format!(
        "目标主机 {}:{} · 登录用户 {}",
        fixture::HOST,
        fixture.port(),
        fixture::USERNAME
    )));
    enter_password(&mut harness, PASSWORD);
    harness.keys("enter");
    match cancelled.try_recv() {
        Err(mpsc::TryRecvError::Empty) => {}
        Err(mpsc::TryRecvError::Disconnected) => panic!("MCP caller disconnected during input"),
        Ok(reply) => panic!(
            "unexpected reply after typing Enter: error={}, timeout={}, cancelled={}, sudo requests={}",
            reply.contains("\"isError\":true"),
            reply.contains("超时"),
            reply.contains("取消"),
            fixture.sudo_requests_for_test(),
        ),
    }
    assert_eq!(fixture.sudo_requests_for_test(), 0);
    harness.click("关闭 MCP 面板");
    let reply = await_reply(
        &mut harness,
        cancelled,
        "dismissing the populated sudo request",
    );
    assert!(reply.contains("\"isError\":true"));
    assert!(!reply.contains(PASSWORD));
    assert_eq!(fixture.sudo_input_attempts_for_test(), 0);
    harness.update(|view, window, cx| {
        view.revoke_mcp_session(cx);
        view.open_mcp(window, cx);
    });
    assert!(!harness.has_accessibility_text(&detail));
    assert!(!harness.has_accessibility_text(SUDO_INPUT));

    let stale = request_service_control(6, &asset, UNIT);
    let reply = await_reply(&mut harness, stale, "rejecting stale scope");
    assert!(reply.contains("\"isError\":true"));
    assert!(!reply.contains(PASSWORD));
    assert!(!harness.has_accessibility_text(&detail));
    let reopened_asset = current_asset(&mut harness, &send, 7);
    assert_ne!(reopened_asset, asset);

    let elevated = request_service_control(8, &reopened_asset, UNIT);
    await_frame(&mut harness, &detail);
    assert!(!harness.has_accessibility_text(SUDO_INPUT));
    harness.click("使用 sudo");
    await_frame(&mut harness, SUDO_INPUT);
    harness.click("确认以 sudo 执行");
    assert!(matches!(
        elevated.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    assert_eq!(fixture.sudo_requests_for_test(), 0);
    harness.click("取消使用 sudo");
    assert!(!harness.has_accessibility_text(SUDO_INPUT));
    enter_password(&mut harness, PASSWORD);
    harness.click("确认以 sudo 执行");
    let reply = await_reply(&mut harness, elevated, "approving sudo service control");
    assert!(reply.contains("服务操作已完成，远端服务状态已核实。"));
    assert!(!reply.contains("\"isError\":true"));
    assert!(!reply.contains(PASSWORD));
    assert!(!harness.has_accessibility_text(SUDO_INPUT));
    assert_eq!(fixture.sudo_requests_for_test(), 1);
    assert_eq!(fixture.sudo_input_attempts_for_test(), 1);

    let failed = request_service_control(9, &reopened_asset, UNIT);
    await_frame(&mut harness, &detail);
    enter_password(&mut harness, WRONG_PASSWORD);
    harness.click("确认以 sudo 执行");
    let reply = await_reply(&mut harness, failed, "rejecting the wrong sudo password");
    assert!(reply.contains("\"isError\":true"));
    assert!(reply.contains("未能核实服务操作及状态查询结果。请先查看服务当前状态。"));
    assert!(!reply.contains(PASSWORD));
    assert!(!reply.contains(WRONG_PASSWORD));
    assert_eq!(fixture.sudo_requests_for_test(), 2);
    assert_eq!(fixture.sudo_input_attempts_for_test(), 2);

    let scope = send(
        json!({"jsonrpc":"2.0","id":10,"method":"resources/read","params":{
            "uri":"myshelltool://mcp/scope"
        }}),
    );
    await_frame(&mut harness, "查看当前面板设置的只读授权范围");
    harness.click("允许本次共享");
    let reply = await_reply(&mut harness, scope, "sharing current scope");
    assert!(reply.contains("nativeScope"));
    assert!(!reply.contains(PASSWORD));
    assert!(!reply.contains(WRONG_PASSWORD));

    assert_eq!(fixture.accepted_connections_for_test(), 1);
    let audit = fs::read_to_string(profile.path.join("mcp-secrets/audit.json")).unwrap();
    assert!(!audit.contains(PASSWORD));
    assert!(!audit.contains(WRONG_PASSWORD));
    let records = serde_json::from_str::<Vec<serde_json::Value>>(&audit).unwrap();
    let mut service_outcomes: Vec<_> = records
        .iter()
        .filter(|record| record["operation"] == "service_control")
        .map(|record| {
            (
                record["outcome"].as_str().unwrap(),
                record["parameterSummary"].as_str(),
            )
        })
        .collect();
    service_outcomes.sort_unstable();
    assert_eq!(
        service_outcomes,
        [
            ("approved_service_mutation", None),
            ("approved_service_mutation", Some("sudo:confirmed")),
            ("approved_service_mutation", Some("sudo:unconfirmed")),
            ("refused", None),
            ("refused", None),
            ("refused", None),
        ]
    );
    harness.click("停止 MCP");
}

#[test]
fn mcp_editor_write_waits_for_separate_gui_save_before_reporting_written() {
    use myshelltool_desktop::transport::fixture;
    const DOCUMENT: &str = "/demo/review-sample.txt";
    const ORIGINAL: &[u8] = b"Original sample prose.\n";
    let profile = legacy_approval_profile();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1280.), px(1000.)));
    harness.update(|view, window, cx| {
        view.fixture = Some(Rc::new(
            fixture::start_editor_fixture(view.runtime.handle(), false).unwrap(),
        ));
        view.start_fixture(window, cx);
    });
    let id = harness.dial();
    harness.accept(id);
    let client = harness.read(|view, _| {
        view.sessions
            .iter()
            .find(|item| item.id == id)
            .unwrap()
            .transport
            .as_ref()
            .unwrap()
            .file_client()
    });
    harness.read(|view, _| {
        view.runtime
            .block_on(client.write_editor_new(DOCUMENT, ORIGINAL.to_vec()))
            .unwrap()
    });
    harness.update(|view, window, cx| view.open_mcp(window, cx));
    harness.click("启动 MCP");
    await_frame(&mut harness, "回环协议握手正常");
    harness.click("复制含令牌的连接地址");
    let endpoint = Zeroizing::new(harness.test.read_from_clipboard().unwrap().text().unwrap());
    let (address, token) = endpoint
        .strip_prefix("http://")
        .unwrap()
        .split_once('/')
        .unwrap();
    let address: SocketAddrV4 = address.parse().unwrap();
    assert!(address.ip().is_loopback());
    let path = Zeroizing::new(format!("/{token}"));
    let init = post(
        address,
        &path,
        "",
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"virtual-edit-test","version":"1"}}}),
    );
    let sid = init
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.eq_ignore_ascii_case("mcp-session-id"))
        .unwrap()
        .1
        .trim();
    let headers = format!("Mcp-Session-Id: {sid}\r\nMcp-Protocol-Version: 2025-11-25\r\n");
    assert!(
        post(
            address,
            &path,
            &headers,
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .starts_with("HTTP/1.1 202")
    );
    let send = |body| {
        let path = path.clone();
        let headers = headers.clone();
        let (send, receive) = mpsc::channel();
        thread::spawn(move || send.send(post(address, &path, &headers, body)).unwrap());
        receive
    };
    let sessions = send(
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"resources/read","params":{"uri":"myshelltool://sessions"}}),
    );
    await_frame(&mut harness, "共享当前已连接的会话元数据");
    harness.click("允许本次共享");
    let sessions = sessions.recv_timeout(Duration::from_secs(6)).unwrap();
    let asset = sessions
        .split(|c: char| !c.is_ascii_hexdigit())
        .find(|s| s.len() == 32 && *s != sid)
        .unwrap();
    harness.click("关闭 MCP 面板");
    harness.update(|view, window, cx| {
        let target = EditorTarget::Remote {
            client: client.clone(),
            path: DOCUMENT.into(),
            identity: Some("synthetic-fixture".into()),
        };
        view.editor
            .update(cx, |editor, cx| editor.open(target, window, cx));
    });
    harness.until("ordinary remote editor loaded", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    let content = "Revised sample prose.\n";
    let request = serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"sftp_write_file","arguments":{
        "asset_id":asset,"path":DOCUMENT,"intent":"Review the prose change","content":content
    }}});
    assert!(post(address, &path, &headers, request.clone()).contains("\"isError\":true"));
    harness.click("允许一次 MCP 文本建议");
    await_frame(&mut harness, "一次授权有效，最长 100 秒");
    let response = send(request);
    await_frame(&mut harness, "审阅 MCP 文本建议");
    harness.click("审阅 MCP 文本建议");
    await_frame(&mut harness, "应用到未保存草稿");
    harness.click("应用到未保存草稿");
    await_frame(&mut harness, "建议仅在草稿");
    assert_eq!(
        harness.read(|view, _| view
            .runtime
            .block_on(client.read_file(DOCUMENT, 128))
            .unwrap()),
        ORIGINAL
    );
    assert!(matches!(
        response.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    harness.click("保存");
    assert!(harness.test.has_pending_prompt());
    harness.test.simulate_prompt_answer("备份并保存");
    let deadline = Instant::now() + Duration::from_secs(6);
    let result = loop {
        harness
            .test
            .executor()
            .advance_clock(Duration::from_millis(160));
        harness.draw();
        if let Ok(reply) = response.try_recv() {
            break reply;
        }
        assert!(
            Instant::now() < deadline,
            "ordinary save did not produce a verified receipt"
        );
        thread::sleep(Duration::from_millis(10));
    };
    assert!(
        result.contains(&format!("写入 {} 字节", content.len()))
            && !result.contains(content.trim())
    );
    assert_eq!(
        harness.read(|view, _| view
            .runtime
            .block_on(client.read_file(DOCUMENT, 128))
            .unwrap()),
        content.as_bytes()
    );
    harness.click("备份");
    await_frame(&mut harness, "查看备份 1");
    harness.click(&format!("查看备份 1 · {} 字节", ORIGINAL.len()));
    await_frame(&mut harness, "只读备份");
    assert!(!harness.has_accessibility_text("允许一次 MCP 文本建议"));
    harness.click_button_by_id("关闭", "editor-close");
    assert!(harness.has_accessibility_text("允许一次 MCP 文本建议"));
}

#[test]
fn mcp_gui_file_approval_waits_for_verified_loopback_sftp_upload() {
    use myshelltool_desktop::files::mcp_transfer::Direction;
    struct Source(PathBuf);
    impl Drop for Source {
        fn drop(&mut self) {
            let _ = fs::remove_file(self.0.join("mcp-transfer-sample.txt"));
            let _ = fs::remove_dir(&self.0);
        }
    }
    let source = Source(
        PathBuf::from(option_env!("CARGO_TARGET_DIR").unwrap_or(env!("CARGO_MANIFEST_DIR")))
            .join(format!("mcp-synthetic-{:032x}", rand::random::<u128>())),
    );
    fs::create_dir(&source.0).unwrap();
    fs::write(
        source.0.join("mcp-transfer-sample.txt"),
        b"reviewed sample\n",
    )
    .unwrap();
    let profile = legacy_approval_profile();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1370.), px(1020.)));
    harness.update(|view, window, cx| view.start_fixture(window, cx));
    let id = harness.dial();
    harness.accept(id);
    harness.until("remote file listing", |view, cx| {
        view.sessions
            .iter()
            .find(|item| item.id == id)
            .unwrap()
            .files
            .read(cx)
            .loaded_remote_directory()
            == Some("/demo")
    });
    harness.click("双栏");
    harness.click("选目录");
    assert!(harness.test.did_prompt_for_paths());
    harness
        .test
        .simulate_path_prompt_response(|_| Some(vec![source.0.clone()]));
    await_frame(&mut harness, "mcp-transfer-sample.txt");
    let point = harness
        .window
        .update(&mut harness.test, |_, window, _| {
            window.harness_file_item_center("mcp-transfer-sample.txt")
        })
        .unwrap()
        .unwrap();
    VisualTestContext::from_window(harness.window, &harness.test)
        .simulate_click(point, Modifiers::default());
    let (pair, client) = harness
        .read(|view, cx| {
            view.sessions
                .iter()
                .find(|item| item.id == id)
                .unwrap()
                .files
                .read(cx)
                .mcp_transfer_pair(Direction::Upload)
        })
        .unwrap();
    harness.update(|view, window, cx| view.open_mcp(window, cx));
    harness.click("启动 MCP");
    await_frame(&mut harness, "回环协议握手正常");
    harness.click("启用本机文件传输许可");
    harness.click("核对当前选定的上传文件");
    await_frame(&mut harness, "单次文件传输已核对");
    harness.click("复制含令牌的连接地址");
    let token_url = Zeroizing::new(harness.test.read_from_clipboard().unwrap().text().unwrap());
    let (address, path) = token_url
        .strip_prefix("http://")
        .unwrap()
        .split_once('/')
        .unwrap();
    let address: SocketAddrV4 = address.parse().unwrap();
    assert!(address.ip().is_loopback());
    let path = Zeroizing::new(format!("/{path}"));
    let init = post(
        address,
        &path,
        "",
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"virtual-transfer-test","version":"1"}}}),
    );
    let sid = init
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.eq_ignore_ascii_case("mcp-session-id"))
        .unwrap()
        .1
        .trim();
    let headers = format!("Mcp-Session-Id: {sid}\r\nMcp-Protocol-Version: 2025-11-25\r\n");
    assert!(
        post(
            address,
            &path,
            &headers,
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .starts_with("HTTP/1.1 202")
    );
    let send = |body| {
        let path = path.clone();
        let headers = headers.clone();
        let (send, receive) = mpsc::channel();
        thread::spawn(move || send.send(post(address, &path, &headers, body)).unwrap());
        receive
    };
    let response = send(
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"resources/read","params":{"uri":"myshelltool://sessions"}}),
    );
    await_frame(&mut harness, "共享当前已连接的会话元数据");
    harness.click("允许本次共享");
    let sessions = response.recv_timeout(Duration::from_secs(6)).unwrap();
    let asset = sessions
        .split(|c: char| !c.is_ascii_hexdigit())
        .find(|s| s.len() == 32 && *s != sid)
        .unwrap()
        .to_owned();
    let body = serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"sftp_upload","arguments":{
        "asset_id":asset,"local_path":pair.local_text(),"remote_path":pair.remote,"intent":"Transfer the reviewed sample"
    }}});
    let response = send(body.clone());
    await_frame(&mut harness, "批准本次文件传输");
    assert!(matches!(
        response.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    assert!(
        harness
            .read(|view, _| view.runtime.block_on(client.stat(&pair.remote)).unwrap())
            .is_none()
    );
    harness.click("批准本次文件传输");
    let deadline = Instant::now() + Duration::from_secs(6);
    let result = loop {
        harness
            .test
            .executor()
            .advance_clock(Duration::from_millis(150));
        harness.draw();
        if let Ok(reply) = response.try_recv() {
            break reply;
        }
        assert!(Instant::now() < deadline, "upload receipt was not returned");
        thread::sleep(Duration::from_millis(10));
    };
    assert!(result.contains("completed") && !result.contains("reviewed sample"));
    assert_eq!(
        harness.read(|view, _| view
            .runtime
            .block_on(client.read_file(&pair.remote, 128))
            .unwrap()),
        b"reviewed sample\n"
    );
    assert!(post(address, &path, &headers, body).contains("\"isError\":true"));
    harness.click("关闭 MCP 面板");
}

#[test]
fn mcp_scope_uses_virtual_clicks_to_sample_capacity_and_approve_a_real_host_fingerprint() {
    use serde_json::json;
    const PAGE_PATH: &str = "/demo/mcp-page.txt";
    let profile = legacy_approval_profile();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(810.)));
    harness.update(|view, window, cx| view.start_fixture(window, cx));
    let id = harness.dial();
    harness.accept(id);
    harness.until(
        "initial SFTP listing before writing the preview source",
        |view, cx| {
            view.sessions
                .iter()
                .find(|session| session.id == id)
                .unwrap()
                .files
                .read(cx)
                .loaded_remote_directory()
                == Some("/demo")
        },
    );
    harness.read(|view, _| {
        let client = view
            .sessions
            .iter()
            .find(|session| session.id == id)
            .unwrap()
            .transport
            .as_ref()
            .unwrap()
            .file_client();
        view.runtime
            .block_on(client.write_editor_new(PAGE_PATH, "中文".as_bytes().to_vec()))
            .unwrap();
        let listing = view.runtime.block_on(client.list(Some("/demo"))).unwrap();
        assert!(listing.entries.iter().any(|entry| entry.path == PAGE_PATH));
    });
    harness.click("刷新");
    harness.until(
        "MCP source includes the synthetic file in the SFTP listing",
        |view, cx| {
            view.sessions
                .iter()
                .find(|session| session.id == id)
                .unwrap()
                .files
                .read(cx)
                .mcp_listing()
                .is_some_and(|directory| {
                    directory.listing.path == "/demo"
                        && directory
                            .listing
                            .entries
                            .iter()
                            .any(|entry| entry.path == PAGE_PATH)
                })
        },
    );
    let fingerprint =
        harness.read(|view, _| view.fixture.as_ref().unwrap().fingerprint().to_owned());
    await_frame(&mut harness, "mcp-page.txt");
    let center = harness
        .window
        .update(&mut harness.test, |_, window, _| {
            window.harness_file_item_center("mcp-page.txt")
        })
        .unwrap()
        .unwrap();
    VisualTestContext::from_window(harness.window, &harness.test)
        .simulate_click(center, Modifiers::default());
    harness.click("预览");
    await_frame(&mut harness, "确认此文本无敏感内容并选作 MCP 来源");
    harness.click("确认此文本无敏感内容并选作 MCP 来源");
    harness.update(|view, window, cx| view.open_mcp(window, cx));
    harness.click("启动 MCP");
    await_frame(&mut harness, "回环协议握手正常");
    harness.click("采集当前目录容量");
    await_frame(&mut harness, "当前用户可用 10240 字节");
    harness.click("复制含令牌的连接地址");
    let config = Zeroizing::new(harness.test.read_from_clipboard().unwrap().text().unwrap());
    let (address, path) = config
        .strip_prefix("http://")
        .unwrap()
        .split_once('/')
        .unwrap();
    let address: SocketAddrV4 = address.parse().unwrap();
    assert!(address.ip().is_loopback());
    let path = Zeroizing::new(format!("/{path}"));
    let init = post(
        address,
        &path,
        "",
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"virtual-mcp-fixture","version":"1"}
        }}),
    );
    let id = init
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.eq_ignore_ascii_case("mcp-session-id"))
        .unwrap()
        .1
        .trim();
    let headers = format!("Mcp-Session-Id: {id}\r\nMcp-Protocol-Version: 2025-11-25\r\n");
    let initialized = post(
        address,
        &path,
        &headers,
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    );
    assert!(initialized.starts_with("HTTP/1.1 202"));
    let body = serde_json::json!({"jsonrpc":"2.0","id":2,"method":"resources/read","params":{"uri":"myshelltool://known-hosts"}});
    let received = {
        let (send, receive) = mpsc::channel();
        let path = path.clone();
        let headers = headers.clone();
        let body = body.clone();
        thread::spawn(move || send.send(post(address, &path, &headers, body)).unwrap());
        receive
    };
    await_frame(&mut harness, "查看此会话已校验的服务器公钥指纹");
    assert!(matches!(
        received.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    harness.click("允许本次共享");
    let result = received.recv_timeout(Duration::from_secs(6)).unwrap();
    assert!(result.contains(&fingerprint));
    assert!(!result.contains("key_hex"));
    let send = |body| {
        let (send, receive) = mpsc::channel();
        let path = path.clone();
        let headers = headers.clone();
        thread::spawn(move || send.send(post(address, &path, &headers, body)).unwrap());
        receive
    };
    let sessions = send(
        json!({"jsonrpc":"2.0","id":3,"method":"resources/read","params":{"uri":"myshelltool://sessions"}}),
    );
    await_frame(&mut harness, "共享当前已连接的会话元数据");
    harness.click("允许本次共享");
    let sessions = sessions.recv_timeout(Duration::from_secs(6)).unwrap();
    let asset = sessions
        .split(|c: char| !c.is_ascii_hexdigit())
        .find(|s| s.len() == 32 && *s != id)
        .unwrap();
    let page = |offset| json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"sftp_read_file","arguments":{"asset_id":asset,"path":PAGE_PATH,"offset":offset,"maxBytes":4}}});
    let first = send(page(0));
    await_frame(&mut harness, "共享已选定的远程普通文本预览");
    assert!(matches!(first.try_recv(), Err(mpsc::TryRecvError::Empty)));
    harness.click("允许本次共享");
    assert!(
        first
            .recv_timeout(Duration::from_secs(6))
            .unwrap()
            .contains("offset=3")
    );
    let second = send(page(3));
    await_frame(&mut harness, "共享已选定的远程普通文本预览");
    assert!(matches!(second.try_recv(), Err(mpsc::TryRecvError::Empty)));
    harness.click("允许本次共享");
    let end = second.recv_timeout(Duration::from_secs(6)).unwrap();
    assert!(end.contains("EOF") && end.contains("\\n文"));
    harness.click("撤销当前共享范围");
    let revoked = post(address, &path, &headers, body);
    assert!(revoked.contains("\"error\"") && !revoked.contains(&fingerprint));
    let audit = profile.path.join("mcp-secrets/audit.json");
    let before = fs::read(&audit).unwrap();
    assert!(
        !before
            .windows(fingerprint.len())
            .any(|window| window == fingerprint.as_bytes())
    );
    let records = serde_json::from_slice::<Vec<serde_json::Value>>(&before).unwrap();
    assert_eq!(records.last().unwrap()["outcome"], "refused");
    await_frame(&mut harness, &format!("匹配 {} 条", records.len()));
    assert!(harness.has_accessibility_text("参数摘要"));
    assert!(harness.has_accessibility_text("已批准/完成"));
    assert!(harness.has_accessibility_text("已拒绝"));
    assert!(harness.has_accessibility_text("未认证"));
    harness.click("清理审计…");
    assert!(harness.test.has_pending_prompt());
    harness.test.simulate_prompt_answer("取消");
    harness.draw();
    assert_eq!(fs::read(&audit).unwrap(), before);
    harness.click("清理审计…");
    harness.test.simulate_prompt_answer("清理已核对记录");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        harness.draw();
        if fs::read(&audit).is_ok_and(|bytes| bytes == b"[]") {
            break;
        }
        assert!(Instant::now() < deadline, "confirmed audit clear completed");
        thread::sleep(Duration::from_millis(10));
    }
    harness.click("停止 MCP");
}

#[test]
fn statusbar_mcp_badge_opens_panel_tracks_health_and_stops_on_shutdown() {
    use myshelltool_desktop::mcp_panel::McpAvailability;

    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(744.)));
    assert!(harness.read(|view, _| view.mcp_panel.is_none()));
    assert!(harness.has_accessibility_text("MCP 不可用"));

    harness.click_button_by_id("MCP 不可用", "statusbar-mcp-status");
    await_frame(&mut harness, "启动 MCP");
    let panel = harness.read(|view, _| view.mcp_panel.as_ref().unwrap().clone());
    assert!(harness.read(|_, cx| panel.read(cx).is_presented() && !panel.read(cx).is_embedded()));

    harness.click("启动 MCP");
    await_frame(&mut harness, "MCP 可用");
    assert_eq!(
        harness.read(|_, cx| panel.read(cx).availability()),
        McpAvailability::Available
    );

    harness.click("关闭 MCP 面板");
    assert!(harness.has_accessibility_text("MCP 可用"));

    harness.update(|view, _, cx| view.stop_mcp_for_shutdown(cx));
    harness.draw();
    assert_eq!(
        harness.read(|_, cx| panel.read(cx).availability()),
        McpAvailability::Unavailable
    );
    assert!(harness.has_accessibility_text("MCP 不可用"));
}

#[test]
fn mcp_saved_grant_reuses_gui_then_opens_background_only_after_authorization() {
    use serde_json::json;
    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    let (fixture, send) = start_saved_asset_mcp(&mut h, true);
    h.test
        .simulate_window_resize(h.window, size(px(1250.), px(1820.)));
    h.click("编辑附加授权范围");
    await_frame(&mut h, "全部授权 · 开");
    h.click("全部授权 · 开");
    await_frame(&mut h, "全部授权 · 关");
    h.click("全部授权 · 关");
    h.click("sudo · 不提权");
    await_frame(&mut h, "仅免密");
    h.click("仅免密");
    h.click("保存授权范围");
    await_frame(&mut h, "确认保存范围变更");
    h.click("确认保存范围变更");
    await_frame(&mut h, "已保存范围");
    h.click("关闭 MCP 面板");
    let list = |h: &mut Harness, id: u64, expected: &str| {
        let request = send(
            json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"list_assets","arguments":{}}}),
        );
        let reply = await_reply(h, request, "listing granted assets");
        let message = reply
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|value| value["id"] == id)
            .unwrap();
        let data: serde_json::Value =
            serde_json::from_str(message["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(data["count"], 1);
        assert_eq!(data["assets"][0]["sudo"], expected);
        data["assets"][0].clone()
    };
    let asset = list(&mut h, 2, "passwordless");
    assert_eq!(asset["status"], "Connected");
    let call = |id: u64, asset: &serde_json::Value, command: &str, sudo: bool| {
        send(
            json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
                "name":"ssh_exec","arguments":{"asset_id":asset["id"],"command":command,"sudo":sudo,"intent":"synthetic read"}
            }}),
        )
    };
    let before = fixture.accepted_connections_for_test();
    let reply = await_reply(&mut h, call(3, &asset, "whoami", false), "reading via GUI");
    assert!(reply.contains("sample-account"));
    assert_eq!(fixture.accepted_connections_for_test(), before);
    h.update(|view, window, cx| view.close_tab(view.active_id.unwrap(), window, cx));
    let asset = list(&mut h, 4, "passwordless");
    assert_eq!(asset["status"], "Idle");
    let rejected = await_reply(&mut h, call(5, &asset, "rm -rf /", true), "hard block");
    assert!(rejected.contains("毁灭性"));
    let denied = call(6, &asset, "whoami; uptime", false);
    await_frame(&mut h, "批准并执行命令");
    assert!(!h.has_accessibility_text("编辑附加授权范围"));
    h.click("拒绝");
    assert!(await_reply(&mut h, denied, "refusal").contains("isError"));
    assert_eq!(fixture.accepted_connections_for_test(), before);
    let request = call(7, &asset, "whoami", true);
    await_frame(&mut h, "批准并执行命令");
    assert!(!h.has_accessibility_text("本次 sudo 密码"));
    h.click("批准并执行命令");
    let reply = await_reply(&mut h, request, "SSH background sudo");
    assert!(reply.contains("passwordless-account"));
    assert_eq!(fixture.accepted_connections_for_test(), before + 1);
    let change_policy = |h: &mut Harness, label: &str| {
        h.test.executor().advance_clock(Duration::from_millis(900));
        h.draw();
        h.update(|view, window, cx| view.open_mcp(window, cx));
        await_frame(h, "编辑附加授权范围");
        h.click("编辑附加授权范围");
        let current = if label == "服务器认证" { "sudo · 仅免密" } else { "sudo · 服务器认证" };
        await_frame(h, current);
        h.click(current);
        await_frame(h, label);
        h.click(label);
        h.click("保存授权范围");
        await_frame(h, "确认保存范围变更");
        h.click("确认保存范围变更");
        await_frame(h, "已保存范围");
        h.click("关闭 MCP 面板");
    };
    change_policy(&mut h, "服务器认证");
    let stale = await_reply(&mut h, call(8, &asset, "whoami", false), "old grant");
    assert!(stale.contains("isError"));
    let asset = list(&mut h, 9, "server");
    let request = call(10, &asset, "sudo whoami", false);
    await_frame(&mut h, "批准并执行命令");
    h.click("批准并执行命令");
    let reply = await_reply(&mut h, request, "server-authorized sudo");
    assert!(reply.contains("server-authorized-account"));
    change_policy(&mut h, "不提权");
    let asset = list(&mut h, 11, "disabled");
    let reply = await_reply(&mut h, call(12, &asset, "whoami", true), "sudo disabled");
    assert!(reply.contains("未允许本次托管 sudo"));
    assert_eq!(fixture.accepted_connections_for_test(), before + 2);
    assert_eq!(fixture.shell_requests_for_test(), 1);
    assert_eq!(fixture.sudo_input_attempts_for_test(), 0);
}

#[test]
fn mcp_shell_managed_service_uses_one_local_password_and_never_passes_it_to_mcp() {
    use serde_json::json;
    let profile = legacy_approval_profile();
    let mut h = Harness::open(&profile);
    let (fixture, send) = start_saved_asset_mcp(&mut h, false);
    let asset = current_asset(&mut h, &send, 2);
    h.click("关闭 MCP 面板");
    let request = send(
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
            "name":"ssh_exec","arguments":{"asset_id":asset,"command":"sudo systemctl restart sample.service","intent":"synthetic service review"}
        }}),
    );
    await_frame(&mut h, "使用 sudo");
    h.click("使用 sudo");
    await_frame(&mut h, "本次 sudo 密码");
    let input = h
        .window
        .update(&mut h.test, |_, window, _| {
            window.harness_input_center("本次 sudo 密码")
        })
        .unwrap()
        .unwrap();
    VisualTestContext::from_window(h.window, &h.test).simulate_click(input, Modifiers::default());
    h.test.simulate_input(h.window, "fixturesudopassword");
    h.draw();
    h.click("确认以 sudo 执行");
    let reply = await_reply(&mut h, request, "managed shell sudo");
    assert!(reply.contains("verifiedService"));
    assert!(!reply.contains("fixturesudopassword"));
    assert_eq!(fixture.sudo_input_attempts_for_test(), 1);
    let audit = fs::read_to_string(profile.path.join("mcp-secrets/audit.json")).unwrap();
    assert!(!audit.contains("fixturesudopassword"));
}

#[test]
fn saved_service_credential_runs_only_listed_service_without_prompt() {
    use serde_json::json;
    use myshelltool_desktop::auth::ServiceCredential;
    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    let (fixture, send) = start_saved_asset_mcp(&mut h, true);
    h.read(|view, _| {
        let asset = view.asset_book.entries().assets.iter().find(|a|a.id=="saved-maintenance-loopback").unwrap();
        let store = view.identity_store.as_ref().unwrap();
        ServiceCredential::edit(store, Some(asset), Some(asset), "sample.service", "fixturesudopassword", ||Ok(())).unwrap();
    });
    let list = |h:&mut Harness,id:u64| {
        let request=send(json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"list_assets","arguments":{}}}));
        let response=await_reply(h,request,"automatic listing");
        let message=response.lines().filter_map(|line|line.strip_prefix("data: ")).filter_map(|line|serde_json::from_str::<serde_json::Value>(line).ok()).find(|v|v["id"]==id).unwrap();
        let data:serde_json::Value=serde_json::from_str(message["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(data["count"],1);
        data["assets"][0].clone()
    };
    h.test.simulate_window_resize(h.window, size(px(1250.), px(1820.)));
    h.click("编辑附加授权范围");
    await_frame(&mut h,"sudo · 不提权");
    h.click("sudo · 不提权");
    h.click("本机代用");
    h.click("保存授权范围");
    await_frame(&mut h,"确认保存范围变更");
    h.click("确认保存范围变更");
    await_frame(&mut h,"已保存范围");
    h.click("关闭 MCP 面板");
    let asset=list(&mut h,3);
    assert_eq!(asset["sudo"],"saved");
    for (id,command,allowed) in [(4,"sudo systemctl restart other.service",false),(5,"sudo whoami",false),(6,"sudo systemctl restart sample.service",true)] {
        let request=send(json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"ssh_exec","arguments":{"asset_id":asset["id"],"command":command,"intent":"synthetic service review"}}}));
        let reply=await_reply(&mut h, request, "saved service");
        assert_eq!(reply.contains("verifiedService"),allowed);
        assert!(!reply.contains("fixturesudopassword"));
    }
    assert_eq!(fixture.sudo_input_attempts_for_test(),1);
    for file in ["mcp-secrets/audit.json","connection-assets.json","native-mcp-scope.json"] {
        assert!(!fs::read_to_string(profile.path.join(file)).unwrap().contains("fixturesudopassword"));
    }
}
