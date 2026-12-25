use gpui_kit::{
    Context, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement, Role, SharedString,
    StatefulInteractiveElement, Styled,
    component::{Sizable, button::ButtonVariants, input::Input},
    div,
    prelude::FluentBuilder,
    px,
};

use crate::{
    mcp::{McpAuditOutcome, McpAuditRecord, Operation},
    theme::{
        ButtonCursorExt, MONO_FONT, WorkspaceTheme, pointer_button, settings_card, settings_heading,
    },
};

use super::{McpPanel, safe_label};
use gpui_kit::assets::IconName;

pub(super) const AUDIT_PAGE_INITIAL: usize = 30;
const AUDIT_PAGE_STEP: usize = 50;
const AUDIT_COL_OUTCOME: f32 = 82.;
const AUDIT_COL_OPERATION: f32 = 112.;
const AUDIT_COL_TIME: f32 = 104.;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum AuditFilter {
    #[default]
    All,
    Approved,
    Refused,
    Unauthorized,
    Attention,
}

impl AuditFilter {
    const ALL: [Self; 5] = [
        Self::All,
        Self::Approved,
        Self::Refused,
        Self::Unauthorized,
        Self::Attention,
    ];

    fn id(self) -> &'static str {
        match self {
            Self::All => "mcp-audit-filter-all",
            Self::Approved => "mcp-audit-filter-approved",
            Self::Refused => "mcp-audit-filter-refused",
            Self::Unauthorized => "mcp-audit-filter-unauthorized",
            Self::Attention => "mcp-audit-filter-attention",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Approved => "已批准/完成",
            Self::Refused => "已拒绝",
            Self::Unauthorized => "未认证",
            Self::Attention => "待核对/异常",
        }
    }

    fn matches(self, outcome: McpAuditOutcome) -> bool {
        match self {
            Self::All => true,
            Self::Approved => matches!(
                outcome,
                McpAuditOutcome::StatusRead
                    | McpAuditOutcome::ApprovedRead
                    | McpAuditOutcome::ApprovedTransfer
                    | McpAuditOutcome::TransferCompleted
                    | McpAuditOutcome::EditorSaved
                    | McpAuditOutcome::ApprovedServiceMutation
                    | McpAuditOutcome::ApprovedRemoteCommand
            ),
            Self::Refused => outcome == McpAuditOutcome::Refused,
            Self::Unauthorized => outcome == McpAuditOutcome::Unauthorized,
            Self::Attention => matches!(
                outcome,
                McpAuditOutcome::TransferCancelled
                    | McpAuditOutcome::TransferUnconfirmed
                    | McpAuditOutcome::TransferFailed
                    | McpAuditOutcome::EditorNotConfirmed
            ),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct AuditRowKey {
    timestamp_ms: u64,
    outcome: McpAuditOutcome,
    operation: Option<Operation>,
    parameter_summary: Option<String>,
}

impl AuditRowKey {
    fn from_record(record: &McpAuditRecord) -> Self {
        Self {
            timestamp_ms: record.timestamp_ms,
            outcome: record.outcome,
            operation: record.operation,
            parameter_summary: record.parameter_summary.clone(),
        }
    }
}

pub(super) struct AuditViewState {
    pub(super) filter: AuditFilter,
    pub(super) visible: usize,
    pub(super) expanded: Option<(usize, AuditRowKey)>,
}

impl Default for AuditViewState {
    fn default() -> Self {
        Self {
            filter: AuditFilter::All,
            visible: AUDIT_PAGE_INITIAL,
            expanded: None,
        }
    }
}

impl AuditViewState {
    pub(super) fn reset_page(&mut self) {
        self.visible = AUDIT_PAGE_INITIAL;
        self.expanded = None;
    }
}

impl McpPanel {
    pub(super) fn render_audit_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let running = self.instance.is_some();
        let pending = self.pending.is_some();
        let query = self
            .audit_search
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();
        let filter = self.audit_view.filter;
        let filtered: Vec<&McpAuditRecord> = self
            .recent
            .iter()
            .filter(|record| audit_matches(record, &query, filter))
            .collect();
        let matching = filtered.len();
        let shown = matching.min(self.audit_view.visible);
        let has_any_filter = !query.is_empty() || filter != AuditFilter::All;
        let summary = format!("匹配 {matching} 条，当前显示 {shown} 条。导出和清理包含全部记录。");

        settings_card(theme)
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        settings_heading("本机脱敏审计", IconName::ClipboardList, theme).flex_1(),
                    )
                    .child(
                        pointer_button("mcp-export-audit")
                            .small()
                            .outline()
                            .label("导出审计")
                            .disabled_with_cursor(pending || self.recent.is_empty())
                            .on_click(cx.listener(|view, _, window, cx| view.export(window, cx))),
                    )
                    .child(
                        pointer_button("mcp-clear-audit")
                            .small()
                            .outline()
                            .label("清理审计…")
                            .disabled_with_cursor(
                                !running
                                    || pending
                                    || self.recent.is_empty()
                                    || self
                                        .instance
                                        .as_ref()
                                        .is_some_and(|service| service.audit_issue().is_some()),
                            )
                            .on_click(
                                cx.listener(|view, _, window, cx| view.clear_audit(window, cx)),
                            ),
                    ),
            )
            .child(
                Input::new(&self.audit_search)
                    .small()
                    .aria_label("搜索审计"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child({
                        let mut segmented = div()
                            .flex()
                            .items_center()
                            .h(px(22.))
                            .rounded(px(5.))
                            .overflow_hidden()
                            .bg(theme.chrome)
                            .border_1()
                            .border_color(theme.border);
                        for (index, item) in AuditFilter::ALL.into_iter().enumerate() {
                            if index > 0 {
                                segmented =
                                    segmented.child(div().w(px(1.)).h_full().bg(theme.border));
                            }
                            let active = item == filter;
                            let style = if active {
                                theme
                                    .button_style(cx)
                                    .foreground(theme.text)
                                    .hover(theme.control)
                                    .active(theme.control)
                            } else {
                                theme
                                    .button_style(cx)
                                    .foreground(theme.muted)
                                    .hover_foreground(theme.text)
                                    .hover(theme.hover)
                                    .active(theme.active)
                            };
                            segmented = segmented.child(
                                pointer_button(item.id())
                                    .h(px(20.))
                                    .px(px(8.))
                                    .rounded(px(0.))
                                    .bg(if active { theme.control } else { theme.chrome })
                                    .custom(style)
                                    .text_size(px(11.5))
                                    .font_weight(if active {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .label(item.label())
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        if view.audit_view.filter != item {
                                            view.audit_view.filter = item;
                                            view.audit_view.reset_page();
                                            cx.notify();
                                        }
                                    })),
                            );
                        }
                        segmented
                    })
                    .when(has_any_filter, |row| {
                        row.child(
                            pointer_button("mcp-audit-clear-filter")
                                .xsmall()
                                .h(px(22.))
                                .ghost()
                                .label("清除筛选")
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.audit_search
                                        .update(cx, |input, cx| input.set_value("", window, cx));
                                    view.audit_view.filter = AuditFilter::All;
                                    view.audit_view.reset_page();
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .id("mcp-audit-summary")
                    .role(Role::Status)
                    .aria_label(summary.clone())
                    .text_size(px(12.))
                    .text_color(theme.muted)
                    .child(summary),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.panel)
                    .overflow_hidden()
                    .child(
                        div()
                            .h(px(26.))
                            .px_2()
                            .flex()
                            .items_center()
                            .gap_2()
                            .border_b_1()
                            .border_color(theme.border)
                            .bg(theme.panel_alt)
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted)
                            .child(div().w(px(AUDIT_COL_OUTCOME)).flex_shrink_0().child("结果"))
                            .child(
                                div()
                                    .w(px(AUDIT_COL_OPERATION))
                                    .flex_shrink_0()
                                    .child("操作"),
                            )
                            .child(div().flex_1().min_w_0().child("参数摘要"))
                            .child(
                                div()
                                    .w(px(AUDIT_COL_TIME))
                                    .flex_shrink_0()
                                    .text_right()
                                    .child("时间"),
                            ),
                    )
                    .child(
                        div()
                            .id("mcp-audit-rows")
                            .max_h(px(300.))
                            .overflow_y_scroll()
                            .when(self.recent.is_empty(), |body| {
                                body.child(
                                    div()
                                        .p_3()
                                        .text_center()
                                        .text_size(px(12.))
                                        .text_color(theme.muted)
                                        .child("暂无审计记录"),
                                )
                            })
                            .when(!self.recent.is_empty() && matching == 0, |body| {
                                body.child(
                                    div()
                                        .p_3()
                                        .text_center()
                                        .text_size(px(12.))
                                        .text_color(theme.muted)
                                        .child("没有匹配的审计记录，请调整搜索或筛选条件"),
                                )
                            })
                            .children(filtered.iter().take(shown).enumerate().map(
                                |(index, record)| {
                                    let key = (index, AuditRowKey::from_record(record));
                                    let is_open = self.audit_view.expanded.as_ref() == Some(&key);
                                    let dot_color = outcome_tone(record.outcome, theme);
                                    let outcome_full = record.outcome_label();
                                    let outcome_text = outcome_short(record.outcome);
                                    let op_label = record
                                        .operation
                                        .map_or("—", |operation| operation.label());
                                    let op_tip = record
                                        .operation
                                        .map_or("无具体工具操作", |operation| {
                                            operation.name()
                                        });
                                    let summary_text = summary_label(record);
                                    let time_short = format_timestamp_short(record.timestamp_ms);
                                    let time_full = format_timestamp_full(record.timestamp_ms);
                                    let row_id =
                                        SharedString::from(format!("mcp-audit-row-{index}"));
                                    let toggle_key = key.clone();
                                    let detail_op = record.operation.map_or_else(
                                        || "无".to_owned(),
                                        |op| format!("{}（{}）", op.label(), op.name()),
                                    );
                                    let detail_summary = if summary_text == "—" {
                                        "无附加参数摘要".to_owned()
                                    } else {
                                        summary_text.clone()
                                    };
                                    div()
                                        .when(index > 0, |wrap| {
                                            wrap.border_t_1().border_color(theme.border_soft)
                                        })
                                        .child(
                                            div()
                                                .id(row_id)
                                                .h(px(28.))
                                                .px_2()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .cursor_pointer()
                                                .bg(if is_open {
                                                    theme.panel_alt
                                                } else {
                                                    theme.panel
                                                })
                                                .hover(move |style| style.bg(theme.hover))
                                                .on_click(cx.listener(move |view, _, _, cx| {
                                                    if view.audit_view.expanded.as_ref()
                                                        == Some(&toggle_key)
                                                    {
                                                        view.audit_view.expanded = None;
                                                    } else {
                                                        view.audit_view.expanded =
                                                            Some(toggle_key.clone());
                                                    }
                                                    cx.notify();
                                                }))
                                                .child(
                                                    div()
                                                        .w(px(AUDIT_COL_OUTCOME))
                                                        .flex_shrink_0()
                                                        .flex()
                                                        .items_center()
                                                        .child(
                                                            div()
                                                                .h(px(19.))
                                                                .px_1()
                                                                .rounded(px(4.))
                                                                .border_1()
                                                                .border_color(theme.border)
                                                                .bg(theme.panel_alt)
                                                                .flex()
                                                                .items_center()
                                                                .gap_1()
                                                                .text_size(px(11.5))
                                                                .text_color(theme.text)
                                                                .child(
                                                                    div()
                                                                        .size(px(5.))
                                                                        .flex_shrink_0()
                                                                        .rounded_full()
                                                                        .bg(dot_color),
                                                                )
                                                                .child(outcome_text),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .w(px(AUDIT_COL_OPERATION))
                                                        .flex_shrink_0()
                                                        .min_w_0()
                                                        .flex()
                                                        .items_center()
                                                        .child(
                                                            div()
                                                                .max_w_full()
                                                                .truncate()
                                                                .px_1()
                                                                .rounded(px(4.))
                                                                .bg(theme.panel_alt)
                                                                .text_size(px(11.5))
                                                                .text_color(theme.muted)
                                                                .child(op_label),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(px(12.))
                                                        .font_family(MONO_FONT)
                                                        .text_color(if summary_text == "—" {
                                                            theme.muted
                                                        } else {
                                                            theme.text
                                                        })
                                                        .child(summary_text),
                                                )
                                                .child(
                                                    div()
                                                        .w(px(AUDIT_COL_TIME))
                                                        .flex_shrink_0()
                                                        .text_right()
                                                        .font_family(MONO_FONT)
                                                        .text_size(px(11.5))
                                                        .text_color(theme.muted)
                                                        .child(time_short),
                                                ),
                                        )
                                        .when(is_open, |wrap| {
                                            wrap.child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "mcp-audit-detail-{index}"
                                                    )))
                                                    .px_3()
                                                    .py_2()
                                                    .border_t_1()
                                                    .border_color(theme.border_soft)
                                                    .bg(theme.panel_alt)
                                                    .flex()
                                                    .flex_col()
                                                    .gap_1()
                                                    .text_size(px(12.))
                                                    .child(detail_line("结果", outcome_full, theme))
                                                    .child(detail_line("操作", detail_op, theme))
                                                    .child(detail_line("时间", time_full, theme))
                                                    .child(detail_line(
                                                        "摘要",
                                                        detail_summary,
                                                        theme,
                                                    ))
                                                    .child(detail_line("工具标识", op_tip, theme)),
                                            )
                                        })
                                },
                            ))
                            .when(matching > shown, |body| {
                                let label = format!("加载更多（已显示 {shown} / {matching} 条）");
                                body.child(
                                    div()
                                        .p_2()
                                        .border_t_1()
                                        .border_color(theme.border_soft)
                                        .flex()
                                        .justify_center()
                                        .child(
                                            pointer_button("mcp-audit-load-more")
                                                .xsmall()
                                                .outline()
                                                .label(label)
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.audit_view.visible = view
                                                        .audit_view
                                                        .visible
                                                        .saturating_add(AUDIT_PAGE_STEP);
                                                    cx.notify();
                                                })),
                                        ),
                                )
                            })
                            .when(matching > 0 && matching <= shown, |body| {
                                body.child(
                                    div()
                                        .py_1()
                                        .border_t_1()
                                        .border_color(theme.border_soft)
                                        .text_center()
                                        .text_size(px(11.5))
                                        .text_color(theme.muted)
                                        .child(format!("共 {matching} 条记录")),
                                )
                            }),
                    ),
            )
    }
}

