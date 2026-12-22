use std::{cell::Cell, rc::Rc, time::Duration};

use gpui_kit::component::label::Label;
use gpui_kit::{
    Bounds, Context, Hsla, InteractiveElement, IntoElement, ParentElement, PathBuilder, Pixels,
    Point, Role, StatefulInteractiveElement, Styled, Window, canvas, div, fill, point, px, size,
};

use super::{Reading, ResourceMonitor, export, format_rate, memory_percentage, percentage};
use crate::{
    files::MonitorSample,
    theme::{MONO_FONT, WorkspaceTheme},
};

const WINDOW: Duration = Duration::from_secs(120);
const MAX_RUN_GAP: Duration = Duration::from_secs(6);
const INSET: Pixels = px(3.);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Metric {
    Cpu,
    Memory,
    Network,
    Disk,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Hover {
    metric: Metric,
    fraction: f32,
    width: Pixels,
}

impl Metric {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Memory => "内存",
            Self::Network => "网络",
            Self::Disk => "磁盘 I/O",
        }
    }

    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Memory => "memory",
            Self::Network => "network",
            Self::Disk => "disk",
        }
    }

    fn values(self, sample: &MonitorSample) -> [Option<f64>; 2] {
        match self {
            Self::Cpu => [percentage(sample.cpu_usage).map(f64::from), None],
            Self::Memory => [memory_percentage(sample).map(f64::from), None],
            Self::Network => [
                sample.net_rx_bytes_per_sec.map(|v| v as f64),
                sample.net_tx_bytes_per_sec.map(|v| v as f64),
            ],
            Self::Disk => [
                sample.disk_read_bytes_per_sec.map(|v| v as f64),
                sample.disk_write_bytes_per_sec.map(|v| v as f64),
            ],
        }
    }

    fn colors(self, theme: WorkspaceTheme) -> [Hsla; 2] {
        match self {
            Self::Cpu => [theme.accent, theme.muted],
            Self::Memory => [theme.success, theme.muted],
            Self::Network => [theme.info, theme.success],
            Self::Disk => [theme.info, theme.warn],
        }
    }

    fn detail(self, sample: &MonitorSample) -> String {
        match self {
            Self::Cpu | Self::Memory => self.values(sample)[0]
                .map(|value| format!("{value:.1}%"))
                .unwrap_or_else(|| "未测得".into()),
            Self::Network => format!(
                "接收 {} · 发送 {}",
                format_rate(sample.net_rx_bytes_per_sec),
                format_rate(sample.net_tx_bytes_per_sec)
            ),
            Self::Disk => format!(
                "读取 {} · 写入 {}",
                format_rate(sample.disk_read_bytes_per_sec),
                format_rate(sample.disk_write_bytes_per_sec)
            ),
        }
    }

    fn scale(self, points: &[DataPoint]) -> f64 {
        match self {
            Self::Cpu | Self::Memory => 100.,
            _ => {
                let peak = points
                    .iter()
                    .flat_map(|p| p.values)
                    .flatten()
                    .fold(1024., f64::max);
                let unit = 10f64.powf(peak.log10().floor());
                [1., 2., 5., 10.]
                    .into_iter()
                    .map(|base| base * unit)
                    .find(|value| *value >= peak)
                    .unwrap_or(peak)
            }
        }
    }

    fn axis(self, value: f64) -> String {
        match self {
            Self::Cpu | Self::Memory => format!("{value:.0}%"),
            Self::Network | Self::Disk => format_rate(Some(value as u64)),
        }
    }
}

#[derive(Clone, Copy)]
struct DataPoint {
    x: f32,
    age: Duration,
    values: [Option<f64>; 2],
    reading: Reading,
}

fn points(metric: Metric, history: &super::SampleHistory) -> Vec<DataPoint> {
    let Some(latest) = history.last() else {
        return Vec::new();
    };
    history
        .samples
        .iter()
        .filter_map(|reading| {
            let age = latest.clock.saturating_duration_since(reading.clock);
            (age <= WINDOW).then(|| DataPoint {
                x: 1. - age.as_secs_f32() / WINDOW.as_secs_f32(),
                age,
                values: metric.values(&reading.sample),
                reading: *reading,
            })
        })
        .collect()
}

