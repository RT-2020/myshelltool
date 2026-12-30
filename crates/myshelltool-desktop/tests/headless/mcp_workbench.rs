use super::*;
use std::{
    io::{Read, Write},
    net::{SocketAddrV4, TcpStream},
    sync::mpsc,
};
use zeroize::Zeroizing;

#[path = "mcp_jobs.rs"]
mod mcp_jobs;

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

fn legacy_service_without_scope_profile() -> Profile {
    let profile = Profile::new();
    fs::create_dir_all(profile.path.join("mcp-secrets")).unwrap();
    fs::File::create_new(profile.path.join("mcp-secrets/mcp.lock")).unwrap();
    profile
}

fn await_frame(harness: &mut Harness, label: &str) {
    await_control(harness, label, |h| h.has_accessibility_text(label));
}

fn await_share_review(harness: &mut Harness, label: &str) {
    // Audit rows also contain the operation name, including after a panel reopens.
    // Only a live review has both the exact status label and the approval button.
    await_control(harness, label, |h| {
        h.draw();
        h.update(|_, window, _| {
            if window
                .harness_button_center_by_id("允许本次共享", "mcp-confirm")
                .is_none()
            {
                return false;
            }
            let json = window.debug_a11y_tree_json().unwrap();
            let tree: serde_json::Value = serde_json::from_str(&json).unwrap();
            tree["nodes"].as_object().unwrap().values().any(|node| {
                let aria = &node["aria"];
                aria["role"] == "Status" && aria["label"] == label
            })
        })
    });
}

fn await_control(harness: &mut Harness, label: &str, mut ready: impl FnMut(&mut Harness) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        harness
            .test
            .executor()
            .advance_clock(Duration::from_millis(650));
        if ready(harness) {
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

fn replace_filter(harness: &mut Harness, label: &str, text: &str) {
    let search = harness
        .update(|_, window, _| window.harness_input_center(label))
        .unwrap_or_else(|| panic!("missing filter {label}"));
    VisualTestContext::from_window(harness.window, &harness.test)
        .simulate_click(search, Modifiers::default());
    harness.keys("ctrl-a backspace");
    if !text.is_empty() {
        harness.test.simulate_input(harness.window, text);
    }
    harness.draw();
}

fn open_scope_editor(h: &mut Harness) {
    // Let the previously closed modal complete its exit animation.
    h.test.executor().advance_clock(Duration::from_millis(650));
    await_frame(h, "编辑附加授权范围");
    h.click("编辑附加授权范围");
    await_frame(h, "保存授权范围");
}

fn save_scope(h: &mut Harness, requires_confirmation: bool) {
    h.click("保存授权范围");
    if requires_confirmation {
        await_frame(h, "确认保存范围变更");
        h.click("确认保存范围变更");
    }
    await_frame(h, "已保存范围");
}

fn saved_scope(profile: &Profile) -> serde_json::Value {
    serde_json::from_slice(&fs::read(profile.path.join("native-mcp-scope.json")).unwrap())
        .expect("valid saved policy")
}

fn assert_tree_actions_aligned(h: &mut Harness, labels: &[&str]) {
    h.draw();
    let edges = h.update(|_, window, _| {
        labels
            .iter()
            .map(|label| {
                window
                    .harness_button_bounds(label)
                    .unwrap_or_else(|| panic!("missing tree action {label}"))
                    .right()
            })
            .collect::<Vec<_>>()
    });
    assert!(
        edges.iter().all(|right| *right == edges[0]),
        "right edges of tree actions {labels:?} are misaligned: {edges:?}"
    );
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
    harness.click("取消范围编辑");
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
        view.asset_book
            .change(|book| {
                *book = catalog;
                Ok(())
            })
            .unwrap();
        view.open_mcp(window, cx);
    });
    await_frame(&mut harness, "显式排除 1 项");
    open_scope_editor(&mut harness);
    let footer = harness.button_center("保存授权范围");
    harness.click("高级设置");
    await_frame(&mut harness, "符合筛选 207 项");
    assert_eq!(harness.button_center("保存授权范围"), footer);
    replace_filter(&mut harness, "筛选授权范围", "201");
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

    open_scope_editor(&mut harness);
    harness.click("高级设置");
    replace_filter(&mut harness, "筛选授权范围", "201");
    harness.click("测试分组 201");
    harness.click("保存授权范围");
    assert!(harness.has_accessibility_text("除明确排除项外"));
    assert!(
        matches!(store.current().state, McpScopeState::Configured(ref policy) if policy.allowed_groups == ["测试分组 201"])
    );
    harness.click("取消本次确认");
    harness.click("取消范围编辑");

    open_scope_editor(&mut harness);
    harness.click("高级设置");
    await_frame(&mut harness, "清空附加限制");
    let reset = harness.button_center("清空附加限制");
    assert_eq!(reset.y, footer.y, "reset must stay in the fixed footer");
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
    assert_eq!(saved_scope(&profile)["allAssets"], false);
}

#[test]
fn mcp_protected_descendant_requires_destination_protection_before_renaming_parent() {
    use super::super::asset_editor::Operation;
    use serde_json::json;

    let profile = legacy_approval_profile();
    let path = profile.path.join("native-mcp-scope.json");
    let mut original = saved_scope(&profile);
    original["schema"] = json!(2);
    original["allAssets"] = json!(true);
    original["deniedGroups"] = json!([{"path":"生产/数据库","exceptIdentities":[]}]);
    fs::write(&path, serde_json::to_vec(&original).unwrap()).unwrap();
    let mut h = Harness::open(&profile);
    h.test
        .simulate_window_resize(h.window, size(px(1168.), px(950.)));
    h.update(|view, window, cx| {
        view.asset_book
            .change(|book| {
                book.groups.push("生产/数据库".into());
                book.assets.push(crate::assets::asset_metadata(
                    "fixture-database".into(),
                    "主库".into(),
                    "database.invalid".into(),
                    22,
                    "fixture".into(),
                    "生产/数据库".into(),
                ));
                Ok(())
            })
            .unwrap();
        view.show_asset_editor(Operation::RenameGroup("生产".into()), window, cx);
    });
    h.draw();
    replace_filter(&mut h, "新路径", "业务");
    h.click("保存");
    await_frame(&mut h, "先保护目标分组");
    assert!(h.has_accessibility_text("业务/数据库"));
    let current =
        |h: &Harness| h.read(|view, _| view.asset_book.reload().unwrap().assets[0].group.clone());
    assert_eq!(current(&h), "生产/数据库");
    h.click("先保护目标分组");
    await_frame(&mut h, "预先排除分组");
    assert_eq!(saved_scope(&profile), original);
    h.click("预先排除分组");
    h.click("保存授权范围");
    h.until("both paths protected before rename", |_, _| {
        saved_scope(&profile)["deniedGroups"]
            .as_array()
            .is_some_and(|groups| groups.len() == 2)
    });
    h.test.executor().advance_clock(Duration::from_millis(650));
    assert_eq!(current(&h), "生产/数据库");
    let protected = saved_scope(&profile);
    assert_eq!(protected["deniedGroups"][0], original["deniedGroups"][0]);
    assert_eq!(
        protected["deniedGroups"][1],
        json!({"path":"业务/数据库","exceptIdentities":[]})
    );
    h.click("保存");
    assert_eq!(current(&h), "业务/数据库");
    assert_eq!(saved_scope(&profile), protected);
}

