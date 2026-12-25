use gpui_kit::ClipboardItem;
use myshelltool_desktop::terminal::TerminalEvent;

use super::*;

#[cfg(feature = "sync")]
#[test]
fn sync_review_pages_and_filters_historical_differences_beyond_two_hundred() {
    use myshelltool_core::{ConnectionAsset, ConnectionAssetStore};
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(840.)));
    let base: ConnectionAsset = serde_json::from_value(serde_json::json!({
        "id": "review-fixture-id", "name": "占位", "host": "fixture.invalid", "port": 22,
        "username": "demo", "auth_method": "password", "group": "实验组", "tags": [],
        "status": "idle", "last_connected": "",
    }))
    .unwrap();
    let local = ConnectionAssetStore {
        assets: vec![],
        groups: vec!["本机空组".into()],
    };
    let backup = ConnectionAssetStore {
        assets: (1..=205)
            .map(|i| ConnectionAsset {
                id: format!("synthetic-private-id-{i}"),
                name: format!("合成连接 {i:03}"),
                ..base.clone()
            })
            .collect(),
        groups: vec!["实验组".into(), "备份空组".into()],
    };
    harness.update(|view, window, cx| {
        view.open_sync(window, cx);
        view.sync_panel.as_ref().unwrap().update(cx, |panel, cx| {
            panel
                .show_synthetic_history_for_test(&local, &backup, window, cx)
                .unwrap();
        });
    });
    assert!(harness.has_accessibility_text("确认恢复所选历史版本"));
    assert!(harness.has_accessibility_text("符合筛选 208 项，共 208 项差异"));
    assert!(harness.has_accessibility_text("合成连接 001"));
    assert!(!harness.has_accessibility_text("合成连接 201"));
    for _ in 0..16 {
        harness.click("下一页差异");
    }
    assert!(harness.has_accessibility_text("合成连接 201"));
    assert!(!harness.has_accessibility_text("synthetic-private-id-201"));
    harness.click("分组");
    assert!(harness.has_accessibility_text("符合筛选 3 项，共 208 项差异"));
    assert!(harness.has_accessibility_text("本机空组"));
    assert!(harness.has_accessibility_text("备份空组"));
    harness.click("全部差异");
    harness.draw();
    let search = harness
        .window
        .update(&mut harness.test, |_, window, _| {
            window
                .harness_input_center("筛选同步差异")
                .expect("sync filter")
        })
        .unwrap();
    VisualTestContext::from_window(harness.window, &harness.test)
        .simulate_click(search, Modifiers::default());
    harness
        .test
        .write_to_clipboard(ClipboardItem::new_string("201".into()));
    harness.keys("ctrl-v");
    assert!(harness.has_accessibility_text("符合筛选 1 项，共 208 项差异"));
    assert!(harness.has_accessibility_text("合成连接 201"));
    harness.click("取消");
    assert!(!harness.has_accessibility_text("确认恢复所选历史版本"));
}

#[test]
fn terminal_line_spacing_applies_to_live_terminals_and_other_windows() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness.update(|view, window, cx| view.start_fixture(window, cx));
    let id = harness.dial();
    harness.accept(id);
    harness.draw();
    let dimensions = |view: &Workbench, cx: &App| {
        view.sessions
            .iter()
            .find(|session| session.id == id)
            .unwrap()
            .terminal
            .read(cx)
            .dimensions()
    };
    let before = harness.read(dimensions);
    harness.update(|view, _, cx| view.open_additional_window(cx));
    harness.draw();
    let second = harness
        .test
        .windows()
        .into_iter()
        .find(|handle| *handle != harness.window)
        .unwrap();
    harness.update(|view, window, cx| {
        let mut next = view.preferences.clone();
        next.terminal_line_height_tenths = 18;
        next.terminal_middle_scroll = true;
        next.terminal_mouse_reporting = false;
        crate::preferences::save(&profile.path, &view.preferences, &next).unwrap();
        view.publish_preferences(next, window, cx);
    });
    harness.draw();
    harness.draw();
    let after = harness.read(dimensions);
    assert_eq!(before.0, after.0);
    assert!(after.1 < before.1);
    second
        .update(&mut harness.test, |root, _, cx| {
            let workbench = child_workbench(root, cx);
            let preferences = &workbench.read(cx).preferences;
            assert_eq!(preferences.terminal_line_height_tenths, 18);
            assert!(preferences.terminal_middle_scroll);
            assert!(!preferences.terminal_mouse_reporting);
        })
        .unwrap();
    let on_disk = crate::preferences::load(&profile.path).unwrap();
    assert_eq!(on_disk.terminal_line_height_tenths, 18);
    assert!(on_disk.terminal_middle_scroll);
    assert!(!on_disk.terminal_mouse_reporting);
}

