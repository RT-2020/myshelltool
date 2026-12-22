use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Selectable, Sizable,
    button::{Button, ButtonVariants},
    input::Input,
    menu::ContextMenuExt,
};
use gpui_kit::{
    AnyElement, App, AppContext, ClickEvent, Context, Div, ElementId, InteractiveElement,
    IntoElement, KeyboardButton, MouseButton, ParentElement, Render, Role, Stateful,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px, uniform_list,
};

use crate::{
    files::{EntryKind, FileEntry},
    theme::{ButtonCursorExt, MONO_FONT, WorkspaceTheme, pointer_button},
};

use super::{
    FilePanel,
    listing::{header, modified_label, select},
    navigation::remote_crumbs,
    remote_parent,
    transfers::{LocalUploadDrag, QueueFilter, RemoteDownloadDrag, Transfer, TransferState},
};

pub(super) fn toolbar_button(id: impl Into<ElementId>, theme: WorkspaceTheme, cx: &App) -> Button {
    pointer_button(id).small().custom(theme.button_style(cx))
}

impl Render for FilePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let connected = self.client.is_some();
        let can_download = !self.selected.is_empty()
            && self.listing.as_ref().is_some_and(|listing| {
                listing
                    .entries
                    .iter()
                    .filter(|entry| self.selected.contains(&entry.path))
                    .all(|entry| matches!(entry.kind, EntryKind::File | EntryKind::Directory))
            });
        let mut selected_files = self.selected.len();
        if self.listing.as_ref().is_some_and(|listing| {
            listing
                .entries
                .iter()
                .any(|entry| self.selected.contains(&entry.path) && entry.kind != EntryKind::File)
        }) {
            selected_files = 0;
        }
        let can_transfer = connected
            && self.listing.is_some()
            && self.picker.is_none()
            && self.directory_task.is_none();
        let count = self
            .transfers
            .iter()
            .filter(|transfer| transfer.state.active())
            .count();
        let queue_label = if count == 0 {
            "传输队列".to_owned()
        } else {
            format!("传输队列 ({count})")
        };

        div()
            .id("file-panel")
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(theme.panel)
            .text_color(theme.text)
            .border_t_1()
            .border_color(theme.border)
            .child(
                div()
                    .id("remote-file-toolbar")
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(4.))
                    .px(px(8.))
                    .py(px(2.))
                    .min_h(px(34.))
                    .flex_shrink_0()
                    .bg(theme.chrome)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme.accent)
                            .mr(px(4.))
                            .child("远程"),
                    )
                    .child(
                        toolbar_button("toggle-local-pane", theme, cx)
                            .label(if self.local.open {
                                "仅远程"
                            } else {
                                "双栏"
                            })
                            .on_click(cx.listener(|panel, _, _, cx| {
                                panel.local.open = !panel.local.open;
                                cx.notify();
                            })),
                    )
                    .child(
                        toolbar_button("terminal-follow-directory", theme, cx)
                            .label(if self.terminal_follow.enabled {
                                "跟随终端"
                            } else {
                                "已关闭跟随"
                            })
                            .tooltip("跟随同一 SSH 会话上报并经 SFTP 核实的目录")
                            .disabled_with_cursor(!connected)
                            .on_click(cx.listener(|panel, _, _, cx| {
                                panel.terminal_follow.toggle();
                                if !panel.terminal_follow.enabled {
                                    panel.pause_terminal_follow(cx);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        toolbar_button("remote-home", theme, cx)
                            .label("主目录")
                            .disabled_with_cursor(!connected)
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.load_directory(None, window, cx)
                            })),
                    )
                    .child(
                        toolbar_button("remote-up", theme, cx)
                            .label("上一级")
                            .disabled_with_cursor(
                                self.current_path().and_then(remote_parent).is_none(),
                            )
                            .on_click(cx.listener(|panel, _, window, cx| panel.go_up(window, cx))),
                    )
                    .child(
                        div().flex_1().min_w(px(120.)).child(
                            Input::new(&self.directory_input)
                                .small()
                                .disabled(!connected),
                        ),
                    )
                    .child(
                        toolbar_button("remote-go", theme, cx)
                            .label("转到")
                            .disabled_with_cursor(!connected)
                            .on_click(
                                cx.listener(|panel, _, window, cx| panel.go_to_input(window, cx)),
                            ),
                    )
                    .child(
                        toolbar_button("remote-refresh", theme, cx)
                            .label("刷新")
                            .disabled_with_cursor(!connected)
                            .on_click(
                                cx.listener(|panel, _, window, cx| panel.refresh(window, cx)),
                            ),
                    )
                    .child(
                        toolbar_button("remote-upload", theme, cx)
                            .label("上传")
                            .tooltip("也可把文件或文件夹拖入工作台")
                            .disabled_with_cursor(!can_transfer)
                            .on_click(
                                cx.listener(|panel, _, window, cx| panel.choose_upload(window, cx)),
                            ),
                    )
                    .child(
                        toolbar_button("remote-mkdir", theme, cx)
                            .label("新建目录")
                            .disabled_with_cursor(!can_transfer)
                            .on_click(
                                cx.listener(|panel, _, window, cx| panel.new_directory(window, cx)),
                            ),
                    )
                    .child(
                        toolbar_button("remote-download", theme, cx)
                            .label("下载")
                            .disabled_with_cursor(
                                !can_transfer
                                    || !can_download
                                    || self.local.open && self.local.request.is_some(),
                            )
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.choose_download(window, cx)
                            })),
                    )
                    .child(
                        toolbar_button("remote-edit", theme, cx)
                            .label("编辑")
                            .disabled_with_cursor(!can_transfer || selected_files != 1)
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.edit_remote_selected(window, cx)
                            })),
                    )
                    .child(
                        toolbar_button("remote-copy-path", theme, cx)
                            .label("复制路径")
                            .disabled_with_cursor(
                                self.listing.is_none()
                                    || self.selected.len() > 1
                                    || self.directory_task.is_some(),
                            )
                            .on_click(cx.listener(|panel, _, _, cx| panel.copy_remote_path(cx))),
                    )
                    .children(self.listing.as_ref().and_then(|listing| {
                        (self.selected.len() == 1
                            && listing.entries.iter().any(|entry| {
                                entry.kind == EntryKind::Symlink
                                    && self.selected.contains(&entry.path)
                            }))
                        .then(|| {
                            toolbar_button("remote-link-target", theme, cx)
                                .label("链接目标")
                                .disabled_with_cursor(
                                    self.link_probe.is_some() || self.directory_task.is_some(),
                                )
                                .on_click(cx.listener(|panel, _, window, cx| {
                                    panel.inspect_selected_link(window, cx)
                                }))
                        })
                    }))
                    .child(
                        toolbar_button("remote-preview", theme, cx)
                            .label("预览")
                            .disabled_with_cursor(!can_transfer || selected_files != 1)
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.preview_selected(window, cx)
                            })),
                    )
                    .child(
                        toolbar_button("remote-rename", theme, cx)
                            .label("重命名")
                            .disabled_with_cursor(!self.can_mutate(false))
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.request_rename(false, window, cx)
                            })),
                    )
                    .child(
                        toolbar_button("remote-recycle", theme, cx)
                            .label("回收")
                            .disabled_with_cursor(!self.can_mutate(false))
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.request_recycle(false, window, cx)
                            })),
                    )
                    .children(self.can_restore(false).then(|| {
                        toolbar_button("remote-restore", theme, cx)
                            .label("还原回收项")
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.restore_recycled(false, window, cx)
                            }))
                    }))
                    .child(
                        toolbar_button("file-transfer-queue", theme, cx)
                            .label(queue_label)
                            .on_click(cx.listener(|panel, _, _, cx| {
                                panel.queue_visible = !panel.queue_visible;
                                cx.notify();
                            })),
                    ),
            )
            .children(self.directory_error.as_ref().map(|error| {
                div()
                    .px(px(8.))
                    .py(px(4.))
                    .text_size(px(12.))
                    .text_color(theme.danger)
                    .child(error.clone())
            }))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .children(self.local.open.then(|| {
                        div()
                            .id("local-internal-file-drop")
                            .w(gpui_kit::relative(0.5))
                            .flex_shrink_0()
                            .min_h_0()
                            .min_w_0()
                            .border_r_1()
                            .border_color(theme.border)
                            .child(self.local_view(theme, cx))
                            .drag_over::<RemoteDownloadDrag>(move |style, _, _, _| {
                                style.bg(theme.accent_soft)
                            })
                            .on_drop(cx.listener(|panel, drag: &RemoteDownloadDrag, window, cx| {
                                panel.drop_remote_download(drag, window, cx)
                            }))
                    }))
                    .child(
                        div()
                            .id("remote-internal-file-drop")
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .child(self.remote_breadcrumbs(theme, cx))
                            .child(self.directory_view(theme, cx))
                            .drag_over::<LocalUploadDrag>(move |style, _, _, _| {
                                style.bg(theme.accent_soft)
                            })
                            .on_drop(cx.listener(|panel, drag: &LocalUploadDrag, window, cx| {
                                panel.drop_local_upload(drag, window, cx);
                            })),
                    ),
            )
            .when(self.queue_visible, |element| {
                element.child(self.queue_view(theme, cx))
            })
    }
}