#[test]
fn mcp_scope_tree_search_preserves_layout_navigation_and_deep_group_coverage() {
    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    h.test
        .simulate_window_resize(h.window, size(px(1168.), px(950.)));
    h.update(|view, window, cx| {
        view.asset_book
            .change(|book| {
                for i in 0..1000 {
                    let group = if i == 0 {
                        format!("嵌套{}", "/子层".repeat(25))
                    } else {
                        "工作站/常规".into()
                    };
                    let mut asset = crate::assets::asset_metadata(
                        format!("fixture-{i}"),
                        format!("工作站 {i}"),
                        format!("node-{i}.invalid"),
                        22,
                        format!("user-{i}"),
                        group,
                    );
                    asset.tags.push(format!("编号{i}"));
                    book.assets.push(asset);
                }
                Ok(())
            })
            .unwrap();
        view.open_mcp(window, cx);
    });
    open_scope_editor(&mut h);
    h.test
        .simulate_window_resize(h.window, size(px(800.), px(600.)));
    let footer = h.button_center("保存授权范围");
    assert!(footer.x < px(800.) && footer.y < px(600.));
    await_frame(&mut h, "嵌套 · 1 条件不足");
    h.click("排除整组 嵌套");
    await_frame(&mut h, "全组 1 台");
    h.click("确认排除整组");
    await_frame(&mut h, "嵌套 · 1 排除");
    h.click("收起 嵌套");
    h.click("收起 工作站");
    for query in ["工作站 999", "node-999.invalid", "user-999", "tag:编号999"] {
        replace_filter(&mut h, "搜索授权资产", query);
        assert!(h.has_accessibility_text("收起 工作站/常规"));
        assert!(h.has_accessibility_text("详情 工作站 999"));
        assert!(!h.has_accessibility_text("详情 工作站 998"));
        assert_tree_actions_aligned(
            &mut h,
            &[
                "排除整组 工作站",
                "排除整组 工作站/常规",
                "单独排除 工作站 999",
            ],
        );
        assert_eq!(h.button_center("保存授权范围"), footer);
    }
    replace_filter(&mut h, "搜索授权资产", "group:不存在");
    assert!(h.has_accessibility_text("没有符合条件的资产"));
    assert_eq!(h.button_center("保存授权范围"), footer);
    replace_filter(&mut h, "搜索授权资产", "");
    await_frame(&mut h, "展开 工作站");
    h.click("展开 工作站");
    h.keys("left");
    await_frame(&mut h, "展开 工作站");
    h.keys("right");
    await_frame(&mut h, "收起 工作站");
    h.keys("escape");
    h.test.executor().advance_clock(Duration::from_millis(650));
    assert!(!h.has_accessibility_text("保存授权范围"));
    assert!(!profile.path.join("native-mcp-scope.json").exists());
}

#[test]
fn mcp_scope_tree_keeps_hover_and_clicks_inside_each_column() {
    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    let path = "生产环境/内部服务/数据平台/归档集群/容灾/运维专用长名称分组";
    let name = "夜间归档数据库及应急接管备用主机长名称样例";
    h.update(|view, window, cx| {
        view.asset_book
            .change(|book| {
                book.assets.push(crate::assets::asset_metadata(
                    "hover-fixture".into(),
                    name.into(),
                    "archive.invalid".into(),
                    22,
                    "synthetic-operator".into(),
                    path.into(),
                ));
                Ok(())
            })
            .unwrap();
        view.open_mcp(window, cx);
    });
    open_scope_editor(&mut h);
    let expand = format!("收起 {path}");
    let detail = format!("详情 {name}");
    let action = format!("单独排除 {name}");
    let bounds = |h: &mut Harness| {
        h.update(|_, window, _| {
            [&expand, &detail, &action].map(|label| {
                window
                    .harness_button_bounds(label)
                    .unwrap_or_else(|| panic!("missing control {label}"))
            })
        })
    };
    for width in [1168., 800., 740.] {
        h.test
            .simulate_window_resize(h.window, size(px(width), px(950.)));
        h.draw();
        let [group, asset, button] = bounds(&mut h);
        assert!(group.right() + px(96.) < button.left());
        assert!(asset.right() + px(96.) < button.left());
        assert!(group.bottom() <= asset.top());
        let between = point((asset.right() + button.left()) / 2., asset.center().y);
        assert_eq!(h.cursor_at(between), gpui_kit::CursorStyle::Arrow);
        assert_eq!(
            h.cursor_at(button.center()),
            gpui_kit::CursorStyle::PointingHand
        );
        assert_eq!(bounds(&mut h), [group, asset, button]);
    }
    h.click(&action);
    await_frame(&mut h, &format!("恢复继承 {name}"));
    assert!(h.has_accessibility_text(&expand));
    assert!(!profile.path.join("native-mcp-scope.json").exists());
}

#[test]
fn mcp_scope_tree_preserves_sidebar_scroll_and_orders_direct_assets_before_subgroups() {
    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    h.test
        .simulate_window_resize(h.window, size(px(1168.), px(950.)));
    h.update(|view, _, cx| {
        view.asset_book
            .change(|book| {
                for i in 0..120 {
                    let path = if i == 0 {
                        "生产".to_owned()
                    } else {
                        format!("生产/组 {}", i / 12)
                    };
                    book.assets.push(crate::assets::asset_metadata(
                        format!("fixture-{i}"),
                        format!("工作站 {i}"),
                        format!("node-{i}.invalid"),
                        22,
                        format!("user-{i}"),
                        path,
                    ));
                }
                Ok(())
            })
            .unwrap();
        view.publish_assets_changed(cx);
    });
    let first = h.button_center("工作站 0 · user-0@node-0.invalid:22");
    let group = "生产/组 0 · 11 个资产";
    assert!(first.y < h.button_center(group).y);
    h.click(group);

    let state = |h: &Harness| {
        h.read(|view, _| {
            (
                view.asset_history_scroll.offset(),
                view.collapsed_asset_groups.clone(),
            )
        })
    };
    assert!(state(&h).1.contains("生产/组 0"));
    // Check painted rows as well as the stored scroll offset: clipping could leave gaps.
    let visible = |h: &mut Harness| {
        h.update(|view, window, _| {
            let bounds = view.asset_history_scroll.bounds();
            (0..120)
                .filter_map(|i| {
                    let key = format!("工作站 {i} · user-{i}@node-{i}.invalid:22");
                    // Hover reveals trailing actions, changing the button width only.
                    let pt = window.harness_button_bounds(&key)?.origin;
                    (pt.y > bounds.top() + px(20.) && pt.y < bounds.bottom() - px(20.))
                        .then_some((i, pt))
                })
                .collect::<Vec<_>>()
        })
    };
    let max = h.read(|view, _| view.asset_history_scroll.max_offset().y);
    for (scroll, embedded) in [(-max / 2., false), (-max, true)] {
        VisualTestContext::from_window(h.window, &h.test).simulate_event(gpui_kit::ScrollEvent {
            position: first,
            delta: gpui_kit::ScrollDelta::Pixels(point(px(0.), scroll)),
            ..Default::default()
        });
        h.draw();
        let before = state(&h);
        if embedded {
            assert_eq!(before.0.y, -max);
        } else {
            assert!(before.0.y < px(0.) && before.0.y > -max);
        }
        let rows = visible(&mut h);
        assert!(
            rows.len() >= 5,
            "expected a populated sidebar, got {rows:?}"
        );
        if embedded {
            h.update(|view, window, cx| view.open_settings(window, cx));
            h.click_button_by_id("MCP", "settings-mcp");
        } else {
            h.update(|view, window, cx| view.open_mcp(window, cx));
        }
        open_scope_editor(&mut h);
        assert_eq!(state(&h), before);
        assert_eq!(visible(&mut h), rows);
        let parent_asset = h.button_center("详情 工作站 0");
        let subtree = h.button_center("收起 生产/组 0");
        assert!(parent_asset.y < subtree.y);
        h.click("取消范围编辑");
        h.test.executor().advance_clock(Duration::from_millis(650));
        if embedded {
            h.keys("escape")
        } else {
            h.click("关闭 MCP 面板")
        }
        h.test.executor().advance_clock(Duration::from_millis(650));
        h.draw();
        assert_eq!(state(&h), before);
        assert_eq!(visible(&mut h), rows);
    }
}

