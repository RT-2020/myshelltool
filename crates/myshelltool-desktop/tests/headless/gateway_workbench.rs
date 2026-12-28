#![cfg(all(feature = "gateway", windows))]

use super::*;
use zeroize::Zeroizing;

fn open_wizard(harness: &mut Harness) {
    harness.click("网关与跳板");
    harness.click("网关向导");
}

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
            start.elapsed() < Duration::from_secs(45),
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
    open_wizard(&mut harness);
    assert!(harness.has_accessibility_text("运维电脑"));
    assert!(harness.has_accessibility_text("客户跳板机"));
    assert!(harness.has_accessibility_text("已有口令 relay"));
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
    assert!(harness.has_accessibility_text("请填写 relay 主机名"));
    harness.click("导入加密包");
    harness.click("离线预检");
    assert!(harness.has_accessibility_text("请选择收到的加密包"));
    assert!(!profile.path.join("offline-gateway").exists());
    assert!(!profile.path.join("connection-assets.json").exists());
}

#[test]
fn existing_relay_bundle_round_trip_uses_pickers_and_preserves_input_after_error() {
    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    h.test
        .simulate_window_resize(h.window, size(px(1168.), px(900.)));
    open_wizard(&mut h);
    h.click("已有口令 relay");
    fill(&mut h, "relay 主机名或 IPv4 地址", "relay.example");
    fill(
        &mut h,
        "允许的目标（IP 或 CIDR 加端口，以逗号分隔）",
        "192.0.2.10:22",
    );
    let original = Zeroizing::new(format!("{:032x}", rand::random::<u128>()));
    let password = Zeroizing::new(format!("{:032x}", rand::random::<u128>()));
    fill(&mut h, "已有 relay 口令", &original);
    scroll_gateway(&mut h, "导出加密包", -520.);
    fill(&mut h, "加密包口令", &password);
    fill(&mut h, "确认口令", &password);
    h.click("离线预检");
    assert!(h.has_accessibility_text("请选择加密包保存位置"));
    fs::create_dir_all(&profile.path).unwrap();
    let path = profile.path.join("用于导入.json");
    h.click("选择保存位置");
    assert!(h.test.did_prompt_for_new_path());
    h.test.simulate_new_path_selection(|_| Some(path.clone()));
    h.draw();
    h.click("离线预检");
    for error in [
        "两次输入",
        "加密包口令应为",
        "relay 口令应为",
        "请选择加密包保存位置",
        "请为加密包单独",
    ] {
        assert!(
            !h.has_accessibility_text(error),
            "unexpected validation: {error}"
        );
    }
    wait_for_text(&mut h, "确认导出加密包");
    assert!(!path.exists());
    assert!(!h.has_accessibility_text(&original));
    assert!(!h.has_accessibility_text(&password));
    h.click("确认导出加密包");
    wait_for_text(&mut h, "已保存加密网关引导包");
    assert!(path.is_file());
    assert!(!profile.path.join("known-hosts.json").exists());
    h.click("确认并保存本机信任");
    wait_for_text(&mut h, "已保存本机网关指纹");
    h.click("确认添加或沿用跳板资产");
    wait_for_text(&mut h, "已保存跳板资产");
    h.click("关闭网关向导");
    open_wizard(&mut h);
    h.click("导入加密包");
    h.click("选择文件");
    assert!(h.test.did_prompt_for_paths());
    h.test
        .simulate_path_prompt_response(|_| Some(vec![path.clone()]));
    h.draw();
    fill(&mut h, "加密包口令", &password);
    h.click("离线预检");
    wait_for_text(&mut h, "确认导入独立配置");
    assert!(h.has_accessibility_text("192.0.2.10/32:22"));
    assert!(!profile.path.join("offline-gateway").exists());
    h.click("确认导入独立配置");
    wait_for_text(&mut h, "已导入独立运行配置");
    h.click("复制启动命令");
    let cmd = h.test.read_from_clipboard().unwrap().text().unwrap();
    assert!(cmd.contains("--gateway --data-dir") && cmd.contains("offline-gateway"));
    assert!(!cmd.contains(original.as_str()) && !cmd.contains(password.as_str()));
    h.click("查看本机运行状态");
    wait_for_text(&mut h, "网关未运行");
    h.click("关闭网关向导");
    open_wizard(&mut h);
    h.click("导入加密包");
    assert!(!h.has_accessibility_text("复制启动命令"));
    h.click("查看本机运行状态");
    wait_for_text(&mut h, "网关未运行");
    h.click("复制启动命令");
    assert_eq!(h.test.read_from_clipboard().unwrap().text().unwrap(), cmd);
}

#[test]
fn deployment_retries_keep_the_authorized_key_until_explicitly_discarded() {
    let profile = Profile::new();
    let mut h = Harness::open(&profile);
    open_wizard(&mut h);
    fill(&mut h, "relay 主机名或 IPv4 地址", "relay.example");
    scroll_gateway(&mut h, "导出加密包", -220.);
    h.click("1  复制部署命令");
    let original = h.test.read_from_clipboard().unwrap().text().unwrap();
    assert!(original.starts_with("docker run ") && !original.contains("PRIVATE"));
    h.click("2  复制读取公钥命令");
    assert!(
        h.test
            .read_from_clipboard()
            .unwrap()
            .text()
            .unwrap()
            .ends_with(".pub")
    );
    h.click("关闭网关向导");
    assert!(h.test.has_pending_prompt());
    h.test.simulate_prompt_answer("继续配置");
    h.draw();
    h.click("1  复制部署命令");
    assert_eq!(
        h.test.read_from_clipboard().unwrap().text().unwrap(),
        original
    );
    h.click("关闭网关向导");
    h.test.simulate_prompt_answer("结束本次配置");
    h.draw();
    assert!(!h.has_accessibility_text("离线网关向导"));
    assert!(!profile.path.join("offline-gateway").exists());
}

#[test]
fn gateway_wizard_requires_separate_review_trust_asset_and_config_writes() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(1000.)));
    open_wizard(&mut harness);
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
