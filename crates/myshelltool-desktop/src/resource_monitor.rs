mod export;
mod plot;

use crate::theme::{ButtonCursorExt, pointer_button};

use std::{
    collections::VecDeque,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use gpui_kit::component::{Sizable, button::ButtonVariants, label::Label};
use gpui_kit::{
    Context, EventEmitter, InteractiveElement, IntoElement, ParentElement, Render, Role,
    StatefulInteractiveElement, Styled, Task, Window, div, px,
};
use tokio::runtime::Handle;
use tokio_util::task::AbortOnDropHandle;

use crate::{
    files::{MonitorClient, MonitorSample, MountCapacity, MountSnapshot},
    theme::{MONO_FONT, WorkspaceTheme},
};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(2);
const HISTORY_LIMIT: usize = 60;
const CAPACITY_INTERVAL: Duration = Duration::from_secs(30);

pub enum MonitorEvent {
    Start,
}

#[derive(Default)]
struct SampleHistory {
    samples: VecDeque<Reading>,
}

#[derive(Clone, Copy)]
struct Reading {
    sample: MonitorSample,
    clock: Instant,
    timestamp: Option<u64>,
}

impl SampleHistory {
    fn push(&mut self, sample: Reading) {
        if self.samples.len() == HISTORY_LIMIT {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
    }

    fn last(&self) -> Option<&Reading> {
        self.samples.back()
    }
}

#[derive(Default)]
enum SampleState {
    #[default]
    Idle,
    Running {
        readings: usize,
    },
    Paused,
    Unavailable(String),
    Disconnected,
}

#[derive(Clone)]
struct Capacity {
    path: String,
    total: u64,
    used: u64,
    available: u64,
    timestamp: Option<u64>,
}

pub struct ResourceMonitor {
    runtime: Handle,
    connected: bool,
    generation: u64,
    client: Option<MonitorClient>,
    task: Option<Task<()>>,
    state: SampleState,
    history: SampleHistory,
    directory: Option<String>,
    capacity: Option<Result<Capacity, String>>,
    mounts: Option<MountSnapshot>,
    capacity_task: Option<Task<()>>,
    capacity_started: Option<Instant>,
    capacity_revision: u64,
    hover: Option<plot::Hover>,
    session_label: Option<String>,
    export_in_progress: bool,
    export_notice: Option<(String, bool)>,
}

impl EventEmitter<MonitorEvent> for ResourceMonitor {}

impl ResourceMonitor {
    pub fn new(runtime: Handle) -> Self {
        Self {
            runtime,
            connected: false,
            generation: 0,
            client: None,
            task: None,
            state: SampleState::Idle,
            history: SampleHistory::default(),
            directory: None,
            capacity: None,
            mounts: None,
            capacity_task: None,
            capacity_started: None,
            capacity_revision: 0,
            hover: None,
            session_label: None,
            export_in_progress: false,
            export_notice: None,
        }
    }

    pub fn set_session_label(&mut self, session_id: String) {
        self.session_label = Some(session_id);
    }

    pub fn has_history(&self) -> bool {
        self.history.last().is_some()
    }

    pub fn is_sampling(&self) -> bool {
        self.connected && matches!(self.state, SampleState::Running { .. })
    }

    pub fn set_directory(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        if self.directory == path {
            return;
        }
        self.directory = path;
        self.cancel_capacity();
        self.capacity = None;
        self.queue_capacity(cx);
        cx.notify();
    }

    pub fn set_connected(&mut self, connected: bool, cx: &mut Context<Self>) {
        if self.connected == connected {
            return;
        }
        self.connected = connected;
        if connected {
            if matches!(self.state, SampleState::Disconnected) {
                self.clear_samples();
                self.state = SampleState::Idle;
            }
            cx.notify();
        } else {
            self.stop_worker();
            self.directory = None;
            self.hover = None;
            self.state = SampleState::Disconnected;
            cx.notify();
        }
    }

    pub fn start(&mut self, client: MonitorClient, cx: &mut Context<Self>) {
        if !self.connected || self.is_sampling() {
            client.close();
            return;
        }
        self.stop_worker();
        // A new MonitorClient starts with fresh counters even when continuing a chart.
        // Only an explicit pause in the same connected session keeps its samples.
        if !matches!(self.state, SampleState::Paused) {
            self.clear_samples();
        }
        self.hover = None;
        self.state = SampleState::Running { readings: 0 };
        self.client = Some(client.clone());
        let generation = self.generation;
        let runtime = self.runtime.clone();
        let timer = cx.background_executor().clone();
        self.task = Some(cx.spawn(async move |view, cx| {
            loop {
                let client = client.clone();
                let request = AbortOnDropHandle::new(runtime.spawn(async move {
                    let sample = client.sample().await?;
                    Ok::<_, crate::files::FileError>(Reading {
                        sample,
                        clock: Instant::now(),
                        timestamp: epoch_millis(),
                    })
                }));
                let result = request
                    .await
                    .map_err(|_| "远端资源采样任务已中断。".to_owned())
                    .and_then(|result| result.map_err(|error| error.to_string()));
                if !matches!(
                    view.update(cx, |view, cx| view.apply_sample(generation, result, cx)),
                    Ok(true)
                ) {
                    return;
                }
                timer.timer(SAMPLE_INTERVAL).await;
            }
        }));
        cx.notify();
    }

    fn apply_sample(
        &mut self,
        generation: u64,
        result: Result<Reading, String>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.generation != generation {
            return false;
        }
        let SampleState::Running { readings } = &mut self.state else {
            return false;
        };
        let keep_running = match result {
            Ok(reading) => {
                *readings = readings.saturating_add(1);
                self.history.push(reading);
                if self
                    .capacity_started
                    .is_none_or(|started| started.elapsed() >= CAPACITY_INTERVAL)
                {
                    self.queue_capacity(cx);
                }
                true
            }
            Err(error) => {
                if let Some(client) = self.client.take() {
                    client.close();
                }
                self.cancel_capacity();
                self.state = SampleState::Unavailable(error);
                false
            }
        };
        cx.notify();
        keep_running
    }

    fn pause(&mut self, cx: &mut Context<Self>) {
        self.stop_worker();
        self.state = SampleState::Paused;
        cx.notify();
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.stop_worker();
        self.clear_samples();
        self.state = SampleState::Idle;
        cx.notify();
    }

    fn clear_samples(&mut self) {
        self.history = SampleHistory::default();
        self.capacity = None;
        self.mounts = None;
        self.hover = None;
    }

    #[cfg(feature = "mcp")]
    pub fn mcp_snapshot(&self) -> Option<(MonitorSample, Option<u64>)> {
        if self.connected && matches!(self.state, SampleState::Running { readings: 1.. }) {
            self.history
                .last()
                .map(|reading| (reading.sample, reading.timestamp))
        } else {
            None
        }
    }

    fn stop_worker(&mut self) {
        self.cancel_capacity();
        self.generation = self.generation.wrapping_add(1);
        if let Some(client) = self.client.take() {
            client.close();
        }
        self.task = None;
    }

    fn cancel_capacity(&mut self) {
        self.capacity_revision = self.capacity_revision.wrapping_add(1);
        self.capacity_task = None;
        self.capacity_started = None;
    }

    fn queue_capacity(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.capacity_task.is_some() || !self.is_sampling() {
            return;
        }
        let path = self.directory.clone();
        let revision = self.capacity_revision;
        self.capacity_started = Some(Instant::now());
        let request = AbortOnDropHandle::new(self.runtime.spawn(async move {
            let capacity = client
                .capacity(path.as_deref())
                .await
                .map(|(path, total, used, available)| Capacity {
                    path,
                    total,
                    used,
                    available,
                    timestamp: epoch_millis(),
                })
                .map_err(|error| error.to_string());
            let mounts = client.mount_capacity().await;
            (capacity, mounts)
        }));
        self.capacity_task = Some(cx.spawn(async move |monitor, cx| {
            let (result, mounts) = request
                .await
                .unwrap_or_else(|_| (Err("容量采样任务中断。".into()), None));
            let _ = monitor.update(cx, |monitor, cx| {
                if monitor.capacity_revision == revision && monitor.is_sampling() {
                    monitor.capacity_task = None;
                    monitor.capacity = Some(result);
                    monitor.mounts = mounts;
                    cx.notify();
                }
            });
        }));
    }
}

fn epoch_millis() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis()
        .try_into()
        .ok()
}

impl Drop for ResourceMonitor {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

impl Render for ResourceMonitor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let (status, color, action) = match (&self.state, self.history.last()) {
            (SampleState::Idle, _) if self.connected => {
                (Some("已连接，等待开始采样"), theme.muted, "开始")
            }
            (SampleState::Idle, _) => (Some("连接 SSH 后可开始采样"), theme.muted, "开始"),
            (SampleState::Running { readings: 0 }, _) => {
                (Some("正在读取远端资源计数…"), theme.muted, "暂停")
            }
            (SampleState::Running { .. }, _) => (None, theme.muted, "暂停"),
            (SampleState::Paused, Some(_)) => {
                (Some("已暂停，显示最后一次采样"), theme.muted, "继续")
            }
            (SampleState::Paused, None) => (Some("已暂停"), theme.muted, "继续"),
            (SampleState::Unavailable(error), _) => (Some(error.as_str()), theme.danger, "重试"),
            (SampleState::Disconnected, Some(_)) => {
                (Some("连接已断开，保留最后一次采样"), theme.muted, "开始")
            }
            (SampleState::Disconnected, None) => (Some("连接已断开"), theme.muted, "开始"),
        };
        let mut lines = vec![];
        if let Some(status) = status {
            lines.push(status.to_owned());
            if matches!(self.state, SampleState::Unavailable(_)) && self.history.last().is_some() {
                lines.push("显示最后一次成功采样".to_owned());
            }
        }
        let latest = self.history.last().map(|reading| &reading.sample);
        let waiting_for_rates = matches!(self.state, SampleState::Running { readings: 0 | 1 });
        let rate_unavailable = if waiting_for_rates {
            "等待下一次采样"
        } else if latest.is_some() {
            "数据不可用"
        } else {
            "未采样"
        };
        let cpu_detail = latest.map(|sample| {
            if sample.cpu_usage.is_none() {
                format!("{} 核 · {rate_unavailable}", sample.cpu_cores)
            } else {
                format!("{} 核", sample.cpu_cores)
            }
        });
        let memory_detail = latest.map(|sample| {
            format!(
                "{} / {}",
                memory_size(sample.mem_used),
                memory_size(sample.mem_total)
            )
        });
        let cpu = plot::plot(self, plot::Metric::Cpu, theme, cx);
        let memory = plot::plot(self, plot::Metric::Memory, theme, cx);
        let network = plot::plot(self, plot::Metric::Network, theme, cx);
        let disk = plot::plot(self, plot::Metric::Disk, theme, cx);
        div()
            .id("resource-monitor")
            .w_full()
            .flex()
            .flex_col()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .h(px(32.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(theme.border_soft)
                    .child(div().text_size(px(12.)).child("监控"))
                    .child(
                        div()
                            .flex()
                            .gap(px(4.))
                            .child(
                                pointer_button("resource-monitor-toggle")
                                    .small()
                                    .ghost()
                                    .label(action)
                                    .disabled_with_cursor(!self.connected)
                                    .on_click(cx.listener(|monitor, _, _, cx| {
                                        if monitor.is_sampling() {
                                            monitor.pause(cx);
                                        } else if monitor.connected {
                                            cx.emit(MonitorEvent::Start);
                                        }
                                    })),
                            )
                            .child(
                                pointer_button("resource-monitor-export")
                                    .small()
                                    .ghost()
                                    .label("导出历史…")
                                    .disabled_with_cursor(
                                        latest.is_none() || self.export_in_progress,
                                    )
                                    .on_click(cx.listener(|monitor, _, window, cx| {
                                        monitor.export(window, cx)
                                    })),
                            ),
                    ),
            )
            .children((!lines.is_empty()).then(|| {
                let summary = lines.join(" · ");
                div()
                    .id("resource-monitor-status")
                    .role(Role::Status)
                    .aria_label(summary)
                    .mx(px(10.))
                    .my(px(6.))
                    .p(px(5.))
                    .rounded_sm()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.panel_alt)
                    .text_color(color)
                    .text_size(px(12.))
                    .children(lines.into_iter().map(|line| div().child(line)))
            }))
            .children(self.export_notice.as_ref().map(|(message, failed)| {
                div()
                    .id("monitor-export-notice")
                    .role(Role::Status)
                    .aria_label(message.clone())
                    .px(px(10.))
                    .text_size(px(11.))
                    .text_color(if *failed { theme.danger } else { theme.muted })
                    .child(message.clone())
            }))
            .child(metric(
                "CPU",
                latest.and_then(|sample| percentage(sample.cpu_usage)),
                cpu_detail,
                cpu,
                theme,
            ))
            .child(metric(
                "内存",
                latest.and_then(memory_percentage),
                memory_detail,
                memory,
                theme,
            ))
            .child(rate_pair(
                "网络",
                [
                    (
                        "接收",
                        latest.and_then(|sample| sample.net_rx_bytes_per_sec),
                    ),
                    (
                        "发送",
                        latest.and_then(|sample| sample.net_tx_bytes_per_sec),
                    ),
                ],
                [theme.info, theme.success],
                rate_unavailable,
                network,
                theme,
            ))
            .child(rate_pair(
                "磁盘 I/O",
                [
                    (
                        "读取",
                        latest.and_then(|sample| sample.disk_read_bytes_per_sec),
                    ),
                    (
                        "写入",
                        latest.and_then(|sample| sample.disk_write_bytes_per_sec),
                    ),
                ],
                [theme.info, theme.warn],
                rate_unavailable,
                disk,
                theme,
            ))
            .children(
                self.mounts
                    .is_none()
                    .then(|| capacity_row(self.capacity.as_ref(), self.is_sampling(), theme)),
            )
            .children(self.mounts.as_ref().map(|mounts| mount_rows(mounts, theme)))
    }
}

