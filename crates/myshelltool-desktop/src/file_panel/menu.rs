use super::{FilePanel, listing::modified_label};
use crate::{
    dialog_style::{dialog_body, dialog_path, workbench_dialog},
    files::{EntryKind, FileEntry},
    theme::WorkspaceTheme,
};
use gpui_kit::{
    ClipboardItem, Context, ParentElement, Window,
    component::{
        WindowExt,
        menu::{PopupMenu, PopupMenuItem},
    },
    px,
};

#[derive(Clone)]
pub(super) struct RowTarget {
    local: bool,
    generation: u64,
    entry: FileEntry,
}

impl RowTarget {
    pub fn capture(panel: &FilePanel, local: bool, entry: &FileEntry) -> Self {
        Self {
            local,
            generation: if local {
                panel.local.generation
            } else {
                panel.directory_generation
            },
            entry: entry.clone(),
        }
    }

    fn current(&self, panel: &FilePanel) -> bool {
        let (generation, idle, entries) = if self.local {
            (
                panel.local.generation,
                panel.local.request.is_none(),
                panel.local.listing.as_ref(),
            )
        } else {
            (
                panel.directory_generation,
                panel.client.is_some() && panel.directory_task.is_none(),
                panel.listing.as_ref(),
            )
        };
        idle && generation == self.generation
            && entries.is_some_and(|listing| listing.entries.contains(&self.entry))
    }
}

#[derive(Clone, Copy)]
enum Action {
    Open,
    Transfer,
    Preview,
    Details,
    Copy,
    Rename,
    Recycle,
    Permissions,
    Link,
}

