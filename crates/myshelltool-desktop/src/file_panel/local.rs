use std::{
    collections::BTreeSet,
    ops::Range,
    path::{Path, PathBuf},
};

use gpui_kit::component::{
    Sizable, WindowExt,
    button::ButtonVariants,
    input::{Input, InputEvent, InputState},
    menu::ContextMenuExt,
};
use gpui_kit::{
    AnyElement, AppContext, Context, Entity, FocusHandle, InteractiveElement, IntoElement,
    MouseButton, ParentElement, PathPromptOptions, StatefulInteractiveElement, Styled,
    Subscription, Task, UniformListScrollHandle, Window, div, px, uniform_list,
};
use tokio_util::task::AbortOnDropHandle;

use crate::{
    editor::EditorLocalFileDrag,
    files::{DirectoryListing, EntryKind, list_local, list_local_below},
    theme::{ButtonCursorExt, WorkspaceTheme, pointer_button},
};

use super::{
    FilePanel,
    listing::{header, select},
    navigation::local_crumbs,
    view::{activates_file_row, file_row, toolbar_button},
};

pub(super) struct LocalBrowser {
    pub open: bool,
    pub listing: Option<DirectoryListing>,
    pub selected: BTreeSet<String>,
    pub(super) view: super::listing::ListingView,
    pub request: Option<Task<()>>,
    pub(super) root: Option<PathBuf>,
    pub(super) input: Entity<InputState>,
    _events: Subscription,
    pub(super) generation: u64,
    pub(super) error: Option<String>,
    pub(super) scroll: UniformListScrollHandle,
    pub(super) list_focus: FocusHandle,
    picker: Option<Task<()>>,
}

impl LocalBrowser {
    pub fn picker_open(&self) -> bool {
        self.picker.is_some()
    }

    pub fn new(window: &mut Window, cx: &mut Context<FilePanel>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("本机路径"));
        let _events = cx.subscribe_in(&input, window, |panel, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                panel.local_input_path(window, cx);
            }
        });
        Self {
            open: false,
            listing: None,
            selected: BTreeSet::new(),
            view: super::listing::ListingView::new(true, window, cx),
            request: None,
            root: None,
            input,
            _events,
            generation: 0,
            error: None,
            scroll: UniformListScrollHandle::new(),
            list_focus: cx.focus_handle().tab_stop(true),
            picker: None,
        }
    }

    pub fn current_path(&self) -> Option<&Path> {
        self.listing
            .as_ref()
            .map(|listing| Path::new(&listing.path))
    }

    fn can_go_up(&self) -> bool {
        self.current_path()
            .zip(self.root.as_deref())
            .is_some_and(|(path, root)| path != root)
    }
}

impl FilePanel {
    fn local_breadcrumbs(&self, theme: WorkspaceTheme, cx: &mut Context<Self>) -> AnyElement {
        let crumbs = self
            .local
            .root
            .as_deref()
            .zip(self.local.current_path())
            .map(|(root, current)| local_crumbs(root, current))
            .unwrap_or_default();
        let disabled = self.local.request.is_some();
        div()
            .id("local-file-crumbs")
            .w_full()
            .overflow_x_scroll()
            .flex()
            .items_center()
            .gap(px(4.))
            .px(px(6.))
            .flex_shrink_0()
            .children(crumbs.into_iter().enumerate().map(|(index, (name, path))| {
                div()
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .children((index != 0).then(|| div().text_color(theme.muted).child("›")))
                    .child(
                        pointer_button(("local-crumb", index))
                            .small()
                            .ghost()
                            .label(name)
                            .disabled_with_cursor(disabled)
                            .on_click(cx.listener(move |panel, _, window, cx| {
                                panel.load_local(path.clone(), false, window, cx);
                            })),
                    )
            }))
            .into_any_element()
    }

