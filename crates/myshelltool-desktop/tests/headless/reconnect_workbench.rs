#![cfg(windows)]

use super::*;
use myshelltool_desktop::transport::fixture::{self, Fixture};

fn start_saved_connection(profile: &Profile) -> (Harness, Fixture, usize) {
    start_saved_connection_with(profile, fixture::start_reconnect_test)
}

fn start_saved_connection_with(
    profile: &Profile,
    start_fixture: fn(&tokio::runtime::Handle) -> std::io::Result<Fixture>,
) -> (Harness, Fixture, usize) {
    let mut h = Harness::open(profile);
    h.test
        .simulate_window_resize(h.window, size(px(1168.), px(744.)));
    let server = h.update(|view, window, cx| {
        let server = start_fixture(view.runtime.handle()).unwrap();
        assert_eq!(fixture::HOST, "127.0.0.1");
        let id = "saved-loopback";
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
            "Saved loopback".into(),
            fixture::HOST.into(),
            server.port(),
            fixture::USERNAME.into(),
            String::new(),
        );
        asset.credential_id = Some(credential);
        asset.keepalive_interval_secs = Some(1);
        view.asset_book
            .change(|store| {
                store.assets.push(asset);
                Ok(())
            })
            .unwrap();
        view.allow_remote = true; // This harness dials only the listener created above.
        view.preferences.auto_reconnect = true;
        view.select_asset(id, window, cx);
        server
    });
    let id = h.dial();
    h.update(|view, window, cx| view.remember_host_key_focus.focus(window, cx));
    h.keys("enter");
    h.until("authenticated pinned SSH", |view, _| {
        view.sessions.iter().any(|session| {
            session.id == id
                && matches!(session.state, SessionState::Connected)
                && session.reconnect_evidence.is_some()
        })
    });
    assert_eq!(server.authentication_attempts_for_test(), 1);
    (h, server, id)
}

fn waiting(h: &mut Harness, id: usize) -> Instant {
    h.until("wait for transport loss and schedule backoff", |view, _| {
        view.sessions.iter().any(|session| {
            session.id == id && matches!(session.state, SessionState::ReconnectWaiting(_))
        })
    });
    h.read(|view, _| match &view.sessions[0].state {
        SessionState::ReconnectWaiting(plan) => plan.deadline,
        _ => unreachable!(),
    })
}