#[test]
fn mcp_scope_tree_round_trips_legacy_modes_and_future_empty_group_rules() {
    use serde_json::json;

    for mode in [
        None,
        Some(json!(null)),
        Some(json!(false)),
        Some(json!(true)),
    ] {
        let profile = legacy_approval_profile();
        let path = profile.path.join("native-mcp-scope.json");
        let mut original = saved_scope(&profile);
        if let Some(value) = mode {
            original["allAssets"] = value;
        }
        original["allowLocalFs"] = json!(true);
        original["agentAccess"] = json!([{"identity":"b".repeat(64),"sudo":"passwordless"}]);
        let original_bytes = serde_json::to_vec(&original).unwrap();
        fs::write(&path, &original_bytes).unwrap();
        let mut h = Harness::open(&profile);
        h.test
            .simulate_window_resize(h.window, size(px(1168.), px(950.)));
        h.update(|view, window, cx| {
            view.asset_book
                .change(|store| {
                    store.groups.push("待接入".into());
                    Ok(())
                })
                .unwrap();
            view.open_mcp(window, cx);
        });
        open_scope_editor(&mut h);
        let mode_label = match original["allAssets"].as_bool() {
            Some(true) => "全部授权 · 开",
            Some(false) => "全部授权 · 关",
            None => "沿用旧会话授权",
        };
        await_frame(&mut h, mode_label);
        h.click("排除整组 待接入");
        h.click("确认排除整组");
        h.click("取消范围编辑");
        assert_eq!(fs::read(&path).unwrap(), original_bytes);
        assert!(!profile.path.join("native-mcp-scope.initialized").exists());

        open_scope_editor(&mut h);
        h.click("高级设置");
        h.click("待接入");
        save_scope(&mut h, false);
        let v1 = saved_scope(&profile);
        assert_eq!(v1["schema"], 1);
        assert_eq!(v1["allowedGroups"], json!(["待接入"]));
        assert!(v1.get("deniedGroups").is_none());

        open_scope_editor(&mut h);
        h.click("排除整组 待接入");
        h.click("确认排除整组");
        save_scope(&mut h, true);
        let v2 = saved_scope(&profile);
        assert_eq!(v2["schema"], 2);
        assert_eq!(v2["allowedGroups"], v1["allowedGroups"]);
        assert_eq!(
            v2["deniedGroups"],
            json!([{"path":"待接入","exceptIdentities":[]}])
        );
        for record in [&v1, &v2] {
            assert_eq!(record["allAssets"], original["allAssets"]);
            if original["allAssets"].is_null() {
                assert!(record.get("allAssets").is_none());
            }
            assert_eq!(record["agentAccess"], original["agentAccess"]);
            assert_eq!(record["allowLocalFs"], true);
        }
        open_scope_editor(&mut h);
        await_frame(&mut h, mode_label);
        await_frame(&mut h, "恢复继承 待接入");
        if original["allAssets"].as_bool() == Some(true) {
            h.click("高级设置");
            h.click("拒绝全部并回退 v1");
            h.click("取消本次确认");
            assert_eq!(saved_scope(&profile), v2);
            h.click("拒绝全部并回退 v1");
            h.click("确认拒绝全部并回退");
            await_frame(&mut h, "已保存范围");
            let blocked = saved_scope(&profile);
            assert_eq!(blocked["schema"], 1);
            assert_eq!(blocked["denyAll"], true);
            assert_eq!(blocked["allAssets"], false);
            assert_eq!(blocked["allowLocalFs"], false);
            assert!(blocked.get("agentAccess").is_none());
        } else {
            h.click("恢复继承 待接入");
            h.click("确认恢复继承");
            h.click("高级设置");
            h.click("回退 v1");
            h.click("确认回退 v1");
            await_frame(&mut h, "已保存范围");
            let mut downgraded = saved_scope(&profile);
            downgraded["revision"] = v1["revision"].clone();
            assert_eq!(downgraded, v1);
        }
    }
}