fn detail_line(
    label: &'static str,
    value: impl Into<SharedString>,
    theme: WorkspaceTheme,
) -> impl IntoElement {
    div()
        .flex()
        .gap_2()
        .min_w_0()
        .child(
            div()
                .w(px(56.))
                .flex_shrink_0()
                .text_color(theme.muted)
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .whitespace_normal()
                .font_family(MONO_FONT)
                .text_color(theme.text)
                .child(value.into()),
        )
}

fn outcome_tone(outcome: McpAuditOutcome, theme: WorkspaceTheme) -> Hsla {
    match outcome {
        McpAuditOutcome::ApprovedRead
        | McpAuditOutcome::ApprovedTransfer
        | McpAuditOutcome::TransferCompleted
        | McpAuditOutcome::EditorSaved
        | McpAuditOutcome::ApprovedServiceMutation
        | McpAuditOutcome::ApprovedRemoteCommand => theme.success,
        McpAuditOutcome::StatusRead => theme.info,
        McpAuditOutcome::TransferCancelled
        | McpAuditOutcome::TransferUnconfirmed
        | McpAuditOutcome::EditorNotConfirmed => theme.warn,
        McpAuditOutcome::Unauthorized
        | McpAuditOutcome::Refused
        | McpAuditOutcome::TransferFailed => theme.danger,
    }
}

