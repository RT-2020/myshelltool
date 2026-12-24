use std::{cmp::Ordering, collections::BTreeSet};

use gpui_kit::{
    App, AppContext, Context, Div, Entity, Focusable, FontWeight, InteractiveElement, IntoElement,
    Modifiers, ParentElement, Role, StatefulInteractiveElement, Styled, Subscription, Window,
    assets::IconName,
    component::{
        Icon, Sizable,
        button::ButtonVariants,
        input::{Input, InputEvent, InputState},
    },
    div, px,
};

use super::FilePanel;
use crate::{
    files::{EntryKind, FileEntry},
    theme::{WorkspaceTheme, pointer_button},
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum SortField {
    #[default]
    Name,
    Type,
    Size,
    Modified,
}

#[derive(Default)]
struct Sort {
    field: SortField,
    descending: bool,
}

pub(super) struct ListingView {
    filter: Entity<InputState>,
    sort: Sort,
    pub anchor: Option<String>,
    _events: Subscription,
}

impl ListingView {
    pub fn new(local: bool, window: &mut Window, cx: &mut Context<FilePanel>) -> Self {
        let label = if local {
            "筛选本机文件名"
        } else {
            "筛选远端文件名"
        };
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(label));
        let events = cx.subscribe(&filter, move |panel, _, event, cx| {
            if !matches!(event, InputEvent::Change) {
                return;
            }
            // A newly hidden row must not remain a filesystem target.
            if local {
                panel.local.selected.clear();
                panel.local.view.anchor = None;
            } else {
                panel.selected.clear();
                panel.remote_view.anchor = None;
            }
            cx.notify();
        });
        Self {
            filter,
            sort: Sort::default(),
            anchor: None,
            _events: events,
        }
    }

    pub fn filter_input(&self, local: bool) -> Input {
        Input::new(&self.filter).xsmall().aria_label(if local {
            "筛选本机文件名"
        } else {
            "筛选远端文件名"
        })
    }

    pub fn has_filter(&self, cx: &App) -> bool {
        !self.filter.read(cx).value().trim().is_empty()
    }

    pub fn focus_filter(&self, window: &mut Window, cx: &mut App) {
        self.filter.focus_handle(cx).focus(window, cx);
    }

    pub fn controls(&self, local: bool, cx: &mut Context<FilePanel>) -> Div {
        let id = if local {
            "select-visible-local"
        } else {
            "select-visible-remote"
        };
        let theme = WorkspaceTheme::read(cx);
        let input_width = if local { px(120.) } else { px(136.) };
        div()
            .gap(px(4.))
            .flex()
            .items_center()
            .flex_shrink_0()
            .child(
                div()
                    .w(input_width)
                    .min_w(px(84.))
                    .h(px(20.))
                    .flex()
                    .items_center()
                    .child(self.filter_input(local)),
            )
            .child(
                pointer_button(id)
                    .size(px(22.))
                    .compact()
                    .rounded(px(4.))
                    .custom(
                        theme
                            .button_style(cx)
                            .foreground(theme.muted)
                            .hover_foreground(theme.text),
                    )
                    .icon(Icon::new(IconName::ListChecks).size(px(14.)))
                    .accessibility_label("全选可见")
                    .tooltip("全选可见")
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        if local {
                            if panel.local.request.is_some() {
                                return;
                            }
                            let Some(listing) = &panel.local.listing else {
                                return;
                            };
                            panel.local.selected = panel
                                .local
                                .view
                                .visible(&listing.entries, cx)
                                .into_iter()
                                .map(|index| listing.entries[index].path.clone())
                                .collect();
                            panel.local.view.anchor = None;
                        } else {
                            if panel.directory_task.is_some() {
                                return;
                            }
                            let Some(listing) = &panel.listing else {
                                return;
                            };
                            panel.selected = panel
                                .remote_view
                                .visible(&listing.entries, cx)
                                .into_iter()
                                .map(|index| listing.entries[index].path.clone())
                                .collect();
                            panel.remote_view.anchor = None;
                        }
                        cx.notify();
                    })),
            )
    }

    pub fn visible(&self, entries: &[FileEntry], cx: &App) -> Vec<usize> {
        visible(entries, &self.filter.read(cx).value(), &self.sort)
    }

    pub fn sort_header_cell(
        &self,
        local: bool,
        field: SortField,
        label: &'static str,
        centered: bool,
        theme: WorkspaceTheme,
        cx: &mut Context<FilePanel>,
    ) -> impl IntoElement + use<> {
        let active = self.sort.field == field;
        let aria_label = if !active {
            label.to_owned()
        } else if self.sort.descending {
            format!("{label} ↓")
        } else {
            format!("{label} ↑")
        };
        let id = if local {
            "sort-local-files"
        } else {
            "sort-remote-files"
        };
        let mut cell = div()
            .id((id, field as usize))
            .role(Role::Button)
            .aria_label(aria_label)
            .h_full()
            .flex()
            .items_center()
            .gap(px(4.))
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if active { theme.accent } else { theme.muted })
            .hover(move |style| style.text_color(if active { theme.accent } else { theme.text }))
            .cursor_pointer()
            .on_click(cx.listener(move |panel, _, _, cx| {
                let (view, scroll) = if local {
                    (&mut panel.local.view, &mut panel.local.scroll)
                } else {
                    (&mut panel.remote_view, &mut panel.directory_scroll)
                };
                view.sort.descending = if view.sort.field == field {
                    !view.sort.descending
                } else {
                    field == SortField::Modified
                };
                view.sort.field = field;
                view.anchor = None;
                *scroll = gpui_kit::UniformListScrollHandle::new();
                cx.notify();
            }))
            .child(label);
        if centered {
            cell = cell.justify_center();
        }
        if active {
            let icon = if self.sort.descending {
                IconName::ChevronDown
            } else {
                IconName::ChevronUp
            };
            cell = cell.child(Icon::new(icon).size(px(12.)).text_color(theme.accent));
        }
        cell
    }
}