impl FilePanel {
    fn remote_breadcrumbs(&self, theme: WorkspaceTheme, cx: &mut Context<Self>) -> AnyElement {
        let crumbs = self.current_path().map(remote_crumbs).unwrap_or_default();
        let disabled = self.directory_task.is_some();
        div()
            .id("remote-directory-crumbs")
            .w_full()
            .overflow_x_scroll()
            .flex()
            .items_center()
            .gap(px(4.))
            .px(px(8.))
            .flex_shrink_0()
            .children(crumbs.into_iter().enumerate().map(|(index, (name, path))| {
                div()
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .children((index != 0).then(|| div().text_color(theme.muted).child("›")))
                    .child(
                        pointer_button(("remote-crumb", index))
                            .small()
                            .ghost()
                            .label(name)
                            .disabled_with_cursor(disabled)
                            .on_click(cx.listener(move |panel, _, window, cx| {
                                panel.load_directory(Some(path.clone()), window, cx);
                            })),
                    )
            }))
            .into_any_element()
    }

    fn directory_view(&self, theme: WorkspaceTheme, cx: &mut Context<Self>) -> AnyElement {
        let idle = |text| {
            div()
                .size_full()
                .min_h_0()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme.muted)
                .text_size(px(12.))
                .child(text)
                .into_any_element()
        };
        let Some(listing) = &self.listing else {
            return idle(if self.client.is_none() {
                "连接 SSH 后浏览远程文件"
            } else if self.directory_task.is_some() {
                "正在读取远程目录…"
            } else {
                "远程目录暂不可用"
            });
        };
        let visible = std::rc::Rc::new(self.remote_view.visible(&listing.entries, cx));
        let count = visible.len();
        let status = if self.directory_task.is_some() {
            "正在读取远程目录…".to_owned()
        } else if self.selected.is_empty() {
            format!("{count} / {} 项", listing.entries.len())
        } else {
            format!("已选 {} 项", self.selected.len())
        };
        div()
            .min_h_0()
            .flex_1()
            .flex()
            .flex_col()
            .child(self.remote_view.controls(false, cx))
            .child(header(&self.remote_view, false, theme, cx))
            .children((count == 0).then(|| {
                idle(if self.directory_task.is_some() {
                    "正在读取远程目录…"
                } else if listing.entries.is_empty() {
                    "此目录为空"
                } else {
                    "没有匹配的远端文件"
                })
            }))
            .child(
                div()
                    .id("remote-file-list-focus")
                    .track_focus(&self.remote_list_focus)
                    .tab_index(0)
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|panel, _, window, cx| {
                            panel.remote_list_focus.focus(window, cx);
                        }),
                    )
                    .on_key_down(cx.listener(FilePanel::remote_list_key_down))
                    .child(
                        uniform_list(
                            "remote-file-list",
                            count,
                            cx.processor(move |panel, range: Range<usize>, _, cx| {
                                let theme = WorkspaceTheme::read(cx);
                                range
                                    .filter_map(|index| {
                                        let entry = panel
                                            .listing
                                            .as_ref()?
                                            .entries
                                            .get(*visible.get(index)?)?;
                                        let path = entry.path.clone();
                                        let target =
                                            super::menu::RowTarget::capture(panel, false, entry);
                                        let owner = cx.weak_entity();
                                        let drag = panel.remote_download_drag(&path, cx);
                                        let row = file_row(
                                            "remote-file-entry",
                                            index,
                                            entry,
                                            panel.selected.contains(&entry.path),
                                            theme,
                                        )
                                        .on_click(cx.listener(move |panel, event, window, cx| {
                                            panel.select_entry(&path, event, window, cx)
                                        }));
                                        let row = if let Some(drag) = drag {
                                            row.on_drag(drag, |drag, _, _, cx| {
                                                let count = drag.entries.len();
                                                cx.new(|_| {
                                                    super::transfers::RemoteDownloadDragPreview(
                                                        count,
                                                    )
                                                })
                                            })
                                        } else {
                                            row
                                        };
                                        Some(row.context_menu(move |menu, _, _| {
                                            FilePanel::row_menu(menu, &target, owner.clone())
                                        }))
                                    })
                                    .collect()
                            }),
                        )
                        .track_scroll(&self.directory_scroll)
                        .flex_1()
                        .min_h_0(),
                    ),
            )
            .child(
                div()
                    .id("remote-directory-status")
                    .role(Role::Status)
                    .aria_label(status.clone())
                    .flex_shrink_0()
                    .h(px(22.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(px(11.))
                    .text_color(theme.muted)
                    .border_t_1()
                    .border_color(theme.border_soft)
                    .child(status),
            )
            .into_any_element()
    }

    fn queue_view(&self, theme: WorkspaceTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let visible = self.queue_filter.count(&self.transfers);
        div()
            .id("transfer-queue")
            .h(px(140.))
            .max_h(gpui_kit::relative(0.36))
            .min_h_0()
            .flex_shrink_0()
            .overflow_hidden()
            .bg(theme.panel)
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(theme.border)
            .child(
                div()
                    .min_h(px(27.))
                    .px(px(8.))
                    .gap(px(6.))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .flex_shrink_0()
                    .bg(theme.chrome)
                    .child(
                        div()
                            .flex_1()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child("传输队列"),
                    )
                    .child(
                        pointer_button("cancel-file-transfer-batches")
                            .small()
                            .ghost()
                            .label("取消全部传输")
                            .disabled_with_cursor(
                                !self.transfers.iter().any(|item| item.state.active()),
                            )
                            .on_click(
                                cx.listener(|panel, _, _, cx| panel.cancel_active_batches(cx)),
                            ),
                    )
                    .child(
                        pointer_button("clear-finished-transfers")
                            .small()
                            .ghost()
                            .label("清理已结束")
                            .disabled_with_cursor(
                                self.transfers
                                    .iter()
                                    .all(|transfer| !transfer.state.settled())
                                    && self.queue_error.is_none(),
                            )
                            .on_click(cx.listener(|panel, _, _, cx| panel.clear_finished(cx))),
                    )
                    .child(
                        pointer_button("close-file-transfer-queue")
                            .small()
                            .ghost()
                            .label("关闭")
                            .on_click(cx.listener(|panel, _, _, cx| {
                                panel.queue_visible = false;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id("file-transfer-filters")
                    .flex()
                    .flex_wrap()
                    .gap(px(3.))
                    .px(px(8.))
                    .flex_shrink_0()
                    .children(QueueFilter::ALL.into_iter().map(|filter| {
                        let label = format!("{} {}", filter.label(), filter.count(&self.transfers));
                        pointer_button(("file-transfer-filter", filter as usize))
                            .label(label)
                            .small()
                            .ghost()
                            .selected(self.queue_filter == filter)
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.queue_filter = filter;
                                cx.notify();
                            }))
                    })),
            )
            .child(
                div()
                    .id("file-transfer-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(self.queue_error.as_ref().map(|message| {
                        let color = if self.queue_notice_is_info {
                            theme.muted
                        } else {
                            theme.danger
                        };
                        div()
                            .px(px(8.))
                            .py(px(4.))
                            .text_color(color)
                            .text_size(px(12.))
                            .child(message.clone())
                    }))
                    .when(visible == 0 && self.queue_error.is_none(), |element| {
                        element.child(
                            div()
                                .px(px(8.))
                                .py(px(6.))
                                .text_color(theme.muted)
                                .text_size(px(12.))
                                .child(if self.transfers.is_empty() {
                                    "暂无传输任务"
                                } else {
                                    "此分类没有传输记录"
                                }),
                        )
                    })
                    .children(
                        self.transfers
                            .iter()
                            .rev()
                            .filter(|item| self.queue_filter.accepts(&item.state))
                            .map(|transfer| {
                                transfer_row(
                                    transfer,
                                    self.can_retry(transfer),
                                    self.can_cancel_batch(transfer),
                                    self.downloadable_text(transfer).is_some(),
                                    self.picker.is_some() || self.directory_task.is_some(),
                                    theme,
                                    cx,
                                )
                            }),
                    ),
            )
    }

    fn select_entry(
        &mut self,
        path: &str,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.directory_task.is_some() {
            return;
        }
        let Some(entry) = self
            .listing
            .as_ref()
            .and_then(|listing| listing.entries.iter().find(|entry| entry.path == path))
        else {
            return;
        };
        if activates_file_row(event) {
            match entry.kind {
                EntryKind::Directory | EntryKind::Symlink => {
                    self.load_directory(Some(entry.path.clone()), window, cx)
                }
                EntryKind::File => self.edit_remote(entry, window, cx),
                EntryKind::Other => {}
            }
            return;
        }
        let entries = &self
            .listing
            .as_ref()
            .expect("entry validated above")
            .entries;
        let order = self.remote_view.visible(entries, cx);
        let paths = order
            .iter()
            .map(|&index| entries[index].path.as_str())
            .collect::<Vec<_>>();
        select(
            &mut self.selected,
            &mut self.remote_view.anchor,
            &paths,
            path,
            event.modifiers(),
        );
        cx.notify();
    }
}