fn outcome_short(outcome: McpAuditOutcome) -> &'static str {
    match outcome {
        McpAuditOutcome::Unauthorized => "未认证",
        McpAuditOutcome::Refused => "已拒绝",
        McpAuditOutcome::StatusRead => "状态查询",
        McpAuditOutcome::ApprovedRead
        | McpAuditOutcome::ApprovedTransfer
        | McpAuditOutcome::ApprovedServiceMutation
        | McpAuditOutcome::ApprovedRemoteCommand => "已批准",
        McpAuditOutcome::TransferCompleted => "已完成",
        McpAuditOutcome::TransferCancelled => "已取消",
        McpAuditOutcome::TransferUnconfirmed => "待核对",
        McpAuditOutcome::TransferFailed => "未完成",
        McpAuditOutcome::EditorSaved => "已核对",
        McpAuditOutcome::EditorNotConfirmed => "未确认",
    }
}

pub(super) fn summary_label(record: &McpAuditRecord) -> String {
    if record.outcome == McpAuditOutcome::ApprovedServiceMutation
        && record.operation == Some(Operation::ServiceControl)
    {
        match record.parameter_summary.as_deref() {
            Some(crate::mcp::SUDO_CONFIRMED) => return "sudo 已核实".into(),
            Some(crate::mcp::SUDO_UNCONFIRMED) => return "sudo 待核对".into(),
            _ => {}
        }
    }
    record
        .parameter_summary
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(safe_label)
        .unwrap_or_else(|| "—".into())
}