#[test]
fn mcp_scope_panel_rejects_stale_edit_and_preserves_corrupt_bytes_during_recovery() {
    use myshelltool_core::mcp_scope::McpScope;
    use myshelltool_desktop::mcp::{McpScopeState, McpScopeStore};
    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    let broken = b"{broken synthetic scope";
    let path = profile.path.join("native-mcp-scope.json");
    fs::write(&path, broken).unwrap();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(950.)));
    harness.update(|view, window, cx| {
        view.asset_book
            .change(|book| {
                book.groups.push("合成恢复组".into());
                Ok(())
            })
            .unwrap();
        view.open_mcp(window, cx);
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
    start_saved_asset_mcp_with(
        harness,
        remember,
        myshelltool_desktop::transport::fixture::start_reconnect_test,
    )
}

fn start_saved_asset_mcp_with(
    harness: &mut Harness,
    remember: bool,
    start_fixture: fn(
        &tokio::runtime::Handle,
    ) -> std::io::Result<myshelltool_desktop::transport::fixture::Fixture>,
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
        let server = start_fixture(view.runtime.handle()).unwrap();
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
    await_share_review(harness, "共享当前已连接的会话元数据");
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
    let records: Vec<serde_json::Value> = serde_json::from_str(&audit).unwrap();
    assert!(records.iter().any(|entry| {
        entry["outcome"] == "approved_remote_command"
            && entry["execution"]["command"] == command
            && entry["execution"]["intent"] == intent
            && entry["execution"]["exitCode"] == 7
    }));
    assert!(!audit.contains("synthetic-command-warning"));
    harness.test.simulate_window_resize(harness.window, size(px(1250.), px(1820.)));
    harness.test.executor().advance_clock(Duration::from_millis(650));
    harness.draw();
    harness.update(|view, window, cx| view.open_mcp(window, cx));
    await_frame(&mut harness, "退出码 7");
    let position = harness.update(|_, window, _| window.harness_region_center("MCP 面板内容")).unwrap();
    VisualTestContext::from_window(harness.window, &harness.test).simulate_event(
        gpui_kit::ScrollEvent {
            position,
            delta: gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-1600.))),
            ..Default::default()
        },
    );
    harness.draw();
    harness.click("复制命令");
    assert!(harness.test.read_from_clipboard().unwrap().text().as_deref() == Some(command));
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
    await_share_review(&mut harness, &detail);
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
    await_share_review(&mut harness, "查看当前面板设置的只读授权范围");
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
    await_share_review(&mut harness, "共享当前已连接的会话元数据");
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
    await_share_review(&mut harness, "共享当前已连接的会话元数据");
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
    await_share_review(&mut harness, "查看此会话已校验的服务器公钥指纹");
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
    await_share_review(&mut harness, "共享当前已连接的会话元数据");
    harness.click("允许本次共享");
    let sessions = sessions.recv_timeout(Duration::from_secs(6)).unwrap();
    let asset = sessions
        .split(|c: char| !c.is_ascii_hexdigit())
        .find(|s| s.len() == 32 && *s != id)
        .unwrap();
    let page = |offset| json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"sftp_read_file","arguments":{"asset_id":asset,"path":PAGE_PATH,"offset":offset,"maxBytes":4}}});
    let first = send(page(0));
    await_share_review(&mut harness, "共享已选定的远程普通文本预览");
    assert!(matches!(first.try_recv(), Err(mpsc::TryRecvError::Empty)));
    harness.click("允许本次共享");
    assert!(
        first
            .recv_timeout(Duration::from_secs(6))
            .unwrap()
            .contains("offset=3")
    );
    let second = send(page(3));
    await_share_review(&mut harness, "共享已选定的远程普通文本预览");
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
    assert!(harness.has_accessibility_text("本机脱敏审计"));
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

fn listed_assets(
    h: &mut Harness,
    send: &impl Fn(serde_json::Value) -> mpsc::Receiver<String>,
    id: u64,
) -> Vec<serde_json::Value> {
    use serde_json::{Value, json};

    let request = send(json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
        "params":{"name":"list_assets","arguments":{}}}));
    let reply = await_reply(h, request, "listing granted assets");
    let message = reply
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|value| value["id"] == id)
        .expect("list_assets response");
    let mut data: Value =
        serde_json::from_str(message["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let assets: Vec<Value> = serde_json::from_value(data["assets"].take()).unwrap();
    assert_eq!(data["count"], assets.len());
    assets
}

fn request_tool(
    send: &impl Fn(serde_json::Value) -> mpsc::Receiver<String>,
    id: u64,
    name: &str,
    arguments: serde_json::Value,
) -> mpsc::Receiver<String> {
    send(
        serde_json::json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
        "params":{"name":name,"arguments":arguments}}),
    )
}

fn result_from_wire(reply: &str, id: u64) -> serde_json::Value {
    reply
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|data| serde_json::from_str::<serde_json::Value>(data).ok())
        .find(|message| message["id"] == id)
        .expect("MCP result for the matching request")["result"]
        .clone()
}

fn assert_native_mode(
    h: &mut Harness,
    send: &impl Fn(serde_json::Value) -> mpsc::Receiver<String>,
    id: u64,
    expected: &str,
) {
    let reply = await_reply(
        h,
        request_tool(send, id, "native_status", serde_json::json!({})),
        "checking native MCP mode",
    );
    let status = result_from_wire(&reply, id);
    assert_eq!(status["structuredContent"]["mode"], expected);
    assert_eq!(
        status["structuredContent"]["upgradePending"],
        expected == "compatibility"
    );
}