pub(super) fn file_row(
    id: &'static str,
    index: usize,
    entry: &FileEntry,
    selected: bool,
    theme: WorkspaceTheme,
) -> Stateful<Div> {
    let (icon, label) = match entry.kind {
        EntryKind::Directory => (IconName::Folder, "目录"),
        EntryKind::File => (IconName::File, "文件"),
        EntryKind::Symlink => (IconName::Link, "链接"),
        EntryKind::Other => (IconName::File, "其他"),
    };
    div()
        .id((id, index))
        .role(Role::ListItem)
        .aria_label(entry.name.clone())
        .aria_description(label)
        .aria_selected(selected)
        .tab_index(0)
        .focus_visible(|row| row.bg(theme.accent_focus))
        .h(px(27.))
        .w_full()
        .px(px(10.))
        .gap(px(5.))
        .flex()
        .items_center()
        .text_size(px(12.))
        .border_b_1()
        .border_color(theme.border_soft)
        .when(selected, |row| row.bg(theme.accent_soft))
        .when(!selected, |row| row.hover(|row| row.bg(theme.hover)))
        .cursor_pointer()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(7.))
                .child(Icon::new(icon).with_size(px(15.)).text_color(
                    if entry.kind == EntryKind::Directory {
                        theme.accent
                    } else {
                        theme.muted
                    },
                ))
                .child(div().truncate().child(entry.name.clone())),
        )
        .child(div().w(px(46.)).text_color(theme.muted).child(label))
        .when(id == "remote-file-entry", |row| {
            row.child(
                div()
                    .w(px(76.))
                    .font_family(MONO_FONT)
                    .text_color(theme.muted)
                    .child(permission_label(entry.permissions)),
            )
        })
        .child(
            div()
                .w(px(63.))
                .font_family(MONO_FONT)
                .text_color(theme.muted)
                .child(if entry.kind == EntryKind::File {
                    format_bytes(entry.size)
                } else {
                    "—".to_owned()
                }),
        )
        .child(
            div()
                .w(px(76.))
                .text_color(theme.muted)
                .child(modified_label(entry.modified)),
        )
}

