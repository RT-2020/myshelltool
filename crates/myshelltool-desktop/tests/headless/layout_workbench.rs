use super::*;
use crate::ui::panes::Divider;

const ASSETS: &str = "调整连接资产栏宽度";
const SUMMARY: &str = "调整会话摘要栏宽度";
const TERMINAL: &str = "调整终端和文件面板高度";

#[test]
fn title_search_stays_centered_when_focused_and_keeps_window_controls_in_view() {
    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    h.update(|view, _, cx| {
        view.allow_remote = true;
        view.summary_collapsed = Some(true);
        cx.notify();
    });
    let measure_titlebar = |h: &mut Harness| {
        h.draw();
        h.window
            .update(&mut h.test, |_, window, _| {
                let search = window
                    .harness_combobox_bounds("全局搜索")
                    .expect("painted global search");
                let controls = [
                    "展开会话摘要",
                    #[cfg(feature = "mcp")]
                    "MCP",
                    "设置",
                    "最小化",
                    "最大化",
                    "关闭",
                ]
                .map(|label| {
                    window
                        .harness_button_bounds(label)
                        .unwrap_or_else(|| panic!("missing or duplicated titlebar button {label}"))
                });
                (search, controls)
            })
            .unwrap()
    };

    assert!(!h.has_accessibility_text("文本编辑器"));
    assert!(!h.has_accessibility_text("新建窗口"));
    assert!(!h.has_accessibility_text("主题跟随系统，点击切换浅色"));
    assert!(!h.has_accessibility_text("资产同步"));
    assert!(!h.has_accessibility_text("原生窗口列表"));
    assert!(!h.has_accessibility_text("已知主机"));
    for width in [800., 860., 1024., 1280.] {
        h.test
            .simulate_window_resize(h.window, size(px(width), px(600.)));
        let (idle, idle_controls) = measure_titlebar(&mut h);
        h.keys("ctrl-k");
        let (focused, focused_controls) = measure_titlebar(&mut h);
        for search in [idle, focused] {
            assert!(
                (search.center().x.as_f32() - width / 2.).abs() <= 1.,
                "search should be centered at {width}px, got {search:?}"
            );
            assert!(search.right() < focused_controls[0].left());
        }
        assert_eq!(idle_controls, focused_controls);
        for controls in focused_controls.windows(2) {
            assert!(controls[0].right() <= controls[1].left());
        }
        assert!(focused_controls.last().unwrap().right() <= px(width));
        if width >= 1024. {
            assert!(focused.size.width > idle.size.width);
        }
        h.keys("escape");
    }
}

fn handle(h: &mut Harness, label: &str) -> Point<Pixels> {
    h.draw();
    h.window
        .update(&mut h.test, |_, window, _| {
            window.harness_splitter_center(label)
        })
        .unwrap()
        .unwrap_or_else(|| panic!("missing divider {label}"))
}

fn drag(h: &mut Harness, label: &str, dx: f32, dy: f32) {
    let from = handle(h, label);
    let to = from + point(px(dx), px(dy));
    let mut window = VisualTestContext::from_window(h.window, &h.test);
    window.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    window.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    window.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    h.draw();
}

