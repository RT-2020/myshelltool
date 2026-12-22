#[cfg(windows)]
use super::*;

#[cfg(windows)]
#[test]
fn cross_window_editor_blocks_same_destination_and_focus_cannot_revive_authorization() {
    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    let target = profile.path.join("Destination.txt");
    fs::write(&target, b"synthetic destination").unwrap();
    let spelling = fs::canonicalize(&target)
        .unwrap()
        .to_string_lossy()
        .to_uppercase();
    let equivalent = EditorTarget::Local(PathBuf::from(spelling));
    let mut h = Harness::open(&profile);
    h.update(|view, _, cx| view.open_additional_window(cx));
    h.draw();
    let peer = h
        .test
        .windows()
        .into_iter()
        .find(|handle| *handle != h.window)
        .unwrap();
    peer.update(&mut h.test, |root, window, cx| {
        child_workbench(root, cx).update(cx, |view, cx| {
            view.editor.update(cx, |editor, cx| {
                editor.open(EditorTarget::Local(target.clone()), window, cx);
            })
        });
    })
    .unwrap();
    let source = h.window;
    assert!(h.read(|view, cx| {
        view.desktop
            .other_window_has_copy_target(source, &equivalent, cx)
    }));
    assert!(!h.read(|view, cx| {
        view.desktop
            .other_window_has_copy_target(peer, &equivalent, cx)
    }));
    h.update(|_, window, _| window.activate_window());
    h.draw();
    let captured = h.read(|view, cx| view.editor.read(cx).copy_authorization_for_test());
    assert!(!captured.is_cancelled());
    peer.update(&mut h.test, |_, window, _| window.activate_window())
        .unwrap();
    h.draw();
    assert!(captured.is_cancelled());
    h.update(|_, window, _| window.activate_window());
    h.draw();
    assert!(captured.is_cancelled());
    assert!(!h.read(|view, cx| {
        view.editor
            .read(cx)
            .copy_authorization_for_test()
            .is_cancelled()
    }));
    assert_eq!(fs::read(&target).unwrap(), b"synthetic destination");
}

#[cfg(windows)]
#[test]
fn startup_restore_preserves_the_windows_left_open_when_the_main_window_closes() {
    use crate::assets::{AssetBook, asset_metadata};
    use crate::{preferences, ui::window_state::WindowState};
    fn assets_by_window(h: &mut Harness) -> Vec<(String, AnyWindowHandle)> {
        let mut result = h
            .test
            .windows()
            .into_iter()
            .filter(|window| *window != h.window)
            .map(|handle| {
                let id = handle
                    .update(&mut h.test, |root, _, cx| {
                        let view = child_workbench(root, cx);
                        let view = view.read(cx);
                        assert!(view.sessions.is_empty() && view.fixture.is_none());
                        view.asset_window_id.clone().unwrap()
                    })
                    .unwrap();
                (id, handle)
            })
            .collect::<Vec<_>>();
        result.sort_by(|a, b| a.0.cmp(&b.0));
        result
    }
    let profile = Profile::new();
    let mut assets = AssetBook::open(Some(&profile.name));
    assets
        .change(|store| {
            for id in ["roster-a", "roster-b"] {
                store.assets.push(asset_metadata(
                    id.into(),
                    id.into(),
                    format!("{id}.invalid"),
                    22,
                    "synthetic".into(),
                    String::new(),
                ));
            }
            Ok(())
        })
        .unwrap();
    let original = preferences::load(&profile.path).unwrap();
    preferences::save(
        &profile.path,
        &original,
        &preferences::Preferences {
            restore_asset_windows_on_start: true,
            ..original.clone()
        },
    )
    .unwrap();

    let mut initial = Harness::open_startup(&profile);
    initial.update(|view, _, cx| {
        view.open_asset_workspace("roster-a", cx);
        view.open_asset_workspace("roster-b", cx);
    });
    initial.draw();
    let first = assets_by_window(&mut initial);
    assert_eq!(
        first.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
        ["roster-a", "roster-b"]
    );
    assert!(VisualTestContext::from_window(initial.window, &initial.test).simulate_close());
    for (_, handle) in first {
        assert!(VisualTestContext::from_window(handle, &initial.test).simulate_close());
    }
    assert_eq!(
        WindowState::load(&profile.path)
            .unwrap()
            .open_assets()
            .collect::<Vec<_>>(),
        ["roster-a", "roster-b"]
    );
    drop(initial);

    let mut second = Harness::open_startup(&profile);
    let restored = assets_by_window(&mut second);
    assert_eq!(
        restored
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        ["roster-a", "roster-b"]
    );
    assert!(VisualTestContext::from_window(restored[0].1, &second.test).simulate_close());
    assert!(VisualTestContext::from_window(second.window, &second.test).simulate_close());
    assert!(VisualTestContext::from_window(restored[1].1, &second.test).simulate_close());
    assert_eq!(
        WindowState::load(&profile.path)
            .unwrap()
            .open_assets()
            .collect::<Vec<_>>(),
        ["roster-b"]
    );
    drop(second);

    let mut final_open = Harness::open_startup(&profile);
    assert_eq!(
        assets_by_window(&mut final_open)
            .into_iter()
            .map(|(id, _)| id)
            .collect::<Vec<_>>(),
        ["roster-b"]
    );
    assert!(final_open.read(|view, _| view.sessions.is_empty() && view.fixture.is_none()));
}

