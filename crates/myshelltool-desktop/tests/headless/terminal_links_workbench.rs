use super::*;

#[test]
fn terminal_clear_shortcut_removes_old_output_but_keeps_current_input_local() {
    use myshelltool_desktop::terminal::TerminalEvent;

    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness.update(|view, window, cx| view.start_fixture(window, cx));
    let id = harness.dial();
    harness.accept(id);
    let terminal = harness.read(|view, _| {
        view.sessions
            .iter()
            .find(|session| session.id == id)
            .unwrap()
            .terminal
            .clone()
    });
    let emitted = Rc::new(RefCell::new(Vec::new()));
    let observed = emitted.clone();
    let monitor = harness.update(|_, window, cx| {
        let subscription = cx.subscribe(&terminal, move |_, _, event, _| {
            if let TerminalEvent::Input(bytes) | TerminalEvent::ProtocolReport(bytes) = event {
                observed.borrow_mut().extend_from_slice(bytes);
            }
        });
        terminal.update(cx, |terminal, cx| {
            terminal.write(b"\x1b[2J\x1b[H", cx);
            for _ in 0..40 {
                terminal.write(b"old-synthetic-output\r\n", cx);
            }
            terminal.write(b"synthetic-prompt $ unfinished", cx);
            terminal.focus(window, cx);
        });
        subscription
    });
    assert!(harness.read(|_, cx| {
        terminal
            .read(cx)
            .contains_output_for_test("old-synthetic-output")
    }));
    harness.keys("ctrl-shift-l");
    assert!(harness.read(|_, cx| {
        terminal
            .read(cx)
            .contains_output_for_test("synthetic-prompt $ unfinished")
    }));
    assert!(!harness.read(|_, cx| {
        terminal
            .read(cx)
            .contains_output_for_test("old-synthetic-output")
    }));
    assert!(emitted.borrow().is_empty());
    drop(monitor);
}

#[test]
fn links_require_local_confirmation_and_stale_targets_cannot_open() {
    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    h.test
        .simulate_window_resize(h.window, size(px(1168.), px(744.)));
    h.update(|view, window, cx| view.start_fixture(window, cx));
    let id = h.dial();
    h.accept(id);
    h.update(|view, window, cx| view.start_fixture(window, cx));
    let other = h.dial();
    h.accept(other);
    assert_ne!(id, other);
    let opens = Rc::new(RefCell::new(Vec::<String>::new()));
    let captured = opens.clone();
    let terminal = h.read(|view, _| {
        view.sessions
            .iter()
            .find(|session| session.id == id)
            .unwrap()
            .terminal
            .clone()
    });
    let output = b"\x1b[2J\x1b[Hhttps://example.invalid/synthetic";
    h.update(|view, window, cx| {
        view.activate(id, window, cx);
        terminal.update(cx, |terminal, cx| {
            terminal.set_web_link_test_opener(Rc::new(move |url| {
                captured.borrow_mut().push(url.to_owned())
            }));
            terminal.write(output, cx);
            terminal.focus(window, cx);
        })
    });
    h.draw();
    let position = h
        .window
        .update(&mut h.test, |_, window, cx| {
            let terminal = terminal.read(cx);
            (45..350)
                .step_by(3)
                .find_map(|y| {
                    (50..980)
                        .step_by(6)
                        .map(|x| point(px(x as f32), px(y as f32)))
                        .find(|&pos| terminal.web_link_exists_at_for_test(pos, window))
                })
                .expect("locate actual rendered URL cells")
        })
        .unwrap();
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::default()
    };
    let click = |h: &mut Harness, modifiers| {
        VisualTestContext::from_window(h.window, &h.test).simulate_click(position, modifiers);
        h.draw();
    };
    click(&mut h, Modifiers::default());
    assert!(!h.has_accessibility_text("在默认浏览器中打开网页"));
    assert!(opens.borrow().is_empty());

    click(&mut h, ctrl);
    assert!(h.has_accessibility_text("https://example.invalid/synthetic"));
    h.click("取消");
    assert!(opens.borrow().is_empty());
    click(&mut h, ctrl);
    assert!(h.has_accessibility_text("在默认浏览器中打开网页"));
    h.click("打开网页");
    assert_eq!(*opens.borrow(), ["https://example.invalid/synthetic"]);

    let mut menu = VisualTestContext::from_window(h.window, &h.test);
    menu.simulate_mouse_down(position, MouseButton::Right, Modifiers::default());
    menu.simulate_mouse_up(position, MouseButton::Right, Modifiers::default());
    h.draw();
    let item = h
        .window
        .update(&mut h.test, |_, window, _| {
            window
                .harness_menu_item_center("核对并打开网页…")
                .expect("link available in terminal menu")
        })
        .unwrap();
    VisualTestContext::from_window(h.window, &h.test).simulate_click(item, Modifiers::default());
    h.draw();
    assert!(h.has_accessibility_text("在默认浏览器中打开网页"));
    h.update(|_, _, cx| terminal.update(cx, |terminal, cx| terminal.write(output, cx)));
    h.click("打开网页");
    assert_eq!(opens.borrow().len(), 1);

    click(&mut h, ctrl);
    assert!(h.has_accessibility_text("在默认浏览器中打开网页"));
    h.update(|view, window, cx| view.activate(other, window, cx));
    h.click("打开网页");
    assert_eq!(opens.borrow().len(), 1);
    h.update(|view, window, cx| {
        view.activate(id, window, cx);
        terminal.update(cx, |terminal, cx| {
            terminal.focus(window, cx);
            terminal.write(b"\x1b[?1000h\x1b[?1006h", cx);
        })
    });
    h.draw();
    click(&mut h, ctrl);
    assert!(!h.has_accessibility_text("在默认浏览器中打开网页"));
    assert_eq!(opens.borrow().len(), 1);
}