#[test]
fn mcp_fresh_profile_uses_minimal_and_switches_to_strict_in_settings() {
    use serde_json::json;

    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    let (fixture, send) = start_saved_asset_mcp(&mut h, true);
    h.test
        .simulate_window_resize(h.window, size(px(1250.), px(1820.)));
    await_frame(&mut h, "Minimal · 1 台资产获授权可按需连接");
    assert_native_mode(&mut h, &send, 2, "minimal");
    let assets = listed_assets(&mut h, &send, 3);
    assert_eq!(assets.len(), 1);
    let asset = assets[0]["id"].as_str().unwrap();
    let command = "printf synthetic-command-output; exit 7";
    let call = |id, shell| {
        request_tool(
            &send,
            id,
            "ssh_exec",
            json!({
                "asset_id":asset,"command":shell,"intent":"synthetic mode verification"
            }),
        )
    };
    let before = fixture.diagnostic_sample_runs_for_test();
    let reply = await_reply(&mut h, call(4, command), "automatic Minimal command");
    let command_result = result_from_wire(&reply, 4);
    assert_eq!(command_result["structuredContent"]["exit_code"], 7);
    assert!(reply.contains("synthetic-command-output"));
    assert_eq!(fixture.diagnostic_sample_runs_for_test(), before + 1);
    assert!(!h.has_accessibility_text("确认本次操作"));

    h.click_button_by_id("模式设置", "mcp-mode-settings");
    await_frame(&mut h, "保存模式");
    h.click_button_by_id("Strict", "strict");
    h.click_button_by_id("保存模式", "mcp-mode-confirm");
    await_frame(&mut h, "Strict · 1 台资产获授权可按需连接");
    assert_native_mode(&mut h, &send, 5, "strict");
    let entered = call(6, command);
    await_frame(&mut h, "确认本次操作");
    assert!(matches!(entered.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert_eq!(fixture.diagnostic_sample_runs_for_test(), before + 1);
    let status = request_tool(
        &send,
        9,
        "service_status",
        json!({"asset_id":asset,"service":"sample.service"}),
    );
    let reply = await_reply(
        &mut h,
        status,
        "fixed query while a separate approval is open",
    );
    let outcome = result_from_wire(&reply, 9);
    let result: serde_json::Value =
        serde_json::from_str(outcome["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(result["tool"], "service_status");
    assert!(
        result["result"]
            .as_str()
            .unwrap()
            .contains("ActiveState=active")
    );
    assert!(matches!(entered.try_recv(), Err(mpsc::TryRecvError::Empty)));
    h.click_button_by_id("确认本次操作", "mcp-agent-confirm");
    let reply = await_reply(&mut h, entered, "confirmed Strict command");
    assert_eq!(
        result_from_wire(&reply, 6)["structuredContent"]["exit_code"],
        7
    );
    let denied = call(10, command);
    await_frame(&mut h, "确认本次操作");
    h.click_button_by_id("拒绝", "mcp-agent-deny");
    let denied = await_reply(&mut h, denied, "refused Strict command");
    assert_eq!(
        result_from_wire(&denied, 10)["structuredContent"]["code"],
        "refused"
    );
    let whitelisted = await_reply(&mut h, call(7, "whoami"), "exact whitelist in Strict mode");
    assert!(whitelisted.contains("sample-account"));
    let rejected = await_reply(
        &mut h,
        call(8, "rm -rf /"),
        "destroying root remains blocked",
    );
    assert_eq!(
        result_from_wire(&rejected, 8)["structuredContent"]["code"],
        "destructive_command"
    );
    assert_eq!(fixture.diagnostic_sample_runs_for_test(), before + 2);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(
            &fs::read(profile.path.join("native-mcp-policy.json")).unwrap()
        )
        .unwrap()["mode"],
        "strict"
    );
}

#[test]
fn mcp_legacy_upgrade_requires_confirmation_and_preserves_explicit_denials() {
    use serde_json::json;

    let profile = legacy_approval_profile();
    let path = profile.path.join("native-mcp-scope.json");
    let mut scope = saved_scope(&profile);
    scope["allAssets"] = json!(true);
    scope["deniedAssetIds"] = json!(["excluded-synthetic-host"]);
    let original = serde_json::to_vec(&scope).unwrap();
    fs::write(&path, &original).unwrap();
    let mut h = Harness::open(&profile);
    let (_fixture, send) = start_saved_asset_mcp(&mut h, true);
    h.test
        .simulate_window_resize(h.window, size(px(1250.), px(1820.)));
    await_frame(&mut h, "兼容模式（升级待确认）");
    assert_native_mode(&mut h, &send, 2, "compatibility");
    let assets = listed_assets(&mut h, &send, 3);
    assert_eq!(assets.len(), 1);

    h.click_button_by_id("查看新版权限", "mcp-mode-settings");
    await_frame(&mut h, "受影响的已授权资产 1 台");
    assert!(h.has_accessibility_text("现有排除包含 1 台单独排除的资产"));
    assert!(h.has_accessibility_text("现有策略禁止触及本机文件系统"));
    h.click_button_by_id("暂时沿用现状", "mcp-mode-cancel");
    assert_native_mode(&mut h, &send, 4, "compatibility");
    assert_eq!(fs::read(&path).unwrap(), original);

    let command = request_tool(
        &send,
        5,
        "ssh_exec",
        json!({
            "asset_id":assets[0]["id"],"command":"printf synthetic-command-output; exit 7","intent":"synthetic compatibility verification"
        }),
    );
    await_frame(&mut h, "批准并执行命令");
    assert!(matches!(command.try_recv(), Err(mpsc::TryRecvError::Empty)));
    h.click_button_by_id("拒绝", "mcp-deny");
    let denied = await_reply(&mut h, command, "legacy command still waits for approval");
    assert_eq!(result_from_wire(&denied, 5)["isError"], true);

    h.click_button_by_id("查看新版权限", "mcp-mode-settings");
    await_frame(&mut h, "确认启用新版");
    h.click_button_by_id("确认启用新版", "mcp-mode-confirm");
    await_frame(&mut h, "Minimal · 1 台资产获授权可按需连接");
    assert_native_mode(&mut h, &send, 6, "minimal");
    assert_eq!(fs::read(&path).unwrap(), original);
    let transfer = request_tool(
        &send,
        7,
        "sftp_upload",
        json!({
            "asset_id":assets[0]["id"],"local_path":"C:/synthetic-file.bin","remote_path":"/demo/synthetic-file.bin","intent":"synthetic denied transfer"
        }),
    );
    let denied = await_reply(
        &mut h,
        transfer,
        "upgraded mode keeps the local file denial",
    );
    assert_eq!(
        result_from_wire(&denied, 7)["structuredContent"]["code"],
        "scope_denied"
    );
}

#[test]
fn mcp_invalid_mode_blocks_operations_until_recovery_is_confirmed() {
    use serde_json::json;

    let profile = legacy_service_without_scope_profile();
    let mut h = Harness::open(&profile);
    let (fixture, send) = start_saved_asset_mcp(&mut h, true);
    h.test
        .simulate_window_resize(h.window, size(px(1250.), px(1820.)));
    assert_native_mode(&mut h, &send, 2, "compatibility");
    let assets = listed_assets(&mut h, &send, 3);
    assert!(!profile.path.join("native-mcp-scope.json").exists());
    let path = profile.path.join("native-mcp-policy.json");
    let corrupt = br#"{"schema":999,"revision":1,"mode":"strict"}"#;
    fs::write(&path, corrupt).unwrap();
    assert_native_mode(&mut h, &send, 4, "unavailable");
    let before = fixture.diagnostic_sample_runs_for_test();
    let operation = request_tool(
        &send,
        5,
        "ssh_exec",
        json!({
            "asset_id":assets[0]["id"],"command":"printf synthetic-command-output; exit 7","intent":"synthetic blocked command"
        }),
    );
    let reply = await_reply(&mut h, operation, "blocking commands in the invalid mode");
    assert_eq!(
        result_from_wire(&reply, 5)["structuredContent"]["code"],
        "policy_unavailable"
    );
    assert_eq!(fixture.diagnostic_sample_runs_for_test(), before);
    assert_eq!(fs::read(&path).unwrap(), corrupt);

    await_frame(&mut h, "模式不可用");
    h.click_button_by_id("模式设置", "mcp-mode-settings");
    await_frame(&mut h, "恢复兼容模式");
    h.click_button_by_id("恢复兼容模式", "mcp-mode-confirm");
    await_frame(&mut h, "兼容模式（升级待确认）");
    assert_native_mode(&mut h, &send, 6, "compatibility");
    let backup = fs::read_dir(&profile.path)
        .unwrap()
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("native-mcp-policy.corrupt-")
        })
        .unwrap();
    assert_eq!(fs::read(backup.path()).unwrap(), corrupt);
    assert!(!profile.path.join("native-mcp-scope.json").exists());
}

#[test]
fn mcp_minimal_uploads_a_binary_by_path_without_a_gui_selection() {
    use myshelltool_desktop::{files::mcp_transfer::Direction, transport::fixture};
    use serde_json::json;
    use sha2::{Digest, Sha256};

    struct Source(PathBuf);
    impl Drop for Source {
        fn drop(&mut self) {
            let _ = fs::remove_file(self.0.join("source.bin"));
            let _ = fs::remove_dir(&self.0);
        }
    }

    let profile = Profile::new();
    let source = Source(
        PathBuf::from(option_env!("CARGO_TARGET_DIR").unwrap_or(env!("CARGO_MANIFEST_DIR")))
            .join(format!("mcp-binary-{:032x}", rand::random::<u128>())),
    );
    fs::create_dir(&source.0).unwrap();
    let local = source.0.join("source.bin");
    let bytes = (0..176_321)
        .map(|index| (index % 251) as u8)
        .collect::<Vec<_>>();
    fs::write(&local, &bytes).unwrap();
    let local = fs::canonicalize(local).unwrap();
    let remote = "/demo/transfer-lab/result.bin";
    let mut h = Harness::open(&profile);
    let (_fixture, send) =
        start_saved_asset_mcp_with(&mut h, true, fixture::start_mcp_transfer_test);
    let assets = listed_assets(&mut h, &send, 2);
    assert_eq!(assets.len(), 1);
    let client = h.read(|view, cx| {
        let tab = view
            .sessions
            .iter()
            .find(|tab| Some(tab.id) == view.active_id)
            .unwrap();
        assert!(
            tab.files
                .read(cx)
                .mcp_transfer_pair(Direction::Upload)
                .is_none()
        );
        tab.transport.as_ref().unwrap().file_client()
    });
    assert!(!h.test.did_prompt_for_paths());
    h.click("关闭 MCP 面板");

    let upload = request_tool(
        &send,
        3,
        "sftp_upload",
        json!({
            "asset_id":assets[0]["id"],"local_path":local,"remote_path":remote,"intent":"upload synthetic binary bytes"
        }),
    );
    let response = await_reply(&mut h, upload, "direct binary transfer");
    let result = result_from_wire(&response, 3);
    let receipt = &result["structuredContent"];
    assert_eq!(receipt["status"], "completed", "{receipt}");
    assert_eq!(receipt["bytes"], bytes.len());
    assert_eq!(receipt["sha256"], format!("{:x}", Sha256::digest(&bytes)));
    assert_eq!(
        h.read(|view, _| view
            .runtime
            .block_on(client.read_file(remote, bytes.len() + 1))
            .unwrap()),
        bytes
    );
    assert!(!h.has_accessibility_text("确认本次操作"));
    assert!(!h.test.did_prompt_for_paths());
}

#[test]
fn mcp_minimal_finishes_local_and_remote_workspace_without_removing_deliverables() {
    use myshelltool_desktop::transport::fixture;
    use serde_json::json;

    const PARENT: &str = "/demo/transfer-lab";
    const DELIVERABLE: &str = "/demo/transfer-lab/retained-report.txt";
    const TEMPORARY_TEXT: &str = "synthetic workspace log\n";
    const REPORT_TEXT: &str = "synthetic retained report\n";
    const DOWNLOAD_NAME: &str = "transient-download.txt";

    struct LocalWorkspace(PathBuf);
    impl Drop for LocalWorkspace {
        fn drop(&mut self) {
            let _ = fs::remove_file(self.0.join(DOWNLOAD_NAME));
            let _ = fs::remove_dir(&self.0);
        }
    }

    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    let (_fixture, send) =
        start_saved_asset_mcp_with(&mut h, true, fixture::start_mcp_transfer_test);
    assert_native_mode(&mut h, &send, 2, "minimal");
    let assets = listed_assets(&mut h, &send, 3);
    assert_eq!(assets.len(), 1);
    let asset = assets[0]["id"].as_str().unwrap();
    let client = h.read(|view, _| {
        let tab = view
            .sessions
            .iter()
            .find(|tab| Some(tab.id) == view.active_id)
            .unwrap();
        tab.transport.as_ref().unwrap().file_client()
    });
    h.click("关闭 MCP 面板");

    let call = |h: &mut Harness, id, name, arguments| {
        let response = request_tool(&send, id, name, arguments);
        let wire = await_reply(h, response, name);
        let result = result_from_wire(&wire, id);
        assert_ne!(
            result["isError"], true,
            "{name}: {}",
            result["structuredContent"]
        );
        result["structuredContent"].clone()
    };
    let task = call(
        &mut h,
        4,
        "task_begin",
        json!({
            "asset_id":asset,"remote_parent":PARENT,"local":true
        }),
    );
    let task_id = task["task_id"].as_str().unwrap();
    assert_eq!(task_id.len(), 32);
    assert!(task_id.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let component = format!("myshelltool-task-{task_id}");
    let remote_directory = task["remote_directory"].as_str().unwrap();
    assert_eq!(remote_directory, format!("{PARENT}/{component}"));
    let local_directory = PathBuf::from(task["local_directory"].as_str().unwrap());
    assert_eq!(
        fs::canonicalize(&local_directory).unwrap(),
        fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(component)
    );
    assert!(local_directory.is_dir());
    let local_workspace = LocalWorkspace(local_directory);
    let local_file = local_workspace.0.join(DOWNLOAD_NAME);
    let temporary_remote = format!("{remote_directory}/temporary-log.txt");
    let task_args = || json!({"asset_id":asset,"task_id":task_id});
    let status = call(&mut h, 5, "task_status", task_args());
    assert_eq!(status["status"], "active");
    assert_eq!(status["temporary_files"], 0);

    let remote_log = call(
        &mut h,
        6,
        "sftp_write_file",
        json!({
            "asset_id":asset,"task_id":task_id,"purpose":"temporary","mode":"direct",
            "path":temporary_remote,"content":TEMPORARY_TEXT,"intent":"save a temporary test log"
        }),
    );
    assert_eq!(remote_log["status"], "completed");
    assert!(remote_log["workspace_cleanup"].is_null());
    let downloaded = call(
        &mut h,
        7,
        "sftp_download",
        json!({
            "asset_id":asset,"task_id":task_id,"purpose":"temporary",
            "remote_path":temporary_remote,"local_path":local_file,"intent":"download a temporary test log"
        }),
    );
    assert_eq!(downloaded["status"], "completed");
    assert!(downloaded["workspace_cleanup"].is_null());
    assert_eq!(fs::read(&local_file).unwrap(), TEMPORARY_TEXT.as_bytes());

    let report = call(
        &mut h,
        8,
        "sftp_write_file",
        json!({
            "asset_id":asset,"task_id":task_id,"purpose":"deliverable","mode":"direct",
            "path":DELIVERABLE,"content":REPORT_TEXT,"intent":"preserve the synthetic final report"
        }),
    );
    assert_eq!(report["status"], "completed");
    let mut status_id = 100;
    let mut status = serde_json::Value::Null;
    await_control(&mut h, "task transfer calls settled", |h| {
        status = call(h, status_id, "task_status", task_args());
        status_id += 1;
        status["active_calls"] == 0
    });
    assert_eq!(status["status"], "active");
    assert_eq!(status["active_calls"], 0);
    assert_eq!(status["temporary_files"], 2);

    let finish = call(&mut h, 10, "task_finish", task_args());
    assert_eq!(finish["status"], "completed", "{finish}");
    assert_eq!(finish["removed_or_absent"], 2);
    assert_eq!(finish["pending_files"], 0);
    assert_eq!(finish["pending_directories"], 0);
    assert!(!local_file.exists());
    assert!(!local_workspace.0.exists());
    h.read(|view, _| {
        view.runtime.block_on(async {
            assert!(client.stat(&temporary_remote).await.unwrap().is_none());
            assert!(client.stat(remote_directory).await.unwrap().is_none());
            assert_eq!(
                client.read_file(DELIVERABLE, 128).await.unwrap(),
                REPORT_TEXT.as_bytes()
            );
        })
    });
    let stale_status = request_tool(&send, 11, "task_status", task_args());
    let reply = await_reply(
        &mut h,
        stale_status,
        "finished workspace no longer has an active task",
    );
    assert_eq!(result_from_wire(&reply, 11)["isError"], true);
    assert!(!h.has_accessibility_text("确认本次操作"));
}

#[test]
fn mcp_scope_tree_filters_one_row_but_protects_the_whole_group_and_future_members() {
    use serde_json::json;

    let profile = legacy_approval_profile();
    let path = profile.path.join("native-mcp-scope.json");
    let mut initial = saved_scope(&profile);
    initial["allAssets"] = json!(true);
    initial["deniedAssetIds"] = json!(["fixture-C"]);
    fs::write(&path, serde_json::to_vec(&initial).unwrap()).unwrap();
    let mut h = Harness::open(&profile);
    let (fixture, send) = start_saved_asset_mcp(&mut h, true);
    let connections = fixture.accepted_connections_for_test();
    h.test
        .simulate_window_resize(h.window, size(px(1168.), px(950.)));

    // One real loopback fixture, with separate saved asset IDs, credential references
    // and role tags. The two "主库" names must not be treated as one identity.
    let update_catalog =
        |h: &mut Harness, additions: &[(&str, &str, &str)], moves: &[(&str, &str)]| {
            h.update(|view, _, cx| {
                let secrets = view
                    .identity_store
                    .as_ref()
                    .unwrap()
                    .secret_store_for_asset_edit()
                    .unwrap();
                view.asset_book
                    .change(|store| {
                        let replica = &mut store.assets[0];
                        replica.name = "只读副本".into();
                        replica.group = "生产/数据库".into();
                        replica.tags = vec!["B".into(), "报表".into()];
                        let template = replica.clone();
                        for &(role, name, group) in additions {
                            let id = format!("fixture-{role}");
                            let credential = format!("{id}:password");
                            secrets
                                .save(&credential, &format!("{:032x}", rand::random::<u128>()))
                                .unwrap();
                            store.assets.push(myshelltool_core::ConnectionAsset {
                                id,
                                name: name.into(),
                                group: group.into(),
                                tags: vec![role.into()],
                                credential_id: Some(credential),
                                ..template.clone()
                            });
                        }
                        for &(role, group) in moves {
                            let asset = store
                                .assets
                                .iter_mut()
                                .find(|asset| asset.tags[0] == role)
                                .unwrap();
                            asset.group = group.into();
                        }
                        Ok(())
                    })
                    .unwrap();
                view.publish_assets_changed(cx);
            });
            h.draw();
        };
    let check = |h: &mut Harness, id, expected: &str| {
        let assets = listed_assets(h, &send, id);
        let mut roles = assets
            .iter()
            .map(|asset| {
                assert_eq!(asset["sudo"], "disabled");
                asset["tags"][0].as_str().unwrap()
            })
            .collect::<Vec<_>>();
        roles.sort_unstable();
        assert_eq!(roles.join(""), expected);
        assets
    };
    update_catalog(
        &mut h,
        &[
            ("A", "主库", "生产/数据库"),
            ("C", "备库", "生产/数据库/容灾"),
            ("D", "应用", "生产/应用"),
            ("E", "主库", "生产测试/数据库"),
            ("F", "测试节点", "测试"),
        ],
        &[],
    );
    let original = check(&mut h, 2, "ABDEF");
    let old_id = &original
        .iter()
        .find(|asset| asset["tags"][0] == "B")
        .unwrap()["id"];
    open_scope_editor(&mut h);
    let footer = h.button_center("保存授权范围");
    assert_tree_actions_aligned(
        &mut h,
        &[
            "排除整组 生产",
            "排除整组 生产/数据库",
            "排除整组 生产/数据库/容灾",
            "恢复继承 备库",
            "单独排除 只读副本",
        ],
    );
    h.click("收起 生产/数据库");
    replace_filter(&mut h, "搜索授权资产", "只读副本");
    await_frame(&mut h, "单独排除 只读副本");
    h.click("排除整组 生产/数据库");
    await_frame(&mut h, "全组 3 台，当前显示 1 台，隐藏 2 台");
    assert!(h.has_accessibility_text("新增排除 2 台"));
    h.click("确认排除整组");
    await_frame(&mut h, "单独允许 只读副本");
    assert_tree_actions_aligned(
        &mut h,
        &["排除整组 生产", "恢复继承 生产/数据库", "单独允许 只读副本"],
    );
    assert_eq!(h.button_center("保存授权范围"), footer);
    assert_eq!(saved_scope(&profile), initial);
    save_scope(&mut h, true);
    let restricted = saved_scope(&profile);
    assert_eq!(restricted["deniedAssetIds"], initial["deniedAssetIds"]);
    assert_eq!(
        restricted["deniedGroups"],
        json!([{"path":"生产/数据库","exceptIdentities":[]}])
    );
    check(&mut h, 3, "DEF");
    let refused = send(
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{
            "name":"ssh_exec","arguments":{"asset_id":old_id,"command":"whoami","intent":"synthetic read"}
        }}),
    );
    assert!(await_reply(&mut h, refused, "revoked group ID").contains("\"isError\":true"));
    assert_eq!(fixture.accepted_connections_for_test(), connections);
    assert!(h.read(|view, _| matches!(view.sessions[0].state, SessionState::Connected)));

    open_scope_editor(&mut h);
    replace_filter(&mut h, "搜索授权资产", "只读副本");
    h.click("单独允许 只读副本");
    save_scope(&mut h, true);
    let excepted = saved_scope(&profile);
    assert_eq!(
        excepted["deniedGroups"][0]["exceptIdentities"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(excepted.get("agentAccess").is_none());
    let permitted = check(&mut h, 5, "BDEF");
    let replica = permitted
        .iter()
        .find(|asset| asset["tags"][0] == "B")
        .unwrap();
    assert_eq!(replica["status"], "Connected");
    let read = send(
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{
            "name":"ssh_exec","arguments":{"asset_id":replica["id"],"command":"whoami","intent":"synthetic read"}
        }}),
    );
    assert!(
        await_reply(&mut h, read, "group exception on active connection")
            .contains("sample-account")
    );
    assert_eq!(fixture.accepted_connections_for_test(), connections);

    update_catalog(
        &mut h,
        &[("G", "新节点", "生产/数据库")],
        &[("F", "生产/数据库/容灾")],
    );
    check(&mut h, 7, "BDE");
    update_catalog(&mut h, &[], &[("A", "测试"), ("C", "测试")]);
    check(&mut h, 8, "ABDE");
    assert_eq!(saved_scope(&profile), excepted);

    open_scope_editor(&mut h);
    h.click("只看例外");
    h.click("恢复继承 生产/数据库");
    h.click("确认恢复继承");
    save_scope(&mut h, true);
    check(&mut h, 9, "ABDEFG");
    assert_eq!(saved_scope(&profile)["deniedGroups"], json!([]));
    open_scope_editor(&mut h);
    h.click("排除整组 生产/数据库");
    h.click("确认排除整组");
    save_scope(&mut h, false);
    check(&mut h, 10, "ADE");
    assert_eq!(
        saved_scope(&profile)["deniedGroups"],
        restricted["deniedGroups"]
    );
}

