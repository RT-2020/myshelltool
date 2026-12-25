//! 先在隐藏状态下布局，实际外框经过复核后再显示主窗口。
//! 主窗必须关闭 Tauri 的预居中，否则系统指定的副屏启动位置会被替换成主屏坐标。
//! 优先使用系统显式指定的启动位置，否则在隐藏窗口所在屏的实际工作区居中。
use myshelltool_core::window_layout::{fit_window, WindowRect};
use tauri::{Manager, PhysicalPosition, PhysicalSize, WebviewWindow};

pub(super) fn geometry(window: &WebviewWindow) -> tauri::Result<WindowRect> {
    let pos = window.outer_position()?;
    let size = window.outer_size()?;
    Ok(WindowRect {
        x: pos.x,
        y: pos.y,
        width: size.width,
        height: size.height,
    })
}

#[cfg(windows)]
fn startup_point() -> Option<(i32, i32)> {
    use windows_sys::Win32::System::Threading::{
        GetStartupInfoW, STARTF_USEPOSITION, STARTUPINFOW,
    };
    let mut info = STARTUPINFOW::default();
    // SAFETY: 传入完整、可写的 STARTUPINFOW。只读取标志与坐标，不解引用系统返回的指针。
    unsafe { GetStartupInfoW(&mut info) };
    // dwX/dwY 由无符号字段承载，虚拟桌面左侧和上方的显示器可有负坐标。
    (info.dwFlags & STARTF_USEPOSITION != 0).then_some((info.dwX as i32, info.dwY as i32))
}

#[cfg(not(windows))]
fn startup_point() -> Option<(i32, i32)> {
    None
}

pub(super) struct WorkArea {
    pub rect: WindowRect,
    pub scale: f64,
}

fn work_area(window: &WebviewWindow, point: Option<(i32, i32)>) -> Option<WorkArea> {
    // 系统可能将初始外框限制在主屏。启动点只用于选择显示器，不能直接当成窗口左上角。
    let monitor = point
        .and_then(|(x, y)| {
            window
                .monitor_from_point(f64::from(x), f64::from(y))
                .ok()
                .flatten()
        })
        .filter(usable)
        .or_else(|| window.current_monitor().ok().flatten().filter(usable))
        .or_else(|| window.primary_monitor().ok().flatten().filter(usable))?;
    let work = monitor.work_area();
    Some(WorkArea {
        rect: WindowRect {
            x: work.position.x,
            y: work.position.y,
            width: work.size.width,
            height: work.size.height,
        },
        scale: monitor.scale_factor(),
    })
}

fn place(window: &WebviewWindow, work: Option<WorkArea>) -> Result<bool, String> {
    let WorkArea { rect: area, scale } = work.ok_or("尚未获得有效的显示器工作区")?;
    let config = window
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == window.label())
        .ok_or("未找到主窗口配置")?;
    let initial_scale = window.scale_factor().map_err(|_| "无法读取窗口缩放")?;
    let outer = geometry(window).map_err(|_| "无法读取窗口外框")?;
    let inner = window.inner_size().map_err(|_| "无法读取窗口内容尺寸")?;
    let frame = (
        outer
            .width
            .checked_sub(inner.width)
            .ok_or("窗口宽度变化中")?,
        outer
            .height
            .checked_sub(inner.height)
            .ok_or("窗口高度变化中")?,
    );
    let layout = fit_window(
        area,
        scale,
        frame,
        (config.width, config.height),
        (
            config.min_width.unwrap_or(config.width),
            config.min_height.unwrap_or(config.height),
        ),
    )
    .ok_or("当前工作区不能容纳窗口")?;
    window
        .set_min_size(Some(PhysicalSize::new(layout.minimum.0, layout.minimum.1)))
        .map_err(|_| "设置最小窗口失败")?;
    if (inner.width, inner.height) != layout.client {
        window
            .set_size(PhysicalSize::new(layout.client.0, layout.client.1))
            .map_err(|_| "设置窗口尺寸失败")?;
    }
    if (outer.x, outer.y) != (layout.outer.x, layout.outer.y) {
        window
            .set_position(PhysicalPosition::new(layout.outer.x, layout.outer.y))
            .map_err(|_| "设置窗口位置失败")?;
    }
    let actual = geometry(window).map_err(|_| "无法复核窗口外框")?;
    // 不同 DPI 的屏幕之间移动会改变实际边框和客户区。等窗口处理完尺寸变化后
    // 重新测量并计算最小尺寸，不能用上一个显示器的边框值直接显示。
    let current_scale = window.scale_factor().map_err(|_| "无法复核窗口缩放")?;
    if !area.contains(actual)
        || (current_scale - scale).abs() > f64::EPSILON
        || initial_scale != current_scale
    {
        return Ok(false);
    }
    window.show().map_err(|_| "显示主窗口失败")?;
    if let Err(error) = window.set_focus() {
        log::warn!("无法聚焦主窗口: {error}");
    }
    Ok(true)
}

fn usable(m: &tauri::Monitor) -> bool {
    let size = m.work_area().size;
    size.width > 0 && size.height > 0 && m.scale_factor().is_finite() && m.scale_factor() > 0.0
}

pub fn show_when_ready(window: WebviewWindow) {
    let point = startup_point();
    show_when_ready_with_probe(window, move |window| work_area(window, point));
}

pub(super) fn show_when_ready_with_probe(
    window: WebviewWindow,
    probe: impl Fn(&WebviewWindow) -> Option<WorkArea> + Clone + Send + 'static,
) {
    // 完全无屏时不一定有 resize 事件。以系统重读结果为准，间隔只用于限制失败重试频率。
    tauri::async_runtime::spawn(async move {
        let mut last_reason = String::new();
        let mut ticker = tokio::time::interval(std::time::Duration::from_millis(350));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            let (sender, reply) = tokio::sync::oneshot::channel();
            let target = window.clone();
            let probe = probe.clone();
            if window
                .run_on_main_thread(move || {
                    let _ = sender.send(place(&target, probe(&target)));
                })
                .is_err()
            {
                break;
            }
            let reason = match reply.await {
                Ok(Ok(true)) | Err(_) => break,
                Ok(Ok(false)) => "等待目标工作区的窗口尺寸和缩放生效".to_string(),
                Ok(Err(reason)) => reason,
            };
            if last_reason != reason {
                log::warn!("等待主窗口布局完成: {reason}");
                last_reason = reason;
            }
        }
    });
}