#[cfg(windows)]
#[test]
fn another_window_rebinding_or_removing_an_asset_does_not_reconnect_or_drop_dirty_edits() {
    use crate::assets::asset_metadata;
    use myshelltool_desktop::transport::fixture;

    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    let server = h.update(|view, _, cx| {
        let server = fixture::start_reconnect_test(view.runtime.handle()).unwrap();
        let mut asset = asset_metadata(
            "bound-fixture".into(),
            "Bound fixture".into(),
            fixture::HOST.into(),
            server.port(),
            fixture::USERNAME.into(),
            String::new(),
        );
        let credential = "bound-fixture:password";
        view.identity_store
            .as_ref()
            .unwrap()
            .secret_store_for_asset_edit()
            .unwrap()
            .save(credential, "synthetic-only-windows-fixture")
            .unwrap();
        asset.credential_id = Some(credential.into());
        view.asset_book
            .change(|store| {
                store.assets.push(asset);
                Ok(())
            })
            .unwrap();
        view.publish_assets_changed(cx);
        view.open_asset_workspace("bound-fixture", cx);
        server
    });
    h.draw();
    let handle = h
        .test
        .windows()
        .into_iter()
        .find(|handle| *handle != h.window)
        .unwrap();
    let editor_workbench = handle
        .update(&mut h.test, |root, _, cx| child_workbench(root, cx))
        .unwrap();
    let mut child = Harness {
        test: h.test.clone(),
        window: handle,
        workbench: editor_workbench,
    };
    child
        .test
        .simulate_window_resize(handle, size(px(1168.), px(744.)));
    child.update(|view, window, cx| {
        view.allow_remote = true; // Synthetic loopback port created by this test.
        window.activate_window();
        cx.notify();
    });
    VisualTestContext::from_window(handle, &child.test).simulate_accessibility_activation();
    let id = child.dial();
    child.accept(id);
    let doc = profile.path.join("bound-window-edit.txt");
    fs::write(&doc, b"synthetic original").unwrap();
    child.update(|view, window, cx| {
        view.editor.update(cx, |editor, cx| {
            editor.open(EditorTarget::Local(doc.clone()), window, cx);
        })
    });
    child.until(
        "open synthetic local editor in asset workbench",
        |view, cx| !view.editor.read(cx).has_pending_operations(cx),
    );
    child.keys("ctrl-a r e d r a f t");
    assert!(child.read(|view, cx| view.editor.read(cx).has_unsaved(cx)));
    let review = child.read(|view, cx| view.editor.read(cx).copy_authorization_for_test());
    for delete in [false, true] {
        h.update(|view, _, cx| {
            assert!(view.asset_book.refresh().is_ok());
            view.asset_book
                .change(|store| {
                    if delete {
                        store.assets.clear();
                    } else {
                        store.assets[0].username = "other-login".into();
                    }
                    Ok(())
                })
                .unwrap();
            view.publish_assets_changed(cx);
        });
        child.draw();
        assert!(child.read(|view, cx| view.editor.read(cx).has_unsaved(cx)));
        assert!(review.is_cancelled());
        if !delete {
            assert!(
                child.read(|view, _| matches!(view.sessions[0].state, SessionState::Connected))
            );
            child.click("收起编辑器");
            child.update(|view, _, cx| view.disconnect(id, cx));
        }
        child.update(|view, window, cx| {
            view.request_manual_retry(id, false, window, cx);
            assert!(view.retry_tab.is_none());
            assert_eq!(
                view.window_notice,
                Some("原会话的资产、用户或跳板已变化。请核对后新建会话。")
            );
        });
        assert_eq!(server.accepted_connections_for_test(), 1);
    }
    assert!(child.read(|view, cx| view.editor.read(cx).has_unsaved(cx)));
    assert_eq!(fs::read(doc).unwrap(), b"synthetic original");
}

