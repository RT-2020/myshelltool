use gpui_kit::component::{
    Selectable, Sizable, button::ButtonVariants, input::Input, label::Label,
};
use gpui_kit::{
    Context, FontWeight, InteractiveElement, IntoElement, ParentElement, Role,
    StatefulInteractiveElement, Styled, div, px,
};

use super::{Pending, SyncPanel};
use crate::{
    sync::{Change, Review, ReviewDetails, ReviewEntry, ReviewKind, ReviewRow, SideChange},
    theme::{ButtonCursorExt, WorkspaceTheme, pointer_button},
};

const PAGE_ROWS: usize = 12;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Filter {
    #[default]
    All,
    Connections,
    Groups,
    LocalOnly,
    BackupOnly,
    Order,
}

impl Filter {
    const ALL: [(Self, &'static str); 6] = [
        (Self::All, "全部差异"),
        (Self::Connections, "连接"),
        (Self::Groups, "分组"),
        (Self::LocalOnly, "仅本机"),
        (Self::BackupOnly, "仅备份"),
        (Self::Order, "顺序变化"),
    ];

    fn includes(self, row: &ReviewRow) -> bool {
        match self {
            Self::All => true,
            Self::Connections => row.kind == ReviewKind::Connection,
            Self::Groups => row.kind == ReviewKind::Group,
            Self::LocalOnly => row.change == SideChange::LocalOnly,
            Self::BackupOnly => row.change == SideChange::BackupOnly,
            Self::Order => row.moved,
        }
    }
}

pub(super) struct ReviewNavigation {
    filter: Filter,
    query: String,
    page: usize,
    shown: Vec<usize>,
}

impl ReviewNavigation {
    pub fn new(review: &ReviewDetails) -> Self {
        Self {
            filter: Filter::All,
            query: String::new(),
            page: 0,
            shown: (0..review.rows.len()).collect(),
        }
    }

    pub fn query(&mut self, value: &str, review: &ReviewDetails) {
        self.query = value
            .trim()
            .chars()
            .take(100)
            .collect::<String>()
            .to_lowercase();
        self.refresh(review);
    }

    fn refresh(&mut self, review: &ReviewDetails) {
        self.page = 0;
        self.shown = review
            .rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                (self.filter.includes(row)
                    && (self.query.is_empty()
                        || row.local.iter().chain(row.backup.iter()).any(|entry| {
                            entry.name.to_lowercase().contains(&self.query)
                                || entry
                                    .group
                                    .as_ref()
                                    .is_some_and(|group| group.to_lowercase().contains(&self.query))
                        })
                        || row.changes.iter().any(|label| label.contains(&self.query))
                        || (row.moved && "顺序变化".contains(&self.query))
                        || ("空分组".contains(&self.query)
                            && row
                                .local
                                .iter()
                                .chain(row.backup.iter())
                                .any(|entry| entry.empty_group == Some(true)))))
                .then_some(index)
            })
            .collect();
    }

    fn page_count(&self) -> usize {
        self.shown.len().div_ceil(PAGE_ROWS).max(1)
    }

    fn page(&self) -> &[usize] {
        let start = self.page * PAGE_ROWS;
        &self.shown[start..(start + PAGE_ROWS).min(self.shown.len())]
    }
}