#[test]
fn settings_diagnostics_are_anonymous_and_layout_reset_survives_reopening() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(744.)));
    harness.update(|view, window, cx| {
        view.start_fixture(window, cx);
        view.sidebar_collapsed = Some(true);
        view.summary_collapsed = Some(true);
        view.persist_window_layout(window, true, cx);
        // Legacy manual snapshot intentionally holds the old collapse overrides.
        view.save_workspace().unwrap();
        view.open_settings(window, cx);
    });
    harness.click_button_by_id("外观", "settings-appearance");
    assert!(harness.has_accessibility_text("行间距（1.0–2.0）"));
    assert!(harness.has_accessibility_text("终端中键滚动"));
    harness.click_button_by_id("关于与更新", "settings-about");
    scroll_settings(&mut harness, "关于与更新", -1200.);
    harness.click("复制诊断信息");
    let report = harness.test.read_from_clipboard().unwrap().text().unwrap();
    assert!(report.contains("隔离测试"));
    assert!(report.contains("已编译功能"));
    assert!(!report.contains("127.0.0.1"));
    assert!(!report.contains("terminal-test"));
    assert!(!report.contains(&profile.name));
    assert!(!report.contains("日志"));
    harness.click("恢复默认布局");
    harness.update(|view, window, _| {
        assert!(!view.is_sidebar_collapsed(window));
        assert!(!view.is_summary_collapsed(window));
    });
    let stored = super::super::window_state::WindowState::load(&profile.path).unwrap();
    let layout = stored
        .layout(true, None)
        .expect("explicit adaptive layout persisted");
    assert!(layout.sidebar_collapsed.is_none());
    assert!(layout.summary_collapsed.is_none());
    drop(harness);
    let reopened = Harness::open(&profile);
    assert!(
        reopened
            .read(|view, _| view.sidebar_collapsed.is_none() && view.summary_collapsed.is_none())
    );
}

fn scroll_settings(harness: &mut Harness, page: &str, delta: f32) {
    harness.draw();
    let position = harness
        .window
        .update(&mut harness.test, |_, window, _| {
            window
                .harness_region_center(page)
                .expect("settings content region")
        })
        .unwrap();
    VisualTestContext::from_window(harness.window, &harness.test).simulate_event(
        gpui_kit::ScrollEvent {
            position,
            delta: gpui_kit::ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        },
    );
    harness.draw();
}

#[test]
#[cfg(feature = "update")]
fn upgrade_accepts_the_requesting_about_page_and_preserves_settings_edits() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    let window = harness.window.into();
    let can_install =
        |harness: &Harness| harness.read(|view, cx| view.desktop.idle_for_upgrade(window, cx));

    harness.click("设置");
    assert!(can_install(&harness));
    assert!(!harness.read(|view, cx| view.idle_for_upgrade(false, cx)));

    harness.click_button_by_id("外观", "settings-appearance");
    assert!(!can_install(&harness));
    let size = harness
        .window
        .update(&mut harness.test, |_, window, _| {
            window
                .harness_input_center("字号（9–28）")
                .expect("terminal font size")
        })
        .unwrap();
    VisualTestContext::from_window(harness.window, &harness.test)
        .simulate_click(size, Modifiers::default());
    harness.keys("ctrl-a");
    harness.keys("1 6");
    harness.click_button_by_id("关于与更新", "settings-about");
    assert!(!can_install(&harness));

    harness.click_button_by_id("外观", "settings-appearance");
    harness.click("保存设置");
    assert!(can_install(&harness));
    assert_eq!(
        crate::preferences::load(&profile.path)
            .unwrap()
            .terminal_font_size,
        16
    );
    harness.click("设置");
    assert!(can_install(&harness));
    harness.click_button_by_id("传输", "settings-transfer");
    harness.click("传输并发 5");
    harness.click_button_by_id("关于与更新", "settings-about");
    assert!(!can_install(&harness));
    harness.click("关闭设置");
    assert!(can_install(&harness));
}

