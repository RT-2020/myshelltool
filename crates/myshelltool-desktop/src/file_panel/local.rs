use std::{
    collections::BTreeSet,
    ops::Range,
    path::{Path, PathBuf},
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable, WindowExt,
    button::ButtonVariants,
    input::{Input, InputEvent, InputState},
    menu::ContextMenuExt,
};
use gpui_kit::{
    AnyElement, AppContext, Context, Entity, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, MouseButton, ParentElement, PathPromptOptions, Role,
    StatefulInteractiveElement, Styled, Subscription, Task, UniformListScrollHandle, Window, div,
    prelude::FluentBuilder, px, uniform_list,
};
use tokio_util::task::AbortOnDropHandle;

use crate::{
    editor::EditorLocalFileDrag,
    files::{DirectoryListing, EntryKind, list_default_local, list_local, list_local_below},
    theme::{ButtonCursorExt, MONO_FONT, WorkspaceTheme},
};

use super::{
    FilePanel,
    listing::{PANE_PAD_X, header, select},
    navigation::local_crumbs,
    view::{activates_file_row, file_icon_button, file_row, toolbar_button},
};

enum LocalLoad {
    Desktop,
    Profile(PathBuf),
    SelectedRoot(PathBuf),
    Below { root: PathBuf, path: PathBuf },
}