#[cfg(feature = "mcp")]
#[test]
fn mcp_workbench_revokes_saved_asset_scope_after_changes_from_another_window() {
    use myshelltool_core::mcp_scope::McpScope;
    use myshelltool_desktop::mcp::McpScopeStore;

    let profile = Profile::new();
    let (mut h, _server, id) = start_saved_connection(&profile);
    h.update(|view, _, cx| view.open_additional_window(cx));
    h.draw();
    let child = h
        .test
        .windows()
        .into_iter()
        .find(|handle| *handle != h.window)
        .expect("second workbench for the same profile");
    let update_other = |h: &mut Harness, change: fn(&mut Workbench, &mut Context<Workbench>)| {
        child
            .update(&mut h.test, |root, _, cx| {
                let root = root.downcast::<gpui_kit::base::Root>().unwrap();
                let view = root
                    .read(cx)
                    .view()
                    .clone()
                    .downcast::<Workbench>()
                    .unwrap();
                view.update(cx, change);
            })
            .unwrap();
    };
    let bind = |h: &mut Harness| {
        h.update(|view, window, cx| {
            window.activate_window();
            view.open_mcp(window, cx);
        });
        h.draw();
        assert!(h.read(|view, cx| {
            view.mcp_session == Some(id)
                && view
                    .mcp_panel
                    .as_ref()
                    .is_some_and(|panel| panel.read(cx).has_session_scope())
                && view
                    .mcp_asset_proof
                    .as_ref()
                    .is_some_and(|proof| proof.is_current())
        }));
        h.click("关闭 MCP 面板");
    };
    let revoked = |h: &mut Harness| {
        h.until("shared scope is revoked in source workbench", |view, cx| {
            view.mcp_session.is_none()
                && view.mcp_asset_proof.is_none()
                && view
                    .mcp_panel
                    .as_ref()
                    .is_some_and(|panel| !panel.read(cx).has_session_scope())
        });
    };

    bind(&mut h);
    let old_proof = h.read(|view, _| view.mcp_asset_proof.clone().unwrap());
    update_other(&mut h, |view, cx| {
        view.asset_book
            .change(|store| {
                store.assets[0].group = "合成组/子组".into();
                Ok(())
            })
            .unwrap();
        view.publish_assets_changed(cx);
    });
    assert!(!old_proof.is_current());
    revoked(&mut h);
    bind(&mut h);
    let before = h.read(|view, _| view.asset_book.entries().clone());
    update_other(&mut h, |view, cx| {
        // Rotating only the saved credential leaves public asset JSON unchanged.
        view.identity_store
            .as_ref()
            .unwrap()
            .secret_store_for_asset_edit()
            .unwrap()
            .save("saved-loopback:password", "rotated-synthetic-password")
            .unwrap();
        view.publish_assets_changed(cx);
    });
    revoked(&mut h);
    assert!(h.read(|view, _| view.asset_book.entries() == &before));

    bind(&mut h);
    update_other(&mut h, |view, _| {
        let policy = McpScopeStore::for_profile(view.asset_book.data_directory().unwrap());
        view.runtime.block_on(async {
            let reviewed = policy.read().await;
            policy
                .save(
                    &reviewed,
                    McpScope {
                        allowed_groups: vec!["合成组".into()],
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        });
    });
    revoked(&mut h);
    assert!(h.read(|view, _| matches!(view.sessions[0].state, SessionState::Connected)));
}

#[test]
fn window_handoff_keeps_conflict_details_without_authorizing_the_new_panel() {
    let profile = Profile::new();
    let (mut h, _server, id) = start_saved_connection(&profile);
    let source = profile.path.join("hello.txt");
    fs::write(&source, b"synthetic handoff conflict").unwrap();
    h.until("loopback SFTP before handoff", |view, cx| {
        view.sessions[0].files.read(cx).loaded_remote_directory() == Some("/demo")
    });
    h.click("上传");
    h.test.simulate_path_prompt_response(|_| Some(vec![source]));
    h.until("original panel can address its conflict", |view, cx| {
        view.sessions[0]
            .files
            .read(cx)
            .has_actionable_conflict_for_test()
    });
    let original_files = h.read(|view, _| view.sessions[0].files.clone());
    h.update(|view, window, cx| view.handoff_session(id, window, cx));
    h.draw();
    let child = h
        .test
        .windows()
        .into_iter()
        .find(|handle| *handle != h.window)
        .expect("session's target window");
    let panel = child
        .update(&mut h.test, |root, window, cx| {
            let root = root.downcast::<gpui_kit::base::Root>().unwrap();
            let workbench = root
                .read(cx)
                .view()
                .clone()
                .downcast::<Workbench>()
                .unwrap();
            workbench.update(cx, |view, cx| {
                assert_ne!(view.sessions[0].files, original_files);
                assert!(!view.sessions[0].files_open && !view.sessions[0].files_attached);
                assert_eq!(
                    view.sessions[0]
                        .files
                        .read(cx)
                        .transfer_overview()
                        .attention,
                    1
                );
                view.toggle_files(id, window, cx);
                view.sessions[0].files.clone()
            })
        })
        .unwrap();
    let start = Instant::now();
    loop {
        h.test.run_until_parked();
        if h.test
            .read(|cx| panel.read(cx).loaded_remote_directory() == Some("/demo"))
        {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(8),
            "waiting for target window SFTP"
        );
        thread::sleep(Duration::from_millis(5));
    }
    assert!(h.test.read(|cx| {
        let panel = panel.read(cx);
        panel.transfer_overview().attention == 1 && !panel.has_actionable_conflict_for_test()
    }));
}

#[test]
fn collapsing_monitor_during_backoff_clears_sampling_intent() {
    let profile = Profile::new();
    let (mut h, server, id) = start_saved_connection(&profile);
    h.update(|view, window, cx| {
        view.set_summary_collapsed(false, window, cx);
        view.start_monitor(id, window, cx);
    });
    h.until("monitor running before interruption", |view, cx| {
        view.sessions[0].monitor.read(cx).mcp_snapshot().is_some()
    });
    server.interrupt_connections_for_test();
    waiting(&mut h, id);
    h.update(|view, window, cx| {
        view.set_summary_collapsed(true, window, cx);
        view.set_summary_collapsed(false, window, cx);
    });
    h.until(
        "file intent restored after collapsing summary",
        |view, cx| {
            matches!(view.sessions[0].state, SessionState::Connected)
                && view.sessions[0].files_open
                && view.sessions[0].files.read(cx).loaded_remote_directory() == Some("/demo")
        },
    );
    assert!(!h.read(|view, cx| view.sessions[0].monitor.read(cx).is_sampling()));
}

#[test]
fn abrupt_loopback_loss_reattaches_the_same_tab_and_short_recovery_does_not_reset_backoff() {
    let profile = Profile::new();
    let (mut h, server, id) = start_saved_connection(&profile);
    h.update(|view, window, cx| {
        view.set_summary_collapsed(false, window, cx);
        view.start_monitor(id, window, cx);
    });
    h.until("initial SFTP and monitor", |view, cx| {
        let session = &view.sessions[0];
        session.files.read(cx).mcp_listing().is_some()
            && session.monitor.read(cx).mcp_snapshot().is_some()
    });
    let terminal = h.read(|view, _| view.sessions[0].terminal.clone());
    server.interrupt_connections_for_test();
    let first = waiting(&mut h, id);
    assert!(first > Instant::now() && first - Instant::now() <= Duration::from_secs(1));
    assert_eq!(server.authentication_attempts_for_test(), 1);
    assert!(h.read(|view, cx| {
        let session = &view.sessions[0];
        !session.files_open
            && session.files.read(cx).loaded_remote_directory().is_none()
            && !session.monitor.read(cx).is_sampling()
    }));
    h.until("real SSH returns after first retry", |view, cx| {
        let tab = &view.sessions[0];
        tab.id == id
            && tab.terminal == terminal
            && tab.files_open
            && matches!(tab.state, SessionState::Connected)
            && tab.files.read(cx).mcp_listing().is_some()
    });
    h.until("fresh monitor on reattached SSH", |view, cx| {
        view.sessions[0].monitor.read(cx).mcp_snapshot().is_some()
    });
    let sample = h.read(|view, cx| view.sessions[0].monitor.read(cx).mcp_snapshot().unwrap().0);
    assert!(
        sample.cpu_usage.is_none()
            && sample.net_rx_bytes_per_sec.is_none()
            && sample.disk_read_bytes_per_sec.is_none()
    );
    assert_eq!(server.authentication_attempts_for_test(), 2);
    server.interrupt_connections_for_test();
    let second = waiting(&mut h, id);
    assert!(second.saturating_duration_since(Instant::now()) > Duration::from_secs(1));
    h.update(|view, _, cx| view.disconnect(id, cx));
    thread::sleep(second.saturating_duration_since(Instant::now()) + Duration::from_millis(50));
    h.update(|view, window, cx| view.poll_events(window, cx));
    assert!(h.read(|view, _| matches!(view.sessions[0].state, SessionState::Closed)));
    assert_eq!(server.authentication_attempts_for_test(), 2);
    h.click("重新连接");
    h.until("manual connection after explicit stop", |view, _| {
        matches!(view.sessions[0].state, SessionState::Connected)
    });
    assert!(
        h.read(|view, cx| !view.sessions[0].files_open
            && !view.sessions[0].monitor.read(cx).is_sampling())
    );
}

#[test]
fn manual_retry_after_unexpected_loss_preserves_only_read_only_view_intent_and_queue_records() {
    let profile = Profile::new();
    let (mut h, server, id) = start_saved_connection(&profile);
    let source = profile.path.join("hello.txt");
    fs::write(&source, b"sealed synthetic conflict").unwrap();
    h.update(|view, window, cx| {
        view.toggle_reconnect(id, cx);
        view.set_summary_collapsed(false, window, cx);
        view.start_monitor(id, window, cx);
    });
    h.until("verified file pane", |view, cx| {
        view.sessions[0].files.read(cx).loaded_remote_directory() == Some("/demo")
    });
    let original = h.read(|view, _| {
        let client = view.sessions[0].transport.as_ref().unwrap().file_client();
        view.runtime
            .block_on(client.read_file("/demo/hello.txt", 128))
            .unwrap()
    });
    h.click("上传");
    h.test.simulate_path_prompt_response(|_| Some(vec![source]));
    h.until("conflict remains queued", |view, cx| {
        view.sessions[0]
            .files
            .read(cx)
            .transfer_overview()
            .attention
            == 1
    });
    h.until("initial monitor sample", |view, cx| {
        view.sessions[0].monitor.read(cx).has_history()
    });
    h.click("暂停");
    #[cfg(feature = "mcp")]
    {
        h.update(|view, window, cx| view.open_mcp(window, cx));
        h.click("关闭 MCP 面板");
        assert!(h.read(|view, _| view.mcp_session == Some(id)));
    }
    server.interrupt_connections_for_test();
    h.until("lost connection with auto retry disabled", |view, _| matches!(&view.sessions[0].state, SessionState::Failed(error) if error.contains("网络")));
    assert!(h.read(|view, cx| {
        let session = &view.sessions[0];
        !session.files_open
            && session.files.read(cx).loaded_remote_directory().is_none()
            && session.files.read(cx).transfer_overview().attention == 1
            && session.monitor.read(cx).has_history()
    }));
    #[cfg(feature = "mcp")]
    assert!(h.read(|view, _| view.mcp_session.is_none()));
    h.click("重试");
    h.until("manually rebound file pane", |view, cx| {
        let session = &view.sessions[0];
        matches!(session.state, SessionState::Connected)
            && session.files_open
            && session.files.read(cx).loaded_remote_directory() == Some("/demo")
    });
    h.read(|view, cx| {
        let session = &view.sessions[0];
        assert!(!session.auto_reconnect && !session.monitor.read(cx).is_sampling());
        assert!(!session.monitor.read(cx).has_history());
        assert_eq!(session.files.read(cx).transfer_overview().attention, 1);
        let client = session.transport.as_ref().unwrap().file_client();
        assert_eq!(
            view.runtime
                .block_on(client.read_file("/demo/hello.txt", 128))
                .unwrap(),
            original
        );
    });
    #[cfg(feature = "mcp")]
    assert!(h.read(|view, _| view.mcp_session.is_none()));
    assert_eq!(server.authentication_attempts_for_test(), 2);
}

#[test]
fn close_prompt_suspends_network_retry_and_refused_authentication_does_not_retry_again() {
    let profile = Profile::new();
    let (mut h, server, id) = start_saved_connection(&profile);
    server.reject_password_for_test(true);
    server.interrupt_connections_for_test();
    let deadline = waiting(&mut h, id);
    assert!(!VisualTestContext::from_window(h.window, &h.test).simulate_close());
    assert!(h.test.has_pending_prompt());
    thread::sleep(deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(50));
    h.update(|view, window, cx| view.poll_events(window, cx));
    assert_eq!(server.authentication_attempts_for_test(), 1);
    h.test.simulate_prompt_answer("保留窗口");
    h.draw();
    h.until("authentication rejection is terminal", |view, _| {
        matches!(&view.sessions[0].state, SessionState::Failed(error) if error.contains("认证失败"))
    });
    let rejected = server.authentication_attempts_for_test();
    assert_eq!(rejected, 2);
    h.update(|view, window, cx| view.poll_events(window, cx));
    assert_eq!(server.authentication_attempts_for_test(), rejected);
    assert!(VisualTestContext::from_window(h.window, &h.test).simulate_close());
}

#[test]
fn closing_during_a_pending_retry_discards_the_old_transport_before_resuming() {
    let profile = Profile::new();
    let (mut h, server, id) = start_saved_connection(&profile);
    server.pause_authentication_for_test(true);
    server.interrupt_connections_for_test();
    waiting(&mut h, id);
    h.until(
        "the retry reached the paused SSH authentication",
        |view, _| {
            matches!(view.sessions[0].state, SessionState::Connecting)
                && server.authentication_attempts_for_test() == 2
        },
    );
    assert!(!VisualTestContext::from_window(h.window, &h.test).simulate_close());
    assert!(h.test.has_pending_prompt());
    assert!(h.read(|view, _| {
        view.sessions[0].transport.is_none()
            && matches!(view.sessions[0].state, SessionState::ReconnectWaiting(_))
    }));
    server.pause_authentication_for_test(false);
    let deadline = waiting(&mut h, id);
    thread::sleep(deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(50));
    h.update(|view, window, cx| view.poll_events(window, cx));
    assert!(h.read(|view, _| view.sessions[0].transport.is_none()));
    assert_eq!(server.authentication_attempts_for_test(), 2);
    h.test.simulate_prompt_answer("保留窗口");
    h.draw();
    h.until("a distinct retry reattached the original tab", |view, _| {
        view.sessions[0].id == id && matches!(view.sessions[0].state, SessionState::Connected)
    });
    assert_eq!(server.authentication_attempts_for_test(), 3);
}

#[test]
fn repairing_corrupt_assets_and_confirming_import_never_launches_a_connection() {
    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    let asset_path = profile.path.join("connection-assets.json");
    fs::write(&asset_path, b"{").unwrap();
    let mut h = Harness::open(&profile);
    h.test
        .simulate_window_resize(h.window, size(px(1168.), px(744.)));
    h.click("重新读取资产");
    assert_eq!(fs::read(&asset_path).unwrap(), b"{");
    fs::write(&asset_path, br#"{"assets":[],"groups":[]}"#).unwrap();
    h.click("重新读取资产");
    assert!(h.has_accessibility_text("添加第一个连接"));
    let server =
        h.update(|view, _, _| fixture::start_reconnect_test(view.runtime.handle()).unwrap());
    let config = profile.path.join("config");
    fs::write(
        &config,
        format!(
            "Host local-fixture\nHostName {}\nUser {}\nPort {}\n",
            fixture::HOST,
            fixture::USERNAME,
            server.port()
        ),
    )
    .unwrap();
    h.click("导入连接");
    assert!(h.test.did_prompt_for_paths());
    h.test.simulate_path_prompt_response(|_| Some(vec![config]));
    let start = Instant::now();
    while !h.has_accessibility_text("确认导入") {
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(5));
    }
    h.click("确认导入");
    assert!(
        h.read(|view, _| view.sessions.is_empty() && view.asset_book.entries().assets.len() == 1)
    );
    assert_eq!(server.accepted_connections_for_test(), 0);
    assert_eq!(server.authentication_attempts_for_test(), 0);
}

#[test]
fn refusing_then_retrying_the_builtin_fixture_keeps_the_terminal_and_reapproves_the_key() {
    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    h.test
        .simulate_window_resize(h.window, size(px(1168.), px(744.)));
    h.update(|view, window, cx| view.start_fixture(window, cx));
    let id = h.dial();
    let terminal = h.read(|view, _| view.sessions[0].terminal.clone());
    h.keys("enter");
    assert!(h.read(|view, _| matches!(view.sessions[0].state, SessionState::Closed)));
    assert!(h.read(|view, _| !view.allow_remote));
    h.click("重新连接");
    h.until("fixture still presents a host key", |view, _| {
        matches!(view.sessions[0].state, SessionState::AwaitingHostKey(_))
    });
    h.accept(id);
    h.read(|view, _| {
        view.sessions[0]
            .transport
            .as_ref()
            .unwrap()
            .try_send_input(b"retainedecho\r\n")
            .unwrap();
    });
    h.until("SSH echo in the terminal grid", |_, cx| {
        terminal.read(cx).contains_output_for_test("retainedecho")
    });
    h.update(|view, _, cx| view.disconnect(id, cx));
    h.click("重新连接");
    h.until("new handshake after disconnect", |view, _| {
        matches!(view.sessions[0].state, SessionState::AwaitingHostKey(_))
    });
    h.accept(id);
    assert!(h.read(|_, cx| terminal.read(cx).contains_output_for_test("retainedecho")));
    assert!(h.read(|view, _| view.sessions.len() == 1
        && view.sessions[0].id == id
        && view.sessions[0].terminal == terminal));
}

#[test]
fn manual_retry_cancels_a_waiting_automatic_attempt_and_failure_can_close_the_original_tab() {
    let profile = Profile::new();
    let (mut h, server, id) = start_saved_connection(&profile);
    let terminal = h.read(|view, _| view.sessions[0].terminal.clone());
    server.interrupt_connections_for_test();
    let deadline = waiting(&mut h, id);
    server.reject_password_for_test(true);
    h.click("重新连接");
    h.until("manual authentication failure", |view, _| {
        matches!(&view.sessions[0].state, SessionState::Failed(error) if error.contains("认证失败"))
    });
    thread::sleep(deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(50));
    h.update(|view, window, cx| view.poll_events(window, cx));
    assert_eq!(server.authentication_attempts_for_test(), 2);
    assert!(h.read(|view, _| view.sessions.len() == 1 && view.sessions[0].terminal == terminal));
    assert!(h.has_accessibility_text("重试"));
    h.click("关闭当前标签");
    assert!(h.read(|view, _| view.sessions.is_empty()));
}

#[test]
fn changed_assets_or_retry_form_identity_cannot_connect_from_the_old_tab() {
    let profile = Profile::new();
    let (mut h, server, id) = start_saved_connection(&profile);
    h.update(|view, _, cx| view.disconnect(id, cx));
    h.click("更改认证方式");
    assert!(h.read(|view, _| view.retry_tab == Some(id)));
    h.update(|view, window, cx| {
        view.form.password.update(cx, |state, cx| {
            state.set_value("synthetic-unused-password", window, cx)
        });
        view.form.username.update(cx, |state, cx| {
            state.set_value("different-user", window, cx)
        });
        view.connect(window, cx);
    });
    assert!(h.read(|view, _| view.form_error.is_some()));
    h.click("取消本次重试");
    assert!(h.read(|view, cx| view.retry_tab.is_none()
        && view.form.asset.is_none()
        && view.form.password.read(cx).value().is_empty()));
    h.click("更改认证方式");
    h.update(|view, window, cx| {
        view.form.private_key.update(cx, |state, cx| {
            state.set_value("synthetic-unused-key-path", window, cx)
        });
        view.form.passphrase.update(cx, |state, cx| {
            state.set_value("synthetic-unused-passphrase", window, cx)
        });
    });
    h.click("收起连接表单");
    assert!(h.read(|view, cx| view.retry_tab.is_none()
        && !view.form_expanded
        && view.form.private_key.read(cx).value().is_empty()
        && view.form.passphrase.read(cx).value().is_empty()));
    h.update(|view, _, _| {
        view.asset_book
            .change(|store| {
                store.assets[0].username = "new-asset-user".into();
                Ok(())
            })
            .unwrap();
    });
    h.click("重新连接");
    assert!(h.read(|view, _| view.window_notice
        == Some("原会话的资产、用户或跳板已变化。请核对后新建会话。")
        && view.sessions[0].id == id
        && matches!(view.sessions[0].state, SessionState::Closed)));
    assert_eq!(server.accepted_connections_for_test(), 1);
}

#[test]
fn failed_tab_explains_authentication_and_can_choose_another_method_before_retrying() {
    let profile = Profile::new();
    let (mut h, server, id) =
        start_saved_connection_with(&profile, fixture::start_retry_authentication_test);
    h.test
        .simulate_window_resize(h.window, size(px(1168.), px(850.)));
    let terminal = h.read(|view, _| view.sessions[0].terminal.clone());
    h.update(|view, _, cx| view.disconnect(id, cx));
    server.reject_password_for_test(true);
    h.click("重新连接");
    h.until("password failure", |view, _| {
        matches!(view.sessions[0].state, SessionState::Failed(_))
    });
    assert!(h.has_accessibility_text("SSH 认证失败"));
    h.click("更改认证方式");
    h.click("私钥");
    h.click("在当前标签重新连接");
    assert!(h.has_accessibility_text("请选择本机私钥"));
    assert_eq!(server.authentication_attempts_for_test(), 2);
    h.click("交互");
    h.click("在当前标签重新连接");
    for response in ["o n e", "t w o"] {
        h.until("keyboard authentication prompt", |view, _| {
            matches!(view.sessions[0].state, SessionState::AwaitingKeyboard(_))
        });
        fill_import_input(&mut h, "认证输入 1", response);
        h.click("提交认证");
    }
    h.until("fresh authentication in original tab", |view, _| {
        view.sessions.len() == 1
            && view.sessions[0].id == id
            && view.sessions[0].terminal == terminal
            && matches!(view.sessions[0].state, SessionState::Connected)
    });
    assert_eq!(server.authentication_attempts_for_test(), 3);
}

fn open_import(h: &mut Harness, path: PathBuf) {
    h.click("导入连接");
    assert!(h.test.did_prompt_for_paths());
    h.test.simulate_path_prompt_response(|_| Some(vec![path]));
    let start = Instant::now();
    while !h.has_accessibility_text("确认导入") {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "waiting for import confirmation"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn fill_import_input(h: &mut Harness, label: &str, keys: &str) {
    h.draw();
    let position = h
        .window
        .update(&mut h.test, |_, window, _| {
            window.harness_input_center(label)
        })
        .unwrap()
        .unwrap_or_else(|| panic!("missing input {label}"));
    VisualTestContext::from_window(h.window, &h.test)
        .simulate_click(position, Modifiers::default());
    h.keys(&format!("ctrl-a backspace {keys}"));
}

#[test]
fn csv_preview_filters_selects_renames_and_undoes_only_the_chosen_metadata() {
    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    h.test
        .simulate_window_resize(h.window, size(px(1168.), px(744.)));
    fs::create_dir_all(&profile.path).unwrap();
    let csv = profile.path.join("selected.csv");
    fs::write(&csv, "name,host,username,group,ignored\nfirst,alpha.invalid,synthetic,,unused\nsecond,beta.invalid,synthetic,fixtures,unused\nother,alpha.invalid,synthetic,,unused\n").unwrap();
    open_import(&mut h, csv.clone());
    assert!(h.has_accessibility_text("同名或重复端点，默认跳过"));
    h.click("清空选择");
    fill_import_input(&mut h, "按名称或主机筛选导入项", "b e t a");
    assert!(h.has_accessibility_text("选择第 2 项"));
    assert!(!h.has_accessibility_text("选择第 1 项"));
    h.click("全选可用");
    fill_import_input(&mut h, "按名称或主机筛选导入项", "");
    h.click("编辑第 3 项");
    fill_import_input(&mut h, "编辑导入连接名称", "r e n a m e d");
    fill_import_input(&mut h, "编辑导入连接分组", "s y n t h e t i c");
    h.click("应用修改");
    h.click("选择第 3 项");
    h.click("确认导入");
    let stored = h.read(|view, _| view.asset_book.reload().unwrap());
    assert_eq!(
        stored
            .assets
            .iter()
            .map(|row| (row.name.as_str(), row.group.as_str()))
            .collect::<Vec<_>>(),
        [("second", "fixtures"), ("renamed", "synthetic")]
    );
    assert!(
        stored
            .assets
            .iter()
            .all(|row| row.credential_id.is_none() && row.private_key_path.is_none())
    );
    assert!(h.read(|view, _| view.sessions.is_empty()));
    h.click("撤销本次导入");
    assert!(h.read(|view, _| view.asset_book.reload().unwrap().assets.is_empty()));

    open_import(&mut h, csv);
    let mut another = crate::assets::AssetBook::open(Some(&profile.name));
    another
        .change(|store| myshelltool_core::ensure_asset_group(store, "outside"))
        .unwrap();
    h.click("确认导入");
    assert!(h.has_accessibility_text("确认已失效"));
    let stored = h.read(|view, _| view.asset_book.reload().unwrap());
    assert!(stored.assets.is_empty());
    assert_eq!(stored.groups, ["outside"]);
}

#[test]
fn legacy_json_preview_requires_the_selected_source_hop_and_stale_undo_keeps_current_data() {
    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    h.test
        .simulate_window_resize(h.window, size(px(1168.), px(744.)));
    fs::create_dir_all(&profile.path).unwrap();
    let json = profile.path.join("legacy.json");
    let row = |name: &str, host: &str, jump: Option<&str>| {
        serde_json::json!({
            "id": format!("source-{name}"), "name": name, "host": host, "port": 22,
        "username": "synthetic", "group": "", "tags": [], "auth_method": "PrivateKey", "status": "Idle",
            "last_connected": "", "jumpHost": jump,
            "privateKeyCredentialId": "synthetic-only-old-reference", "private_key_path": "unused-source-path"
        })
    };
    fs::write(&json, serde_json::json!({ "assets": [row("goal", "target.invalid", Some("relay.invalid")), row("hop", "relay.invalid", None)] }).to_string()).unwrap();
    open_import(&mut h, json);
    assert!(h.has_accessibility_text("跳板路径 synthetic@relay.invalid:22"));
    h.click("取消第 2 项");
    assert!(h.has_accessibility_text("请先选中原文件中的完整跳板链"));
    assert!(h.read(|view, _| view.asset_book.entries().assets.is_empty()));
    h.click("选择第 2 项");
    h.click("确认导入");
    let mut another = crate::assets::AssetBook::open(Some(&profile.name));
    another
        .change(|store| myshelltool_core::ensure_asset_group(store, "outside"))
        .unwrap();
    h.click("撤销本次导入");
    let stored = h.read(|view, _| view.asset_book.reload().unwrap());
    assert_eq!(stored.assets.len(), 2);
    assert!(stored.groups.iter().any(|group| group == "outside"));
    assert!(
        stored
            .assets
            .iter()
            .all(|row| row.private_key_credential_id.is_none()
                && row.private_key_path.is_none()
                && row.id.starts_with("import-"))
    );
    assert!(h.read(|view, _| view.sessions.is_empty()));
}

#[test]
fn imported_private_key_metadata_can_be_reconfigured_without_reading_or_connecting() {
    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    h.test
        .simulate_window_resize(h.window, size(px(1168.), px(880.)));
    fs::create_dir_all(&profile.path).unwrap();
    let config = profile.path.join("selected-config");
    fs::write(&config, "Host imported\n HostName key-test.invalid\n User synthetic@login.invalid\n IdentityFile unrelated-old-key\n").unwrap();
    open_import(&mut h, config);
    h.click("确认导入");
    let id = h.read(|view, _| view.asset_book.entries().assets[0].id.clone());
    h.click_button_by_id("关闭", "cancel-import");
    let open = |h: &mut Harness| {
        h.update(|view, window, cx| {
            view.show_asset_editor(
                crate::ui::asset_editor::Operation::SaveAsset(Some(id.clone())),
                window,
                cx,
            );
        })
    };
    open(&mut h);
    let key_path = profile.path.join("synthetic-key-sentinel");
    fs::write(&key_path, "synthetic non-key sentinel").unwrap();
    h.click("选择本机私钥文件…");
    assert!(h.test.did_prompt_for_paths());
    h.test
        .simulate_path_prompt_response(|_| Some(vec![key_path.clone()]));
    let start = Instant::now();
    while !h.has_accessibility_text("synthetic-key-sentinel") {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "waiting for selected local key path"
        );
        thread::sleep(Duration::from_millis(5));
    }
    fill_import_input(&mut h, "私钥 passphrase（留空不修改）", "s y n t h e t i c");
    h.click("保存");
    let reference = format!("{id}:passphrase");
    h.read(|view, _| {
        let entries = view.asset_book.reload().unwrap();
        let asset = &entries.assets[0];
        assert_eq!(asset.username, "synthetic@login.invalid");
        assert_eq!(asset.private_key_path.as_deref(), key_path.to_str());
        assert_eq!(
            asset.passphrase_credential_id.as_deref(),
            Some(reference.as_str())
        );
        assert!(asset.private_key_credential_id.is_none());
        assert!(
            view.identity_store
                .as_ref()
                .unwrap()
                .secret_store_for_asset_edit()
                .unwrap()
                .get_status(&reference)
                .unwrap()
                .exists
        );
        assert!(view.sessions.is_empty());
    });
    open(&mut h);
    h.click("清除私钥 passphrase");
    assert!(h.has_accessibility_text("保留私钥 passphrase"));
    h.click("保存");
    h.read(|view, _| {
        let entries = view.asset_book.reload().unwrap();
        assert!(entries.assets[0].passphrase_credential_id.is_none());
        assert_eq!(
            entries.assets[0].private_key_path.as_deref(),
            key_path.to_str()
        );
        assert!(
            !view
                .identity_store
                .as_ref()
                .unwrap()
                .secret_store_for_asset_edit()
                .unwrap()
                .get_status(&reference)
                .unwrap()
                .exists
        );
        assert!(view.sessions.is_empty());
    });
    assert_eq!(
        fs::read_to_string(key_path).unwrap(),
        "synthetic non-key sentinel"
    );
}