#[test]
fn settings_tabs_keep_drafts_and_scroll_only_the_current_pane() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(800.), px(600.)));
    harness.click("设置");

    let about_before = harness.button_center("关于与更新");
    let close_before = harness.button_center("关闭设置");
    let save_before = harness.button_center("保存设置");
    assert_eq!(
        harness.read(|view, _| view.settings.scroll_offset_for_test()),
        px(0.)
    );
    scroll_settings(&mut harness, "关于与更新", -320.);
    assert!(harness.read(|view, _| view.settings.scroll_offset_for_test()) < px(0.));
    assert_eq!(harness.button_center("关于与更新"), about_before);
    assert_eq!(harness.button_center("关闭设置"), close_before);
    assert_eq!(harness.button_center("保存设置"), save_before);

    harness.click_button_by_id("传输", "settings-transfer");
    assert_eq!(
        harness.read(|view, _| view.settings.scroll_offset_for_test()),
        px(0.)
    );
    harness.click("传输并发 5");
    assert!(harness.has_accessibility_text("最大并发传输数"));
    assert!(harness.has_accessibility_text("传输保障机制"));
    harness.click_button_by_id("同步", "settings-sync");
    #[cfg(feature = "sync")]
    {
        assert!(harness.has_accessibility_text("GitHub 授权"));
        assert!(harness.has_accessibility_text("资产和凭据备份"));
        assert!(harness.has_accessibility_text("主密码与备份操作"));
        scroll_settings(&mut harness, "同步", -480.);
        assert!(harness.has_accessibility_text("高级设置"));
        assert!(harness.read(|view, _| view.settings.scroll_offset_for_test()) < px(0.));
        assert_eq!(harness.button_center("保存设置"), save_before);
    }
    harness.click_button_by_id("MCP", "settings-mcp");
    assert_eq!(
        harness.read(|view, _| view.settings.scroll_offset_for_test()),
        px(0.)
    );
    #[cfg(feature = "mcp")]
    {
        assert!(harness.has_accessibility_text("服务状态与接入"));
        assert!(harness.has_accessibility_text("附加授权范围"));
        assert!(harness.has_accessibility_text("本机脱敏审计"));
    }
    harness.click_button_by_id("资产", "settings-assets");
    assert!(harness.has_accessibility_text("导入连接"));
    assert!(harness.has_accessibility_text("打开导入向导…"));
    assert!(!harness.has_accessibility_text("最大并发传输数"));
    harness.click_button_by_id("外观", "settings-appearance");
    assert!(harness.has_accessibility_text("主题"));
    assert!(harness.has_accessibility_text("终端排版"));
    harness.click("深色");
    harness.click("保存设置");
    assert!(!harness.has_accessibility_text("保存设置"));

    let saved = crate::preferences::load(&profile.path).unwrap();
    assert_eq!(saved.transfer_limit, 5);
    assert!(saved.theme == crate::preferences::AppearancePreference::Dark);

    harness.update(|view, window, cx| view.open_settings(window, cx));
    assert!(harness.has_accessibility_text("github.com/RT-2020/myshelltool"));
    harness.click_button_by_id("传输", "settings-transfer");
    harness.click("传输并发 1");
    harness.keys("escape");
    assert!(!harness.has_accessibility_text("保存设置"));
    assert_eq!(
        crate::preferences::load(&profile.path)
            .unwrap()
            .transfer_limit,
        5
    );
}

#[test]
fn closing_import_returns_keyboard_control_to_the_asset_settings_tab() {
    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    let config = profile.path.join("config");
    fs::write(
        &config,
        "Host sample\nHostName fixture.invalid\nUser demo\n",
    )
    .unwrap();
    let mut harness = Harness::open(&profile);
    harness.update(|view, window, cx| view.open_settings(window, cx));
    harness.click_button_by_id("资产", "settings-assets");
    harness.click("打开导入向导…");
    assert!(harness.test.did_prompt_for_paths());
    harness
        .test
        .simulate_path_prompt_response(|_| Some(vec![config]));

    let start = Instant::now();
    while !harness.has_accessibility_text("确认导入") {
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(5));
    }
    harness.keys("escape");
    assert!(harness.has_accessibility_text("打开导入向导…"));
    harness.keys("escape");
    assert!(!harness.has_accessibility_text("保存设置"));
    assert!(harness.read(|view, _| view.asset_book.entries().assets.is_empty()));
}

