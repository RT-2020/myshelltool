//! 在真实 WebView2 窗口上执行启动检查，只替换工作区探测结果。
#![cfg(windows)]
#[allow(dead_code)]
#[path = "../src/startup_window.rs"]
mod startup_window;

use myshelltool_core::window_layout::WindowRect;
use startup_window::WorkArea;
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tauri::{WebviewUrl, WebviewWindow, WebviewWindowBuilder};

async fn observe_recovery(
    window: WebviewWindow,
    probes: &AtomicUsize,
    fixture_area: WindowRect,
) -> Result<(usize, Duration, WindowRect), String> {
    let start = Instant::now();
    // 等待至少三轮不存在的探测，期间保持同一个主窗。
    while probes.load(Ordering::Acquire) < 3 {
        if window.is_visible().map_err(|e| e.to_string())? {
            return Err("工作区未找到前窗口已显示".into());
        }
        if start.elapsed() > Duration::from_secs(4) {
            return Err("工作区未重新探测".into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    if window.is_visible().map_err(|e| e.to_string())? {
        return Err("恢复工作区前窗口已显示".into());
    }
    let restored_at = Instant::now();
    let before_restore = probes.swap(usize::MAX, Ordering::AcqRel);
    loop {
        if restored_at.elapsed() > Duration::from_secs(5) {
            return Err("恢复后 5 秒内未显示主窗".into());
        }
        if window.is_visible().map_err(|e| e.to_string())? {
            let rect = startup_window::geometry(&window).map_err(|e| e.to_string())?;
            if !fixture_area.contains(rect) || !window.is_resizable().map_err(|e| e.to_string())? {
                return Err(format!("窗口未恢复到目标工作区: {rect:?}"));
            }
            return Ok((before_restore, restored_at.elapsed(), rect));
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[test]
#[ignore = "需要可交互的 Windows 桌面和 WebView2，会显示一个隔离测试窗口"]
fn hidden_native_window_recovers_when_work_area_returns() {
    const FIXTURE_DIR: &str = "MYSHELLTOOL_STARTUP_RECOVERY_FIXTURE";
    assert!(std::env::var_os("WEBVIEW2_USER_DATA_FOLDER").is_none());
    if let Some(dir) = std::env::var_os(FIXTURE_DIR) {
        let dir = PathBuf::from(dir);
        assert!(dir.is_absolute() && dir.is_dir());
        return run_native_recovery(&dir);
    }

    let profile = tempfile::tempdir().expect("temporary WebView2 directory");
    // WebView2 can retain profile handles until the window's process exits.
    let status = Command::new(std::env::current_exe().expect("test executable"))
        .args([
            "--exact",
            "hidden_native_window_recovers_when_work_area_returns",
            "--ignored",
            "--nocapture",
        ])
        .env(FIXTURE_DIR, profile.path())
        .status()
        .expect("launch native window test");
    let cleanup = Instant::now();
    loop {
        match std::fs::remove_dir_all(profile.path()) {
            Ok(()) => break,
            Err(error) if error.kind() == ErrorKind::NotFound => break,
            Err(error) if cleanup.elapsed() >= Duration::from_secs(5) => {
                panic!("remove temporary WebView2 directory: {error}")
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    assert!(status.success(), "native window test failed: {status}");
}

fn run_native_recovery(profile: &Path) {
    let mut context = tauri::generate_context!();
    context.config_mut().identifier =
        format!("com.redtei.myshelltool.test.{}", uuid::Uuid::new_v4());
    let config = context
        .config_mut()
        .app
        .windows
        .iter_mut()
        .find(|window| window.label == "main")
        .expect("main window config");
    assert!(!config.visible && !config.center);
    config.create = false;
    config.url = WebviewUrl::External("about:blank".parse().unwrap());
    config.title = "myshelltool · 工作区恢复验证".into();
    let config = config.clone();
    let directory = profile.join("webview");
    let (record, result) = std::sync::mpsc::channel();
    let app = tauri::Builder::default()
        .any_thread()
        .setup(move |app| {
            let window = WebviewWindowBuilder::from_config(app, &config)?
                .data_directory(directory)
                .build()?;
            let monitor = window
                .primary_monitor()?
                .ok_or("测试桌面需要一个可用主屏")?;
            let work = monitor.work_area();
            let fixture_area = WindowRect {
                x: work.position.x,
                y: work.position.y,
                width: work.size.width.min(800),
                height: work.size.height.min(552),
            };
            let scale = monitor.scale_factor();
            let probes = Arc::new(AtomicUsize::new(0));
            let observe = Arc::clone(&probes);
            startup_window::show_when_ready_with_probe(window.clone(), move |_| {
                let state = probes.fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                    count.checked_add(1)
                });
                state.is_err().then_some(WorkArea {
                    rect: fixture_area,
                    scale,
                })
            });
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let outcome = observe_recovery(window, &observe, fixture_area).await;
                let code = if outcome.is_ok() { 0 } else { 1 };
                let _ = record.send(outcome);
                handle.exit(code);
            });
            Ok(())
        })
        .build(context)
        .expect("build native test app");
    let exit = app.run_return(|_, _| {});
    let (attempts, elapsed, rect) = result.recv().expect("native test result").unwrap();
    assert_eq!(exit, 0);
    eprintln!("hidden through {attempts} probes then visible after {elapsed:?} with {rect:?}");
}
