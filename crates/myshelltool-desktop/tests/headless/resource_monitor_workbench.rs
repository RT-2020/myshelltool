#![cfg(feature = "mcp")]

use super::*;

fn await_label(h: &mut Harness, label: &str) {
    let start = Instant::now();
    while !h.has_accessibility_text(label) {
        assert!(
            start.elapsed() < Duration::from_secs(8),
            "missing monitor control {label}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn hover_chart(h: &mut Harness, chart: &str, value: &str) {
    let center = h
        .window
        .update(&mut h.test, |_, window, _| {
            window.harness_region_center(chart)
        })
        .unwrap()
        .expect("visible monitor chart");
    for offset in (40..=126).step_by(2) {
        let at = center + point(px(offset as f32), px(0.));
        VisualTestContext::from_window(h.window, &h.test).simulate_mouse_move(
            at,
            MouseButton::Left,
            Modifiers::default(),
        );
        h.draw();
        if h.has_accessibility_text(" UTC · ") && h.has_accessibility_text(value) {
            return;
        }
    }
    panic!("sample value not exposed after moving across {chart}");
}

#[test]
fn monitor_resumes_with_history_and_fresh_rates_and_exports_without_replacing_files() {
    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    let mut h = Harness::open(&profile);
    h.test
        .simulate_window_resize(h.window, size(px(1440.), px(1050.)));
    h.update(|view, window, cx| {
        view.start_fixture(window, cx);
        view.set_summary_collapsed(false, window, cx);
    });
    let id = h.dial();
    h.accept(id);
    assert!(h.read(|view, cx| view.sessions[0].monitor.read(cx).mcp_snapshot().is_none()));
    h.click("开始");
    h.until("first actual monitor reading", |view, cx| {
        view.sessions[0].monitor.read(cx).mcp_snapshot().is_some()
    });
    h.test.executor().advance_clock(Duration::from_secs(2));
    h.until("paired graphics have actual rates", |view, cx| {
        view.sessions[0]
            .monitor
            .read(cx)
            .mcp_snapshot()
            .is_some_and(|(sample, timestamp)| {
                timestamp.is_some()
                    && sample.cpu_usage.is_some()
                    && sample.net_rx_bytes_per_sec.is_some()
                    && sample.net_tx_bytes_per_sec.is_some()
                    && sample.disk_read_bytes_per_sec.is_some()
                    && sample.disk_write_bytes_per_sec.is_some()
            })
    });
    await_label(&mut h, "挂载点 / · 已用");
    await_label(&mut h, "挂载点 /volume · 已用");
    await_label(&mut h, "挂载点 /unavailable · 容量不可用");
    assert!(!h.has_accessibility_text("挂载点 /network"));
    hover_chart(&mut h, "CPU历史图", "33.3%");
    hover_chart(&mut h, "内存历史图", "25.0%");
    hover_chart(&mut h, "网络历史图", "接收");
    hover_chart(&mut h, "磁盘 I/O历史图", "读取");

    h.click("暂停");
    await_label(&mut h, "已暂停，显示最后一次采样");
    assert!(h.read(|view, cx| view.sessions[0].monitor.read(cx).mcp_snapshot().is_none()));
    h.test.executor().advance_clock(Duration::from_secs(6));
    let path = profile.path.join("capacity-history.json");
    h.click("导出历史…");
    assert!(h.test.did_prompt_for_new_path());
    h.test.simulate_new_path_selection(|_| Some(path.clone()));
    await_label(&mut h, "资源历史已导出");
    let before = fs::read(&path).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&before).unwrap();
    assert_eq!(json["sessionId"], id.to_string());
    assert_eq!(json["history"].as_array().unwrap().len(), 2);
    assert!(json["history"][0]["cpuUsage"].is_null());
    assert_eq!(json["snapshot"]["diskTotal"], 51200);
    assert_eq!(
        json["snapshot"]["filesystemCapacity"]["availableBytes"],
        10240
    );
    assert!(json["snapshot"]["timestamp"].is_u64());
    h.click("导出历史…");
    h.test.simulate_new_path_selection(|_| Some(path.clone()));
    await_label(&mut h, "目标已经存在");
    assert_eq!(fs::read(&path).unwrap(), before);
    h.click("继续");
    h.until("fresh resumed reading", |view, cx| {
        view.sessions[0]
            .monitor
            .read(cx)
            .mcp_snapshot()
            .is_some_and(|(sample, _)| {
                sample.cpu_usage.is_none()
                    && sample.net_rx_bytes_per_sec.is_none()
                    && sample.net_tx_bytes_per_sec.is_none()
                    && sample.disk_read_bytes_per_sec.is_none()
                    && sample.disk_write_bytes_per_sec.is_none()
            })
    });
    await_label(&mut h, "等待下一次采样");
    let resumed = profile.path.join("continued-history.json");
    h.click("导出历史…");
    h.test
        .simulate_new_path_selection(|_| Some(resumed.clone()));
    await_label(&mut h, "资源历史已导出");
    let resumed: serde_json::Value = serde_json::from_slice(&fs::read(resumed).unwrap()).unwrap();
    let history = resumed["history"].as_array().unwrap();
    assert_eq!(history.len(), 3);
    assert_eq!(history[0], json["history"][0]);
    assert_eq!(history[1]["timestamp"], json["history"][1]["timestamp"]);
    assert_eq!(history[1]["cpuUsage"], json["history"][1]["cpuUsage"]);
    assert!(history[2]["cpuUsage"].is_null());
    assert_eq!(resumed["snapshot"]["diskTotal"], 51200);

    h.test.executor().advance_clock(Duration::from_secs(2));
    h.until("rates from two samples since resuming", |view, cx| {
        view.sessions[0]
            .monitor
            .read(cx)
            .mcp_snapshot()
            .is_some_and(|(sample, _)| {
                sample.cpu_usage.is_some()
                    && sample.net_rx_bytes_per_sec.is_some()
                    && sample.disk_read_bytes_per_sec.is_some()
            })
    });
    h.update(|view, _, _| view.sessions[0].transport.as_ref().unwrap().close());
    h.until("consume the synthetic SSH closure", |view, _| {
        matches!(view.sessions[0].state, SessionState::Closed)
    });
    await_label(&mut h, "连接已断开，保留最后一次采样");
    assert!(h.read(|view, cx| view.sessions[0].monitor.read(cx).mcp_snapshot().is_none()));
}