#[cfg(windows)]
#[test]
fn unverified_release_cannot_transfer_or_open_a_workbench() {
    use crate::assets::asset_metadata;

    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(744.)));
    harness.update(|view, window, cx| {
        view.start_fixture(window, cx);
        let target = view.fixture_target().unwrap();
        view.asset_book
            .change(|book| {
                book.assets.push(asset_metadata(
                    "fixture-drag".into(),
                    "Synthetic asset".into(),
                    target.host,
                    target.port,
                    target.username,
                    String::new(),
                ));
                Ok(())
            })
            .unwrap();
        view.publish_assets_changed(cx);
    });
    let id = harness.dial();
    harness.accept(id);
    harness.update(|view, _, cx| view.open_additional_window(cx));
    harness.draw();
    let second = harness
        .test
        .windows()
        .into_iter()
        .find(|handle| *handle != harness.window)
        .expect("second real workbench view on the test platform");
    let desktop = harness.read(|view, _| view.desktop.clone());
    second
        .update(&mut harness.test, |root, window, cx| {
            child_workbench(root, cx).update(cx, |view, cx| {
                assert!(view.direct_receiver_ready(&desktop, id, window, cx));
                view.open_settings(window, cx);
                assert!(!view.direct_receiver_ready(&desktop, id, window, cx));
            });
        })
        .unwrap();
    harness.update(|_, window, _| window.activate_window());
    harness.draw();
    let tab = harness.tab_label(id);
    let outside = point(px(1310.), px(181.));
    harness.drag_towards(&tab, outside);
    // The GPUI TestPlatform has no native HWND or Win32 capture. An event stream which
    // otherwise looks like a drag must never transfer or detach a terminal on that basis.
    harness.release_at(outside);
    assert_eq!(harness.test.windows().len(), 2);
    assert!(harness.read(|view, _| view.sessions.iter().any(|session| {
        session.id == id
            && session
                .transport
                .as_ref()
                .is_some_and(|transport| transport.is_active())
    })));

    let target = harness.read(|view, _| view.fixture_target().unwrap());
    let asset = harness.button_center(&format!("Synthetic asset · {}", target.title()));
    let mut window = VisualTestContext::from_window(harness.window, &harness.test);
    window.simulate_mouse_down(asset, MouseButton::Left, Modifiers::default());
    window.simulate_mouse_move(outside, MouseButton::Left, Modifiers::default());
    harness.draw();
    assert!(harness.test.read(|cx| cx.has_active_drag()));
    harness.release_at(outside);
    assert_eq!(harness.test.windows().len(), 2);
    let rosters = crate::ui::window_state::WindowState::load(&profile.path).unwrap();
    assert!(rosters.open_assets().next().is_none());
}

