use std::{
    cell::RefCell,
    fs,
    path::PathBuf,
    rc::Rc,
    thread,
    time::{Duration, Instant},
};

use gpui::{
    AnyWindowHandle, App, Context, CursorStyle, Entity, Modifiers, MouseButton, OperatingSystem,
    Pixels, PlatformInfo, PlatformTarget, Point, TestAppContext, VisualTestContext, Window, point,
    px, size,
};
#[cfg(feature = "sync")]
use gpui_kit::ClipboardItem;
use gpui_kit::component::WindowExt;
use myshelltool_desktop::editor::EditorTarget;

use super::{Desktop, SessionState, Workbench};

struct Profile {
    name: String,
    path: PathBuf,
}

impl Profile {
    fn new() -> Self {
        let name = format!("headless-workbench-{:032x}", rand::random::<u128>());
        let path = std::env::temp_dir()
            .join("myshelltool-native-tests")
            .join(format!("profile-{name}"));
        assert!(!path.exists(), "profile starts empty");
        Self { name, path }
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        if self.path.exists() {
            assert!(
                self.path
                    .starts_with(std::env::temp_dir().join("myshelltool-native-tests"))
            );
            fs::remove_dir_all(&self.path).expect("remove unique synthetic profile");
        }
    }
}

struct Harness {
    test: TestAppContext,
    window: AnyWindowHandle,
    workbench: Entity<Workbench>,
}

impl Harness {
    fn open(profile: &Profile) -> Self {
        Self::open_workbench(profile, false)
    }

    fn open_startup(profile: &Profile) -> Self {
        Self::open_workbench(profile, true)
    }

    fn open_workbench(profile: &Profile, startup: bool) -> Self {
        let mut test = TestAppContext::single();
        test.set_platform_info(PlatformInfo {
            os: OperatingSystem::Windows,
            target: PlatformTarget::Native,
        });
        let (desktop, opening) = test.update(|cx| {
            gpui_kit::init(cx);
            cx.bind_keys(super::workbench_shortcuts());
            let desktop = Desktop::new(
                tokio::runtime::Runtime::new().unwrap(),
                Some(profile.name.clone()),
                false,
            );
            let opening = if startup {
                desktop.open_startup(cx)
            } else {
                desktop.open(true, cx)
            };
            (desktop, opening)
        });
        let result = Rc::new(RefCell::new(None));
        let pending = result.clone();
        test.update(|cx| {
            cx.spawn(async move |_| *pending.borrow_mut() = Some(opening.await))
                .detach()
        });
        test.run_until_parked();
        let (window, workbench) = result
            .borrow_mut()
            .take()
            .expect("virtual window must open")
            .expect("assemble GPUI Kit Root");
        if !startup {
            assert_eq!(test.windows(), vec![window]);
        }
        drop(desktop);
        let mut harness = Self {
            test,
            window,
            workbench,
        };
        harness.update(|_, window, _| window.activate_window());
        harness
            .test
            .simulate_window_resize(window, size(px(800.), px(600.)));
        let mut virtual_window = VisualTestContext::from_window(window, &harness.test);
        virtual_window.simulate_accessibility_activation();
        harness.draw();
        assert!(harness.update(|_, window, _| window.is_window_active()));
        harness
    }

    fn update<T>(
        &mut self,
        action: impl FnOnce(&mut Workbench, &mut Window, &mut Context<Workbench>) -> T,
    ) -> T {
        self.window
            .update(&mut self.test, |_, window, cx| {
                self.workbench
                    .update(cx, |view, cx| action(view, window, cx))
            })
            .unwrap()
    }

    fn read<T>(&self, f: impl FnOnce(&Workbench, &App) -> T) -> T {
        self.test.read(|cx| f(self.workbench.read(cx), cx))
    }