#[test]
fn mcp_other_window_group_exclusion_revokes_pending_approval_and_all_routes() {
    use myshelltool_core::mcp_scope::{DeniedGroup, McpScope};
    use myshelltool_desktop::mcp::McpScopeStore;
    use serde_json::json;

    let profile = legacy_service_without_scope_profile();
    let mut h = Harness::open(&profile);
    let (fixture, send) = start_saved_asset_mcp(&mut h, true);
    let connections = fixture.accepted_connections_for_test();
    let initial = listed_assets(&mut h, &send, 2);
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0]["sudo"], "disabled");
    assert!(!profile.path.join("native-mcp-scope.json").exists());
    let request = send(json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
    "params":{"name":"ssh_exec","arguments":{
        "asset_id":initial[0]["id"],"command":"whoami -h","intent":"synthetic approval"
    }}}));
    await_frame(&mut h, "批准并执行命令");
    h.update(|view, _, cx| view.open_additional_window(cx));
    h.draw();
    let other = h
        .test
        .windows()
        .into_iter()
        .find(|w| *w != h.window)
        .unwrap();
    other
        .update(&mut h.test, |root, _, cx| {
            let root = root.downcast::<gpui_kit::base::Root>().unwrap();
            let workbench = root
                .read(cx)
                .view()
                .clone()
                .downcast::<Workbench>()
                .unwrap();
            workbench.update(cx, |view, _| {
                let store = McpScopeStore::for_profile(view.asset_book.data_directory().unwrap());
                view.runtime.block_on(async {
                    let reviewed = store.read().await;
                    store
                        .save(
                            &reviewed,
                            McpScope {
                                denied_groups: vec![DeniedGroup {
                                    path: crate::assets::UNGROUPED.into(),
                                    except_identities: vec![],
                                }],
                                ..Default::default()
                            },
                        )
                        .await
                        .unwrap();
                });
            });
        })
        .unwrap();
    let reply = await_reply(
        &mut h,
        request,
        "pending approval revoked by another window",
    );
    assert!(reply.contains("\"isError\":true"));
    assert!(!reply.contains("sample-account"));
    h.until("old GUI proof revoked", |view, _| {
        view.mcp_session.is_none()
    });
    h.update(|view, window, cx| {
        window.activate_window();
        view.open_mcp(window, cx);
    });
    await_frame(&mut h, "当前会话不符合范围");
    assert!(!h.has_accessibility_text("批准并执行命令"));
    assert!(listed_assets(&mut h, &send, 4).is_empty());
    let read = send(json!({"jsonrpc":"2.0","id":5,"method":"resources/read",
        "params":{"uri":"myshelltool://sessions"}}));
    let denied = await_reply(&mut h, read, "blocked current session");
    assert!(denied.contains("\"error\"") || denied.contains("\"isError\":true"));
    assert!(!denied.contains("合成服务维护资产"));
    assert_eq!(fixture.accepted_connections_for_test(), connections);
    assert!(h.read(|view, _| matches!(view.sessions[0].state, SessionState::Connected)));

    open_scope_editor(&mut h);
    h.click("单独允许 合成服务维护资产");
    save_scope(&mut h, true);
    h.update(|view, window, cx| view.open_mcp(window, cx));
    await_frame(&mut h, "当前会话符合范围");
    current_asset(&mut h, &send, 6);
    h.click("关闭 MCP 面板");
    h.update(|view, window, cx| view.close_tab(view.active_id.unwrap(), window, cx));
    let now = listed_assets(&mut h, &send, 7);
    assert_eq!(now.len(), 1);
    assert_ne!(now[0]["id"], initial[0]["id"]);
    assert_eq!(now[0]["status"], "Idle");
    assert_eq!(now[0]["sudo"], "disabled");
    let read = send(json!({"jsonrpc":"2.0","id":8,"method":"tools/call",
    "params":{"name":"ssh_exec","arguments":{
        "asset_id":now[0]["id"],"command":"whoami","intent":"synthetic background read"
    }}}));
    assert!(await_reply(&mut h, read, "exception after disconnect").contains("sample-account"));
    assert_eq!(fixture.accepted_connections_for_test(), connections + 1);
}