fn nearest(data: &[DataPoint], x: f32) -> Option<DataPoint> {
    if data.first().is_none_or(|point| x + 0.04 < point.x) {
        return None;
    }
    data.iter()
        .min_by(|a, b| (a.x - x).abs().total_cmp(&(b.x - x).abs()))
        .copied()
}

pub(super) fn plot(
    monitor: &ResourceMonitor,
    metric: Metric,
    theme: WorkspaceTheme,
    cx: &mut Context<ResourceMonitor>,
) -> impl IntoElement + use<> {
    let data = Rc::new(points(metric, &monitor.history));
    let max = metric.scale(&data);
    let hover = monitor.hover.filter(|hover| hover.metric == metric);
    let picked = hover.and_then(|hover| nearest(&data, hover.fraction));
    let bounds = Rc::new(Cell::<Option<Bounds<Pixels>>>::new(None));
    let record = bounds.clone();
    let label = format!("{}历史图", metric.label());
    let regions = data.clone();
    let colors = metric.colors(theme);
    let mut view = div()
        .id(format!("monitor-plot-{}", metric.id()))
        .role(Role::Region)
        .aria_label(label)
        .relative()
        .w_full()
        .h(px(44.))
        .cursor_crosshair()
        .on_mouse_move(
            cx.listener(move |monitor, event: &gpui_kit::MouseMoveEvent, _, cx| {
                let next = bounds
                    .get()
                    .filter(|b| b.contains(&event.position))
                    .and_then(|bounds| {
                        let width = bounds.size.width;
                        let local = event.position.x - bounds.left() - INSET;
                        let fraction = (local / (width - INSET * 2.).max(px(1.))).clamp(0., 1.);
                        nearest(&regions, fraction).map(|point| Hover {
                            metric,
                            fraction: point.x,
                            width,
                        })
                    });
                if (next.is_some() || monitor.hover.is_some_and(|hover| hover.metric == metric))
                    && monitor.hover != next
                {
                    monitor.hover = next;
                    cx.notify();
                }
            }),
        )
        .on_hover(cx.listener(move |monitor, hovering: &bool, _, cx| {
            if !hovering && monitor.hover.is_some_and(|hover| hover.metric == metric) {
                monitor.hover = None;
                cx.notify();
            }
        }))
        .child(
            canvas(
                move |bounds, _, _| record.set(Some(bounds)),
                move |bounds, (), window, _| {
                    paint(bounds, &data, max, colors, theme, picked, window)
                },
            )
            .w_full()
            .h_full(),
        );
    if let Some((picked, hover)) = picked.zip(hover) {
        let max_width = hover.width.min(px(174.));
        let x = position_x(px(0.), hover.width, picked.x);
        let right = x + px(9.);
        let left = if right + max_width <= hover.width {
            right
        } else {
            (x - max_width - px(9.)).max(px(0.))
        };
        let when = picked
            .reading
            .timestamp
            .map_or_else(|| "采样时刻不可用".into(), export::clock_label);
        let detail = metric.detail(&picked.reading.sample);
        let label = format!("{when} · {detail}");
        view = view.child(
            div()
                .id(format!("monitor-tooltip-{}", metric.id()))
                .role(Role::Status)
                .aria_label(label)
                .absolute()
                .left(left)
                .bottom(px(2.))
                .w(max_width)
                .px(px(5.))
                .py(px(3.))
                .rounded_sm()
                .border_1()
                .border_color(theme.border_strong)
                .bg(theme.panel)
                .font_family(MONO_FONT)
                .text_size(px(10.))
                .child(Label::new(when))
                .child(Label::new(detail)),
        );
    }
    div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .child(
            div()
                .flex()
                .gap(px(5.))
                .items_center()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .justify_between()
                        .w(px(51.))
                        .h(px(44.))
                        .font_family(MONO_FONT)
                        .text_size(px(9.))
                        .text_color(theme.muted)
                        .child(metric.axis(max))
                        .child(metric.axis(max / 2.))
                        .child(metric.axis(0.)),
                )
                .child(div().flex_1().min_w_0().child(view)),
        )
        .child(
            div()
                .flex()
                .justify_between()
                .text_size(px(9.))
                .text_color(theme.muted)
                .pl(px(56.))
                .child("−2 分钟")
                .child("最新"),
        )
}