pub(super) fn audit_matches(record: &McpAuditRecord, query: &str, filter: AuditFilter) -> bool {
    if !filter.matches(record.outcome) {
        return false;
    }
    if query.is_empty() {
        return true;
    }
    record.outcome_label().to_ascii_lowercase().contains(query)
        || record.operation.is_some_and(|operation| {
            operation.name().to_ascii_lowercase().contains(query)
                || operation.label().to_ascii_lowercase().contains(query)
        })
        || summary_label(record).to_ascii_lowercase().contains(query)
}

fn format_timestamp_full(timestamp_ms: u64) -> String {
    if timestamp_ms == 0 {
        return "—".into();
    }
    let seconds = timestamp_ms / 1000;
    #[cfg(feature = "sync")]
    {
        if let Ok(seconds) = i64::try_from(seconds)
            && let Some(utc) = chrono::DateTime::from_timestamp(seconds, 0)
        {
            return utc
                .with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string();
        }
        "未知".into()
    }
    #[cfg(not(feature = "sync"))]
    {
        let (y, m, d, h, min, s) = utc_parts(seconds);
        format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}")
    }
}

fn format_timestamp_short(timestamp_ms: u64) -> String {
    if timestamp_ms == 0 {
        return "—".into();
    }
    let seconds = timestamp_ms / 1000;
    #[cfg(feature = "sync")]
    {
        if let Ok(seconds) = i64::try_from(seconds)
            && let Some(utc) = chrono::DateTime::from_timestamp(seconds, 0)
        {
            let local = utc.with_timezone(&chrono::Local);
            let now = chrono::Local::now();
            if local.date_naive() == now.date_naive() {
                return local.format("%H:%M:%S").to_string();
            }
            return local.format("%m-%d %H:%M:%S").to_string();
        }
        "未知".into()
    }
    #[cfg(not(feature = "sync"))]
    {
        let (_, m, d, h, min, s) = utc_parts(seconds);
        format!("{m:02}-{d:02} {h:02}:{min:02}:{s:02}")
    }
}

