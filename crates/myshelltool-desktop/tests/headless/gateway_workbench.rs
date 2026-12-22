#![cfg(all(feature = "gateway", windows))]

use super::*;
use zeroize::Zeroizing;

fn fill(harness: &mut Harness, label: &str, value: &str) {
    harness.draw();
    let center = harness
        .window
        .update(&mut harness.test, |_, window, _| {
            window.harness_input_center(label)
        })
        .unwrap()
        .expect("named gateway input is painted");
    VisualTestContext::from_window(harness.window, &harness.test)
        .simulate_click(center, Modifiers::default());
    harness.test.simulate_input(harness.window, value);
    harness.draw();
}

fn wait_for_text(harness: &mut Harness, text: &str) {
    let start = Instant::now();
    while !harness.has_accessibility_text(text) {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "missing gateway state {text}"
        );
        thread::sleep(Duration::from_millis(8));
    }
}

fn scroll_gateway(harness: &mut Harness, mode: &str, delta: f32) {
    harness.draw();
    let position = harness
        .window
        .update(&mut harness.test, |_, window, _| {
            window
                .harness_region_center(mode)
                .expect("gateway content region")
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
fn gateway_preflight_stays_clickable_in_the_minimum_client_area() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness.click("网关向导");
    assert!(harness.has_accessibility_text("第 1 步，核对 relay 指纹"));
    assert!(harness.has_accessibility_text("第 2 步，准备加密包"));
    assert!(harness.has_accessibility_text("第 3 步，导入并复核"));
    let center = harness.button_center("离线预检");
    assert!(center.x < px(800.) && center.y < px(600.));
    let navigation = harness.button_center("口令配置");
    let close = harness.button_center("关闭网关向导");
    let status = harness.button_center("查看本机运行状态");
    let host = harness
        .window
        .update(&mut harness.test, |_, window, _| {
            window
                .harness_input_center("relay 主机名或 IPv4 地址")
                .expect("gateway host input")
        })
        .unwrap();
    scroll_gateway(&mut harness, "导出加密包", -240.);
    let scrolled_host = harness
        .window
        .update(&mut harness.test, |_, window, _| {
            window.harness_input_center("relay 主机名或 IPv4 地址")
        })
        .unwrap();
    assert!(scrolled_host.is_none_or(|scrolled_host| scrolled_host.y < host.y));
    assert_eq!(harness.button_center("口令配置"), navigation);
    assert_eq!(harness.button_center("离线预检"), center);
    assert_eq!(harness.button_center("查看本机运行状态"), status);
    assert_eq!(harness.button_center("关闭网关向导"), close);
    harness.click("离线预检");
    assert!(harness.has_accessibility_text("请使用至少 16 字节的强随机口令"));
    assert!(!profile.path.join("offline-gateway").exists());
    assert!(!profile.path.join("connection-assets.json").exists());
}

#[test]
fn gateway_wizard_requires_separate_review_trust_asset_and_config_writes() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(1000.)));
    harness.click("网关向导");
    assert!(harness.has_accessibility_text("离线网关向导"));
    harness.click("口令配置");
    assert!(!harness.has_accessibility_text("部署准备步骤"));
    assert!(!profile.path.join("offline-gateway").exists());
    let password = Zeroizing::new(format!("{:032x}", rand::random::<u128>()));
    fill(&mut harness, "relay 主机名或 IPv4 地址", "relay.example");
    fill(
        &mut harness,
        "允许的目标（IP 或 CIDR 加端口，以逗号分隔）",
        "192.0.2.10:22",
    );
    fill(&mut harness, "口令", &password);
    fill(&mut harness, "确认口令", &password);
    assert!(!harness.has_accessibility_text(&password));
    harness.click("离线预检");
    wait_for_text(&mut harness, "确认并保存本机信任");
    assert!(harness.has_accessibility_text("SHA256:"));
    assert!(harness.has_accessibility_text("192.0.2.10/32:22"));
    assert!(!profile.path.join("offline-gateway").exists());
    assert!(!profile.path.join("known-hosts.json").exists());
    assert!(!profile.path.join("connection-assets.json").exists());
    let save_position = harness.button_center("确认保存口令配置");
    scroll_gateway(&mut harness, "口令配置", -480.);
    assert_eq!(harness.button_center("确认保存口令配置"), save_position);
    harness.click("确认并保存本机信任");
    wait_for_text(&mut harness, "已保存本机网关指纹");
    assert!(profile.path.join("known-hosts.json").exists());
    assert!(!profile.path.join("connection-assets.json").exists());
    harness.click("确认添加跳板资产");
    wait_for_text(&mut harness, "已保存跳板资产");
    assert!(harness.read(|workbench, _| {
        workbench.asset_book.entries().assets.iter().any(|asset| {
            myshelltool_desktop::gateway_asset::is_gateway_asset(asset)
                && asset.host == "relay.example"
                && asset.port == 2222
                && asset.private_key_credential_id.is_some()
        })
    }));
    let config = profile
        .path
        .join("offline-gateway")
        .join("gateway-config.json");
    assert!(!config.exists());
    harness.click("确认保存口令配置");
    assert!(
        !harness.has_accessibility_text("已保存跳板资产"),
        "the reviewed save button left the previous notice untouched"
    );
    let start = Instant::now();
    while !harness.has_accessibility_text("已保存网关口令配置") {
        assert!(
            !harness.test.has_pending_prompt(),
            "saving this reviewed config unexpectedly opened a native confirmation"
        );
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "gateway save did not report success (config exists: {}, operation visible: {}, write marked complete: {})",
            config.is_file(),
            harness.has_accessibility_text("正在进行本机离线处理"),
            harness.has_accessibility_text("已完成写入"),
        );
        thread::sleep(Duration::from_millis(8));
    }
    assert!(config.is_file());
    harness.click("查看本机运行状态");
    wait_for_text(&mut harness, "网关未运行");
    assert!(harness.read(|workbench, _| workbench.sessions.is_empty()));
}