#[test]
fn terminal_context_menu_routes_paste_and_mouse_reports_independently() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness.update(|view, window, cx| view.start_fixture(window, cx));
    let id = harness.dial();
    harness.accept(id);
    let observed = Rc::new(RefCell::new(Vec::new()));
    let captured = observed.clone();
    let _subscription = harness.update(|view, _, cx| {
        let terminal = view.sessions[0].terminal.clone();
        cx.subscribe(&terminal, move |_, _, event, _| match event {
            TerminalEvent::Input(bytes) => captured.borrow_mut().push((false, bytes.clone())),
            TerminalEvent::ProtocolReport(bytes) => {
                captured.borrow_mut().push((true, bytes.clone()))
            }
            _ => {}
        })
    });
    let center = point(px(315.), px(200.));
    let open_menu = |harness: &mut Harness, modifiers: Modifiers| {
        let mut window = VisualTestContext::from_window(harness.window, &harness.test);
        window.simulate_mouse_down(center, MouseButton::Right, modifiers);
        window.simulate_mouse_up(center, MouseButton::Right, modifiers);
        harness.draw();
    };
    let pick = |harness: &mut Harness, label: &str| {
        let menu_center = harness
            .window
            .update(&mut harness.test, |_, window, _| {
                window
                    .harness_menu_item_center(label)
                    .unwrap_or_else(|| panic!("missing menu item {label}"))
            })
            .unwrap();
        VisualTestContext::from_window(harness.window, &harness.test)
            .simulate_click(menu_center, Modifiers::default());
        harness.draw();
    };
    // TestPlatform substitutes its in-memory clipboard. No system clipboard is touched.
    for text in ["first isolated segment", "second isolated segment"] {
        harness
            .test
            .write_to_clipboard(ClipboardItem::new_string(text.into()));
        open_menu(&mut harness, Modifiers::default());
        assert!(harness.has_accessibility_text("复制选中"));
        pick(&mut harness, "粘贴");
    }
    assert_eq!(
        *observed.borrow(),
        [
            (false, b"first isolated segment".to_vec()),
            (false, b"second isolated segment".to_vec()),
        ]
    );
    harness
        .test
        .write_to_clipboard(ClipboardItem::new_string("safe first\nsafe second".into()));
    open_menu(&mut harness, Modifiers::default());
    pick(&mut harness, "粘贴");
    assert!(harness.has_accessibility_text("确认粘贴到当前终端"));
    assert_eq!(observed.borrow().len(), 2);
    harness.keys("escape");
    assert_eq!(observed.borrow().len(), 2);
    harness.update(|view, _, cx| {
        view.sessions[0].terminal.update(cx, |terminal, cx| {
            terminal.write(b"\x1b[?1000h\x1b[?1006h", cx)
        });
    });
    harness.draw();
    open_menu(&mut harness, Modifiers::default());
    assert!(!harness.has_accessibility_text("复制主机地址"));
    assert!(
        observed
            .borrow()
            .iter()
            .skip(2)
            .any(|(protocol, bytes)| *protocol && bytes.starts_with(b"\x1b[<2;"))
    );
    open_menu(
        &mut harness,
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );
    pick(&mut harness, "复制主机地址");
    assert_eq!(
        harness
            .test
            .read_from_clipboard()
            .unwrap()
            .text()
            .as_deref(),
        Some("terminal-test@127.0.0.1")
    );
    assert_eq!(harness.read(|view, _| view.active_id), Some(id));

    harness.update(|view, window, cx| {
        let mut prefs = view.preferences.clone();
        prefs.terminal_middle_scroll = true;
        prefs.terminal_mouse_reporting = false;
        view.publish_preferences(prefs, window, cx);
    });
    harness.draw();
    let mut window = VisualTestContext::from_window(harness.window, &harness.test);
    window.simulate_mouse_down(center, MouseButton::Middle, Modifiers::default());
    window.simulate_mouse_move(
        center - point(px(0.), px(50.)),
        MouseButton::Middle,
        Modifiers::default(),
    );
    harness.draw();
    assert!(!harness.read(|view, cx| view.sessions[0].terminal.read(cx).can_detach_for_handoff()));
    harness.release_button(center, MouseButton::Middle);
    assert!(harness.read(|view, cx| view.sessions[0].terminal.read(cx).can_detach_for_handoff()));
}

#[test]
fn closing_tabs_from_the_menu_requires_confirmation_without_closing_the_anchor() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(744.)));
    harness.update(|view, window, cx| view.start_fixture(window, cx));
    let first = harness.dial();
    harness.accept(first);
    let second = harness.dial();
    harness.accept(second);
    harness.until("all session-file operations complete", |view, cx| {
        view.sessions
            .iter()
            .all(|tab| tab.files.read(cx).can_detach_for_handoff())
    });
    let anchor = harness.tab_label(first);
    let request_right_close = |harness: &mut Harness| {
        let point = harness.button_center(&anchor);
        let mut window = VisualTestContext::from_window(harness.window, &harness.test);
        window.simulate_mouse_down(point, MouseButton::Right, Modifiers::default());
        window.simulate_mouse_up(point, MouseButton::Right, Modifiers::default());
        harness.draw();
        let close = harness
            .window
            .update(&mut harness.test, |_, window, _| {
                window
                    .harness_menu_item_center("关闭右侧标签")
                    .expect("right-hand tab action")
            })
            .unwrap();
        VisualTestContext::from_window(harness.window, &harness.test)
            .simulate_click(close, Modifiers::default());
        harness.draw();
        assert!(harness.test.has_pending_prompt());
    };
    request_right_close(&mut harness);
    harness.test.simulate_prompt_answer("保留标签");
    harness.draw();
    assert_eq!(harness.read(|view, _| view.sessions.len()), 2);
    request_right_close(&mut harness);
    harness.test.simulate_prompt_answer("断开并关闭");
    harness.draw();
    assert_eq!(
        harness.read(|view, _| view.sessions.iter().map(|tab| tab.id).collect::<Vec<_>>()),
        [first]
    );
    assert_eq!(harness.read(|view, _| view.active_id), Some(first));
}