pub(super) struct LocalBrowser {
    pub open: bool,
    pub listing: Option<DirectoryListing>,
    pub selected: BTreeSet<String>,
    pub(super) view: super::listing::ListingView,
    pub request: Option<Task<()>>,
    pub(super) root: Option<PathBuf>,
    #[cfg(feature = "mcp")]
    pub(super) root_selected: bool,
    pub(super) input: Entity<InputState>,
    pub(super) path_editing: bool,
    pub(super) filter_open: bool,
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
        let _events = cx.subscribe_in(&input, window, |panel, _, event, window, cx| match event {
            InputEvent::PressEnter { .. } => {
                panel.local.path_editing = false;
                panel.local_input_path(window, cx);
            }
            InputEvent::Blur => {
                if panel.local.path_editing {
                    panel.local.path_editing = false;
                    if let Some(current) = panel
                        .local
                        .current_path()
                        .map(|path| path.to_string_lossy().into_owned())
                    {
                        panel
                            .local
                            .input
                            .update(cx, |input, cx| input.set_value(current, window, cx));
                    }
                    cx.notify();
                }
            }
            _ => {}
        });
        Self {
            open: true,
            listing: None,
            selected: BTreeSet::new(),
            view: super::listing::ListingView::new(true, window, cx),
            request: None,
            root: None,
            #[cfg(feature = "mcp")]
            root_selected: false,
            input,
            path_editing: false,
            filter_open: false,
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
    pub(super) fn load_default_local_directory(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.local.open
            || self.local.root.is_some()
            || self.local.request.is_some()
            || self.local.error.is_some()
            || self.local.picker_open()
        {
            return;
        }
        let source = if self.isolated {
            let Some(profile) = self.editor_profile.clone() else {
                return;
            };
            LocalLoad::Profile(profile)
        } else {
            LocalLoad::Desktop
        };
        self.start_local_load(source, window, cx);
    }

    fn local_breadcrumbs(&self, theme: WorkspaceTheme, cx: &mut Context<Self>) -> AnyElement {
        let loaded = self.local.listing.is_some();
        if self.local.path_editing {
            return div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(4.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .on_key_down(cx.listener(
                            |panel, event: &gpui_kit::KeyDownEvent, window, cx| {
                                if event.keystroke.key == "escape" {
                                    panel.local.path_editing = false;
                                    if let Some(current) = panel
                                        .local
                                        .current_path()
                                        .map(|path| path.to_string_lossy().into_owned())
                                    {
                                        panel.local.input.update(cx, |input, cx| {
                                            input.set_value(current, window, cx)
                                        });
                                    }
                                    cx.stop_propagation();
                                    cx.notify();
                                }
                            },
                        ))
                        .child(Input::new(&self.local.input).small().disabled(!loaded)),
                )
                .child(
                    file_icon_button(
                        "local-cancel-path-edit",
                        IconName::X,
                        "取消编辑路径",
                        theme,
                        cx,
                    )
                    .on_click(cx.listener(|panel, _, window, cx| {
                        panel.local.path_editing = false;
                        if let Some(current) = panel
                            .local
                            .current_path()
                            .map(|path| path.to_string_lossy().into_owned())
                        {
                            panel
                                .local
                                .input
                                .update(cx, |input, cx| input.set_value(current, window, cx));
                        }
                        cx.notify();
                    })),
                )
                .into_any_element();
        }
        let crumbs = self
            .local
            .root
            .as_deref()
            .zip(self.local.current_path())
            .map(|(root, current)| local_crumbs(root, current))
            .unwrap_or_default();
        let last = crumbs.len().saturating_sub(1);
        let disabled = self.local.request.is_some();
        div()
            .id("local-file-crumbs")
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .flex()
            .items_center()
            .gap(px(2.))
            .font_family(MONO_FONT)
            .text_size(px(12.))
            .children(crumbs.into_iter().enumerate().map(|(index, (name, path))| {
                let is_last = index == last;
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .flex_shrink_0()
                    .children((index != 0).then(|| {
                        Icon::new(IconName::ChevronRight)
                            .size(px(11.))
                            .text_color(theme.muted)
                    }))
                    .child(
                        div()
                            .id(("local-crumb", index))
                            .role(Role::Button)
                            .aria_label(name.clone())
                            .px(px(4.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .text_color(if is_last { theme.text } else { theme.muted })
                            .font_weight(if is_last {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .hover(move |style| {
                                if disabled {
                                    style
                                } else {
                                    style.bg(theme.hover).text_color(theme.text)
                                }
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(move |panel, _, window, cx| {
                                if !disabled {
                                    panel.load_local(path.clone(), false, window, cx);
                                }
                            }))
                            .child(name),
                    )
            }))
            .children(loaded.then(|| {
                file_icon_button(
                    "local-edit-path",
                    IconName::Pencil,
                    "编辑本机路径",
                    theme,
                    cx,
                )
                .size(px(20.))
                .on_click(cx.listener(|panel, _, window, cx| {
                    if let Some(current) = panel
                        .local
                        .current_path()
                        .map(|path| path.to_string_lossy().into_owned())
                    {
                        panel
                            .local
                            .input
                            .update(cx, |input, cx| input.set_value(current, window, cx));
                    }
                    panel.local.path_editing = true;
                    panel.local.input.focus_handle(cx).focus(window, cx);
                    cx.notify();
                }))
            }))
            .children((!loaded).then(|| {
                div()
                    .text_size(px(12.))
                    .text_color(theme.muted)
                    .truncate()
                    .child("未选目录")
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
        let source = if choose_root {
            LocalLoad::SelectedRoot(path)
        } else {
            let Some(root) = self
                .local
                .root
                .as_ref()
                .filter(|root| path.starts_with(root))
            else {
                return;
            };
            LocalLoad::Below {
                root: root.clone(),
                path,
            }
        };
        self.start_local_load(source, window, cx);
    }

    fn start_local_load(&mut self, source: LocalLoad, window: &mut Window, cx: &mut Context<Self>) {
        self.local.generation = self.local.generation.wrapping_add(1);
        let generation = self.local.generation;
        self.local.error = None;
        let replace_root = !matches!(&source, LocalLoad::Below { .. });
        #[cfg(feature = "mcp")]
        let root_selected = matches!(&source, LocalLoad::SelectedRoot(_));
        let request = AbortOnDropHandle::new(self.runtime.spawn(async move {
            match source {
                LocalLoad::Desktop => list_default_local().await,
                LocalLoad::Profile(path) | LocalLoad::SelectedRoot(path) => {
                    list_local(Some(&path)).await
                }
                LocalLoad::Below { root, path } => list_local_below(&root, &path).await,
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
                        if replace_root
                            || local
                                .root
                                .as_ref()
                                .is_some_and(|root| Path::new(&listing.path).starts_with(root)) =>
                    {
                        if replace_root {
                            local.root = Some(PathBuf::from(&listing.path));
                            #[cfg(feature = "mcp")]
                            {
                                local.root_selected = root_selected;
                            }
                        }
                        if local.current_path() != Some(Path::new(&listing.path)) || replace_root {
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
        let owner = cx.weak_entity();
        let empty_owner = owner.clone();
        let can_local_mutate = loaded && self.local.request.is_none() && !self.mutation_busy;
        let show_local_filter = self.local.filter_open || self.local.view.has_filter(cx);
        let show_local_selection_bar = !self.local.selected.is_empty() || self.can_restore(true);
        let body =
            if entries == 0 {
                let (icon_name, title, desc) = if self.local.request.is_some() {
                    (IconName::LoaderCircle, "正在读取本机目录…", "")
                } else if loaded && self.local.view.has_filter(cx) {
                    (IconName::File, "无匹配", "没有匹配的本机文件")
                } else if loaded {
                    (IconName::Folder, "该目录为空", "")
                } else {
                    (
                        IconName::Folder,
                        "尚未选择本地目录",
                        "点击上方「选目录」选择本机文件夹",
                    )
                };
                div()
                    .id("local-empty-state")
                    .size_full()
                    .min_h_0()
                    .flex_1()
                    .p(px(8.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .context_menu(move |menu, _, _| {
                        FilePanel::directory_menu(
                            menu,
                            true,
                            can_local_mutate,
                            true,
                            empty_owner.clone(),
                        )
                    })
                    .child(
                        div()
                            .size_full()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .gap(px(4.))
                            .rounded(px(4.))
                            .border_1()
                            .border_dashed()
                            .border_color(theme.border)
                            .bg(theme.panel_alt)
                            .child(Icon::new(icon_name).size(px(18.)).text_color(theme.muted))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text)
                                    .child(title),
                            )
                            .children((!desc.is_empty()).then(|| {
                                div().text_size(px(11.)).text_color(theme.muted).child(desc)
                            })),
                    )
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
                    .bg(theme.panel)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|panel, _, window, cx| {
                            panel.local.list_focus.focus(window, cx);
                        }),
                    )
                    .on_key_down(cx.listener(FilePanel::local_list_key_down))
                    .context_menu(move |menu, _, _| {
                        FilePanel::directory_menu(menu, true, can_local_mutate, true, owner.clone())
                    })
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
                                            false,
                                            theme,
                                        );
                                        let row = if let Some(payload) = upload {
                                            row.child(
                                                div()
                                                    .id(("drag-local-upload", index))
                                                    .w(px(16.))
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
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
            .bg(theme.panel)
            .child(
                div()
                    .id("local-pane-header")
                    .flex()
                    .items_center()
                    .h(px(28.))
                    .px(px(PANE_PAD_X))
                    .gap(px(6.))
                    .flex_shrink_0()
                    .bg(theme.panel_alt)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .h(px(18.))
                            .px(px(9.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .rounded(px(4.))
                            .bg(theme.info.opacity(0.14))
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.info)
                            .child("本机"),
                    )
                    .child(self.local_breadcrumbs(theme, cx))
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .child(
                                toolbar_button("local-root", theme, cx)
                                    .xsmall()
                                    .h(px(20.))
                                    .px(px(6.))
                                    .label("选目录")
                                    .disabled_with_cursor(self.local.picker.is_some())
                                    .on_click(cx.listener(|panel, _, window, cx| {
                                        panel.choose_local_root(window, cx)
                                    })),
                            )
                            .child(
                                toolbar_button("edit-local-selected", theme, cx)
                                    .xsmall()
                                    .h(px(20.))
                                    .px(px(6.))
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
                                file_icon_button(
                                    "local-focus-filter",
                                    IconName::Funnel,
                                    "过滤本机目录",
                                    theme,
                                    cx,
                                )
                                .when(show_local_filter, |button| {
                                    button
                                        .bg(theme.accent_soft)
                                        .custom(theme.button_style(cx).foreground(theme.accent))
                                })
                                .on_click(cx.listener(
                                    |panel, _, window, cx| {
                                        panel.local.filter_open = !panel.local.filter_open;
                                        if panel.local.filter_open {
                                            panel.local.view.focus_filter(window, cx);
                                        }
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                file_icon_button(
                                    "local-parent",
                                    IconName::ArrowUp,
                                    "本机上级目录",
                                    theme,
                                    cx,
                                )
                                .disabled_with_cursor(!self.local.can_go_up())
                                .on_click(
                                    cx.listener(|panel, _, window, cx| {
                                        panel.local_go_up(window, cx)
                                    }),
                                ),
                            )
                            .child(
                                file_icon_button(
                                    "local-refresh",
                                    IconName::RefreshCw,
                                    "刷新本机目录",
                                    theme,
                                    cx,
                                )
                                .disabled_with_cursor(!loaded)
                                .on_click(cx.listener(
                                    |panel, _, window, cx| panel.refresh_local(window, cx),
                                )),
                            ),
                    ),
            )
            .when(show_local_filter, |view| {
                view.child(
                    div()
                        .id("local-filter-bar")
                        .h(px(26.))
                        .px(px(PANE_PAD_X))
                        .gap(px(4.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .bg(theme.panel)
                        .border_b_1()
                        .border_color(theme.border_soft)
                        .child(self.local.view.controls(true, cx))
                        .child(
                            file_icon_button(
                                "local-close-filter",
                                IconName::X,
                                "收起本机筛选",
                                theme,
                                cx,
                            )
                            .on_click(cx.listener(
                                |panel, _, _, cx| {
                                    panel.local.filter_open = false;
                                    cx.notify();
                                },
                            )),
                        ),
                )
            })
            .children(self.local.error.as_ref().map(|error| {
                div()
                    .px(px(8.))
                    .py(px(4.))
                    .bg(theme.danger_soft)
                    .text_size(px(12.))
                    .text_color(theme.danger)
                    .child(error.clone())
            }))
            .child(header(&self.local.view, true, false, theme, cx))
            .child(body)
            .when(show_local_selection_bar, |view| {
                view.child(
                    div()
                        .id("local-selection-actions")
                        .h(px(26.))
                        .px(px(PANE_PAD_X))
                        .gap(px(4.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .overflow_x_scroll()
                        .bg(theme.panel_alt)
                        .border_t_1()
                        .border_color(theme.border_soft)
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.))
                                .text_color(theme.muted)
                                .pr(px(4.))
                                .child(format!("已选 {} 项", self.local.selected.len())),
                        )
                        .child(
                            file_icon_button(
                                "local-mkdir",
                                IconName::FolderPlus,
                                "新建目录",
                                theme,
                                cx,
                            )
                            .disabled_with_cursor(!can_local_mutate)
                            .on_click(cx.listener(
                                |panel, _, window, cx| panel.new_local_directory(window, cx),
                            )),
                        )
                        .child(
                            file_icon_button(
                                "upload-local-selected",
                                IconName::Upload,
                                "上传到远程",
                                theme,
                                cx,
                            )
                            .disabled_with_cursor(!can_upload)
                            .on_click(cx.listener(
                                |panel, _, window, cx| panel.upload_local_selected(window, cx),
                            )),
                        )
                        .child(
                            file_icon_button("local-rename", IconName::Pencil, "重命名", theme, cx)
                                .disabled_with_cursor(!self.can_mutate(true))
                                .on_click(cx.listener(|panel, _, window, cx| {
                                    panel.request_rename(true, window, cx)
                                })),
                        )
                        .child(
                            file_icon_button("local-recycle", IconName::Trash, "回收", theme, cx)
                                .disabled_with_cursor(!self.can_mutate(true))
                                .on_click(cx.listener(|panel, _, window, cx| {
                                    panel.request_recycle(true, window, cx)
                                })),
                        )
                        .children(self.can_restore(true).then(|| {
                            toolbar_button("local-restore", theme, cx)
                                .xsmall()
                                .h(px(20.))
                                .label("还原回收项")
                                .on_click(cx.listener(|panel, _, window, cx| {
                                    panel.restore_recycled(true, window, cx)
                                }))
                        })),
                )
            })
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