    fn draw(&mut self) {
        self.test.run_until_parked();
        self.window
            .update(&mut self.test, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
    }

    fn keys(&mut self, keys: &str) {
        self.draw();
        self.test.simulate_keystrokes(self.window, keys);
        self.draw();
    }

    fn until(&mut self, label: &str, check: impl Fn(&Workbench, &App) -> bool) {
        let start = Instant::now();
        loop {
            self.test.run_until_parked();
            self.update(|view, window, cx| view.poll_events(window, cx));
            if self.read(&check) {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "waiting for {label}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn dial(&mut self) -> usize {
        self.update(|view, window, cx| view.connect(window, cx));
        let id = self.read(|view, _| view.active_id.expect("new session created"));
        self.until("host-key challenge", |view, _| {
            matches!(
                view.sessions
                    .iter()
                    .find(|session| session.id == id)
                    .unwrap()
                    .state,
                SessionState::AwaitingHostKey(_)
            )
        });
        assert!(self.update(|view, window, _| view.reject_host_key_focus.is_focused(window)));
        self.draw();
        id
    }

    fn accept(&mut self, id: usize) {
        self.update(|view, window, cx| view.accept_host_key_focus.focus(window, cx));
        self.keys("enter");
        self.until("trusted fixture SSH session", |view, _| {
            view.sessions
                .iter()
                .any(|session| session.id == id && matches!(session.state, SessionState::Connected))
        });
    }

    fn button_center(&mut self, label: &str) -> Point<Pixels> {
        self.draw();
        self.window
            .update(&mut self.test, |_, window, _| {
                window.harness_button_center(label)
            })
            .unwrap()
            .unwrap_or_else(|| panic!("missing button {label}"))
    }

    fn click(&mut self, label: &str) {
        let center = self.button_center(label);
        VisualTestContext::from_window(self.window, &self.test)
            .simulate_click(center, Modifiers::default());
        self.draw();
    }

    fn cursor_at(&mut self, position: Point<Pixels>) -> CursorStyle {
        VisualTestContext::from_window(self.window, &self.test).simulate_mouse_move(
            position,
            None,
            Modifiers::default(),
        );
        self.draw();
        self.test.read(|cx| {
            let state = cx.debug_state();
            let window = state["windows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|window| window["id"] == self.window.window_id().as_u64())
                .expect("debug state contains the workbench window");
            serde_json::from_value::<Option<CursorStyle>>(window["cursor_style"].clone())
                .expect("debug state contains the resolved cursor")
                .unwrap_or_default()
        })
    }

    fn click_button_by_id(&mut self, label: &str, element_id: &'static str) {
        self.draw();
        let center = self
            .window
            .update(&mut self.test, |_, window, _| {
                window.harness_button_center_by_id(label, element_id)
            })
            .unwrap()
            .unwrap_or_else(|| panic!("missing button {element_id} ({label})"));
        VisualTestContext::from_window(self.window, &self.test)
            .simulate_click(center, Modifiers::default());
        self.draw();
    }

    fn tab_label(&self, id: usize) -> String {
        self.read(|view, _| {
            let session = view
                .sessions
                .iter()
                .find(|session| session.id == id)
                .unwrap();
            let endpoint = session.target.endpoint();
            let duplicate = view
                .sessions
                .iter()
                .any(|other| other.id != id && other.target == session.target);
            let prefix = if duplicate {
                format!("{} · ", id + 1)
            } else {
                String::new()
            };
            format!("{prefix}{endpoint} · {}", session.state.label())
        })
    }

    fn drag_towards(&mut self, tab: &str, target: Point<Pixels>) {
        let start = self.button_center(tab);
        let mut window = VisualTestContext::from_window(self.window, &self.test);
        window.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        window.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
        self.draw();
        assert!(self.read(|view, cx| view.tab_drag.is_some() && cx.has_active_drag()));
    }

    fn release_at(&mut self, target: Point<Pixels>) {
        self.release_button(target, MouseButton::Left);
    }

    fn release_button(&mut self, target: Point<Pixels>, button: MouseButton) {
        VisualTestContext::from_window(self.window, &self.test).simulate_mouse_up(
            target,
            button,
            Modifiers::default(),
        );
        self.draw();
    }

    fn has_accessibility_text(&mut self, text: &str) -> bool {
        self.draw();
        self.window
            .update(&mut self.test, |_, window, _| {
                window
                    .debug_a11y_tree_json()
                    .is_some_and(|tree| tree.contains(text))
            })
            .unwrap()
    }
}

#[test]
fn jump_role_hides_only_the_explicit_entry_and_preserves_the_catalogue() {
    use crate::assets::asset_metadata;
    use super::jump_center::Page;
    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    h.update(|view, _, cx| {
        let mut business = asset_metadata("business".into(), "Target for jump".into(),
            "target.invalid".into(), 22, "ops".into(), "业务".into());
        business.jump_host = Some("shared.invalid:22".into());
        let shared = asset_metadata("shared".into(), "Shared connection".into(),
            "shared.invalid".into(), 22, "ops".into(), "跳板测试".into());
        view.asset_book.change(|book| {
            book.assets.extend([business, shared]);
            Ok(())
        }).unwrap();
        view.publish_assets_changed(cx);
    });
    h.click("网关与跳板");
    assert!(h.has_accessibility_text("Shared connection"));
    h.click("详情");
    assert!(h.has_accessibility_text("当前角色 · 兼用"));
    let path = profile.path.join("connection-assets.json");
    let assets_before = fs::read(&path).unwrap();
    h.click("仅作跳板");
    assert!(h.has_accessibility_text("当前角色 · 仅作跳板"));
    h.click_button_by_id("关闭", "close-jump-center");
    h.update(|view, _, _| {
        assert!(view.jump_only(&view.asset_book.entries().assets[1]));
        let result = view.search_connections("Shared").remove(0);
        assert!(result.label.ends_with("跳板"));
    });
    assert_eq!(fs::read(&path).unwrap(), assets_before);
    drop(h);
    let mut h = Harness::open(&profile);
    h.update(|view, window, cx| {
        assert!(view.jump_only(&view.asset_book.entries().assets[1]));
        view.open_jump_center(Page::Role("shared".into()), window, cx);
    });
    h.click("兼作跳板");
    assert!(h.has_accessibility_text("当前角色 · 兼用"));
    assert_eq!(fs::read(&path).unwrap(), assets_before);
}

#[test]
fn jump_batch_keeps_confirmation_visible_when_the_preview_scrolls() {
    use crate::assets::asset_metadata;
    use super::jump_center::Page;

    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    VisualTestContext::from_window(h.window, &h.test)
        .simulate_window_resize(h.window, size(px(514.), px(470.)));
    h.update(|view, window, cx| {
        view.asset_book.change(|book| {
            book.assets.push(asset_metadata(
                "fixture-jump".into(), "Fixture SSH jump".into(),
                "jump.invalid".into(), 22, "ops".into(), String::new(),
            ));
            for index in 0..8 {
                let mut host = asset_metadata(
                    format!("target-{index}"), format!("Target {index}"),
                    format!("target-{index}.invalid"), 22, "ops".into(), "Fixture group".into(),
                );
                if index == 0 {
                    host.jump_host = Some("jump.invalid:22".into());
                }
                book.assets.push(host);
            }
            Ok(())
        }).unwrap();
        view.publish_assets_changed(cx);
        view.open_jump_center(Page::Group("Fixture group".into()), window, cx);
    });
    h.click("设置为直连");
    h.click("应用到所选主机");
    assert!(h.has_accessibility_text("当前路径"));
    assert!(h.has_accessibility_text("拟用路径"));
    assert!(h.has_accessibility_text("已选 0 台主机"));
    h.click("选择");
    assert!(h.has_accessibility_text("已选 1 台主机"));
    let confirm = h.button_center("确认更新路径");
    let position = h.button_center("取消选择");
    VisualTestContext::from_window(h.window, &h.test).simulate_event(gpui_kit::ScrollEvent {
        position,
        delta: gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-500.))),
        ..Default::default()
    });
    assert_eq!(h.button_center("确认更新路径"), confirm);
    h.click("确认更新路径");
    assert!(h.read(|view, _| view.asset_book.entries().assets[1].jump_host.is_none()));
}

#[test]
fn cancelling_inline_jump_creation_keeps_the_target_editor() {
    use super::{asset_editor::Operation, jump_center::Page};
    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    h.update(|view, window, cx| {
        view.show_asset_editor(Operation::SaveAsset(None), window, cx);
        view.open_jump_center(Page::Choose, window, cx);
    });
    h.click("新增 SSH 跳板");
    assert!(h.has_accessibility_text("新增 SSH 跳板"));
    h.click("关闭新增 SSH 跳板");
    assert!(h.has_accessibility_text("新增连接资产"));
    assert!(!profile.path.join("connection-assets.json").exists());
}

#[test]
fn new_asset_dialog_keeps_actions_visible_and_saves_the_validated_destination() {
    use super::Target;
    use super::asset_editor::Operation;

    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    let scroll_form = |harness: &mut Harness, delta| {
        let position = harness
            .update(|_, window, _| window.harness_region_center("连接资产表单"))
            .expect("asset form scroll area");
        VisualTestContext::from_window(harness.window, &harness.test).simulate_event(
            gpui_kit::ScrollEvent {
                position,
                delta: gpui_kit::ScrollDelta::Pixels(point(px(0.), px(delta))),
                ..Default::default()
            },
        );
        harness.draw();
    };
    let sudo_field = |harness: &mut Harness| {
        harness.draw();
        harness.update(|_, window, _| window.harness_input_center("sudo 密码"))
    };
    harness.update(|view, window, cx| {
        view.form.fill(
            &Target {
                host: "2001:db8::1".into(),
                port: 2202,
                username: "fixture".into(),
            },
            window,
            cx,
        );
        view.show_asset_editor(
            Operation::AddAssetInGroup("Fixture/Test".into()),
            window,
            cx,
        );
    });

    let close = harness.button_center("关闭新增连接资产");
    let cancel = harness.button_center("取消");
    let confirm = harness.button_center("确认");
    assert!(close.y < cancel.y && cancel.y == confirm.y && confirm.y < px(600.));
    assert_eq!(harness.cursor_at(confirm), CursorStyle::PointingHand);
    let input = harness
        .update(|_, window, _| window.harness_input_center("名称"))
        .expect("asset name input");
    assert_eq!(harness.cursor_at(input), CursorStyle::IBeam);
    assert!(harness.has_accessibility_text("新增连接资产"));
    assert!(sudo_field(&mut harness).is_none());
    harness.click("高级设置");
    scroll_form(&mut harness, -300.);
    assert!(sudo_field(&mut harness).is_some());
    assert_eq!(harness.button_center("关闭新增连接资产"), close);
    assert_eq!(harness.button_center("确认"), confirm);
    scroll_form(&mut harness, 600.);
    harness.click("高级设置");
    assert!(sudo_field(&mut harness).is_none());
    harness.click("确认");
    assert!(harness.has_accessibility_text("请输入有效的资产名称。"));
    assert!(harness.read(|view, _| view.asset_book.entries().assets.is_empty()));

    harness.click("关闭新增连接资产");
    assert!(harness.read(|view, _| !view.asset_editor.is_open()));
    harness.update(|view, window, cx| {
        view.show_asset_editor(
            Operation::AddAssetInGroup("Fixture/Test".into()),
            window,
            cx,
        );
    });
    harness.draw();
    harness
        .test
        .simulate_input(harness.window, "Synthetic asset");
    harness.click("确认");
    assert!(harness.read(|view, _| !view.asset_editor.is_open()));
    harness.read(|view, _| {
        let assets = &view.asset_book.entries().assets;
        assert_eq!(assets.len(), 1);
        let asset = &assets[0];
        assert_eq!(asset.name, "Synthetic asset");
        assert_eq!(asset.host, "2001:db8::1");
        assert_eq!(asset.port, 2202);
        assert_eq!(asset.username, "fixture");
        assert_eq!(asset.group, "Fixture/Test");
        assert!(asset.credential_id.is_none());
    });

    let asset_id = harness.read(|view, _| view.asset_book.entries().assets[0].id.clone());
    harness.update(|view, window, cx| {
        view.show_asset_editor(Operation::SaveAsset(Some(asset_id.clone())), window, cx);
    });
    harness.draw();
    let (name, address) = harness
        .window
        .update(&mut harness.test, |_, window, _| {
            (
                window.harness_input_center("名称").unwrap(),
                window.harness_input_center("连接地址").unwrap(),
            )
        })
        .unwrap();
    let close = harness.button_center("关闭资产操作");
    let cancel = harness.button_center("取消");
    let save = harness.button_center("保存");
    assert!(name.x < address.x && name.y == address.y);
    assert!(close.y < name.y && name.y < save.y && cancel.y == save.y && save.y < px(600.));
    assert!(sudo_field(&mut harness).is_none());
    harness.click("高级设置");
    scroll_form(&mut harness, -300.);
    assert!(sudo_field(&mut harness).is_some());
    assert_eq!(harness.button_center("关闭资产操作"), close);
    assert_eq!(harness.button_center("保存"), save);
    scroll_form(&mut harness, 600.);
    harness.click("高级设置");
    assert!(sudo_field(&mut harness).is_none());

    VisualTestContext::from_window(harness.window, &harness.test)
        .simulate_click(name, Modifiers::default());
    harness.keys("ctrl-a");
    harness.test.simulate_input(harness.window, "Renamed asset");
    harness.click("保存");
    assert!(harness.read(|view, _| !view.asset_editor.is_open()));
    harness.read(|view, _| {
        let asset = &view.asset_book.entries().assets[0];
        assert_eq!(asset.name, "Renamed asset");
        assert_eq!(asset.host, "2001:db8::1");
        assert_eq!(asset.port, 2202);
        assert_eq!(asset.username, "fixture");
        assert!(asset.credential_id.is_none());
    });

    harness.update(|view, window, cx| {
        view.show_asset_editor(
            Operation::RemoveAsset {
                id: asset_id,
                name: "Renamed asset".into(),
            },
            window,
            cx,
        );
    });
    assert!(harness.button_center("删除").y < px(600.));
    harness.keys("enter");
    assert!(harness.read(|view, _| {
        !view.asset_editor.is_open() && view.asset_book.entries().assets.len() == 1
    }));
}

#[test]
fn sidebar_drags_reorder_siblings_move_assets_and_reject_stale_or_cancelled_releases() {
    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    h.test
        .simulate_window_resize(h.window, size(px(1168.), px(744.)));
    h.update(|view, _, cx| {
        view.sidebar_collapsed = Some(false);
        view.asset_book
            .change(|store| {
                store.groups = ["Zeta", "Hidden", "Alpha", "Alpha/Empty"]
                    .map(str::to_owned)
                    .to_vec();
                for (id, name, group) in [("a", "Synthetic A", "Zeta"), ("b", "Synthetic B", "")] {
                    let asset = crate::assets::asset_metadata(
                        id.into(),
                        name.into(),
                        format!("{id}.example"),
                        22,
                        "demo".into(),
                        group.into(),
                    );
                    store.assets.push(asset);
                }
                Ok(())
            })
            .unwrap();
        view.publish_assets_changed(cx);
        cx.notify();
    });
    let group_a = "Zeta · 1 个资产";
    let group_b = "Alpha · 0 个资产";
    let drag = |h: &mut Harness, source: &str, target: Point<Pixels>| {
        let source = h.button_center(source);
        let mut window = VisualTestContext::from_window(h.window, &h.test);
        window.simulate_mouse_down(source, MouseButton::Left, Modifiers::default());
        window.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
        h.draw();
        assert!(h.read(|view, cx| view.sidebar_drag.is_some() && cx.has_active_drag()));
    };
    let after = point(
        h.button_center(group_b).x,
        h.button_center(group_b).y + px(7.),
    );
    drag(&mut h, group_a, after);
    h.release_at(after);
    assert_eq!(
        h.read(|view, _| view.asset_book.entries().groups.clone()),
        ["Hidden", "Alpha", "Alpha/Empty", "Zeta"],
    );
    let before = point(
        h.button_center(group_b).x,
        h.button_center(group_b).y - px(7.),
    );
    drag(&mut h, group_a, before);
    h.release_at(before);
    assert_eq!(
        h.read(|view, _| view.asset_book.entries().groups.clone()),
        ["Hidden", "Zeta", "Alpha", "Alpha/Empty"],
    );
    let target = h.button_center(group_b);
    let asset = "Synthetic A · demo@a.example:22";
    drag(&mut h, asset, target);
    h.keys("escape");
    h.release_at(target);
    drag(&mut h, asset, target);
    h.release_button(target, MouseButton::Right);
    assert!(h.read(|view, cx| {
        view.asset_book.entries().assets[0].group == "Zeta" && !cx.has_active_drag()
    }));
    drag(&mut h, asset, target);
    h.update(|view, _, _| {
        view.asset_book
            .change(|store| {
                store.groups.push("Concurrent".into());
                Ok(())
            })
            .unwrap();
    });
    h.release_at(target);
    assert!(h.read(|view, _| view.asset_book.entries().assets[0].group == "Zeta"));
    drag(&mut h, asset, target);
    h.release_at(target);
    assert!(h.read(|view, _| view.asset_book.entries().assets[0].group == "Alpha"));
    let ungrouped = h.button_center("未分组 · 1 个资产");
    drag(&mut h, asset, ungrouped);
    h.release_at(ungrouped);

    let reopened = crate::assets::AssetBook::open(Some(&profile.name));
    assert_eq!(
        reopened.entries().groups,
        ["Hidden", "Zeta", "Alpha", "Alpha/Empty", "Concurrent"]
    );
    assert_eq!(reopened.entries().assets[0].group, "未分组");
    assert_eq!(reopened.entries().assets[0].host, "a.example");
    assert_eq!(h.test.windows().len(), 1);
}

#[cfg(feature = "sync")]
#[test]
fn recovery_guide_copies_only_the_current_validated_local_backup_id() {
    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    let state = profile.path.join("sync-state.json");
    let id = "cafe1234567890abcdefdeadbeef987654";
    fs::write(&state, format!(r#"{{"gist_id":"{id}"}}"#)).unwrap();
    let mut h = Harness::open(&profile);
    h.test
        .simulate_window_resize(h.window, size(px(1168.), px(900.)));
    h.update(|view, window, cx| view.open_sync(window, cx));
    assert!(!h.has_accessibility_text(id));
    assert!(h.has_accessibility_text("已绑定备份 · 987654"));
    h.click("换机恢复指引");
    h.click("复制当前备份 Gist ID");
    assert_eq!(
        h.test.read_from_clipboard().unwrap().text().as_deref(),
        Some(id)
    );
    assert!(!h.has_accessibility_text(id));
    for contents in [
        r#"{"gist_id":"https://example.invalid/redacted"}"#,
        "{}",
        "{",
    ] {
        fs::write(&state, contents).unwrap();
        h.test.update(|cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("synthetic-sentinel".into()))
        });
        h.click("复制当前备份 Gist ID");
        assert_eq!(
            h.test.read_from_clipboard().unwrap().text().as_deref(),
            Some("synthetic-sentinel")
        );
        assert!(h.has_accessibility_text("未复制"));
    }
}

#[cfg(feature = "sync")]
#[test]
fn isolated_workbench_has_no_startup_sync_and_exposes_only_the_disabled_panel() {
    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    h.test
        .simulate_window_resize(h.window, size(px(1168.), px(744.)));
    let owner = h.window;
    assert!(h.read(|view, cx| {
        view.sync_panel.is_none() && view.desktop.blocks_automatic_sync(owner, cx)
    }));
    h.click("设置");
    h.click_button_by_id("同步", "settings-sync");
    assert!(h.read(|view, cx| {
        view.sync_panel.is_some() && view.desktop.blocks_automatic_sync(owner, cx)
    }));
    let started = Instant::now();
    while !h.has_accessibility_text("隔离测试环境，GitHub 同步已禁用") {
        if started.elapsed() > Duration::from_secs(5) {
            let accessibility = h
                .window
                .update(&mut h.test, |_, window, _| window.debug_a11y_tree_json())
                .unwrap();
            panic!("isolated sync notice missing from accessibility tree {accessibility:?}");
        }
        thread::sleep(Duration::from_millis(5));
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        for handle in self.test.windows() {
            let _ = handle.update(&mut self.test, |_, window, _| window.remove_window());
        }
        self.test.run_until_parked();
    }
}

#[test]
fn loopback_button_requires_a_debug_build_and_an_isolated_profile() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    for isolated in [true, false] {
        for collapsed in [true, false] {
            harness.update(|view, window, cx| {
                view.test_profile = isolated;
                view.change_sidebar_preference(collapsed, window);
                cx.notify();
            });
            harness.button_center(if collapsed {
                "展开连接资产"
            } else {
                "收起连接资产"
            });
            let visible = harness
                .update(|_, window, _| window.harness_button_center("启动回环测试服务").is_some());
            assert_eq!(visible, cfg!(debug_assertions) && isolated);
        }
    }
}

