use std::{
    cmp::Ordering,
    collections::BTreeSet,
    time::{SystemTime, UNIX_EPOCH},
};

use gpui_kit::{
    App, AppContext, Context, Div, Entity, Modifiers, ParentElement, Styled, Subscription, Window,
    component::{
        Sizable,
        button::{Button, ButtonVariants},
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
        Input::new(&self.filter).small().aria_label(if local {
            "筛选本机文件名"
        } else {
            "筛选远端文件名"
        })
    }

    pub fn controls(&self, local: bool, cx: &mut Context<FilePanel>) -> Div {
        let id = if local {
            "select-visible-local"
        } else {
            "select-visible-remote"
        };
        div()
            .px(px(6.))
            .gap(px(4.))
            .flex()
            .items_center()
            .flex_shrink_0()
            .child(div().flex_1().min_w_0().child(self.filter_input(local)))
            .child(
                pointer_button(id)
                    .small()
                    .ghost()
                    .label("全选可见")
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

    pub fn sort_button(
        &self,
        local: bool,
        field: SortField,
        label: &'static str,
        cx: &mut Context<FilePanel>,
    ) -> Button {
        let tail = if self.sort.field != field {
            ""
        } else if self.sort.descending {
            " ↓"
        } else {
            " ↑"
        };
        let id = if local {
            "sort-local-files"
        } else {
            "sort-remote-files"
        };
        pointer_button((id, field as usize))
            .small()
            .ghost()
            .label(format!("{label}{tail}"))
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

pub(super) fn header(
    view: &ListingView,
    local: bool,
    theme: WorkspaceTheme,
    cx: &mut Context<FilePanel>,
) -> Div {
    div()
        .h(px(24.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .px(px(10.))
        .gap(px(5.))
        .text_size(px(11.))
        .text_color(theme.muted)
        .bg(theme.panel_alt)
        .border_b_1()
        .border_color(theme.border_soft)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(view.sort_button(local, SortField::Name, "名称", cx)),
        )
        .child(
            div()
                .w(px(46.))
                .child(view.sort_button(local, SortField::Type, "类型", cx)),
        )
        .children((!local).then(|| div().w(px(76.)).child("权限")))
        .child(
            div()
                .w(px(63.))
                .child(view.sort_button(local, SortField::Size, "大小", cx)),
        )
        .child(
            div()
                .w(px(76.))
                .child(view.sort_button(local, SortField::Modified, "修改时间", cx)),
        )
}

pub(super) fn modified_label(time: Option<u64>) -> String {
    let Some(time) = time else {
        return "—".into();
    };
    let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return "未知".into();
    };
    let Some(age) = now.as_secs().checked_sub(time) else {
        return "未来".into();
    };
    match age {
        0..60 => "刚刚".into(),
        60..3600 => format!("{} 分钟前", age / 60),
        3600..86400 => format!("{} 小时前", age / 3600),
        _ => format!("{} 天前", age / 86400),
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