#[cfg(not(feature = "sync"))]
fn utc_parts(seconds: u64) -> (i64, u64, u64, u64, u64, u64) {
    let days = (seconds / 86_400) as i64;
    let secs_of_day = seconds % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    (y, m, d, hour, minute, second)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_label_formats_sudo_and_sanitizes_text() {
        let confirmed = McpAuditRecord {
            timestamp_ms: 1_700_000_000_000,
            outcome: McpAuditOutcome::ApprovedServiceMutation,
            operation: Some(Operation::ServiceControl),
            parameter_summary: Some(crate::mcp::SUDO_CONFIRMED.into()),
        };
        assert_eq!(summary_label(&confirmed), "sudo 已核实");

        let unconfirmed = McpAuditRecord {
            parameter_summary: Some(crate::mcp::SUDO_UNCONFIRMED.into()),
            ..confirmed.clone()
        };
        assert_eq!(summary_label(&unconfirmed), "sudo 待核对");

        let empty = McpAuditRecord {
            parameter_summary: Some("  ".into()),
            ..confirmed
        };
        assert_eq!(summary_label(&empty), "—");
    }

    #[test]
    fn audit_matches_filters_outcome_and_searches_case_insensitively() {
        let record = McpAuditRecord {
            timestamp_ms: 1_700_000_000_000,
            outcome: McpAuditOutcome::Refused,
            operation: Some(Operation::SftpUpload),
            parameter_summary: Some("target=/tmp/demo.txt".into()),
        };
        assert!(audit_matches(&record, "", AuditFilter::All));
        assert!(audit_matches(&record, "", AuditFilter::Refused));
        assert!(!audit_matches(&record, "", AuditFilter::Approved));
        assert!(audit_matches(&record, "sftp", AuditFilter::Refused));
        assert!(audit_matches(&record, "demo.txt", AuditFilter::All));
    }

    #[test]
    fn format_timestamp_handles_zero_and_nonzero_values() {
        assert_eq!(format_timestamp_full(0), "—");
        assert_eq!(format_timestamp_short(0), "—");
        let full = format_timestamp_full(1_700_000_000_000);
        assert!(full.len() == 19 && full.contains('-') && full.contains(':'));
    }
}