#[test]
fn actual_root_opens_narrow_and_renders_corrupt_profile_without_overwrite() {
    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    for name in [
        "preferences.json",
        "workspace-restore.json",
        "connection-assets.json",
    ] {
        fs::write(profile.path.join(name), b"{").unwrap();
    }
    let mut harness = Harness::open(&profile);
    harness.update(|view, window, _| {
        assert_eq!(window.viewport_size(), size(px(800.), px(600.)));
        assert!(view.test_profile && !view.allow_remote);
        assert!(view.is_sidebar_collapsed(window));
        assert!(view.is_summary_collapsed(window));
        assert!(view.sessions.is_empty());
        assert!(view.asset_book.load_error().is_some());
        assert!(view.preferences_error.is_some());
        assert!(view.restore_plan.is_err());
    });
    harness.update(|view, window, cx| view.open_settings(window, cx));
    harness.draw();
    assert!(harness.read(|view, _| view.settings.is_open()));
    harness.keys("escape");
    assert!(!harness.read(|view, _| view.settings.is_open()));
    harness.keys("ctrl-shift-n");
    assert_eq!(harness.test.windows().len(), 2);
    for name in [
        "preferences.json",
        "workspace-restore.json",
        "connection-assets.json",
    ] {
        assert_eq!(fs::read(profile.path.join(name)).unwrap(), b"{");
    }
}