fn double_click(h: &mut Harness, label: &str) {
    let position = handle(h, label);
    let mut window = VisualTestContext::from_window(h.window, &h.test);
    window.simulate_click(position, Modifiers::default());
    window.simulate_event(gpui::MouseDownEvent {
        position,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    window.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
    h.draw();
}

#[test]
fn divider_drag_keys_and_old_window_preferences_survive_an_isolated_restart() {
    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    h.test
        .simulate_window_resize(h.window, size(px(1180.), px(750.)));
    let default = h.update(|view, window, _| view.pane_geometry(window));
    assert_eq!((default.sidebar, default.summary), (260., 280.));
    let divider = handle(&mut h, ASSETS);
    assert_eq!(h.cursor_at(divider), CursorStyle::ResizeColumn);
    drag(&mut h, ASSETS, 45., 0.);
    drag(&mut h, SUMMARY, -35., 0.);
    let adjusted = h.update(|view, window, _| view.pane_geometry(window));
    assert_eq!((adjusted.sidebar, adjusted.summary), (305., 315.));
    assert!(h.update(|view, window, _| view.panes.focus(Divider::Summary).is_focused(window)));
    h.keys("shift-left");
    assert_eq!(
        h.update(|view, window, _| view.pane_geometry(window).summary),
        347.
    );
    h.keys("home");
    assert_eq!(
        h.update(|view, window, _| view.pane_geometry(window).summary),
        280.
    );
    drag(&mut h, SUMMARY, -30., 0.);
    let prefs = h.read(|view, _| view.panes.sizes);
    let separator = handle(&mut h, ASSETS);
    {
        let mut window = VisualTestContext::from_window(h.window, &h.test);
        let to = separator + point(px(25.), px(0.));
        window.simulate_mouse_down(separator, MouseButton::Left, Modifiers::default());
        window.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        h.keys("escape");
        window.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        h.draw();
    }
    assert_eq!(h.read(|view, _| view.panes.sizes), prefs);
    h.click("设置");
    assert!(h.has_accessibility_text("恢复默认布局"));
    {
        let mut window = VisualTestContext::from_window(h.window, &h.test);
        let to = separator + point(px(25.), px(0.));
        window.simulate_mouse_down(separator, MouseButton::Left, Modifiers::default());
        window.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        window.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    }
    assert_eq!(h.read(|view, _| view.panes.sizes), prefs);
    h.keys("escape");
    h.test
        .simulate_window_resize(h.window, size(px(800.), px(600.)));
    h.draw();
    assert!(!h.has_accessibility_text(ASSETS));
    assert!(!h.has_accessibility_text(SUMMARY));
    assert_eq!(h.read(|view, _| view.panes.sizes), prefs);
    h.test
        .simulate_window_resize(h.window, size(px(1180.), px(750.)));
    h.draw();
    assert_eq!(
        h.update(|view, window, _| view.pane_geometry(window).sidebar),
        305.
    );
    h.click("收起连接资产");
    h.test
        .simulate_window_resize(h.window, size(px(800.), px(600.)));
    h.test
        .simulate_window_resize(h.window, size(px(1180.), px(750.)));
    assert!(!h.has_accessibility_text(ASSETS));
    assert_eq!(h.read(|view, _| view.panes.sizes), prefs);
    drop(h);

    let mut h = Harness::open(&profile);
    h.test
        .simulate_window_resize(h.window, size(px(1180.), px(750.)));
    assert_eq!(h.read(|view, _| view.panes.sizes), prefs);
    assert!(!h.has_accessibility_text(ASSETS));
    h.click("展开连接资产");
    assert_eq!(
        h.update(|view, window, _| view.pane_geometry(window).sidebar),
        305.
    );
    double_click(&mut h, ASSETS);
    assert_eq!(
        h.update(|view, window, _| view.pane_geometry(window).sidebar),
        260.
    );
    assert_eq!(
        h.update(|view, window, _| view.pane_geometry(window).summary),
        310.
    );
}

#[test]
fn narrow_panes_restore_and_manual_expansions_apply_to_the_current_width_range() {
    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    assert!(!h.has_accessibility_text(ASSETS));
    assert!(!h.has_accessibility_text(SUMMARY));
    assert_eq!(
        h.read(|view, _| (view.sidebar_collapsed, view.summary_collapsed)),
        (None, None)
    );

    h.click("展开连接资产");
    h.click("展开会话摘要");
    assert!(h.has_accessibility_text(ASSETS));
    assert!(h.has_accessibility_text(SUMMARY));

    for width in [859., 860., 1023., 1024.] {
        h.test
            .simulate_window_resize(h.window, size(px(width), px(600.)));
        assert!(h.has_accessibility_text(ASSETS));
        assert!(h.has_accessibility_text(SUMMARY));
    }

    h.test
        .simulate_window_resize(h.window, size(px(1023.), px(600.)));
    assert!(h.has_accessibility_text(ASSETS));
    assert!(!h.has_accessibility_text(SUMMARY));
    h.test
        .simulate_window_resize(h.window, size(px(860.), px(600.)));
    assert!(h.has_accessibility_text(ASSETS));
    h.test
        .simulate_window_resize(h.window, size(px(859.), px(600.)));
    assert!(!h.has_accessibility_text(ASSETS));
    assert!(!h.has_accessibility_text(SUMMARY));
    assert_eq!(
        h.read(|view, _| (view.sidebar_collapsed, view.summary_collapsed)),
        (Some(false), Some(false))
    );

    drop(h);
    let mut h = Harness::open(&profile);
    assert!(!h.has_accessibility_text(ASSETS));
    assert!(!h.has_accessibility_text(SUMMARY));
    h.test
        .simulate_window_resize(h.window, size(px(1024.), px(600.)));
    assert!(h.has_accessibility_text(ASSETS));
    assert!(h.has_accessibility_text(SUMMARY));

    h.click("收起连接资产");
    h.click_button_by_id("收起会话摘要", "toggle-session-summary");
    h.test
        .simulate_window_resize(h.window, size(px(800.), px(600.)));
    h.test
        .simulate_window_resize(h.window, size(px(1400.), px(750.)));
    assert!(!h.has_accessibility_text(ASSETS));
    assert!(!h.has_accessibility_text(SUMMARY));
    assert_eq!(
        h.read(|view, _| (view.sidebar_collapsed, view.summary_collapsed)),
        (Some(true), Some(true))
    );
}

#[test]
fn terminal_split_reaches_the_real_loopback_pty_and_restores_after_file_pane_reopens() {
    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    assert!(h.has_accessibility_text(TERMINAL));
    assert!(h.has_accessibility_text("连接 SSH 后浏览远程文件"));
    assert!(!h.has_accessibility_text("上传"));
    h.click("收起文件面板");
    assert!(!h.has_accessibility_text(TERMINAL));
    h.click("打开文件面板");
    assert!(h.has_accessibility_text(TERMINAL));

    h.test
        .simulate_window_resize(h.window, size(px(1180.), px(750.)));
    h.update(|view, window, cx| view.start_fixture(window, cx));
    let id = h.dial();
    assert!(h.has_accessibility_text(TERMINAL));
    assert!(h.has_accessibility_text("SSH 连接成功后加载远程文件"));
    assert!(h.read(|view, _| !view.sessions[0].files_attached));
    h.accept(id);
    assert!(h.has_accessibility_text(TERMINAL));
    assert!(!h.has_accessibility_text("SSH 连接成功后加载远程文件"));
    h.until("default SFTP listing", |view, cx| {
        let tab = &view.sessions[0];
        tab.files_open && tab.files.read(cx).loaded_remote_directory() == Some("/demo")
    });
    let default_files = h.update(|view, window, _| view.pane_geometry(window).files);
    let dimensions = |view: &Workbench, cx: &App| {
        view.sessions
            .iter()
            .find(|s| s.id == id)
            .unwrap()
            .terminal
            .read(cx)
            .dimensions()
    };
    let rows = h.read(dimensions).1;
    drag(&mut h, TERMINAL, 0., -75.);
    h.until("terminal resized after moving divider", |view, cx| {
        dimensions(view, cx).1 < rows
    });
    let (_, changed_rows) = h.read(dimensions);
    let resized = h.update(|view, window, _| view.pane_geometry(window).files);
    assert!(resized >= default_files + 70.);
    let columns = h.read(dimensions).0;
    h.until("loopback ssh received the new PTY size", |view, _| {
        view.fixture.as_ref().unwrap().resized_pty_for_test() == Some((columns, changed_rows))
    });
    h.click("收起文件面板");
    assert!(!h.has_accessibility_text(TERMINAL));
    h.click("打开文件面板");
    assert_eq!(
        h.update(|view, window, _| view.pane_geometry(window).files),
        resized
    );
    double_click(&mut h, TERMINAL);
    assert_eq!(
        h.update(|view, window, _| view.pane_geometry(window).files),
        default_files
    );

    h.test
        .simulate_window_resize(h.window, size(px(800.), px(600.)));
    drag(&mut h, TERMINAL, 0., 150.);
    assert_eq!(
        h.update(|view, window, _| view.pane_geometry(window).files),
        120.
    );
    assert!(h.read(dimensions).1 > 0);

    let before = h.read(dimensions);
    h.click("打开隧道面板");
    assert!(h.update(|_, window, cx| window.has_active_dialog(cx)));
    assert!(h.has_accessibility_text("SSH 隧道"));
    assert!(h.read(|view, cx| {
        let tab = &view.sessions[0];
        tab.files_open && tab.files.read(cx).loaded_remote_directory() == Some("/demo")
    }));
    assert_eq!(
        h.update(|view, window, _| view.pane_geometry(window).files),
        120.
    );
    assert_eq!(h.read(dimensions), before);
    h.click("动态 SOCKS5");
    assert!(h.button_center("启动转发").y < px(572.));
    h.keys("escape");
    assert!(!h.update(|_, window, cx| window.has_active_dialog(cx)));
    assert!(h.has_accessibility_text(TERMINAL));
    assert!(!h.has_accessibility_text("本机转发"));
    assert_eq!(h.read(dimensions), before);
    h.click("收起文件面板");
    h.click("打开隧道面板");
    assert!(h.has_accessibility_text("仅支持 TCP CONNECT"));
    assert!(!h.read(|view, _| view.sessions[0].files_open));
    h.update(|view, _, cx| view.disconnect(id, cx));
    h.draw();
    assert!(!h.update(|_, window, cx| window.has_active_dialog(cx)));
    assert!(!h.has_accessibility_text("动态 SOCKS5"));
}