fn visible(entries: &[FileEntry], query: &str, sort: &Sort) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    let mut rows = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            (query.is_empty() || entry.name.to_lowercase().contains(&query)).then_some(index)
        })
        .collect::<Vec<_>>();
    rows.sort_by(|&a, &b| {
        let (a, b) = (&entries[a], &entries[b]);
        let folder = (a.kind != EntryKind::Directory).cmp(&(b.kind != EntryKind::Directory));
        if folder != Ordering::Equal {
            return folder;
        }
        if sort.field == SortField::Modified {
            let unknown = a.modified.is_none().cmp(&b.modified.is_none());
            if unknown != Ordering::Equal {
                return unknown;
            }
        }
        let ordering = match sort.field {
            SortField::Name => a.name.cmp(&b.name),
            SortField::Type => a.kind.cmp(&b.kind),
            SortField::Size => a.size.cmp(&b.size),
            SortField::Modified => a.modified.cmp(&b.modified),
        };
        (if sort.descending {
            ordering.reverse()
        } else {
            ordering
        })
        .then_with(|| a.name.cmp(&b.name))
        .then_with(|| a.path.cmp(&b.path))
    });
    rows
}

pub(super) fn select(
    selected: &mut BTreeSet<String>,
    anchor: &mut Option<String>,
    ordered: &[&str],
    path: &str,
    modifiers: Modifiers,
) {
    if !ordered.contains(&path) {
        return;
    }
    if modifiers.shift
        && let Some((start, end)) = anchor.as_deref().and_then(|anchor| {
            ordered
                .iter()
                .position(|candidate| *candidate == anchor)
                .zip(ordered.iter().position(|candidate| *candidate == path))
        })
    {
        if !modifiers.control {
            selected.clear();
        }
        selected.extend(
            ordered[start.min(end)..=start.max(end)]
                .iter()
                .map(|path| (*path).to_owned()),
        );
        return;
    }
    if modifiers.control {
        if !selected.remove(path) {
            selected.insert(path.to_owned());
        }
    } else {
        selected.clear();
        selected.insert(path.to_owned());
    }
    *anchor = Some(path.to_owned());
}

pub(super) const PANE_PAD_X: f32 = 8.;
pub(super) const ICON_COL_WIDTH: f32 = 16.;
pub(super) const PERM_COL_WIDTH: f32 = 84.;
pub(super) const SIZE_COL_WIDTH: f32 = 68.;
pub(super) const TYPE_COL_WIDTH: f32 = 52.;
pub(super) const TIME_COL_WIDTH: f32 = 136.;

pub(super) fn header(
    view: &ListingView,
    local: bool,
    show_full: bool,
    theme: WorkspaceTheme,
    cx: &mut Context<FilePanel>,
) -> Div {
    let mut row = div()
        .h(px(24.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .px(px(PANE_PAD_X))
        .gap(px(8.))
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.muted)
        .bg(theme.panel)
        .border_b_1()
        .border_color(theme.border)
        .child(div().w(px(ICON_COL_WIDTH)).flex_shrink_0())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(view.sort_header_cell(local, SortField::Name, "名称", false, theme, cx)),
        );
    if show_full && !local {
        row = row.child(
            div()
                .w(px(PERM_COL_WIDTH))
                .flex_shrink_0()
                .flex()
                .justify_center()
                .child("权限"),
        );
    }
    row = row
        .child(
            div()
                .w(px(SIZE_COL_WIDTH))
                .flex_shrink_0()
                .h_full()
                .child(view.sort_header_cell(local, SortField::Size, "大小", true, theme, cx)),
        )
        .child(
            div()
                .w(px(TYPE_COL_WIDTH))
                .flex_shrink_0()
                .h_full()
                .child(view.sort_header_cell(local, SortField::Type, "类型", true, theme, cx)),
        );
    if show_full {
        row =
            row.child(div().w(px(TIME_COL_WIDTH)).flex_shrink_0().h_full().child(
                view.sort_header_cell(local, SortField::Modified, "修改时间", true, theme, cx),
            ));
    }
    row
}