fn child_workbench(root: gpui::AnyView, cx: &App) -> Entity<Workbench> {
    let root = root.downcast::<gpui_kit::base::Root>().unwrap();
    root.read(cx)
        .view()
        .clone()
        .downcast::<Workbench>()
        .unwrap()
}

#[test]
fn named_asset_windows_restore_explicitly_without_connecting_and_keep_per_window_layout() {
    use crate::assets::asset_metadata;
    use crate::preferences::AppearancePreference;

    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness.update(|view, _, cx| {
        view.asset_book
            .change(|book| {
                for id in ["asset-1", "asset-2"] {
                    book.assets.push(asset_metadata(
                        id.into(),
                        id.into(),
                        format!("{id}.example"),
                        22,
                        "synthetic".into(),
                        String::new(),
                    ));
                }
                Ok(())
            })
            .unwrap();
        view.publish_assets_changed(cx);
        view.open_asset_workspace("asset-1", cx);
        view.open_asset_workspace("asset-1", cx);
        view.open_asset_workspace("asset-2", cx);
    });
    harness.draw();
    assert_eq!(harness.test.windows().len(), 3);

    let children: Vec<_> = harness
        .test
        .windows()
        .into_iter()
        .filter(|handle| *handle != harness.window)
        .map(|handle| {
            let id = handle
                .update(&mut harness.test, |root, window, cx| {
                    let view = child_workbench(root, cx);
                    let view = view.read(cx);
                    assert!(view.sessions.is_empty());
                    let id = view.asset_window_id.clone().unwrap();
                    assert_eq!(view.form.target(cx).unwrap().host, format!("{id}.example"));
                    assert!(window.bounds().size.width > px(0.));
                    id
                })
                .unwrap();
            (handle, id)
        })
        .collect();
    let (first, _) = children.iter().find(|(_, id)| id == "asset-1").unwrap();
    let (second, _) = children.iter().find(|(_, id)| id == "asset-2").unwrap();
    first
        .update(&mut harness.test, |root, window, cx| {
            child_workbench(root, cx)
                .update(cx, |view, cx| view.set_summary_collapsed(true, window, cx));
        })
        .unwrap();
    harness.click("设置");
    harness.click_button_by_id("外观", "settings-appearance");
    harness.click("浅色");
    harness.click("保存设置");
    harness.draw();
    first
        .update(&mut harness.test, |root, _, cx| {
            assert!(matches!(
                child_workbench(root, cx).read(cx).appearance,
                AppearancePreference::Light
            ));
        })
        .unwrap();

    assert!(VisualTestContext::from_window(*second, &harness.test).simulate_close());
    harness.draw();
    let state = super::window_state::WindowState::load(&profile.path).unwrap();
    assert_eq!(state.open_assets().collect::<Vec<_>>(), ["asset-1"]);

    assert!(VisualTestContext::from_window(harness.window, &harness.test).simulate_close());
    assert!(VisualTestContext::from_window(*first, &harness.test).simulate_close());
    drop(harness);
    let mut reopened = Harness::open(&profile);
    assert_eq!(reopened.test.windows().len(), 1);
    assert!(reopened.read(|view, _| matches!(view.appearance, AppearancePreference::Light)));
    reopened.update(|view, _, cx| view.restore_asset_workspaces(cx));
    reopened.draw();
    assert_eq!(reopened.test.windows().len(), 2);
    let child = reopened
        .test
        .windows()
        .into_iter()
        .find(|handle| *handle != reopened.window)
        .unwrap();
    child
        .update(&mut reopened.test, |root, _, cx| {
            let view = child_workbench(root, cx);
            let view = view.read(cx);
            assert_eq!(view.asset_window_id.as_deref(), Some("asset-1"));
            assert_eq!(view.summary_collapsed, Some(true));
            assert!(view.sessions.is_empty());
            assert_eq!(view.form.target(cx).unwrap().host, "asset-1.example");
        })
        .unwrap();
}

#[cfg(feature = "update")]
#[test]
fn about_in_an_isolated_profile_renders_embedded_notes_and_has_no_install_action() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness.update(|view, window, cx| view.open_settings(window, cx));
    assert!(harness.has_accessibility_text("关于与更新"));
    assert!(harness.has_accessibility_text("隔离测试禁止访问在线更新服务"));
    assert!(harness.has_accessibility_text(&format!(
        "原生版本 v{}",
        myshelltool_desktop::update::APP_VERSION
    )));
    assert!(harness.has_accessibility_text("当前版本更新日志"));
    assert!(!harness.has_accessibility_text("查看完整更新说明"));
    assert!(!harness.has_accessibility_text("安装更新"));
}

#[cfg(feature = "update")]
#[test]
fn available_update_shows_notes_before_download_and_expands_them_in_settings() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(800.), px(600.)));
    let notes = concat!(
        "## 合成新版发布说明\n\n",
        "- 新增**文件上传容量核对**。\n- 优化后台任务管理。\n",
        "- 第三条详情只在完整说明显示。\n\n",
        "[参考文档](https://update-notes.example.invalid/guide)\n\n",
        "```text\nsynthetic command\n```",
    );
    harness.update(|view, window, cx| {
        view.open_settings(window, cx);
        view.desktop.about_panel(cx).update(cx, |panel, cx| {
            panel.show_update_notes_fixture(notes, cx);
        });
    });
    assert!(harness.has_accessibility_text("新版 v999.1.0"));
    assert!(harness.has_accessibility_text("下载新版"));
    assert!(harness.has_accessibility_text("新增文件上传容量核对。"));
    assert!(harness.has_accessibility_text("优化后台任务管理。"));
    assert!(!harness.has_accessibility_text("**文件上传容量核对**"));
    assert!(!harness.has_accessibility_text("第三条详情只在完整说明显示。"));

    harness.click_button_by_id("查看完整更新说明", "update-notes-toggle");
    assert!(harness.has_accessibility_text("第三条详情只在完整说明显示。"));
    assert!(harness.has_accessibility_text("合成新版发布说明"));
    assert!(harness.has_accessibility_text("参考文档"));
    assert!(harness.has_accessibility_text("synthetic command"));
    assert!(!harness.has_accessibility_text("update-notes.example.invalid"));
    assert!(harness.has_accessibility_text("下载新版"));
    harness.click_button_by_id("收起更新说明", "update-notes-toggle");
    assert!(!harness.has_accessibility_text("第三条详情只在完整说明显示。"));

    harness.update(|view, _, cx| {
        view.desktop.about_panel(cx).update(cx, |panel, cx| {
            panel.show_update_notes_fixture("", cx);
        });
    });
    assert!(harness.has_accessibility_text("本次发布未附更新说明。"));
    assert!(harness.has_accessibility_text("下载新版"));
    assert!(!harness.has_accessibility_text("查看完整更新说明"));
}

#[test]
fn native_close_requires_confirmation_for_live_connections_and_waits_for_file_selection() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness.update(|view, window, cx| view.start_fixture(window, cx));
    let id = harness.dial();
    harness.accept(id);
    harness.until("SFTP listing", |view, cx| {
        view.sessions[0].files.read(cx).mcp_listing().is_some()
    });
    harness.click("上传");
    assert!(harness.test.did_prompt_for_paths());
    assert!(!VisualTestContext::from_window(harness.window, &harness.test).simulate_close());
    assert!(!harness.test.has_pending_prompt());
    assert!(harness.read(|view, _| view.window_notice.is_some()));
    harness.test.simulate_path_prompt_response(|_| None);
    harness.draw();

    assert!(!VisualTestContext::from_window(harness.window, &harness.test).simulate_close());
    assert!(harness.test.has_pending_prompt());
    harness.test.simulate_prompt_answer("保留窗口");
    harness.draw();
    assert!(harness.read(|view, _| view.sessions[0].transport.as_ref().unwrap().is_active()));
    assert!(!VisualTestContext::from_window(harness.window, &harness.test).simulate_close());
    harness.test.simulate_prompt_answer("断开并关闭");
    harness.test.run_until_parked();
    assert!(harness.test.windows().is_empty());
    assert!(harness.read(|view, _| view.sessions[0].transport.is_none()));
}