    pub(super) fn choose_local_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.local.picker.is_some() {
            return;
        }
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择要浏览的本机文件夹".into()),
        });
        self.local.picker = Some(cx.spawn_in(window, async move |panel, cx| {
            let choice = receiver.await;
            let _ = panel.update_in(cx, |panel, window, cx| {
                panel.local.picker = None;
                match choice {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            panel.load_local(path, true, window, cx);
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ => panel.local.error = Some("无法打开本机目录选择窗口。".into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn local_input_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(current), Some(root)) = (self.local.current_path(), self.local.root.as_deref())
        else {
            return;
        };
        let typed = self.local.input.read(cx).value();
        match local_navigation(root, current, Path::new(typed.as_ref())) {
            Ok(path) => self.load_local(path, false, window, cx),
            Err(message) => {
                self.local.error = Some(message.to_owned());
                cx.notify();
            }
        }
    }

    fn local_go_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.local.can_go_up()
            && let Some(parent) = self
                .local
                .current_path()
                .and_then(Path::parent)
                .map(Path::to_path_buf)
        {
            self.load_local(parent, false, window, cx);
        }
    }

    pub(super) fn refresh_local(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.local.current_path().map(Path::to_path_buf) {
            self.load_local(path, false, window, cx);
        }
    }

    pub(super) fn load_local(
        &mut self,
        path: PathBuf,
        choose_root: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !choose_root
            && !self
                .local
                .root
                .as_ref()
                .is_some_and(|root| path.starts_with(root))
        {
            return;
        }
        self.local.generation = self.local.generation.wrapping_add(1);
        let generation = self.local.generation;
        self.local.error = None;
        let root = if choose_root {
            None
        } else {
            self.local.root.clone()
        };
        let request = AbortOnDropHandle::new(self.runtime.spawn(async move {
            match root {
                Some(root) => list_local_below(&root, &path).await,
                None => list_local(Some(&path)).await,
            }
        }));
        self.local.request = Some(cx.spawn_in(window, async move |panel, cx| {
            let result = request.await;
            let _ = panel.update_in(cx, |panel, window, cx| {
                let local = &mut panel.local;
                if local.generation != generation {
                    return;
                }
                local.request = None;
                match result {
                    Ok(Ok(listing))
                        if choose_root
                            || local
                                .root
                                .as_ref()
                                .is_some_and(|root| Path::new(&listing.path).starts_with(root)) =>
                    {
                        if choose_root {
                            local.root = Some(PathBuf::from(&listing.path));
                        }
                        if local.current_path() != Some(Path::new(&listing.path)) || choose_root {
                            local.selected.clear();
                            local.view.anchor = None;
                            local.scroll = UniformListScrollHandle::new();
                        } else {
                            local.selected.retain(|path| {
                                listing.entries.iter().any(|entry| &entry.path == path)
                            });
                        }
                        local.input.update(cx, |input, cx| {
                            input.set_value(listing.path.clone(), window, cx)
                        });
                        local.listing = Some(listing);
                    }
                    Ok(Ok(_)) => local.error = Some("此路径位于当前选择的本机文件夹之外。".into()),
                    Ok(Err(error)) => local.error = Some(error.to_string()),
                    Err(_) => local.error = Some("读取本机目录的任务已中断。".into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn select_local(
        &mut self,
        path: &str,
        event: &gpui_kit::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.local.request.is_some() {
            return;
        }
        let Some(entry) = self
            .local
            .listing
            .as_ref()
            .and_then(|listing| listing.entries.iter().find(|entry| entry.path == path))
        else {
            return;
        };
        if activates_file_row(event) {
            match entry.kind {
                EntryKind::Directory => {
                    self.load_local(PathBuf::from(&entry.path), false, window, cx)
                }
                EntryKind::File => self.edit_local(entry, window, cx),
                _ => {}
            }
            return;
        }
        let entries = &self
            .local
            .listing
            .as_ref()
            .expect("entry validated above")
            .entries;
        let order = self.local.view.visible(entries, cx);
        let paths = order
            .iter()
            .map(|&index| entries[index].path.as_str())
            .collect::<Vec<_>>();
        select(
            &mut self.local.selected,
            &mut self.local.view.anchor,
            &paths,
            path,
            event.modifiers(),
        );
        cx.notify();
    }

    pub(super) fn local_view(&self, theme: WorkspaceTheme, cx: &mut Context<Self>) -> AnyElement {
        let loaded = self.local.listing.is_some();
        let can_edit = self.local.request.is_none()
            && self.local.selected.len() == 1
            && self.local.listing.as_ref().is_some_and(|listing| {
                listing.entries.iter().any(|entry| {
                    entry.kind == EntryKind::File && self.local.selected.contains(&entry.path)
                })
            });
        let can_upload = self.client.is_some()
            && self.listing.is_some()
            && self.directory_task.is_none()
            && self.local.request.is_none()
            && self.local.listing.as_ref().is_some_and(|listing| {
                !self.local.selected.is_empty()
                    && listing
                        .entries
                        .iter()
                        .filter(|entry| self.local.selected.contains(&entry.path))
                        .all(|entry| matches!(entry.kind, EntryKind::File | EntryKind::Directory))
            });
        let visible = std::rc::Rc::new(
            self.local
                .listing
                .as_ref()
                .map(|listing| self.local.view.visible(&listing.entries, cx))
                .unwrap_or_default(),
        );
        let entries = visible.len();
        let body =
            if entries == 0 {
                let label = if self.local.request.is_some() {
                    "正在读取本机目录…"
                } else if loaded {
                    "此目录为空或没有匹配的文件"
                } else {
                    "选择要浏览的本机文件夹"
                };
                div()
                    .size_full()
                    .min_h_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme.muted)
                    .text_size(px(12.))
                    .child(label)
                    .into_any_element()
            } else {
                div()
                    .id("local-file-list-focus")
                    .track_focus(&self.local.list_focus)
                    .tab_index(0)
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|panel, _, window, cx| {
                            panel.local.list_focus.focus(window, cx);
                        }),
                    )
                    .on_key_down(cx.listener(FilePanel::local_list_key_down))
                    .child(
                        uniform_list(
                            "local-file-list",
                            entries,
                            cx.processor(move |panel, range: Range<usize>, _, cx| {
                                let theme = WorkspaceTheme::read(cx);
                                range
                                    .filter_map(|index| {
                                        let listing = panel.local.listing.as_ref()?;
                                        let entry = listing.entries.get(*visible.get(index)?)?;
                                        let path = entry.path.clone();
                                        let target =
                                            super::menu::RowTarget::capture(panel, true, entry);
                                        let owner = cx.weak_entity();
                                        let drag = EditorLocalFileDrag::from_listing(
                                            listing,
                                            &panel.local.selected,
                                            &path,
                                        )
                                        .filter(|_| panel.local.request.is_none());
                                        let upload = panel.local_upload_drag(&path, cx);
                                        let row = file_row(
                                            "local-file-entry",
                                            index,
                                            entry,
                                            panel.local.selected.contains(&entry.path),
                                            theme,
                                        );
                                        let row = if let Some(payload) = upload {
                                            row.child(
                                                div()
                                                    .id(("drag-local-upload", index))
                                                    .flex_shrink_0()
                                                    .text_color(theme.accent)
                                                    .aria_label("拖到远端上传")
                                                    .child("↗")
                                                    .on_drag(payload, |drag, _, _, cx| {
                                                        let count = drag.paths.len();
                                                        cx.new(|_| LocalDragPreview(count))
                                                    }),
                                            )
                                        } else {
                                            row
                                        };
                                        let row = if let Some(files) = drag {
                                            row.on_drag(files, |drag, _, _, cx| {
                                                let count = drag.len();
                                                cx.new(|_| LocalDragPreview(count))
                                            })
                                        } else {
                                            row
                                        };
                                        Some(
                                            row.on_click(cx.listener(
                                                move |panel, event, window, cx| {
                                                    panel.select_local(&path, event, window, cx)
                                                },
                                            ))
                                            .context_menu(move |menu, _, _| {
                                                FilePanel::row_menu(menu, &target, owner.clone())
                                            }),
                                        )
                                    })
                                    .collect()
                            }),
                        )
                        .track_scroll(&self.local.scroll)
                        .flex_1()
                        .min_h_0(),
                    )
                    .into_any_element()
            };
        div()
            .id("local-file-panel")
            .size_full()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .min_h(px(32.))
                    .px(px(6.))
                    .gap(px(4.))
                    .flex_wrap()
                    .flex_shrink_0()
                    .bg(theme.panel_alt)
                    .border_b_1()
                    .border_color(theme.border_soft)
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme.accent)
                            .child("本机"),
                    )
                    .child(
                        toolbar_button("local-root", theme, cx)
                            .label("选目录")
                            .disabled_with_cursor(self.local.picker.is_some())
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.choose_local_root(window, cx)
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.local.input).small().disabled(!loaded)),
                    )
                    .child(
                        toolbar_button("local-parent", theme, cx)
                            .label("上级")
                            .disabled_with_cursor(!self.local.can_go_up())
                            .on_click(
                                cx.listener(|panel, _, window, cx| panel.local_go_up(window, cx)),
                            ),
                    )
                    .child(
                        toolbar_button("local-refresh", theme, cx)
                            .label("刷新")
                            .disabled_with_cursor(!loaded)
                            .on_click(
                                cx.listener(|panel, _, window, cx| panel.refresh_local(window, cx)),
                            ),
                    )
                    .child(
                        toolbar_button("local-mkdir", theme, cx)
                            .label("新建目录")
                            .disabled_with_cursor(
                                !loaded || self.local.request.is_some() || self.mutation_busy,
                            )
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.new_local_directory(window, cx)
                            })),
                    )
                    .child(
                        toolbar_button("local-rename", theme, cx)
                            .label("重命名")
                            .disabled_with_cursor(!self.can_mutate(true))
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.request_rename(true, window, cx)
                            })),
                    )
                    .child(
                        toolbar_button("local-recycle", theme, cx)
                            .label("回收")
                            .disabled_with_cursor(!self.can_mutate(true))
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.request_recycle(true, window, cx)
                            })),
                    )
                    .children(self.can_restore(true).then(|| {
                        toolbar_button("local-restore", theme, cx)
                            .label("还原回收项")
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.restore_recycled(true, window, cx)
                            }))
                    }))
                    .child(
                        toolbar_button("edit-local-selected", theme, cx)
                            .label("编辑")
                            .tooltip("编辑选中的本机文件，也可把文件拖到此处")
                            .disabled_with_cursor(!can_edit)
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.edit_local_selected(window, cx)
                            }))
                            .drag_over::<EditorLocalFileDrag>(move |style, _, _, _| {
                                style.bg(theme.accent_soft)
                            })
                            .on_drop(cx.listener(
                                |panel, files: &EditorLocalFileDrag, window, cx| {
                                    if panel.local.request.is_none()
                                        && !window.has_active_prompt()
                                        && !window.has_active_dialog(cx)
                                        && let Some(editor) = &panel.editor_workspace
                                    {
                                        editor.update(cx, |editor, cx| {
                                            editor.open_local_drop(files, window, cx)
                                        });
                                        cx.stop_propagation();
                                    }
                                },
                            )),
                    )
                    .child(
                        toolbar_button("upload-local-selected", theme, cx)
                            .label("上传")
                            .disabled_with_cursor(!can_upload)
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.upload_local_selected(window, cx)
                            })),
                    ),
            )
            .children(self.local.error.as_ref().map(|error| {
                div()
                    .px(px(8.))
                    .py(px(4.))
                    .text_size(px(12.))
                    .text_color(theme.danger)
                    .child(error.clone())
            }))
            .child(self.local_breadcrumbs(theme, cx))
            .child(self.local.view.controls(true, cx))
            .child(header(&self.local.view, true, theme, cx))
            .child(body)
            .child(
                div()
                    .h(px(22.))
                    .px(px(8.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .border_t_1()
                    .border_color(theme.border_soft)
                    .text_color(theme.muted)
                    .text_size(px(11.))
                    .child(if self.local.selected.is_empty() {
                        format!("{entries} 项")
                    } else {
                        format!("已选 {} 项", self.local.selected.len())
                    }),
            )
            .into_any_element()
    }
}