pub(super) fn infer_entry_type(entry: &FileEntry) -> String {
    match entry.kind {
        EntryKind::Directory => return "DIR".into(),
        EntryKind::Symlink => return "LNK".into(),
        EntryKind::Other => return "OTHER".into(),
        EntryKind::File => {}
    }
    let Some(dot) = entry.name.rfind('.') else {
        return "FILE".into();
    };
    if dot == 0 || dot + 1 >= entry.name.len() {
        return "FILE".into();
    }
    let ext = entry.name[dot + 1..].to_ascii_uppercase();
    ext.chars().take(5).collect()
}

pub(super) fn format_entry_permissions(entry: &FileEntry) -> String {
    let Some(mode) = entry.permissions else {
        return "—".into();
    };
    let type_char = match entry.kind {
        EntryKind::Directory => 'd',
        EntryKind::Symlink => 'l',
        EntryKind::File | EntryKind::Other => '-',
    };
    let class = |value, bit, ordinary, special, with, without| {
        if mode & bit != 0 {
            if mode & value != 0 { with } else { without }
        } else if mode & value != 0 {
            ordinary
        } else {
            special
        }
    };
    let flag = |bit, letter| if mode & bit != 0 { letter } else { '-' };
    [
        type_char,
        flag(0o400, 'r'),
        flag(0o200, 'w'),
        class(0o100, 0o4000, 'x', '-', 's', 'S'),
        flag(0o040, 'r'),
        flag(0o020, 'w'),
        class(0o010, 0o2000, 'x', '-', 's', 'S'),
        flag(0o004, 'r'),
        flag(0o002, 'w'),
        class(0o001, 0o1000, 'x', '-', 't', 'T'),
    ]
    .iter()
    .collect()
}

pub(super) fn modified_label(time: Option<u64>) -> String {
    let Some(time) = time else {
        return "—".into();
    };
    #[cfg(feature = "sync")]
    {
        if let Ok(seconds) = i64::try_from(time)
            && let Some(utc) = chrono::DateTime::from_timestamp(seconds, 0)
        {
            return utc
                .with_timezone(&chrono::Local)
                .format("%Y/%m/%d %H:%M")
                .to_string();
        }
        "未知".into()
    }
    #[cfg(not(feature = "sync"))]
    {
        let days = (time / 86_400) as i64;
        let secs_of_day = time % 86_400;
        let hour = secs_of_day / 3_600;
        let minute = (secs_of_day % 3_600) / 60;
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
        format!("{y:04}/{m:02}/{d:02} {hour:02}:{minute:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, kind: EntryKind, size: u64, modified: Option<u64>) -> FileEntry {
        FileEntry {
            name: name.into(),
            path: name.into(),
            kind,
            size,
            size_reported: true,
            modified,
            permissions: None,
        }
    }

    #[test]
    fn sorting_retains_directories_and_unknown_times_without_touching_canonical_paths() {
        let entries = [
            entry("dir", EntryKind::Directory, 10, None),
            entry("示例 A", EntryKind::File, 4, None),
            entry("示例 b", EntryKind::File, 9, Some(2)),
            entry("misc", EntryKind::Symlink, 3, Some(1)),
        ];
        assert_eq!(visible(&entries, "示例 B", &Sort::default()), [2]);
        assert_eq!(
            visible(
                &entries,
                "",
                &Sort {
                    field: SortField::Modified,
                    descending: true
                }
            ),
            [0, 2, 3, 1]
        );
        assert_eq!(
            visible(
                &entries,
                "示例",
                &Sort {
                    field: SortField::Size,
                    descending: false
                }
            ),
            [1, 2]
        );
    }

    #[test]
    fn shift_range_uses_visible_order_and_never_includes_filtered_rows() {
        let mut set = BTreeSet::new();
        let mut anchor = None;
        let rows = ["first", "third", "second"];
        select(&mut set, &mut anchor, &rows, "third", Modifiers::default());
        select(
            &mut set,
            &mut anchor,
            &rows,
            "second",
            Modifiers {
                shift: true,
                ..Default::default()
            },
        );
        assert_eq!(set.into_iter().collect::<Vec<_>>(), ["second", "third"]);
    }
}