fn position_x(left: Pixels, width: Pixels, fraction: f32) -> Pixels {
    left + INSET + (width - INSET * 2.).max(px(1.)) * fraction
}

fn point_at(bounds: Bounds<Pixels>, reading: DataPoint, ratio: f64) -> Point<Pixels> {
    point(
        position_x(bounds.left(), bounds.size.width, reading.x),
        bounds.bottom() - INSET - (bounds.size.height - INSET * 2.) * ratio.clamp(0., 1.) as f32,
    )
}

fn paint(
    bounds: Bounds<Pixels>,
    data: &[DataPoint],
    max: f64,
    colors: [Hsla; 2],
    theme: WorkspaceTheme,
    picked: Option<DataPoint>,
    window: &mut Window,
) {
    for level in [0., 0.25, 0.5, 0.75, 1.] {
        let y = bounds.top() + INSET + (bounds.size.height - INSET * 2.) * level;
        window.paint_quad(fill(
            Bounds::new(point(bounds.left(), y), size(bounds.size.width, px(1.))),
            theme.border_soft,
        ));
    }
    for (series, color) in colors.into_iter().enumerate() {
        let mut stroke = PathBuilder::stroke(px(1.35));
        if series == 1 {
            stroke = stroke.dash_array(&[px(4.), px(3.)]);
        }
        let mut previous: Option<DataPoint> = None;
        for &reading in data {
            let Some(value) = reading.values[series] else {
                previous = None;
                continue;
            };
            let here = point_at(bounds, reading, value / max);
            if previous.is_some_and(|last| last.age.saturating_sub(reading.age) <= MAX_RUN_GAP) {
                stroke.line_to(here);
            } else {
                stroke.move_to(here);
                marker(here, color, window);
            }
            previous = Some(reading);
        }
        if let Ok(path) = stroke.build() {
            window.paint_path(path, color);
        }
    }
    if let Some(reading) = picked {
        let x = position_x(bounds.left(), bounds.size.width, reading.x);
        window.paint_quad(fill(
            Bounds::new(point(x, bounds.top()), size(px(1.), bounds.size.height)),
            theme.border_strong,
        ));
        for (series, color) in colors.into_iter().enumerate() {
            if let Some(value) = reading.values[series] {
                marker(point_at(bounds, reading, value / max), color, window);
            }
        }
    }
}

fn marker(point: Point<Pixels>, color: Hsla, window: &mut Window) {
    window.paint_quad(fill(
        Bounds::new(
            point - gpui_kit::point(px(2.), px(2.)),
            size(px(4.), px(4.)),
        ),
        color,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource_monitor::{SampleHistory, tests::reading};

    #[test]
    fn maps_samples_to_actual_time_and_keeps_missing_and_zero_points_distinct() {
        let mut history = SampleHistory::default();
        let mut first = reading(None, 8, 4);
        let t0 = first.clock;
        first.sample.net_rx_bytes_per_sec = Some(0);
        first.sample.disk_read_bytes_per_sec = Some(50);
        history.push(first);
        let mut next = reading(Some(25.), 8, 2);
        next.clock = t0 + Duration::from_secs(40);
        next.sample.net_tx_bytes_per_sec = Some(3000);
        next.sample.disk_write_bytes_per_sec = Some(10);
        history.push(next);
        let mut latest = next;
        latest.clock = t0 + Duration::from_secs(120);
        history.push(latest);
        let network = points(Metric::Network, &history);
        assert_eq!(network[0].x, 0.);
        assert!((network[1].x - 1. / 3.).abs() < 1e-5);
        assert_eq!(network[2].x, 1.);
        assert_eq!(nearest(&network, 0.1).unwrap().values, [Some(0.), None]);
        assert_eq!(nearest(&network, 0.35).unwrap().values, [None, Some(3000.)]);
        assert_eq!(Metric::Network.scale(&network), 5000.);
        assert_eq!(points(Metric::Disk, &history)[1].values, [None, Some(10.)]);
        assert_eq!(points(Metric::Cpu, &history)[0].values, [None, None]);
        assert_eq!(
            points(Metric::Memory, &history)[0].values,
            [Some(50.), None]
        );
    }
}