struct LocalDragPreview(usize);

impl gpui_kit::Render for LocalDragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        div()
            .p_2()
            .rounded(px(5.))
            .bg(theme.panel)
            .text_color(theme.text)
            .child(format!("{} 个本机文件", self.0))
    }
}

fn local_navigation(root: &Path, current: &Path, typed: &Path) -> Result<PathBuf, &'static str> {
    if typed.as_os_str().is_empty() {
        return Ok(root.to_path_buf());
    }
    let candidate = if typed.is_absolute() {
        typed.to_path_buf()
    } else {
        current.join(typed)
    };
    if !candidate.starts_with(root)
        || candidate
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return Err("此路径位于当前选择的本机文件夹之外。请重新选择文件夹。");
    }
    Ok(candidate)
}

#[cfg(test)]
mod tests {
    use super::local_navigation;
    use std::path::Path;

    #[test]
    fn local_navigation_cannot_leave_its_selected_folder_by_components() {
        let root = Path::new("fixture/workspace");
        let current = root.join("one");
        assert_eq!(
            local_navigation(root, &current, Path::new("two")).unwrap(),
            current.join("two")
        );
        assert_eq!(
            local_navigation(root, &current, Path::new("")).unwrap(),
            root
        );
        assert!(local_navigation(root, &current, Path::new("../outside")).is_err());
    }
}