#[test]
fn remote_to_local_file_drag_uses_the_selected_folder_and_locates_it_without_opening_file() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    let folder = profile.path.join("synthetic-downloads");
    fs::create_dir_all(&folder).unwrap();
    fs::write(profile.path.join("default-pane.txt"), b"initial directory marker").unwrap();
    fs::write(folder.join("drop-marker.txt"), b"target marker").unwrap();
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1250.), px(840.)));
    harness.update(|view, window, cx| view.start_fixture(window, cx));
    let id = harness.dial();
    harness.accept(id);
    harness.until("verified directory for internal download", |view, cx| {
        view.sessions
            .iter()
            .find(|session| session.id == id)
            .unwrap()
            .files
            .read(cx)
            .loaded_remote_directory()
            == Some("/demo")
    });
    assert!(harness.button_center("双栏").x < harness.button_center("仅远程").x);
    let deadline = Instant::now() + Duration::from_secs(8);
    while !harness.has_accessibility_text("default-pane.txt") {
        assert!(Instant::now() < deadline, "default local directory did not load");
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!harness.test.did_prompt_for_paths());
    harness.click("双栏");
    assert!(harness.has_accessibility_text("default-pane.txt"));
    harness.click("仅远程");
    assert!(!harness.has_accessibility_text("default-pane.txt"));
    harness.click("双栏");
    assert!(harness.has_accessibility_text("default-pane.txt"));
    harness.click("选目录");
    assert!(harness.test.did_prompt_for_paths());
    harness
        .test
        .simulate_path_prompt_response(|_| Some(vec![folder.clone()]));
    let deadline = Instant::now() + Duration::from_secs(8);
    let (source, target) = loop {
        harness.draw();
        let (source, target) = harness
            .window
            .update(&mut harness.test, |_, window, _| {
                (
                    window.harness_file_item_center("hello.txt"),
                    window.harness_file_item_center("drop-marker.txt"),
                )
            })
            .unwrap();
        if let (Some(source), Some(target)) = (source, target) {
            break (source, target);
        }
        assert!(
            Instant::now() < deadline,
            "drag rows unavailable after selecting the synthetic directory: remote hello.txt = {source:?}, local drop-marker.txt = {target:?}"
        );
        thread::sleep(Duration::from_millis(10));
    };
    let mut drag = VisualTestContext::from_window(harness.window, &harness.test);
    drag.simulate_mouse_down(source, MouseButton::Left, Modifiers::default());
    drag.simulate_mouse_move(
        point(source.x - px(30.), source.y + px(5.)),
        MouseButton::Left,
        Modifiers::default(),
    );
    drag.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    drag.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    let deadline = Instant::now() + Duration::from_secs(8);
    while !harness.has_accessibility_text("定位目标目录") {
        harness
            .test
            .executor()
            .advance_clock(Duration::from_millis(120));
        assert!(
            Instant::now() < deadline,
            "download queue did not produce a completion action"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        fs::read(folder.join("hello.txt")).unwrap(),
        "SSH 回环示例文件\n".as_bytes()
    );
    harness.click("定位目标目录");
    assert!(!harness.update(|_, window, cx| window.has_active_dialog(cx)));
    harness.click("收起文件面板");

    harness.update(|view, window, cx| view.start_fixture(window, cx));
    let other = harness.dial();
    harness.accept(other);
    assert_ne!(id, other);
    assert!(harness.read(|view, _| view.active_id == Some(other)));
    assert!(harness.has_accessibility_text("在文件夹中显示下载文件"));
    harness.click("关闭下载提醒");
    assert!(!harness.has_accessibility_text("在文件夹中显示下载文件"));
    assert!(harness.read(|view, _| view.active_id == Some(other)));
    harness.click("打开本窗口传输队列，0 个排队，0 个进行中，0 个待处理，1 个已结束");
    assert!(harness.read(|view, _| view.active_id == Some(id)));
    harness
        .test
        .simulate_window_resize(harness.window, size(px(800.), px(600.)));
    assert!(harness.has_accessibility_text("已结束 1"));
    harness.click("失败 0");
    assert!(!harness.has_accessibility_text("在编辑器中打开"));
    harness.click("已结束 1");
    harness.click("在编辑器中打开");
    let deadline = Instant::now() + Duration::from_secs(8);
    while !harness.has_accessibility_text("文件正文") {
        harness
            .test
            .executor()
            .advance_clock(Duration::from_millis(120));
        assert!(
            Instant::now() < deadline,
            "download did not open inside the internal text editor"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        fs::read(folder.join("hello.txt")).unwrap(),
        "SSH 回环示例文件\n".as_bytes()
    );
    assert!(harness.read(|view, _| {
        view.active_id == Some(id) && view.sessions.iter().any(|s| s.id == id && s.files_open)
    }));
    assert!(harness.has_accessibility_text("定位目标目录"));
    harness.click("收起编辑器");
    harness.update(|view, _, cx| view.disconnect(id, cx));
    harness.click("打开本窗口传输队列，0 个排队，0 个进行中，0 个待处理，1 个已结束");
    assert!(harness.has_accessibility_text("定位目标目录"));
    assert!(harness.read(|view, _| {
        view.sessions
            .iter()
            .any(|session| session.id == id && session.files_open && !session.files_attached)
    }));
}

#[test]
fn file_transfer_prompts_review_remote_replacement_and_merge_without_clobbering_originals() {
    use myshelltool_desktop::transport::fixture;

    fn wait(harness: &mut Harness, condition: impl Fn(&mut Harness) -> bool, label: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            harness
                .test
                .executor()
                .advance_clock(Duration::from_millis(110));
            harness.draw();
            if condition(harness) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "missing file transfer interaction {label}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    let source = profile.path.join("hello.txt");
    fs::write(&source, b"synthetic upload").unwrap();
    let merge = profile.path.join("示例");
    fs::create_dir(&merge).unwrap();
    fs::write(merge.join("child.txt"), b"synthetic directory child").unwrap();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1250.), px(820.)));
    harness.update(|view, window, cx| {
        view.fixture = Some(Rc::new(
            fixture::start_editor_fixture(view.runtime.handle(), false).unwrap(),
        ));
        view.start_fixture(window, cx);
    });
    let id = harness.dial();
    harness.accept(id);
    harness.until("verified remote destination", |view, cx| {
        view.sessions
            .iter()
            .find(|item| item.id == id)
            .unwrap()
            .files
            .read(cx)
            .loaded_remote_directory()
            == Some("/demo")
    });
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
    let original = harness.read(|view, _| {
        view.runtime
            .block_on(client.read_file("/demo/hello.txt", 128))
            .unwrap()
    });

    harness.click("上传");
    harness
        .test
        .simulate_path_prompt_response(|_| Some(vec![source]));
    wait(
        &mut harness,
        |h| h.has_accessibility_text("处理冲突"),
        "ordinary upload conflict",
    );
    harness.click("处理冲突");
    assert!(harness.has_accessibility_text("传输目标已存在"));
    assert!(harness.has_accessibility_text("/demo/hello.txt"));
    harness.click("备份并覆盖…");
    wait(
        &mut harness,
        |h| h.test.has_pending_prompt(),
        "review after fingerprinting target",
    );
    harness.test.simulate_prompt_answer("取消");
    wait(
        &mut harness,
        |h| h.has_accessibility_text("处理冲突"),
        "cancel leaves unsettled conflict",
    );
    assert_eq!(
        harness.read(|view, _| view
            .runtime
            .block_on(client.read_file("/demo/hello.txt", 128))
            .unwrap()),
        original
    );
    harness.click("处理冲突");
    harness.click("备份并覆盖…");
    wait(
        &mut harness,
        |h| h.test.has_pending_prompt(),
        "review successor",
    );
    harness.test.simulate_prompt_answer("备份并覆盖");
    wait(
        &mut harness,
        |h| h.has_accessibility_text("复制备份路径"),
        "show verified backup path",
    );
    harness.click("复制备份路径");
    let backup = harness.test.read_from_clipboard().unwrap().text().unwrap();
    assert_eq!(
        harness.read(|view, _| view
            .runtime
            .block_on(client.read_file(&backup, 128))
            .unwrap()),
        original
    );
    assert_eq!(
        harness.read(|view, _| view
            .runtime
            .block_on(client.read_file("/demo/hello.txt", 128))
            .unwrap()),
        b"synthetic upload"
    );
    harness.until("listing is ready after upload", |view, cx| {
        view.sessions
            .iter()
            .find(|item| item.id == id)
            .unwrap()
            .files
            .read(cx)
            .loaded_remote_directory()
            == Some("/demo")
    });

    harness.update(|view, window, cx| {
        let files = view
            .sessions
            .iter()
            .find(|item| item.id == id)
            .unwrap()
            .files
            .clone();
        files.update(cx, |files, cx| {
            let destination = files.drop_target().unwrap();
            files.upload_dropped_paths(destination, &[merge], window, cx);
        });
    });
    wait(
        &mut harness,
        |h| h.has_accessibility_text("处理冲突"),
        "same-name directory conflict",
    );
    harness.click("处理冲突");
    harness.click("合并目录");
    wait(
        &mut harness,
        |h| {
            h.read(|view, _| {
                view.runtime
                    .block_on(client.stat("/demo/示例/child.txt"))
                    .is_ok_and(|entry| entry.is_some())
            })
        },
        "merge into existing directory",
    );
    assert_eq!(
        harness.read(|view, _| view
            .runtime
            .block_on(client.read_file("/demo/示例/child.txt", 128))
            .unwrap()),
        b"synthetic directory child"
    );
}