#[cfg(windows)]
#[test]
fn startup_window_restore_is_explicit_bounded_and_never_dials() {
    use crate::assets::{AssetBook, asset_metadata};
    use crate::{
        preferences,
        ui::window_state::{WindowLayout, WindowState},
    };
    let profile = Profile::new();
    let mut assets = AssetBook::open(Some(&profile.name));
    assets
        .change(|store| {
            store.assets.push(asset_metadata(
                "restore-one".into(),
                "Synthetic window".into(),
                "fixture.invalid".into(),
                2222,
                "synthetic".into(),
                String::new(),
            ));
            Ok(())
        })
        .unwrap();
    let layout = WindowLayout {
        sidebar_collapsed: Some(true),
        ..WindowLayout::default()
    };
    for id in ["restore-one", "removed-profile-asset"] {
        WindowState::persist(&profile.path, false, Some(id), layout.clone(), true).unwrap();
    }
    let preferences = preferences::load(&profile.path).unwrap();
    assert!(!preferences.restore_asset_windows_on_start);
    assert_eq!(Harness::open_startup(&profile).test.windows().len(), 1);
    let enabled = crate::preferences::Preferences {
        restore_asset_windows_on_start: true,
        ..preferences.clone()
    };
    crate::preferences::save(&profile.path, &preferences, &enabled).unwrap();

    let mut harness = Harness::open_startup(&profile);
    let children = harness
        .test
        .windows()
        .into_iter()
        .filter(|handle| *handle != harness.window)
        .collect::<Vec<_>>();
    assert_eq!(children.len(), 1);
    children[0]
        .update(&mut harness.test, |root, _, cx| {
            let view = child_workbench(root, cx);
            let view = view.read(cx);
            assert_eq!(view.asset_window_id.as_deref(), Some("restore-one"));
            assert_eq!(view.sidebar_collapsed, Some(true));
            assert_eq!(view.form.host.read(cx).value().as_str(), "fixture.invalid");
            assert!(view.sessions.is_empty());
            assert!(view.fixture.is_none());
        })
        .unwrap();
    assert!(harness.read(|view, _| view.sessions.is_empty()));
    harness.update(|view, _, cx| view.restore_asset_workspaces(cx));
    harness.draw();
    assert_eq!(harness.test.windows().len(), 2);
    drop(harness);

    fs::write(profile.path.join("workbench-windows.json"), b"{").unwrap();
    let damaged = Harness::open_startup(&profile);
    assert_eq!(damaged.test.windows().len(), 1);
    assert_eq!(
        fs::read(profile.path.join("workbench-windows.json")).unwrap(),
        b"{"
    );

    let many = Profile::new();
    let mut assets = AssetBook::open(Some(&many.name));
    assets
        .change(|store| {
            for index in 0..17 {
                store.assets.push(asset_metadata(
                    format!("restore-{index}"),
                    format!("Synthetic {index}"),
                    "fixture.invalid".into(),
                    2222,
                    "synthetic".into(),
                    String::new(),
                ));
            }
            Ok(())
        })
        .unwrap();
    for index in 0..17 {
        WindowState::persist(
            &many.path,
            false,
            Some(&format!("restore-{index}")),
            layout.clone(),
            true,
        )
        .unwrap();
    }
    let old = crate::preferences::load(&many.path).unwrap();
    crate::preferences::save(&many.path, &old, &enabled).unwrap();
    let capped = Harness::open_startup(&many);
    assert_eq!(capped.test.windows().len(), 1);
    assert_eq!(
        WindowState::load(&many.path).unwrap().open_assets().count(),
        17
    );
}