fn permission_label(mode: Option<u32>) -> String {
    let Some(mode) = mode else {
        return "—".into();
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

pub(super) fn activates_file_row(event: &ClickEvent) -> bool {
    matches!(event, ClickEvent::Keyboard(key) if key.button == KeyboardButton::Enter)
        || event.click_count() == 2
}

fn transfer_row(
    transfer: &Transfer,
    can_retry: bool,
    can_cancel_batch: bool,
    can_open_text: bool,
    picker_open: bool,
    theme: WorkspaceTheme,
    cx: &mut Context<FilePanel>,
) -> impl IntoElement + use<> {
    let id = transfer.id;
    let (mut status, color, action) = match &transfer.state {
        TransferState::Pending => ("等待传输".into(), theme.muted, Some("取消")),
        TransferState::Running(cancel) | TransferState::WaitingForSlot(cancel)
            if cancel.is_cancelled() =>
        {
            ("正在取消".into(), theme.muted, None)
        }
        TransferState::WaitingForSlot(_) => ("等待传输".into(), theme.muted, Some("取消")),
        TransferState::Running(_) => (
            format!(
                "{} / {}",
                format_bytes(transfer.progress.transferred),
                format_bytes(transfer.progress.total)
            ),
            theme.accent,
            Some("取消"),
        ),
        TransferState::Finished => (
            format!("已完成 · {}", format_bytes(transfer.progress.transferred)),
            theme.success,
            Some("定位目标目录"),
        ),
        TransferState::Cancelled => ("已取消".into(), theme.muted, can_retry.then_some("重试")),
        TransferState::Skipped => ("已跳过".into(), theme.muted, None),
        TransferState::Failed(message) => {
            (message.clone(), theme.danger, can_retry.then_some("重试"))
        }
        TransferState::NeedsVerification(message) => {
            (message.clone(), theme.warn, Some("复制核对信息"))
        }
        TransferState::Conflict => (
            "目标已存在，原文件已保留".into(),
            theme.warn,
            (can_retry && !picker_open).then_some("处理冲突"),
        ),
    };
    if matches!(&transfer.state, TransferState::Running(cancel) if !cancel.is_cancelled())
        && let Some((rate, remaining)) = transfer
            .rate
            .estimate_remaining(transfer.progress, std::time::Instant::now())
    {
        let eta = if remaining < 60 {
            format!("{remaining} 秒")
        } else if remaining < 3600 {
            format!("{} 分 {} 秒", remaining / 60, remaining % 60)
        } else {
            format!("{} 小时 {} 分", remaining / 3600, remaining % 3600 / 60)
        };
        status.push_str(&format!(" · {}/秒 · 剩余 {eta}", format_bytes(rate)));
    }
    if let Some(backup) = &transfer.backup {
        status.push_str(&format!(" · 原文件备份 {}", backup.display()));
    }
    if let Some(summary) = &transfer.tree_summary {
        status.push_str(&format!(
            " · {}/{} 个文件",
            summary.files_completed, summary.files_total
        ));
        if summary.symlinks_skipped != 0 {
            status.push_str(&format!(" · 跳过 {} 个链接", summary.symlinks_skipped));
        }
        if summary.files_skipped != 0 {
            status.push_str(&format!(" · 跳过 {} 个文件", summary.files_skipped));
        }
        if summary.files_failed != 0 {
            status.push_str(&format!(" · {} 个文件失败", summary.files_failed));
        }
        if !summary.unconfirmed.is_empty() {
            status.push_str(&format!(" · {} 个目标待核对", summary.unconfirmed.len()));
        }
        if summary.files_completed != 0 && !matches!(transfer.state, TransferState::Finished) {
            status.push_str(" · 已保存的文件予以保留");
        }
    }
    if !can_retry && matches!(transfer.state, TransferState::Failed(_)) {
        status.push_str(" · 请重新选定来源后传输");
    }
    div()
        .id(("file-transfer", id))
        .w_full()
        .h(px(26.))
        .px(px(8.))
        .gap(px(8.))
        .flex()
        .items_center()
        .border_b_1()
        .border_color(theme.border_soft)
        .text_size(px(12.))
        .child(
            div()
                .w(px(28.))
                .flex_shrink_0()
                .text_color(theme.muted)
                .child(transfer.paths.direction()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(transfer.name.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(color)
                .child(status.clone()),
        )
        .children(action.map(|label| {
            let details = status.clone();
            pointer_button(("transfer-action", id))
                .label(label)
                .small()
                .ghost()
                .tooltip(status.clone())
                .on_click(cx.listener(move |panel, _, window, cx| match label {
                    "取消" => panel.cancel_transfer(id, cx),
                    "重试" => panel.retry_transfer(id, window, cx),
                    "定位目标目录" => panel.reveal_transfer_destination(id, window, cx),
                    "复制核对信息" => {
                        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(details.clone()))
                    }
                    _ => panel.resolve_conflict(id, window, cx),
                }))
        }))
        .children(can_cancel_batch.then(|| {
            pointer_button(("cancel-transfer-batch", id))
                .label("取消本批")
                .small()
                .ghost()
                .on_click(cx.listener(move |panel, _, _, cx| panel.cancel_transfer_batch(id, cx)))
        }))
        .children(can_open_text.then(|| {
            pointer_button(("open-downloaded-text", id))
                .label("在编辑器中打开")
                .small()
                .ghost()
                .on_click(cx.listener(move |panel, _, window, cx| {
                    panel.open_downloaded_text(id, window, cx)
                }))
        }))
        .children(
            matches!(
                transfer.state,
                TransferState::Conflict
                    | TransferState::Failed(_)
                    | TransferState::NeedsVerification(_)
            )
            .then(|| {
                pointer_button(("dismiss-transfer-issue", id))
                    .label("移除记录")
                    .small()
                    .ghost()
                    .tooltip("移除此队列记录，保留磁盘上的文件")
                    .on_click(
                        cx.listener(move |panel, _, _, cx| panel.dismiss_transfer_issue(id, cx)),
                    )
            }),
        )
        .children(transfer.backup.as_ref().map(|path| {
            let path = path.display();
            pointer_button(("transfer-copy-backup-path", id))
                .label("复制备份路径")
                .small()
                .ghost()
                .tooltip(path.clone())
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(path.clone()));
                })
        }))
        .children(
            transfer
                .tree_summary
                .as_ref()
                .filter(|summary| !summary.backups.is_empty())
                .map(|summary| {
                    let paths = summary.backups.join("\n");
                    pointer_button(("transfer-copy-tree-backup-paths", id))
                        .label(format!("复制 {} 条备份路径", summary.backups.len()))
                        .small()
                        .ghost()
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                                paths.clone(),
                            ));
                        })
                }),
        )
}

fn format_bytes(value: u64) -> String {
    if value < 1024 {
        return format!("{value} B");
    }
    let mut scaled = value as f64;
    for unit in ["KB", "MB", "GB", "TB", "PB", "EB"] {
        scaled /= 1024.;
        if scaled < 1024. || unit == "EB" {
            return format!("{scaled:.1} {unit}");
        }
    }
    unreachable!()
}