#[test]
fn editor_tools_format_and_undo_with_a_synthetic_local_document() {
    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    let path = profile.path.join("format-example.json");
    let source = b"{\"number\":1,\"message\":\"synthetic\"}";
    fs::write(&path, source).unwrap();
    let mut harness = Harness::open(&profile);
    harness.update(|view, window, cx| {
        view.editor.update(cx, |editor, cx| {
            editor.open(EditorTarget::Local(path.clone()), window, cx)
        });
    });
    harness.until("load local JSON", |view, cx| {
        !view.editor.read(cx).has_unsaved(cx)
    });
    harness.click("格式化 JSON");
    assert!(harness.read(|view, cx| view.editor.read(cx).has_unsaved(cx)));
    harness.keys("ctrl-z");
    assert!(!harness.read(|view, cx| view.editor.read(cx).has_unsaved(cx)));
    harness.click("跳行");
    harness.keys("1 enter");
    harness.click("收起编辑器");
    assert_eq!(fs::read(&path).unwrap(), source);
}

#[test]
fn remote_workspace_shows_sort_filter_and_visible_selection_controls() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness.update(|view, window, cx| view.start_fixture(window, cx));
    let id = harness.dial();
    harness.accept(id);
    harness.until("remote workspace canonical listing", |view, cx| {
        view.sessions
            .iter()
            .find(|session| session.id == id)
            .unwrap()
            .files
            .read(cx)
            .loaded_remote_directory()
            == Some("/demo")
    });
    harness.click("仅远程");
    assert!(harness.has_accessibility_text("筛选远端文件名"));
    assert!(harness.has_accessibility_text("修改时间"));
    harness.click("修改时间");
    assert!(harness.has_accessibility_text("修改时间 ↓"));
    harness.click("全选可见");
    assert_eq!(
        harness.read(|view, cx| {
            view.sessions
                .iter()
                .find(|session| session.id == id)
                .unwrap()
                .files
                .read(cx)
                .remote_selection_count()
        }),
        3
    );
    assert!(harness.has_accessibility_text("已选 3 项"));
}

#[test]
fn native_osc_routes_only_the_active_verified_session_and_preloads_sftp_home() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness.update(|view, window, cx| view.start_fixture(window, cx));
    let first = harness.dial();
    harness.accept(first);
    harness.click("收起文件面板");
    let second = harness.dial();
    harness.accept(second);
    let directory = |view: &Workbench, cx: &App, id| {
        view.sessions
            .iter()
            .find(|session| session.id == id)
            .unwrap()
            .files
            .read(cx)
            .loaded_remote_directory()
            .map(str::to_owned)
    };
    harness.until(
        "automatic first SFTP canonical directory in both sessions",
        |view, cx| {
            directory(view, cx, first).as_deref() == Some("/demo")
                && directory(view, cx, second).as_deref() == Some("/demo")
        },
    );
    assert!(
        harness.read(|view, _| { !view.sessions[0].files_open && view.sessions[1].files_open })
    );
    assert!(harness.has_accessibility_text("收起文件面板"));
    harness.update(|view, window, cx| view.activate(first, window, cx));
    assert!(harness.has_accessibility_text("打开文件面板"));
    harness.update(|view, window, cx| view.activate(second, window, cx));
    assert!(harness.has_accessibility_text("收起文件面板"));

    let send = |view: &mut Workbench, id, bytes: &[u8]| {
        view.sessions
            .iter()
            .find(|session| session.id == id)
            .unwrap()
            .transport
            .as_ref()
            .unwrap()
            .try_send_input(bytes)
            .unwrap();
    };
    harness.update(|view, _, _| {
        send(
            view,
            first,
            b"\x1b]1;first tab\x07\x1b]7;file:///demo/%E7%A4%BA%E4%BE%8B\x07",
        );
        send(
            view,
            second,
            b"\x1b]0;second tab\x07\x1b]7;file://unrelated.invalid/demo/%E7%A4%BA%E4%BE%8B\x07",
        );
    });
    harness.until("per-session titles from the verified echo", |view, _| {
        view.sessions
            .iter()
            .any(|session| session.id == first && session.osc_title.as_deref() == Some("first tab"))
            && view.sessions.iter().any(|session| {
                session.id == second && session.osc_title.as_deref() == Some("second tab")
            })
    });
    assert!(harness.read(
        |view, cx| directory(view, cx, first).as_deref() == Some("/demo")
            && directory(view, cx, second).as_deref() == Some("/demo")
    ));

    harness.update(|view, _, _| send(view, second, b"\x1b]7;file:///demo/%E7%A4%BA"));
    harness.draw();
    assert_eq!(
        harness
            .read(|view, cx| directory(view, cx, second))
            .as_deref(),
        Some("/demo")
    );
    harness.update(|view, _, _| send(view, second, b"%E4%BE%8B\x1b\\"));
    harness.until("fragmented report followed via real SFTP", |view, cx| {
        directory(view, cx, second).as_deref() == Some("/demo/示例")
    });
    assert_eq!(
        harness
            .read(|view, cx| directory(view, cx, first))
            .as_deref(),
        Some("/demo")
    );
    harness.draw();
    assert!(harness.has_accessibility_text("second tab"));
}