fn rate_pair(
    title: &'static str,
    pair: [(&'static str, Option<u64>); 2],
    colors: [gpui_kit::Hsla; 2],
    unavailable: &str,
    chart: impl IntoElement,
    theme: WorkspaceTheme,
) -> impl IntoElement {
    let empty = pair
        .iter()
        .all(|(_, value)| value.is_none())
        .then(|| unavailable.to_owned());
    div()
        .id(format!("monitor-rate-card-{title}"))
        .px(px(10.))
        .py(px(6.))
        .flex()
        .flex_col()
        .gap(px(3.))
        .border_b_1()
        .border_color(theme.border_soft)
        .child(Label::new(title).text_size(px(12.)))
        .child(
            div()
                .flex()
                .gap(px(9.))
                .flex_wrap()
                .font_family(MONO_FONT)
                .text_size(px(11.))
                .children(pair.into_iter().zip(colors).enumerate().map(
                    |(index, ((name, value), color))| {
                        Label::new(format!("{name} {}", format_rate(value)))
                            .id((title, index))
                            .text_color(color)
                    },
                )),
        )
        .child(chart)
        .children(empty.map(|text| Label::new(text).text_size(px(11.)).text_color(theme.muted)))
}

fn format_rate(rate: Option<u64>) -> String {
    match rate {
        None => "—".into(),
        Some(rate) if rate < 1024 => format!("{rate} B/s"),
        Some(rate) if rate < 1_048_576 => format!("{:.1} KiB/s", rate as f64 / 1024.0),
        Some(rate) if rate < 1_073_741_824 => format!("{:.1} MiB/s", rate as f64 / 1_048_576.0),
        Some(rate) => format!("{:.1} GiB/s", rate as f64 / 1_073_741_824.0),
    }
}

fn metric(
    title: &'static str,
    current: Option<f32>,
    detail: Option<String>,
    chart: impl IntoElement,
    theme: WorkspaceTheme,
) -> impl IntoElement {
    let current = current
        .map(|value| format!("{value:.1}%"))
        .unwrap_or_else(|| "—".into());
    div()
        .id(format!("monitor-ratio-card-{title}"))
        .px(px(10.))
        .py(px(7.))
        .flex()
        .flex_col()
        .gap(px(3.))
        .border_b_1()
        .border_color(theme.border_soft)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .text_size(px(12.))
                .child(title)
                .child(
                    div()
                        .font_family(MONO_FONT)
                        .text_size(px(16.))
                        .child(current),
                ),
        )
        .child(chart)
        .children(detail.map(|text| {
            div()
                .font_family(MONO_FONT)
                .text_size(px(11.))
                .text_color(theme.muted)
                .child(text)
        }))
}

fn mount_rows(snapshot: &MountSnapshot, theme: WorkspaceTheme) -> impl IntoElement {
    div()
        .id("monitor-mount-list")
        .px(px(10.))
        .py(px(6.))
        .flex()
        .flex_col()
        .gap(px(3.))
        .child(Label::new("已核对的本地文件系统挂载点").text_size(px(11.)))
        .children(
            snapshot
                .rows
                .iter()
                .enumerate()
                .map(|(index, MountCapacity { path, sizes })| {
                    let text = sizes.map_or_else(
                        || format!("挂载点 {path} · 容量不可用"),
                        |(total, used, _)| {
                            let percent = 100. * used as f64 / total as f64;
                            format!(
                                "挂载点 {path} · 已用 {} / {} · {percent:.1}%",
                                memory_size(used),
                                memory_size(total)
                            )
                        },
                    );
                    div()
                        .id(("monitor-mount-capacity", index))
                        .role(Role::Status)
                        .aria_label(text.clone())
                        .text_size(px(11.))
                        .text_color(theme.muted)
                        .child(text)
                }),
        )
        .children(
            snapshot
                .limited
                .then(|| Label::new("挂载点列表已达采样上限。").text_size(px(11.))),
        )
}

fn capacity_row(
    current: Option<&Result<Capacity, String>>,
    running: bool,
    theme: WorkspaceTheme,
) -> impl IntoElement {
    let wrap = div().px(px(10.)).py(px(6.)).flex().flex_col().gap(px(3.));
    match current {
        Some(Ok(capacity)) => {
            let fraction = if capacity.total == 0 {
                0.0
            } else {
                (capacity.used as f64 / capacity.total as f64) as f32
            };
            let color = if fraction >= 0.85 {
                theme.danger
            } else if fraction >= 0.70 {
                theme.warn
            } else {
                theme.success
            };
            wrap.child(
                Label::new(format!("当前目录所在文件系统 {}", capacity.path)).text_size(px(11.)),
            )
            .child(
                Label::new(format!(
                    "已用 {} / {} · 可用 {}",
                    memory_size(capacity.used),
                    memory_size(capacity.total),
                    memory_size(capacity.available)
                ))
                .text_size(px(11.))
                .text_color(theme.muted),
            )
            .child(
                div()
                    .w_full()
                    .h(px(3.))
                    .rounded_sm()
                    .bg(theme.border_soft)
                    .child(
                        div()
                            .h_full()
                            .w(gpui_kit::relative(fraction))
                            .rounded_sm()
                            .bg(color),
                    ),
            )
        }
        Some(Err(error)) => wrap.child(
            Label::new(format!("目录容量不可用 · {error}"))
                .text_size(px(11.))
                .text_color(theme.muted),
        ),
        None if running => wrap.child(
            Label::new("正在读取当前目录容量…")
                .text_size(px(11.))
                .text_color(theme.muted),
        ),
        _ => wrap.child(
            Label::new("当前目录容量尚未采样")
                .text_size(px(11.))
                .text_color(theme.muted),
        ),
    }
}

fn percentage(value: Option<f32>) -> Option<f32> {
    value.filter(|value| (0.0..=100.0).contains(value))
}

fn memory_percentage(sample: &MonitorSample) -> Option<f32> {
    (sample.mem_total > 0 && sample.mem_used <= sample.mem_total)
        .then(|| (100.0 * sample.mem_used as f64 / sample.mem_total as f64) as f32)
}

fn memory_size(bytes: u64) -> String {
    match bytes {
        0..=1023 => format!("{bytes} B"),
        1024..=1_048_575 => format!("{:.1} KiB", bytes as f64 / 1024.),
        1_048_576..=1_073_741_823 => format!("{:.1} MiB", bytes as f64 / 1_048_576.),
        1_073_741_824..=1_099_511_627_775 => format!("{:.2} GiB", bytes as f64 / 1_073_741_824.),
        _ => format!("{:.2} TiB", bytes as f64 / 1_099_511_627_776.),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn reading(cpu_usage: Option<f32>, mem_total: u64, mem_used: u64) -> Reading {
        let sample = MonitorSample {
            cpu_usage,
            mem_total,
            mem_used,
            cpu_cores: 4,
            net_rx_bytes_per_sec: None,
            net_tx_bytes_per_sec: None,
            disk_read_bytes_per_sec: None,
            disk_write_bytes_per_sec: None,
            net_rx_bytes: None,
            net_tx_bytes: None,
            disk_read_bytes: None,
            disk_write_bytes: None,
        };
        Reading {
            sample,
            clock: Instant::now(),
            timestamp: Some(10),
        }
    }

    #[test]
    fn unknown_samples_are_gaps_and_zero_is_retained_as_a_real_reading() {
        let mut history = SampleHistory::default();
        history.push(reading(None, 2_000, 0));
        history.push(reading(Some(0.), 0, 0));
        history.push(reading(Some(f32::NAN), 2_000, 500));
        assert_eq!(
            history
                .samples
                .iter()
                .map(|r| percentage(r.sample.cpu_usage))
                .collect::<Vec<_>>(),
            [None, Some(0.), None]
        );
        assert_eq!(
            history
                .samples
                .iter()
                .map(|r| memory_percentage(&r.sample))
                .collect::<Vec<_>>(),
            [Some(0.), None, Some(25.)]
        );
    }

    #[test]
    fn monitor_history_retains_only_the_latest_sixty_samples() {
        let mut history = SampleHistory::default();
        for usage in 0..=HISTORY_LIMIT {
            history.push(reading(Some(usage as f32), 8, 3));
        }
        assert_eq!(history.samples.len(), HISTORY_LIMIT);
        assert_eq!(history.samples[0].sample.cpu_usage, Some(1.));
        assert_eq!(
            history.last().unwrap().sample.cpu_usage,
            Some(HISTORY_LIMIT as f32)
        );
    }

    #[test]
    fn throughput_labels_keep_unknown_and_measured_zero_distinct() {
        assert_eq!(format_rate(None), "—");
        assert_eq!(format_rate(Some(0)), "0 B/s");
        assert_eq!(format_rate(Some(1536)), "1.5 KiB/s");
        assert_eq!(format_rate(Some(2 * 1_048_576)), "2.0 MiB/s");
    }
}