pub(super) fn render(
    panel: &SyncPanel,
    pending: &Pending,
    theme: WorkspaceTheme,
    cx: &mut Context<SyncPanel>,
) -> impl IntoElement {
    let review = &pending.review;
    let nav = &pending.navigation;
    let data = &review.details;
    let restoring = matches!(review.action, Change::Pull | Change::ChooseRemote);
    let compare = data.backup.is_some() && review.action != Change::ChangePassword;
    let (commit, impact) = impact(review);
    let local = data.local;
    let baseline = format!(
        "本机 {} 个连接 · {} 个分组 · {} 个空分组",
        local.connections, local.groups, local.empty_groups
    );
    let backup = data.backup.map(|backup| {
        format!(
            "{} {} · {} 个连接 · {} 个分组 · {} 个空分组",
            if review.is_historical() {
                "所选历史版本"
            } else {
                "当前备份版本"
            },
            review
                .backup_version
                .map_or_else(|| "未知".into(), |value| value.to_string()),
            backup.connections,
            backup.groups,
            backup.empty_groups,
        )
    });
    let total = nav.shown.len();
    let page = nav.page();
    let start = if total == 0 {
        0
    } else {
        nav.page * PAGE_ROWS + 1
    };
    let page_text = format!(
        "符合筛选 {} 项，共 {} 项差异 · 显示 {}–{} · 第 {} / {} 页",
        total,
        data.rows.len(),
        start,
        nav.page * PAGE_ROWS + page.len(),
        nav.page + 1,
        nav.page_count()
    );
    div()
        .border_1().border_color(theme.warn).rounded_sm().p(px(8.))
        .flex().flex_col().gap(px(6.))
        .child(div().font_weight(FontWeight::MEDIUM).child("审阅同步变更"))
        .child(Label::new(impact).text_sm().text_color(theme.warn))
        .child(baseline)
        .children(compare.then(|| Label::new(format!("{}。{}", super::relation_text(review.remote_relation),
            if review.local_changed { "本机存在未同步变化。" } else { "本机与上次确认一致。" })).text_sm()))
        .children(backup)
        .children(compare.then(|| Label::new(format!("仅本机 {} 个连接，只有备份 {} 个连接，同一连接内容不同 {} 个。仅本机 {} 个分组，只有备份 {} 个分组。",
            data.local_only, data.backup_only, data.changed_connections, data.local_only_groups, data.backup_only_groups)).text_sm()))
        .children(data.order_only.then(|| Label::new("两侧仅顺序不同，连接和分组内容相同。").text_sm()))
        .children(data.connection_order_changed.then(|| Label::new("共有连接的相对顺序不同。").text_sm()))
        .children(data.group_order_changed.then(|| Label::new("共有显式分组的相对顺序不同。").text_sm()))
        .children((compare && data.rows.is_empty()).then(|| Label::new("未发现连接、分组或顺序差异。仍需核对凭据范围和覆盖方向。").text_sm()))
        .children((review.missing_local_credentials > 0).then(|| Label::new(format!("本机缺少 {} 项关联凭据。", review.missing_local_credentials)).text_sm().text_color(theme.warn)))
        .children((restoring && !review.remote_includes_credentials).then(|| Label::new("该备份不含凭据。仅保留登录身份和路由均一致的本机凭据关联。").text_sm().text_color(theme.warn)))
        .children(review.drops_remote_credentials.then(|| Label::new("本次云端新修订不含凭据。以前的历史修订仍可能含有凭据。").text_sm().text_color(theme.warn)))
        .children((restoring && review.credential_writes > 0).then(|| Label::new(format!("本机将新增或替换 {} 项凭据。", review.credential_writes)).text_sm().text_color(theme.warn)))
        .children(restoring.then(|| {
            Label::new(if review.retains_auto_sync_on_restore {
                "沿用当前备份的本机免密设置。如果本次输入主密码，将尝试更新由当前 Windows 用户保护的本机密钥。自动推送需单独授权。"
            } else {
                "本次恢复后本机免密关闭。可在同步面板另行启用。本机免密和自动推送分别授权。"
            }).text_sm()
        }))
        .children((!data.rows.is_empty()).then(|| div().flex().flex_col().gap(px(5.))
            .child(Input::new(&panel.review_filter).small().aria_label("筛选同步差异"))
            .child(button_row().children(Filter::ALL.into_iter().enumerate().map(|(index, (filter, name))| {
                pointer_button(("sync-review-filter", index)).label(name).small().outline().selected(nav.filter == filter)
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        if let Some(pending) = &mut panel.pending {
                            pending.navigation.filter = filter;
                            pending.navigation.refresh(&pending.review.details);
                            cx.notify();
                        }
                    }))
            })))
            .child(div().id("sync-review-page-status").role(Role::Status).aria_label(page_text.clone()).child(page_text))
            .children(page.is_empty().then(|| Label::new("没有符合筛选条件的差异。").text_sm()))
            .child(div().id("sync-reviewed-differences").max_h(px(162.)).overflow_y_scroll().flex().flex_col().gap(px(4.))
                .children(page.iter().map(|index| {
                    let description = describe(&data.rows[*index], *index + 1);
                    div().id(("sync-reviewed-row", *index)).role(Role::ListItem)
                        .aria_label(description.clone()).child(Label::new(description).text_sm())
                })))
            .child(button_row()
                .child(pointer_button("sync-review-previous").label("上一页差异").small().outline().disabled_with_cursor(nav.page == 0)
                    .on_click(cx.listener(|panel, _, _, cx| panel.review_turn(false, cx))))
                .child(pointer_button("sync-review-next").label("下一页差异").small().outline().disabled_with_cursor(nav.page + 1 >= nav.page_count())
                    .on_click(cx.listener(|panel, _, _, cx| panel.review_turn(true, cx)))))))
        .child(button_row()
            .children(pending.generated.is_some().then(|| pointer_button("sync-review-copy-recovery")
                .small().ghost().label("复制已生成的密码")
                .on_click(cx.listener(|panel, _, _, cx| panel.copy_generated_recovery(cx)))))
            .child(pointer_button("sync-review-cancel").small().outline().label("取消").on_click(cx.listener(|panel, _, _, cx| {
                panel.pending = None;
                cx.notify();
            })))
            .child(pointer_button("sync-review-commit").small().danger().label(commit).disabled_with_cursor(panel.busy || panel.service.is_err())
                .on_click(cx.listener(|panel, _, window, cx| panel.apply(window, cx)))))
}