#[test]
fn hierarchical_asset_tree_supports_favorites_search_menu_and_double_click() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness.update(|view, window, cx| {
        view.start_fixture(window, cx);
        let target = view.fixture_target().unwrap();
        view.asset_book
            .change(|book| {
                use crate::assets::asset_metadata;
                book.groups
                    .extend(["运维/数据库".into(), "运维/空组".into()]);
                let mut asset = asset_metadata(
                    "asset-fixture".into(),
                    "回环资产".into(),
                    target.host,
                    target.port,
                    target.username,
                    "运维/数据库".into(),
                );
                asset.tags.push("测试标签".into());
                book.assets.push(asset);
                Ok(())
            })
            .unwrap();
        view.publish_assets_changed(cx);
    });
    let selection =
        harness.read(|view, _| format!("回环资产 · {}", view.fixture_target().unwrap().title()));
    harness.click("运维 · 1 个资产");
    assert!(!harness.has_accessibility_text(&selection));
    harness.update(|view, window, cx| {
        view.asset_filter.update(cx, |filter, cx| {
            filter.set_value("tag:测试标签", window, cx)
        })
    });
    assert!(harness.has_accessibility_text(&selection));
    harness.update(|view, window, cx| {
        view.asset_filter
            .update(cx, |filter, cx| filter.set_value("", window, cx))
    });
    assert!(!harness.has_accessibility_text(&selection));
    harness.click("运维 · 1 个资产");
    harness.click("仅收藏");
    assert!(!harness.has_accessibility_text(&selection));
    harness.click("仅收藏");
    assert!(!harness.has_accessibility_text("收藏资产"));
    let row_center = harness.button_center(&selection);
    VisualTestContext::from_window(harness.window, &harness.test).simulate_mouse_move(
        row_center,
        None,
        Modifiers::default(),
    );
    harness.draw();
    harness.click("收藏资产");
    harness.click("仅收藏");
    assert!(harness.has_accessibility_text(&selection));
    assert!(
        harness.read(|view, _| super::asset_tree::favorite(&view.asset_book.entries().assets[0]))
    );

    let center = harness.button_center(&selection);
    let mut window = VisualTestContext::from_window(harness.window, &harness.test);
    window.simulate_mouse_down(center, MouseButton::Right, Modifiers::default());
    window.simulate_mouse_up(center, MouseButton::Right, Modifiers::default());
    assert!(harness.has_accessibility_text("复制资产元数据"));
    harness.keys("escape");

    let center = harness.button_center(&selection);
    let mut window = VisualTestContext::from_window(harness.window, &harness.test);
    window.simulate_event(gpui::MouseDownEvent {
        position: center,
        modifiers: Modifiers::default(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    window.simulate_event(gpui::MouseUpEvent {
        position: center,
        modifiers: Modifiers::default(),
        button: MouseButton::Left,
        click_count: 2,
    });
    harness.until("double click opens the loopback asset", |view, _| {
        view.sessions.iter().any(|s| {
            s.asset_id.as_deref() == Some("asset-fixture")
                && matches!(s.state, SessionState::AwaitingHostKey(_))
        })
    });
}

#[test]
fn inline_title_search_selects_results_and_dismisses_without_connecting() {
    use super::Target;

    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    let first = Target {
        host: "alpha.invalid".into(),
        port: 22,
        username: "dev".into(),
    };
    let second = Target {
        host: "beta.invalid".into(),
        port: 22,
        username: "dev".into(),
    };
    harness.update(|view, _, _| view.recent = vec![first.clone(), second.clone()]);

    harness.keys("ctrl-k");
    assert!(harness.has_accessibility_text("搜索建议"));
    assert!(harness.read(|view, _| view.palette.is_none()));
    harness.keys("down up down enter");
    assert!(harness.read(|view, _| view.selected_target.as_ref() == Some(&second)));
    assert!(!harness.has_accessibility_text("搜索建议"));

    let input_center = harness
        .window
        .update(&mut harness.test, |_, window, _| {
            window.harness_input_center("全局搜索").unwrap()
        })
        .unwrap();
    let mut window = VisualTestContext::from_window(harness.window, &harness.test);
    window.simulate_click(input_center, Modifiers::default());
    assert!(harness.has_accessibility_text("搜索建议"));
    let first_center = harness
        .window
        .update(&mut harness.test, |_, window, _| {
            window.harness_search_option_center(&first.title()).unwrap()
        })
        .unwrap();
    assert!(first_center.y > input_center.y);
    assert_eq!(harness.cursor_at(first_center), CursorStyle::PointingHand);
    window.simulate_click(first_center, Modifiers::default());
    assert!(harness.read(|view, _| view.selected_target.as_ref() == Some(&first)));
    assert!(!harness.has_accessibility_text("搜索建议"));

    harness.keys("ctrl-k n o n e");
    assert!(harness.has_accessibility_text("未找到与「none」匹配的结果"));
    harness.keys("escape");
    assert!(!harness.has_accessibility_text("搜索建议"));
    harness.keys("ctrl-k");
    assert!(harness.has_accessibility_text(&second.title()));
    window.simulate_click(point(px(10.), px(500.)), Modifiers::default());
    assert!(!harness.has_accessibility_text("搜索建议"));

    harness.keys("ctrl-k");
    harness.test.simulate_input(harness.window, "new@host");
    assert!(harness.has_accessibility_text("准备连接 new@host:22"));
    assert!(harness.read(|view, _| view.selected_target.as_ref() == Some(&first)));
    harness.keys("enter");
    assert!(harness.read(|view, cx| view.form_expanded
        && view.form.host.read(cx).value().as_ref() == "host"
        && view.sessions.is_empty()));

    let targets: Vec<_> = (0..24)
        .map(|index| Target {
            host: format!("fixture-{index:02}.invalid"),
            port: 22,
            username: "dev".into(),
        })
        .collect();
    harness
        .test
        .simulate_window_resize(harness.window, size(px(800.), px(600.)));
    harness.update(|view, _, _| view.recent = targets.clone());
    harness.keys("ctrl-k");
    let (field, bounds) = harness
        .window
        .update(&mut harness.test, |_, window, _| {
            (
                window.harness_combobox_bounds("全局搜索").unwrap(),
                window.harness_search_suggestions_bounds().unwrap(),
            )
        })
        .unwrap();
    assert!(bounds.top() > field.bottom());
    assert!(bounds.size.width >= px(250.) && bounds.right() <= px(800.));
    assert!(bounds.size.height <= px(300.));
    window.simulate_event(gpui::ScrollEvent {
        position: bounds.center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-720.))),
        ..Default::default()
    });
    harness.draw();
    let last = targets.last().unwrap();
    let last_center = harness
        .window
        .update(&mut harness.test, |_, window, _| {
            window.harness_search_option_center(&last.title()).unwrap()
        })
        .unwrap();
    assert!(bounds.contains(&last_center));
    assert_eq!(harness.cursor_at(last_center), CursorStyle::PointingHand);
    window.simulate_click(last_center, Modifiers::default());
    assert!(harness.read(|view, _| view.selected_target.as_ref() == Some(last)));
}

#[test]
fn actual_root_loopback_two_tabs_monitor_files_editor_settings_and_window_handoff() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness.update(|view, window, cx| view.start_fixture(window, cx));
    let denied = harness.dial();
    harness.keys("enter");
    assert!(harness.read(|view, _| matches!(
        view.sessions.iter().find(|s| s.id == denied).unwrap().state,
        SessionState::Closed
    )));
    harness.update(|view, window, cx| view.close_tab(denied, window, cx));

    let first = harness.dial();
    harness.accept(first);
    let second = harness.dial();
    harness.accept(second);
    assert_ne!(first, second);
    assert!(harness.read(|view, _| view.sessions.len() == 2
        && view.active_id == Some(second)
        && view.sessions[0].terminal != view.sessions[1].terminal));
    harness.keys("ctrl-tab");
    assert!(harness.read(|view, _| view.active_id == Some(first)));
    harness.keys("ctrl-shift-tab");
    assert!(harness.read(|view, _| view.active_id == Some(second)));

    harness.keys("ctrl-shift-p");
    assert!(harness.has_accessibility_text("命令面板"));
    harness.keys("s h o r t c u t down enter");
    assert!(harness.has_accessibility_text("快捷键速查"));
    harness.keys("escape");
    assert!(harness.read(|view, _| view.palette.is_none()));
    harness.keys("ctrl-k");
    harness.test.simulate_input(harness.window, "?");
    assert!(harness.has_accessibility_text("搜索建议"));
    assert!(!harness.has_accessibility_text("快捷键速查"));
    harness.keys("escape");

    let first_label = harness.tab_label(first);
    let second_label = harness.tab_label(second);
    let first_center = harness.button_center(&first_label);
    harness.drag_towards(&second_label, first_center);
    harness.release_at(first_center);
    assert!(
        harness.read(|view, _| view.sessions[0].id == second && view.active_id == Some(second))
    );
    harness.keys("ctrl-alt-right");
    assert!(
        harness.read(|view, _| view.sessions[1].id == second && view.active_id == Some(second))
    );

    let drop_zone = harness.button_center("将会话移到新窗口");
    harness.drag_towards(&second_label, drop_zone);
    harness.keys("escape");
    harness.release_at(drop_zone);
    assert_eq!(harness.test.windows().len(), 1);
    assert!(harness.read(|view, cx| view.sessions.len() == 2 && !cx.has_active_drag()));

    harness.drag_towards(&second_label, drop_zone);
    harness.release_button(drop_zone, MouseButton::Right);
    assert_eq!(harness.test.windows().len(), 1);
    assert!(harness.read(|view, cx| view.sessions.len() == 2 && !cx.has_active_drag()));

    harness.drag_towards(&second_label, drop_zone);
    VisualTestContext::from_window(harness.window, &harness.test).deactivate_window();
    harness.draw();
    assert!(harness.update(|_, window, _| !window.is_window_active()));
    harness.release_at(drop_zone);
    assert_eq!(harness.test.windows().len(), 1);
    assert!(harness.read(|view, cx| view.sessions.len() == 2 && !cx.has_active_drag()));
    harness.update(|_, window, _| window.activate_window());

    let outside = point(px(-30.), px(-30.));
    harness.drag_towards(&second_label, outside);
    harness.release_at(outside);
    assert_eq!(harness.test.windows().len(), 1);
    assert!(harness.read(|view, _| view.sessions.len() == 2));

    harness.update(|view, window, cx| {
        view.sidebar_collapsed = Some(true);
        view.set_summary_collapsed(false, window, cx);
        view.start_monitor(second, window, cx);
    });
    harness.until("monitor sample and SFTP listing", |view, cx| {
        let session = view
            .sessions
            .iter()
            .find(|session| session.id == second)
            .unwrap();
        session.monitor.read(cx).mcp_snapshot().is_some()
            && session.files.read(cx).mcp_listing().is_some_and(|listing| {
                // This is the in-process preview kept for scope/generation checks.
                // Protocol disclosure and redaction are checked in the MCP-specific tests.
                listing.is_default
                    && listing.listing.path == "/demo"
                    && listing
                        .listing
                        .entries
                        .iter()
                        .any(|entry| entry.name == "hello.txt")
            })
    });
    harness.draw();
    harness.click("上传");
    assert!(harness.test.did_prompt_for_paths());
    harness.update(|view, window, cx| view.handoff_session(second, window, cx));
    assert_eq!(harness.test.windows().len(), 1);
    assert!(harness.read(|view, _| view.window_notice.is_some()));
    harness.test.simulate_path_prompt_response(|_| None);
    harness.draw();

    let target = harness.read(|view, _| {
        let session = view
            .sessions
            .iter()
            .find(|session| session.id == second)
            .unwrap();
        EditorTarget::Remote {
            path: "/demo/hello.txt".into(),
            client: session.transport.as_ref().unwrap().file_client(),
            identity: Some("synthetic-fixture".into()),
        }
    });
    harness.update(|view, window, cx| {
        view.editor
            .update(cx, |editor, cx| editor.open(target.clone(), window, cx))
    });
    harness.until("file editor loads", |view, cx| {
        !view.editor.read(cx).has_unsaved(cx)
    });
    harness.draw();
    assert!(harness.update(|_, window, cx| window.has_active_dialog(cx)));
    harness.keys("z");
    assert!(harness.read(|view, cx| view.editor.read(cx).has_unsaved(cx)));
    harness.click("收起编辑器");
    assert!(!harness.update(|_, window, cx| window.has_active_dialog(cx)));
    let drop_zone = harness.button_center("将会话移到新窗口");
    harness.drag_towards(&second_label, drop_zone);
    harness.release_at(drop_zone);
    assert_eq!(harness.test.windows().len(), 1);
    assert!(harness.read(|view, _| view.window_notice.is_some() && view.sessions.len() == 2));
    harness.update(|view, window, cx| {
        view.editor
            .update(cx, |editor, cx| editor.open(target, window, cx));
    });
    harness.keys("ctrl-z");
    assert!(!harness.read(|view, cx| view.editor.read(cx).has_unsaved(cx)));
    harness.click("收起编辑器");

    harness.update(|view, window, cx| view.open_settings(window, cx));
    harness.draw();
    assert!(harness.read(|view, _| view.settings.is_open()));
    harness.keys("ctrl-w");
    assert!(harness.read(|view, _| view.sessions.len() == 2));
    harness.keys("escape");
    assert!(!harness.read(|view, _| view.settings.is_open()));

    let original_terminal = harness.read(|view, _| {
        view.sessions
            .iter()
            .find(|session| session.id == second)
            .unwrap()
            .terminal
            .clone()
    });
    harness.update(|view, window, cx| view.toggle_files(second, window, cx));
    let drop_zone = harness.button_center("将会话移到新窗口");
    harness.drag_towards(&second_label, drop_zone);
    harness.release_at(drop_zone);
    harness.test.run_until_parked();
    assert_eq!(harness.test.windows().len(), 2);
    assert!(harness.read(|view, _| view.sessions.len() == 1
        && view.active_id == Some(first)
        && view.handoff.is_none()));
    let child = harness
        .test
        .windows()
        .into_iter()
        .find(|handle| *handle != harness.window)
        .unwrap();
    child
        .update(&mut harness.test, |root, window, cx| {
            let root = root.downcast::<gpui_kit::base::Root>().unwrap();
            let child = root
                .read(cx)
                .view()
                .clone()
                .downcast::<Workbench>()
                .unwrap();
            child.update(cx, |view, cx| {
                let session = view
                    .sessions
                    .iter()
                    .find(|session| session.id == second)
                    .unwrap();
                assert_eq!(session.terminal, original_terminal);
                assert!(matches!(session.state, SessionState::Connected));
                assert!(
                    session
                        .transport
                        .as_ref()
                        .is_some_and(|transport| transport.is_active())
                );
                assert!(session.monitor.read(cx).mcp_snapshot().is_none());
            });
            window.draw(cx).clear(cx);
        })
        .unwrap();
    harness.test.simulate_keystrokes(child, "ctrl-alt-m");
    harness.test.run_until_parked();
    assert!(
        harness.read(|view, _| view.sessions.iter().any(|s| s.id == second
            && s.terminal == original_terminal
            && matches!(s.state, SessionState::Connected)))
    );
}