#[test]
fn mcp_saved_grant_reuses_gui_then_opens_background_only_after_authorization() {
    use serde_json::json;
    let profile = legacy_service_without_scope_profile();
    let mut h = Harness::open(&profile);
    let (fixture, send) = start_saved_asset_mcp(&mut h, true);
    h.test
        .simulate_window_resize(h.window, size(px(1250.), px(1820.)));
    h.click("编辑附加授权范围");
    await_frame(&mut h, "全部授权 · 开");
    assert!(!profile.path.join("native-mcp-scope.json").exists());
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
        let mut assets = listed_assets(h, &send, id);
        assert_eq!(assets.len(), 1);
        assert_eq!(assets[0]["sudo"], expected);
        assets.remove(0)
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
    assert_eq!(list(&mut h,2)["sudo"],"disabled");
    assert!(!profile.path.join("native-mcp-scope.json").exists());
    h.test.simulate_window_resize(h.window, size(px(1250.), px(1820.)));
    h.click("编辑附加授权范围");
    await_frame(&mut h,"sudo · 不提权");
    h.click("sudo · 不提权");
    h.click("本机代用");
    h.click("保存授权范围");
    await_frame(&mut h,"确认保存范围变更");
    assert!(!profile.path.join("native-mcp-scope.json").exists());
    h.click("确认保存范围变更");
    await_frame(&mut h,"已保存范围");
    let saved: serde_json::Value = serde_json::from_slice(
        &fs::read(profile.path.join("native-mcp-scope.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(saved["allAssets"], true);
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
    h.update(|view, window, cx| view.open_mcp(window, cx));
    await_frame(&mut h, "编辑附加授权范围");
    h.click("编辑附加授权范围");
    await_frame(&mut h, "收起 未分组");
    let save_position = h.button_center("保存授权范围");
    let exclude_position = h.button_center("单独排除 合成服务维护资产");
    h.click("收起 未分组");
    h.click("展开 未分组");
    assert_eq!(exclude_position, h.button_center("单独排除 合成服务维护资产"));
    h.click("单独排除 合成服务维护资产");
    await_frame(&mut h, "未分组 · 1 排除");
    assert_eq!(exclude_position.y, h.button_center("恢复继承 合成服务维护资产").y);
    assert_eq!(save_position, h.button_center("保存授权范围"));
    h.click("保存授权范围");
    await_frame(&mut h, "已保存范围");
    let excluded = send(json!({"jsonrpc":"2.0","id":7,"method":"tools/call",
        "params":{"name":"list_assets","arguments":{}}}));
    let response = await_reply(&mut h, excluded, "list excludes the selected asset");
    let entry = response.lines().filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|entry| entry["id"] == 7).unwrap();
    let listed: serde_json::Value = serde_json::from_str(
        entry["result"]["content"][0]["text"].as_str().unwrap()
    ).unwrap();
    assert_eq!(listed["count"], 0);
    for file in ["mcp-secrets/audit.json","connection-assets.json","native-mcp-scope.json"] {
        assert!(!fs::read_to_string(profile.path.join(file)).unwrap().contains("fixturesudopassword"));
    }
}