impl SyncPanel {
    fn review_turn(&mut self, next: bool, cx: &mut Context<Self>) {
        if let Some(pending) = &mut self.pending {
            let cursor = &mut pending.navigation;
            cursor.page = if next {
                (cursor.page + 1).min(cursor.page_count() - 1)
            } else {
                cursor.page.saturating_sub(1)
            };
            cx.notify();
        }
    }
}

fn button_row() -> gpui_kit::Div {
    div().flex().flex_wrap().items_center().gap(px(6.))
}

fn describe(row: &ReviewRow, number: usize) -> String {
    let kind = match row.kind {
        ReviewKind::Connection => "连接",
        ReviewKind::Group => "分组",
    };
    let change = match row.change {
        SideChange::LocalOnly => "仅本机",
        SideChange::BackupOnly => "仅备份",
        SideChange::Both => "两侧均有",
    };
    let entry = |side: &str, item: Option<&ReviewEntry>| match item {
        None => format!("{side}无"),
        Some(item) => {
            let group = match (item.group.as_deref(), item.empty_group) {
                (Some(group), _) => format!(" · 分组 {group}"),
                (_, Some(true)) => " · 空分组".into(),
                _ => String::new(),
            };
            format!("{side}第 {} 项 「{}」{group}", item.position, item.name)
        }
    };
    let detail = row
        .changes
        .iter()
        .copied()
        .chain(row.moved.then_some("相对顺序"))
        .collect::<Vec<_>>()
        .join("、");
    format!(
        "{kind}差异 {number} · {change} · {} · {}{}",
        entry("本机", row.local.as_ref()),
        entry("备份", row.backup.as_ref()),
        if detail.is_empty() {
            String::new()
        } else {
            format!(" · 变化项 {detail}")
        }
    )
}

fn impact(review: &Review) -> (&'static str, String) {
    let details = &review.details;
    match review.action {
        Change::Pull | Change::ChooseRemote if review.is_historical() => (
            "确认恢复所选历史版本",
            format!(
                "用所选历史版本覆盖本机资产。本机独有的 {} 个连接和 {} 个分组会从本机清单移除。云端当前版本保持不变，之后推送须重新核对云端。",
                details.local_only, details.local_only_groups
            ),
        ),
        Change::Pull | Change::ChooseRemote => (
            "确认恢复本机",
            format!(
                "用当前备份覆盖本机资产。本机独有的 {} 个连接和 {} 个分组会从本机清单移除。云端备份保持不变。",
                details.local_only, details.local_only_groups
            ),
        ),
        Change::Push | Change::ChooseLocal => (
            "确认写入云端",
            format!(
                "用本机资产替换云端当前备份。备份独有的 {} 个连接和 {} 个分组会从新修订移除。此前的云端历史不会因此删除，本机清单保持不变。",
                details.backup_only, details.backup_only_groups
            ),
        ),
        Change::ChangePassword => (
            "确认更换备份主密码",
            "重新加密当前云端备份并生成新修订。本机资产不会写入云端，本机清单和历史修订保持不变。"
                .into(),
        ),
        Change::Create => (
            "确认创建私有备份",
            "根据当前本机资产创建新的私有备份。现有云端备份与本机资产均不会被覆盖。".into(),
        ),
    }
}