#[test]
fn settings_button_paints_hover_and_press_with_stable_geometry_in_both_themes() {
    use gpui::Bounds;
    use gpui_kit::component::ThemeMode;
    use myshelltool_desktop::theme::WorkspaceTheme;

    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    let away = point(px(2.), px(80.));
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        harness.update(|_, _, cx| WorkspaceTheme::apply(mode, cx));
        let theme = harness.read(|_, cx| WorkspaceTheme::read(cx));
        let center = harness.button_center("设置");
        let bounds = Bounds {
            origin: center - point(px(14.), px(14.)),
            size: size(px(28.), px(28.)),
        };
        let has_fill = |harness: &mut Harness, color: gpui::Hsla| {
            harness.update(|_, window, _| {
                let bounds = bounds.scale(window.scale_factor());
                window
                    .painted_quads()
                    .iter()
                    .any(|quad| quad.bounds == bounds && quad.background == color.into())
            })
        };

        assert!(!has_fill(&mut harness, theme.button_hover));
        assert_eq!(harness.cursor_at(center), CursorStyle::PointingHand);
        assert_eq!(harness.button_center("设置"), center);
        assert!(has_fill(&mut harness, theme.button_hover));

        VisualTestContext::from_window(harness.window, &harness.test).simulate_mouse_down(
            center,
            MouseButton::Left,
            Modifiers::default(),
        );
        assert_eq!(harness.button_center("设置"), center);
        assert!(has_fill(&mut harness, theme.button_active));

        VisualTestContext::from_window(harness.window, &harness.test).simulate_mouse_move(
            away,
            MouseButton::Left,
            Modifiers::default(),
        );
        harness.release_at(away);
        assert!(!has_fill(&mut harness, theme.button_hover));
        assert!(!has_fill(&mut harness, theme.button_active));
        assert!(!harness.read(|view, _| view.settings.is_open()));
    }
}

#[test]
fn disabled_action_button_uses_the_default_cursor() {
    use gpui::ParentElement;
    use myshelltool_desktop::theme::{ButtonCursorExt, pointer_button};

    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness.update(|_, window, cx| {
        window.open_dialog(cx, |dialog, _, _| {
            dialog.child(
                pointer_button("disabled-action")
                    .label("不可用操作")
                    .disabled_with_cursor(true)
                    .on_click(|_, _, _| panic!("disabled button received a click")),
            )
        });
    });
    let center = harness.button_center("不可用操作");
    assert_eq!(harness.cursor_at(center), CursorStyle::Arrow);
    harness.click("不可用操作");
}

#[test]
fn sidebar_asset_click_and_double_click_connect_without_opening_quick_connect_form() {
    use myshelltool_desktop::transport::fixture;

    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(744.)));
    let server = harness.update(|view, _, cx| {
        view.sidebar_collapsed = Some(false);
        let server = fixture::start_reconnect_test(view.runtime.handle()).unwrap();
        let id = "direct-dblclick-asset";
        let credential = format!("{id}:password");
        view.identity_store
            .as_ref()
            .unwrap()
            .secret_store_for_asset_edit()
            .unwrap()
            .save(&credential, "synthetic-loopback-password")
            .unwrap();
        let mut saved = crate::assets::asset_metadata(
            id.into(),
            "Direct Asset".into(),
            fixture::HOST.into(),
            server.port(),
            fixture::USERNAME.into(),
            String::new(),
        );
        saved.credential_id = Some(credential);
        let missing_cred = crate::assets::asset_metadata(
            "no-cred-asset".into(),
            "No Cred Asset".into(),
            fixture::HOST.into(),
            server.port(),
            fixture::USERNAME.into(),
            String::new(),
        );
        view.asset_book
            .change(|store| {
                store.assets.push(saved);
                store.assets.push(missing_cred);
                Ok(())
            })
            .unwrap();
        view.allow_remote = true;
        view.publish_assets_changed(cx);
        cx.notify();
        server
    });
    let label = format!(
        "Direct Asset · {}@{}:{}",
        fixture::USERNAME,
        fixture::HOST,
        server.port()
    );
    let center = harness.button_center(&label);
    VisualTestContext::from_window(harness.window, &harness.test)
        .simulate_click(center, Modifiers::default());
    harness.draw();
    assert!(harness.read(|view, _| !view.form_expanded && view.sessions.is_empty()));

    harness.update(|view, window, cx| {
        view.connect_sidebar_asset("direct-dblclick-asset", window, cx);
    });
    assert!(harness.read(|view, _| !view.form_expanded && view.sessions.len() == 1));
    harness.until("host-key challenge after double-click", |view, _| {
        matches!(
            view.sessions.first().map(|s| &s.state),
            Some(SessionState::AwaitingHostKey(_))
        )
    });
    assert!(harness.read(|view, _| !view.form_expanded));
    harness.click("拒绝连接");

    harness.update(|view, window, cx| {
        view.connect_sidebar_asset("no-cred-asset", window, cx);
    });
    assert!(harness.read(|view, _| view.form_expanded
        && view.form_error == Some(super::connection::MISSING_PASSWORD)));
}