impl FilePanel {
    pub(super) fn directory_menu(
        menu: PopupMenu,
        local: bool,
        can_transfer: bool,
        local_open: bool,
        owner: gpui_kit::WeakEntity<Self>,
    ) -> PopupMenu {
        if local {
            let choose = owner.clone();
            let mkdir = owner.clone();
            let refresh = owner.clone();
            let toggle = owner.clone();
            return menu
                .item(
                    PopupMenuItem::new("选择本机目录…").on_click(move |_, window, cx| {
                        let _ = choose.update(cx, |panel, cx| panel.choose_local_root(window, cx));
                    }),
                )
                .item(
                    PopupMenuItem::new("新建本机目录")
                        .disabled(!can_transfer)
                        .on_click(move |_, window, cx| {
                            let _ =
                                mkdir.update(cx, |panel, cx| panel.new_local_directory(window, cx));
                        }),
                )
                .item(
                    PopupMenuItem::new("刷新本机目录")
                        .disabled(!can_transfer)
                        .on_click(move |_, window, cx| {
                            let _ = refresh.update(cx, |panel, cx| panel.refresh_local(window, cx));
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new("隐藏本机面板").on_click(move |_, _, cx| {
                        let _ = toggle.update(cx, |panel, cx| {
                            panel.local.open = false;
                            cx.notify();
                        });
                    }),
                );
        }
        let upload = owner.clone();
        let mkdir = owner.clone();
        let refresh = owner.clone();
        let toggle = owner.clone();
        menu.item(
            PopupMenuItem::new("上传文件到当前目录…")
                .disabled(!can_transfer)
                .on_click(move |_, window, cx| {
                    let _ = upload.update(cx, |panel, cx| panel.choose_upload(window, cx));
                }),
        )
        .item(
            PopupMenuItem::new("新建远程目录")
                .disabled(!can_transfer)
                .on_click(move |_, window, cx| {
                    let _ = mkdir.update(cx, |panel, cx| panel.new_directory(window, cx));
                }),
        )
        .item(
            PopupMenuItem::new("刷新当前目录")
                .disabled(!can_transfer)
                .on_click(move |_, window, cx| {
                    let _ = refresh.update(cx, |panel, cx| panel.refresh(window, cx));
                }),
        )
        .separator()
        .item(
            PopupMenuItem::new(if local_open {
                "隐藏本机面板"
            } else {
                "显示本机面板"
            })
            .on_click(move |_, window, cx| {
                let _ = toggle.update(cx, |panel, cx| {
                    panel.local.open = !panel.local.open;
                    panel.load_default_local_directory(window, cx);
                    cx.notify();
                });
            }),
        )
    }

    pub(super) fn row_menu(
        menu: PopupMenu,
        target: &RowTarget,
        owner: gpui_kit::WeakEntity<Self>,
    ) -> PopupMenu {
        let item = |label: &'static str, action| {
            let owner = owner.clone();
            let target = target.clone();
            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                let _ = owner.update(cx, |panel, cx| {
                    panel.apply_row_action(&target, action, window, cx)
                });
            })
        };
        let entry = &target.entry;
        let regular = entry.kind == EntryKind::File;
        let browsable = entry.kind == EntryKind::Directory;
        let menu = menu
            .item(item("文件详情", Action::Details))
            .item(item("复制路径", Action::Copy))
            .separator()
            .item(
                item(
                    if browsable {
                        "进入目录"
                    } else {
                        "编辑文件"
                    },
                    Action::Open,
                )
                .disabled(!(regular || browsable)),
            )
            .item(
                item(
                    if target.local {
                        "上传选中项目"
                    } else {
                        "下载选中项目"
                    },
                    Action::Transfer,
                )
                .disabled(!(regular || browsable)),
            );
        let menu = if target.local {
            menu
        } else {
            menu.item(item("只读预览", Action::Preview).disabled(!regular))
                .item(
                    item(
                        if regular {
                            "调整权限…"
                        } else {
                            "调整权限（仅普通文件）"
                        },
                        Action::Permissions,
                    )
                    .disabled(
                        !regular
                            || entry.modified.is_none()
                            || entry.permissions.is_none_or(|mode| mode > 0o777),
                    ),
                )
                .item(
                    item("查看符号链接目标", Action::Link)
                        .disabled(entry.kind != EntryKind::Symlink),
                )
        };
        menu.separator()
            .item(item("重命名…", Action::Rename).disabled(!(regular || browsable)))
            .item(
                item("移入回收项…", Action::Recycle)
                    .disabled(!(regular || browsable))
                    .danger(),
            )
    }

    fn apply_row_action(
        &mut self,
        target: &RowTarget,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !target.current(self) {
            return;
        }
        let entry = &target.entry;
        match action {
            Action::Details => show_details(entry, window, cx),
            Action::Copy => {
                if entry.path.chars().all(crate::terminal::osc::printable) {
                    cx.write_to_clipboard(ClipboardItem::new_string(entry.path.clone()));
                }
            }
            Action::Open if entry.kind == EntryKind::Directory => {
                if target.local {
                    self.load_local(std::path::PathBuf::from(&entry.path), false, window, cx);
                } else {
                    self.load_directory(Some(entry.path.clone()), window, cx);
                }
            }
            Action::Open if entry.kind == EntryKind::File => {
                if target.local {
                    self.edit_local(entry, window, cx);
                } else {
                    self.edit_remote(entry, window, cx);
                }
            }
            Action::Open => {}
            Action::Preview => self.preview(entry.clone(), window, cx),
            action => {
                let selected = if target.local {
                    &mut self.local.selected
                } else {
                    &mut self.selected
                };
                if !matches!(action, Action::Transfer) || !selected.contains(&entry.path) {
                    selected.clear();
                    selected.insert(entry.path.clone());
                }
                match action {
                    Action::Transfer if target.local => self.upload_local_selected(window, cx),
                    Action::Transfer => self.choose_download(window, cx),
                    Action::Rename => self.request_rename(target.local, window, cx),
                    Action::Recycle => self.request_recycle(target.local, window, cx),
                    Action::Permissions => self.request_permissions(window, cx),
                    Action::Link => self.inspect_selected_link(window, cx),
                    _ => {}
                }
                cx.notify();
            }
        }
    }
}

fn show_details(entry: &FileEntry, window: &mut Window, cx: &mut Context<FilePanel>) {
    let display = |value: &str| {
        value
            .chars()
            .filter(|&value| crate::terminal::osc::printable(value))
            .collect::<String>()
    };
    let name = display(&entry.name);
    let path = display(&entry.path);
    let kind = match entry.kind {
        EntryKind::File => "普通文件",
        EntryKind::Directory => "目录",
        EntryKind::Symlink => "符号链接",
        EntryKind::Other => "其他",
    };
    let size = if entry.kind == EntryKind::File {
        format!("{} 字节", entry.size)
    } else {
        "—".into()
    };
    let permissions = entry
        .permissions
        .map_or_else(|| "—".into(), |mode| format!("{mode:04o}"));
    let modified = modified_label(entry.modified);
    window.open_dialog(cx, move |dialog, _, cx| {
        let theme = WorkspaceTheme::read(cx);
        workbench_dialog(dialog, px(580.), theme)
            .overlay_closable(true)
            .title("文件详情")
            .child(
                dialog_body(theme)
                    .child(name.clone())
                    .child(dialog_path(path.clone(), theme))
                    .child(format!("类型 {kind}"))
                    .child(format!("大小 {size}"))
                    .child(format!("权限 {permissions}"))
                    .child(format!("修改时间 {modified}")),
            )
    });
}
