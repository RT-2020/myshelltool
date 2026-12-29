use std::{cell::Cell, rc::Rc};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputContentType};
use gpui_kit::component::menu::{ContextMenuExt, PopupMenu, PopupMenuItem};
use gpui_kit::component::{Selectable, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    AnyElement, App, Context, ElementId, Focusable, FontWeight, Hsla, InteractiveElement,
    IntoElement, ParentElement, Pixels, Role, SharedString, StatefulInteractiveElement, Styled,
    Window, div, px, transparent_black,
};
use myshelltool_core::{ConnectionAsset, ConnectionAssetStore};
use myshelltool_desktop::auth::AuthMethod;
use myshelltool_desktop::theme::{MONO_FONT, WorkspaceTheme, pointer_button};

use super::asset_editor::Operation;
use super::controls::*;
use super::{
    Target, Workbench,
    asset_tree::{self, Group, GroupPlacement},
    tab_drag::{SidebarDrag, SidebarDragSource},
};
use crate::assets::UNGROUPED;

const GROUP_HEIGHT: f32 = 34.;
const MAX_GUIDE_DEPTH: usize = 5;
const GROUP_ACTION_SLOT: f32 = 22.;
const ASSET_GAP: f32 = 2.;
const ASSET_PITCH: f32 = ROW_HEIGHT + ASSET_GAP;

/// While MCP covers the sidebar, skip constructing off-screen controls.
/// The same scroll handle, row heights and group expansion remain in use.
struct BackgroundRows {
    top: f32,
    bottom: f32,
    next: f32,
    margin: f32,
}

impl BackgroundRows {
    fn assets(&mut self, depth: usize, count: usize) -> std::ops::Range<usize> {
        // A nested group contributes either its parent's top padding or a sibling gap.
        if depth > 0 {
            self.next += ASSET_GAP;
        }
        let first = self.next + GROUP_HEIGHT + ASSET_GAP;
        self.next += GROUP_HEIGHT + ASSET_PITCH * count as f32;
        let start = ((self.top - first) / ASSET_PITCH).floor() as usize;
        let end = ((self.bottom - first) / ASSET_PITCH).ceil() as usize;
        start.min(count)..end.min(count)
    }
}

fn skipped_height(count: usize) -> Option<f32> {
    // The flex column contributes the final gap between this spacer and the next row.
    (count > 0).then_some(count as f32 * ASSET_PITCH - ASSET_GAP)
}

fn skipped_assets(count: usize) -> Option<gpui_kit::Div> {
    skipped_height(count).map(|height| div().h(px(height)).flex_none())
}

impl Workbench {
    pub(super) fn sidebar(
        &self,
        width: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = WorkspaceTheme::read(cx);
        if self.is_sidebar_collapsed(window) {
            let rail = div()
                .w(width)
                .h_full()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .py_1()
                .border_r_1()
                .border_color(theme.border)
                .bg(theme.panel)
                .child(
                    icon_button(
                        "expand-connection-sidebar",
                        IconName::PanelLeftOpen,
                        "展开连接资产",
                        cx,
                    )
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.change_sidebar_preference(false, window);
                        view.persist_window_layout(window, true, cx);
                        cx.notify();
                    })),
                )
                .child(
                    div()
                        .w(px(18.))
                        .border_t_1()
                        .border_color(theme.border_soft)
                        .my_2(),
                )
                .child(
                    icon_button("new-rail-asset", IconName::Plus, "添加连接资产", cx).on_click(
                        cx.listener(|view, _, window, cx| {
                            view.show_asset_editor(Operation::SaveAsset(None), window, cx)
                        }),
                    ),
                );
            #[cfg(debug_assertions)]
            let rail = rail.when(self.test_profile, |rail| {
                rail.child(self.fixture_button(cx, true))
            });
            return rail
                .children(self.gateway_sidebar_action(cx))
                .child(div().flex_1())
                .child(
                    icon_button("open-rail-quick-connect", IconName::Zap, "快速连接", cx).on_click(
                        cx.listener(|view, _, window, cx| view.focus_quick_connect(window, cx)),
                    ),
                )
                .into_any_element();
        }

        div()
            .w(width)
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme.panel)
            .child(
                div()
                    .h(px(ROW_HEIGHT))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pl_3()
                    .pr_2()
                    .border_b_1()
                    .border_color(theme.border_soft)
                    .text_size(px(TEXT_CHROME))
                    .text_color(theme.muted)
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child("连接资产")
                            .child(
                                div()
                                    .rounded(px(4.))
                                    .bg(theme.panel_alt)
                                    .px_1()
                                    .font_family(MONO_FONT)
                                    .child(self.asset_book.entries().assets.iter()
                                        .filter(|asset| !self.jump_only(asset)).count().to_string()),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .children(self.gateway_sidebar_action(cx))
                            .child(
                                icon_button("import-assets", IconName::Import, "导入连接", cx)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.choose_import_file(window, cx)
                                    })),
                            )
                            .child(
                                icon_button(
                                    "collapse-connection-sidebar",
                                    IconName::PanelLeftClose,
                                    "收起连接资产",
                                    cx,
                                )
                                .on_click(cx.listener(
                                    |view, _, window, cx| {
                                        view.change_sidebar_preference(true, window);
                                        view.persist_window_layout(window, true, cx);
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                icon_button(
                                    "new-asset-group",
                                    IconName::FolderPlus,
                                    "新建分组",
                                    cx,
                                )
                                .on_click(cx.listener(
                                    |view, _, window, cx| {
                                        view.show_asset_editor(Operation::CreateGroup, window, cx)
                                    },
                                )),
                            )
                            .child(
                                icon_button(
                                    "new-sidebar-asset",
                                    IconName::Plus,
                                    "添加连接资产",
                                    cx,
                                )
                                .bg(theme.accent_soft)
                                .icon(icon(IconName::Plus, 15., theme.accent))
                                .on_click(cx.listener(
                                    |view, _, window, cx| {
                                        view.show_asset_editor(
                                            Operation::SaveAsset(None),
                                            window,
                                            cx,
                                        )
                                    },
                                )),
                            ),
                    ),
            )
            .child(
                div().px_3().py_2().flex_shrink_0().child(field(
                    Input::new(&self.asset_filter)
                        .accessibility_id("asset-filter")
                        .aria_label("筛选连接")
                        .prefix(icon(IconName::Search, 13., theme.muted)),
                    theme,
                    theme.panel_alt,
                    transparent_black(),
                )),
            )
            .child(
                div()
                    .px_3()
                    .pb_2()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .child(
                        quiet_row(
                            "asset-favorites-only",
                            if self.asset_favorites_only {
                                theme.accent
                            } else {
                                theme.muted
                            },
                            cx,
                        )
                        .xsmall()
                        .h(px(24.))
                        .px_2()
                        .border_1()
                        .border_color(if self.asset_favorites_only {
                            theme.accent_focus
                        } else {
                            theme.border_soft
                        })
                        .bg(if self.asset_favorites_only {
                            theme.accent_soft
                        } else {
                            theme.panel_alt
                        })
                        .label("仅收藏")
                        .icon(icon(
                            if self.asset_favorites_only {
                                IconName::StarFill
                            } else {
                                IconName::Star
                            },
                            12.,
                            if self.asset_favorites_only {
                                theme.accent
                            } else {
                                theme.muted
                            },
                        ))
                        .toggled(self.asset_favorites_only)
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.asset_favorites_only = !view.asset_favorites_only;
                            cx.notify();
                        })),
                    ),
            )
            .child(self.connection_history(window, cx))
            .child(self.quick_connect_footer(cx))
            .into_any_element()
    }

    fn connection_history(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        #[cfg(feature = "mcp")]
        let covered = self
            .mcp_panel
            .as_ref()
            .is_some_and(|panel| panel.read(cx).covers_asset_sidebar());
        #[cfg(not(feature = "mcp"))]
        let covered = false;
        let mut background = (covered && self.asset_book.load_error().is_none()).then(|| {
            let top = -f32::from(self.asset_history_scroll.offset().y);
            let margin = f32::from(window.rem_size()) * 0.25;
            BackgroundRows {
                top: top - ASSET_PITCH,
                bottom: top + f32::from(window.viewport_size().height) + ASSET_PITCH,
                next: margin, // connection-history pt_1
                margin,
            }
        });
        let query = self.asset_filter.read(cx).value();
        let normalized = query.trim().to_lowercase();
        let book = self.asset_book.entries();
        let groups = asset_tree::tree(book, &normalized, self.asset_favorites_only, self.asset_book.jump_settings().ok());
        let filtered = !normalized.is_empty() || self.asset_favorites_only;
        let matches: Vec<_> = self
            .matching_targets(&query)
            .filter(|target| {
                !self.asset_favorites_only
                    && !book
                        .assets
                        .iter()
                        .any(|asset| Target::from_asset(asset) == **target)
            })
            .cloned()
            .collect();
        let empty_all = self.recent.is_empty() && book.assets.iter().all(|asset| self.jump_only(asset)) && book.groups.is_empty();
        let empty = matches.is_empty() && groups.children.is_empty();
        div()
            .id("connection-history")
            .track_scroll(&self.asset_history_scroll)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_2()
            .pt_1()
            .pb_3()
            .children(self.asset_book.load_error().map(|error| {
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_2()
                    .text_size(px(TEXT_SMALL))
                    .child(
                        div()
                            .id("asset-load-error")
                            .role(gpui_kit::Role::Status)
                            .aria_label(error.to_owned())
                            .text_color(theme.danger)
                            .child(error.to_owned()),
                    )
                    .child(
                        secondary("refresh-native-assets", cx)
                            .label("重新读取资产")
                            .on_click(cx.listener(|view, _, window, cx| {
                                if view.asset_book.refresh() == Ok(true) {
                                    view.publish_assets_changed(cx);
                                    view.refresh_asset_workbench_title(window, cx);
                                }
                                cx.notify();
                            })),
                    )
            }))
            .children(
                groups
                    .ordered_children()
                    .map(|group| self.asset_group(group, 0, filtered, &mut background, window, cx)),
            )
            .when(empty && self.asset_book.load_error().is_none(), |list| {
                list.child(
                    div()
                        .w_full()
                        .min_h(px(if empty_all { 234. } else { 172. }))
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_4()
                        .border_1()
                        .border_color(theme.border_strong)
                        .rounded(px(RADIUS))
                        .p_4()
                        .when(empty_all, |card| card.py(px(32.)))
                        .child(
                            div()
                                .size(px(40.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(10.))
                                .bg(theme.panel_alt)
                                .border_1()
                                .border_color(theme.border)
                                .child(icon(
                                    if empty_all {
                                        IconName::Server
                                    } else {
                                        IconName::Search
                                    },
                                    20.,
                                    theme.muted,
                                )),
                        )
                        .child(div().text_size(px(TEXT_SMALL)).child(if empty_all {
                            "尚未添加连接资产"
                        } else {
                            "未找到匹配的连接"
                        }))
                        .when(empty_all, |card| {
                            card.child(
                                div()
                                    .text_color(theme.muted)
                                    .text_size(px(TEXT_SMALL))
                                    .child("新增连接会保存在原生客户端。"),
                            )
                            .child(
                                primary("first-sidebar-connection")
                                    .mt_2()
                                    .label("添加第一个连接")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.show_asset_editor(
                                            Operation::SaveAsset(None),
                                            window,
                                            cx,
                                        )
                                    })),
                            )
                        }),
                )
            })
            .when(!matches.is_empty(), |list| {
                list.child(
                    div()
                        .flex()
                        .items_center()
                        .h(px(ROW_HEIGHT))
                        .gap_2()
                        .px_2()
                        .child(icon(IconName::ChevronDown, 12., theme.muted))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("本次连接"),
                        )
                        .child(div().flex_1())
                        .child(count_badge(matches.len(), theme)),
                )
            })
            .children(matches.into_iter().enumerate().map(|(index, target)| {
                let selected = self.selected_target.as_ref() == Some(&target);
                let status = self
                    .sessions
                    .iter()
                    .rev()
                    .find(|session| session.target == target)
                    .map(|session| &session.state);
                let color = status.map_or(theme.muted, |state| state.color(theme));
                let title = target.title();
                div()
                    .relative()
                    .h(px(ROW_HEIGHT))
                    .rounded(px(RADIUS))
                    .when(selected, |row| {
                        row.bg(theme.accent_soft).child(active_bar(theme))
                    })
                    .child(
                        quiet_row(("recent-target", index), theme.text, cx)
                            .w_full()
                            .h_full()
                            .accessibility_label(title.clone())
                            .tooltip(title.clone())
                            .child(
                                // Button renders children inside a centered flex box; expand to
                                // full width so row content stays left-aligned.
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(dot(color))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(TEXT_SMALL))
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(title),
                                    ),
                            )
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.select_target(&target, window, cx)
                            })),
                    )
            }))
    }

    fn asset_group(
        &self,
        group: &Group<'_>,
        depth: usize,
        filtered: bool,
        background: &mut Option<BackgroundRows>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = WorkspaceTheme::read(cx);
        let expanded = filtered || !self.collapsed_asset_groups.contains(&group.path);
        let count = if expanded { group.assets.len() } else { 0 };
        let visible = if let Some(rows) = background {
            let range = rows.assets(depth, count);
            let height = GROUP_HEIGHT + ASSET_PITCH * count as f32;
            if (!expanded || group.children.is_empty())
                && (rows.next <= rows.top || rows.next - height >= rows.bottom)
            {
                rows.next += rows.margin;
                return div().h(px(height)).mb_1().flex_none().into_any_element();
            }
            range
        } else {
            0..count
        };
        let path = SharedString::from(group.path.clone());
        let hover_group = SharedString::from(format!("asset-group-hover:{path}"));
        let group_key = path.clone();
        let cursor = quiet_row(
            SharedString::from(format!("group-toggle:{path}")),
            theme.text,
            cx,
        )
        .h_full()
        .min_w_0()
        .flex_1()
        .when(filtered, |button| button.cursor_default())
        .aria_expanded(expanded)
        .accessibility_label(format!("{} · {} 个资产", group.path, group.count))
        .child(
            // Expand to full width because gpui-kit Button wraps children in a centered flex row.
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(icon(
                            if expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            },
                            12.,
                            theme.muted,
                        ))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_size(px(12.5))
                                .child(group.name.to_owned()),
                        ),
                )
                .child(count_badge(group.count, theme)),
        )
        .on_click(cx.listener(move |view, _, window, cx| {
            if filtered {
                return;
            }
            if !view.collapsed_asset_groups.remove(group_key.as_ref()) {
                if view.collapsed_asset_groups.len() >= 128 || group_key.len() > 256 {
                    view.window_notice = Some("此分组展开状态超出可保存范围。");
                    cx.notify();
                    return;
                }
                view.collapsed_asset_groups.insert(group_key.to_string());
            }
            view.persist_window_layout(window, true, cx);
            cx.notify();
        }));
        let cursor = if group.path == UNGROUPED {
            cursor
        } else {
            self.draggable_sidebar_row(
                cursor,
                SidebarDragSource::Group(group.path.clone()),
                group.name.to_owned(),
                window,
                cx,
            )
        };
        let group_bounds = Rc::new(Cell::new(None));
        let recorded_bounds = group_bounds.clone();
        let target = group.path.clone();
        let eligible = target.clone();
        let mut header = div()
            .id(SharedString::from(format!("asset-group:{path}")))
            .group(hover_group.clone())
            .relative()
            .h(px(GROUP_HEIGHT))
            .w_full()
            .flex()
            .items_center()
            .gap(px(2.))
            .rounded(px(RADIUS))
            .drag_over::<SidebarDrag>(move |style, drag, window, _| {
                if drag.can_drop_on(&eligible, window) {
                    style.bg(theme.accent_soft)
                } else {
                    style
                }
            })
            .on_drop(cx.listener(move |view, drag: &SidebarDrag, window, cx| {
                view.sidebar_group_drop(drag, &target, &group_bounds, window, cx);
            }))
            .child(
                gpui_kit::canvas(
                    move |bounds, _, _| recorded_bounds.set(Some(bounds)),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .child(cursor);
        let header = if group.path != UNGROUPED {
            let group_path = group.path.clone();
            let owner = cx.weak_entity();
            let visible_owner = owner.clone();
            let visible_path = group_path.clone();
            let add_id = SharedString::from(format!("group-add-asset:{path}"));
            header = header.child(
                div()
                    .flex_shrink_0()
                    .mr(px(2.))
                    .opacity(0.)
                    .group_hover(hover_group, |style| style.opacity(1.))
                    .child(
                        row_icon_button(add_id, IconName::Plus, "在该组新增连接", false, cx)
                            .on_click(move |_, window, cx| {
                                let _ = visible_owner.update(cx, |view, cx| {
                                    view.show_asset_editor(
                                        Operation::AddAssetInGroup(visible_path.clone()),
                                        window,
                                        cx,
                                    )
                                });
                            }),
                    ),
            );
            header
                .context_menu(move |menu, _, cx| {
                    let snapshot = owner
                        .read_with(cx, |view, _| Rc::new(view.asset_book.entries().clone()))
                        .ok();
                    group_menu(menu, owner.clone(), &group_path, snapshot)
                })
                .into_any_element()
        } else {
            // Reserve the trailing action slot so the count badge aligns with sibling groups.
            header
                .child(div().w(px(GROUP_ACTION_SLOT)).flex_shrink_0())
                .into_any_element()
        };
        let has_children = !group.assets.is_empty() || !group.children.is_empty();
        let node = div()
            .flex()
            .flex_col()
            .mb_1()
            .child(header)
            .when(expanded && has_children, |node| {
                node.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(ASSET_GAP))
                        .pt(px(ASSET_GAP))
                        .when(depth < MAX_GUIDE_DEPTH, |children| {
                            children
                                .ml(px(14.))
                                .pl(px(5.))
                                .border_l_1()
                                .border_color(theme.border_soft)
                        })
                        .children(skipped_assets(visible.start))
                        .children(
                            group.assets[visible.clone()]
                                .iter()
                                .map(|asset| self.asset_row(asset, window, cx)),
                        )
                        .children(skipped_assets(count - visible.end))
                        .children(group.ordered_children().map(|group| {
                            self.asset_group(group, depth + 1, filtered, background, window, cx)
                        })),
                )
            })
            .into_any_element();
        if let Some(rows) = background {
            rows.next += rows.margin; // mb_1
        }
        node
    }

    fn asset_row(
        &self,
        asset: &ConnectionAsset,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = WorkspaceTheme::read(cx);
        let target = Target::from_asset(asset);
        let is_selected = self.selected_target.as_ref() == Some(&target);
        let is_hovered = self.hovered_asset_id.as_deref() == Some(asset.id.as_str());
        let is_starred = asset_tree::favorite(asset);
        let color = self
            .sessions
            .iter()
            .rev()
            .find(|session| session.target == target)
            .map_or(theme.muted, |session| session.state.color(theme));
        let id = asset.id.clone();
        let row_id = SharedString::from(format!("asset-{id}"));
        let select_btn_id = SharedString::from(format!("asset-select:{id}"));
        let fav_btn_id = SharedString::from(format!("asset-fav:{id}"));
        let workspace_btn_id = SharedString::from(format!("asset-workspace:{id}"));
        let edit_btn_id = SharedString::from(format!("asset-edit:{id}"));
        let remove_btn_id = SharedString::from(format!("asset-remove:{id}"));
        let hover_id = id.clone();
        let draggable_id = id.clone();
        let selection = format!("{} · {}", asset.name, target.title());
        let edit_id = id.clone();
        let window_id = id.clone();
        let select_id = id.clone();
        let star_id = id.clone();
        let menu_asset = asset.clone();
        let owner = cx.weak_entity();
        let remove = Operation::RemoveAsset {
            id,
            name: asset.name.clone(),
        };
        let fav_tint = if is_starred {
            theme.accent
        } else {
            theme.muted
        };
        let fav_style = theme
            .button_style(cx)
            .foreground(fav_tint)
            .hover_foreground(if is_starred { theme.accent } else { theme.text });
        div()
            .id(row_id)
            .relative()
            .h(px(ROW_HEIGHT))
            .w_full()
            .flex()
            .items_center()
            .gap(px(2.))
            .rounded(px(RADIUS))
            .when(is_selected, |row| {
                row.bg(theme.accent_soft).child(active_bar(theme))
            })
            .when(!is_selected, |row| {
                row.hover(move |style| style.bg(theme.hover))
            })
            .on_hover(cx.listener(move |view, hovering: &bool, _, cx| {
                if *hovering {
                    if view.hovered_asset_id.as_deref() != Some(hover_id.as_str()) {
                        view.hovered_asset_id = Some(hover_id.clone());
                        cx.notify();
                    }
                } else if view.hovered_asset_id.as_deref() == Some(hover_id.as_str()) {
                    view.hovered_asset_id = None;
                    cx.notify();
                }
            }))
            .child(
                self.draggable_sidebar_row(
                    row_select_button(select_btn_id, theme.text, cx)
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .tooltip(selection.clone())
                        .accessibility_label(selection)
                        .child(
                            // Expand to full width because gpui-kit Button centers its children.
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(dot(color))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(TEXT_SMALL))
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(asset.name.clone()),
                                ),
                        )
                        .on_click(cx.listener(
                            move |view, event: &gpui_kit::ClickEvent, window, cx| {
                                if event.click_count() == 2 {
                                    view.connect_sidebar_asset(&select_id, window, cx);
                                } else {
                                    view.select_asset_quiet(&select_id, window, cx);
                                }
                            },
                        )),
                    SidebarDragSource::Asset(draggable_id),
                    asset.name.clone(),
                    window,
                    cx,
                ),
            )
            .when(is_hovered, |row| {
                row.child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(2.))
                        .pr_1()
                        .child(
                            row_icon_button(
                                fav_btn_id,
                                if is_starred {
                                    IconName::StarFill
                                } else {
                                    IconName::Star
                                },
                                if is_starred {
                                    "取消收藏"
                                } else {
                                    "收藏资产"
                                },
                                false,
                                cx,
                            )
                            .custom(fav_style)
                            .toggled(is_starred)
                            .on_click(cx.listener(
                                move |view, _, _, cx| view.toggle_asset_favorite(&star_id, cx),
                            )),
                        )
                        .child(
                            row_icon_button(
                                workspace_btn_id,
                                IconName::SquareArrowOutUpRight,
                                "在独立资产工作区打开",
                                false,
                                cx,
                            )
                            .on_click(cx.listener(
                                move |view, _, _, cx| view.open_asset_workspace(&window_id, cx),
                            )),
                        )
                        .child(
                            row_icon_button(
                                edit_btn_id,
                                IconName::Pencil,
                                "编辑连接资产",
                                false,
                                cx,
                            )
                            .on_click(cx.listener(
                                move |view, _, window, cx| {
                                    view.show_asset_editor(
                                        Operation::SaveAsset(Some(edit_id.clone())),
                                        window,
                                        cx,
                                    )
                                },
                            )),
                        )
                        .child(
                            row_icon_button(
                                remove_btn_id,
                                IconName::Trash,
                                "删除连接资产",
                                true,
                                cx,
                            )
                            .on_click(cx.listener(
                                move |view, _, window, cx| {
                                    view.show_asset_editor(remove.clone(), window, cx)
                                },
                            )),
                        ),
                )
            })
            .when(!is_hovered && is_starred, |row| {
                row.child(
                    div()
                        .flex_shrink_0()
                        .pr_2()
                        .flex()
                        .items_center()
                        .child(icon(IconName::StarFill, 12., theme.accent)),
                )
            })
            .context_menu(move |menu, _, _| asset_menu(menu, owner.clone(), &menu_asset))
            .into_any_element()
    }

    fn gateway_sidebar_action(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        Some(icon_button("open-gateway-sidebar", IconName::Network, "网关与跳板", cx)
            .on_click(cx.listener(|view, _, window, cx| view.open_jump_center(super::jump_center::Page::Entries, window, cx)))
            .into_any_element())
    }

    pub(super) fn connect_sidebar_asset(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let asset = self
            .asset_book
            .entries()
            .assets
            .iter()
            .find(|asset| asset.id == id);
        let already_connected = asset.is_some_and(|asset| {
            let target = Target::from_asset(asset);
            self.sessions.iter().any(|session| {
                session.asset_id.as_deref() == Some(id)
                    && session.target == target
                    && session.transport.is_some()
            })
        });
        self.select_asset_quiet(id, window, cx);
        if !already_connected && self.form.asset.as_ref().is_some_and(|asset| asset.id == id) {
            if let Err(error) = self.open_session(window, cx) {
                self.form_error = Some(error);
                if matches!(
                    error,
                    super::connection::MISSING_PASSWORD | super::connection::MISSING_PRIVATE_KEY
                ) {
                    self.form_expanded = true;
                    let target_focus = if error == super::connection::MISSING_PASSWORD {
                        self.form.password.focus_handle(cx)
                    } else {
                        self.form.private_key.focus_handle(cx)
                    };
                    target_focus.focus(window, cx);
                }
                cx.notify();
            }
        }
    }

    fn toggle_asset_favorite(&mut self, id: &str, cx: &mut Context<Self>) {
        let result = self.asset_book.change(|store| {
            let asset = store
                .assets
                .iter_mut()
                .find(|asset| asset.id == id)
                .ok_or("找不到要修改的连接资产。")?;
            let enabled = !asset_tree::favorite(asset);
            asset_tree::set_favorite(&mut asset.tags, enabled);
            Ok(())
        });
        if result.is_ok() {
            self.publish_assets_changed(cx);
        }
        self.window_notice = Some(if result.is_ok() {
            "已保存资产收藏状态。"
        } else {
            "无法修改收藏。请重新核对连接资产后重试。"
        });
        cx.notify();
    }

    fn duplicate_sidebar_asset(&mut self, id: &str, cx: &mut Context<Self>) {
        let result = self.asset_book.change(|store| {
            let asset = store
                .assets
                .iter()
                .find(|asset| asset.id == id)
                .ok_or("找不到要复制的连接资产。")?;
            if super::gateway::is_gateway_asset(asset) {
                return Err("请通过网关向导创建网关资产。".into());
            }
            let duplicate =
                asset_tree::duplicate(asset, format!("native-{:032x}", rand::random::<u128>()));
            super::jump_center::guard_duplicate_jump_endpoint(store, &duplicate)?;
            myshelltool_core::upsert_connection_asset(store, duplicate)
        });
        if result.is_ok() {
            self.publish_assets_changed(cx);
        }
        self.window_notice = Some(if result.is_ok() {
            "已复制资产元数据。请为副本重新配好凭据。"
        } else {
            "无法复制资产。请重新核对连接资产后重试。"
        });
        cx.notify();
    }

    fn quick_connect_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let footer = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .border_t_1()
            .border_color(theme.border_soft)
            .bg(theme.panel)
            .when(self.form_expanded, |footer| {
                footer.child(self.connection_form(cx))
            })
            .children(self.form_error.map(|error| {
                div()
                    .id("connection-form-error")
                    .role(Role::Status)
                    .aria_label(error)
                    .text_size(px(TEXT_SMALL))
                    .text_color(theme.danger)
                    .child(error)
            }));
        #[cfg(debug_assertions)]
        let footer = footer.when(self.test_profile, |footer| {
            footer.child(self.fixture_button(cx, false))
        });
        footer.child(
            div()
                .flex()
                .gap_1()
                .items_center()
                .child(
                    div().flex_1().min_w_0().child(field(
                        Input::new(&self.quick_connect)
                            .accessibility_id("quick-connect")
                            .aria_label("快速连接")
                            .font_family(MONO_FONT)
                            .prefix(icon(IconName::Zap, 13., theme.muted)),
                        theme,
                        theme.panel_alt,
                        transparent_black(),
                    )),
                )
                .child(
                    icon_button(
                        "toggle-quick-connect-form",
                        if self.form_expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronUp
                        },
                        if self.form_expanded {
                            "收起连接表单"
                        } else {
                            "展开连接表单"
                        },
                        cx,
                    )
                    .on_click(cx.listener(|view, _, window, cx| {
                        if view.form_expanded {
                            view.cancel_manual_retry(window, cx);
                            view.form_expanded = false;
                            cx.notify();
                        } else {
                            view.show_connection_form(window, cx);
                        }
                    })),
                ),
        )
    }

    fn connection_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let retrying = self.retry_tab.is_some();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_size(px(TEXT_CHROME))
                    .text_color(theme.muted)
                    .child(if retrying {
                        "当前标签的重新连接"
                    } else {
                        "快速连接"
                    }),
            )
            .child(form_field(
                "主机",
                Input::new(&self.form.host).accessibility_id("host"),
                theme,
            ))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(form_field(
                        "用户名",
                        Input::new(&self.form.username).accessibility_id("username"),
                        theme,
                    )))
                    .child(div().w(px(64.)).child(form_field(
                        "端口",
                        Input::new(&self.form.port).accessibility_id("port"),
                        theme,
                    ))),
            )
            .when(self.allow_remote, |form| {
                form.child(self.authentication_fields(cx))
            })
            .child(
                primary("connect")
                    .label(if retrying {
                        "在当前标签重新连接"
                    } else {
                        "连接 SSH"
                    })
                    .icon(icon(IconName::PlugZap, 14., theme.accent_on))
                    .on_click(cx.listener(|view, _, window, cx| view.connect(window, cx))),
            )
            .when(retrying, |form| {
                form.child(
                    quiet("cancel-manual-retry", theme.muted, cx)
                        .label("取消本次重试")
                        .on_click(
                            cx.listener(|view, _, window, cx| view.cancel_manual_retry(window, cx)),
                        ),
                )
            })
    }

    fn authentication_fields(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let method = self.form.method;
        let stored_password = self
            .form
            .target(cx)
            .ok()
            .as_ref()
            .and_then(|target| self.form.matching_asset(target))
            .and_then(|asset| asset.credential_id.as_ref())
            .is_some();
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_color(theme.muted)
                    .text_size(px(TEXT_SMALL))
                    .child("认证方式"),
            )
            .child(
                div().flex().flex_wrap().gap_1().children(
                    [
                        (AuthMethod::Password, "密码"),
                        (AuthMethod::PrivateKey, "私钥"),
                        (AuthMethod::Agent, "Agent"),
                        (AuthMethod::KeyboardInteractive, "交互"),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(index, (choice, label))| {
                        quiet(
                            ("connection-auth-method", index),
                            if method == choice {
                                theme.accent
                            } else {
                                theme.text
                            },
                            cx,
                        )
                        .label(label)
                        .aria_selected(method == choice)
                        .selected(method == choice)
                        .when(method == choice, |button| button.bg(theme.accent_soft))
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                if view.form.method != choice {
                                    view.form.clear_secrets(window, cx);
                                    view.form.method = choice;
                                    cx.notify();
                                }
                            },
                        ))
                    }),
                ),
            );
        if method == AuthMethod::Password {
            panel = panel.child(form_field(
                if stored_password {
                    "密码（留空使用已保存凭据）"
                } else {
                    "密码"
                },
                Input::new(&self.form.password)
                    .accessibility_id("password")
                    .content_type(InputContentType::Password),
                theme,
            ));
        } else if method == AuthMethod::PrivateKey {
            panel = panel
                .child(form_field(
                    "本机私钥文件",
                    Input::new(&self.form.private_key).accessibility_id("private-key"),
                    theme,
                ))
                .child(form_field(
                    "私钥口令（可选）",
                    Input::new(&self.form.passphrase)
                        .accessibility_id("passphrase")
                        .content_type(InputContentType::Password),
                    theme,
                ));
        }
        panel
    }

    #[cfg(debug_assertions)]
    fn fixture_button(
        &self,
        cx: &mut Context<Self>,
        rail: bool,
    ) -> gpui_kit::component::button::Button {
        let theme = WorkspaceTheme::read(cx);
        let label = if self.fixture.is_some() {
            "填入回环测试目标"
        } else {
            "启动回环测试服务"
        };
        let button = if rail {
            icon_button("start-loopback", IconName::Server, label, cx)
        } else {
            secondary("start-loopback", cx)
                .icon(icon(IconName::Server, 14., theme.muted))
                .label(label)
        };
        button.on_click(cx.listener(|view, _, window, cx| view.start_fixture(window, cx)))
    }

    fn focus_quick_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::Focusable;
        self.change_sidebar_preference(false, window);
        self.quick_connect.focus_handle(cx).focus(window, cx);
        cx.notify();
    }
}

fn asset_menu(
    menu: PopupMenu,
    owner: gpui_kit::WeakEntity<Workbench>,
    asset: &ConnectionAsset,
) -> PopupMenu {
    let managed_gateway = super::gateway::is_gateway_asset(asset);
    let edits = |label, operation| editor_menu_item(label, owner.clone(), operation);
    let id = asset.id.clone();
    let duplicate = {
        let owner = owner.clone();
        let id = id.clone();
        PopupMenuItem::new("复制资产元数据")
            .disabled(managed_gateway)
            .on_click(move |_, _, cx| {
                let _ = owner.update(cx, |view, cx| view.duplicate_sidebar_asset(&id, cx));
            })
    };
    let detached = {
        let owner = owner.clone();
        let id = id.clone();
        PopupMenuItem::new("在独立窗口打开").on_click(move |_, _, cx| {
            let _ = owner.update(cx, |view, cx| view.open_asset_workspace(&id, cx));
        })
    };
    let star = {
        let owner = owner.clone();
        let id = id.clone();
        PopupMenuItem::new(if asset_tree::favorite(asset) {
            "取消收藏"
        } else {
            "收藏资产"
        })
        .on_click(move |_, _, cx| {
            let _ = owner.update(cx, |view, cx| view.toggle_asset_favorite(&id, cx));
        })
    };
    let role = {
        let owner = owner.clone();
        let id = id.clone();
        PopupMenuItem::new("管理跳板角色…").on_click(move |_, window, cx| {
            let _ = owner.update(cx, |view, cx| {
                view.open_jump_center(super::jump_center::Page::Role(id.clone()), window, cx)
            });
        })
    };
    menu.item(edits("编辑连接", Operation::SaveAsset(Some(id.clone()))).disabled(managed_gateway))
        .item(role)
        .item(duplicate)
        .item(star)
        .separator()
        .item(edits("移动到分组…", Operation::MoveAsset(id.clone())))
        .item(detached)
        .separator()
        .item(
            edits(
                "删除连接",
                Operation::RemoveAsset {
                    id,
                    name: asset.name.clone(),
                },
            )
            .danger(),
        )
}

fn group_menu(
    menu: PopupMenu,
    owner: gpui_kit::WeakEntity<Workbench>,
    path: &str,
    snapshot: Option<Rc<ConnectionAssetStore>>,
) -> PopupMenu {
    let menu_item = |label, operation| editor_menu_item(label, owner.clone(), operation);
    let move_item = |label: &'static str, placement| {
        let owner = owner.clone();
        let path = path.to_owned();
        let snapshot = snapshot.clone();
        PopupMenuItem::new(label)
            .disabled(snapshot.is_none())
            .on_click(move |_, _, cx| {
                if let Some(snapshot) = &snapshot {
                    let _ = owner.update(cx, |view, cx| {
                        view.move_sidebar_group(&path, placement, snapshot, cx)
                    });
                }
            })
    };
    let jump_default = {
        let owner = owner.clone();
        let path = path.to_owned();
        PopupMenuItem::new("设置分组默认跳板…").disabled(path == UNGROUPED)
            .on_click(move |_, window, cx| {
                let _ = owner.update(cx, |view, cx| {
                    view.open_jump_center(super::jump_center::Page::Group(path.clone()), window, cx)
                });
            })
    };
    menu.item(menu_item(
        "在该组新增连接…",
        Operation::AddAssetInGroup(path.into()),
    ))
    .item(jump_default)
    .item(menu_item(
        "新建子分组…",
        Operation::CreateSubgroup(path.into()),
    ))
    .item(menu_item(
        "重命名分组…",
        Operation::RenameGroup(path.into()),
    ))
    .item(move_item("在同级中上移", GroupPlacement::Before))
    .item(move_item("在同级中下移", GroupPlacement::After))
    .separator()
    .item(menu_item("解散分组", Operation::DissolveGroup(path.into())).danger())
}

fn editor_menu_item(
    label: &'static str,
    owner: gpui_kit::WeakEntity<Workbench>,
    operation: Operation,
) -> PopupMenuItem {
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        let _ = owner.update(cx, |view, cx| {
            view.show_asset_editor(operation.clone(), window, cx)
        });
    })
}

fn quiet_row(id: impl Into<ElementId>, text: Hsla, cx: &App) -> Button {
    let theme = WorkspaceTheme::read(cx);
    let variant = theme
        .button_style(cx)
        .foreground(text)
        .hover(theme.hover)
        .active(theme.active);
    let variant = if text == theme.muted {
        variant.hover_foreground(theme.text)
    } else {
        variant
    };
    pointer_button(id)
        .small()
        .rounded(px(RADIUS))
        .custom(variant)
}

fn row_select_button(id: impl Into<ElementId>, text: Hsla, cx: &App) -> Button {
    let theme = WorkspaceTheme::read(cx);
    let variant = theme
        .button_style(cx)
        .foreground(text)
        .hover(transparent_black())
        .active(theme.active);
    pointer_button(id)
        .small()
        .rounded(px(RADIUS))
        .custom(variant)
}

fn row_icon_button(
    id: impl Into<ElementId>,
    name: IconName,
    label: &'static str,
    danger: bool,
    cx: &App,
) -> Button {
    let theme = WorkspaceTheme::read(cx);
    let variant = theme.button_style(cx).foreground(theme.muted);
    let variant = if danger {
        variant
            .hover_foreground(theme.danger)
            .hover(theme.danger_soft)
    } else {
        variant.hover_foreground(theme.text)
    };
    pointer_button(id)
        .xsmall()
        .compact()
        .rounded(px(RADIUS))
        .custom(variant)
        .icon(name)
        .accessibility_label(label)
        .tooltip(label)
}

fn count_badge(count: usize, theme: WorkspaceTheme) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .min_w(px(18.))
        .h(px(16.))
        .px_1()
        .rounded_full()
        .bg(theme.panel_alt)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(11.))
        .font_family(MONO_FONT)
        .text_color(theme.muted)
        .child(count.to_string())
}

fn active_bar(theme: WorkspaceTheme) -> impl IntoElement {
    div()
        .absolute()
        .left(px(2.))
        .top(px(8.))
        .h(px(16.))
        .w(px(3.))
        .bg(theme.accent)
        .rounded(px(2.))
}

fn form_field(label: &'static str, input: Input, theme: WorkspaceTheme) -> impl IntoElement {
    myshelltool_desktop::dialog_style::labeled_field(
        label,
        field(input.aria_label(label), theme, theme.control, theme.border),
    )
    .text_color(theme.text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_rows_preserve_visible_edges_and_spacer_height() {
        for (top, bottom, expected) in [
            (-34., 40., 0..0),
            (39., 40.5, 0..1),
            (40., 74., 0..1),
            (74., 108., 1..2),
            (74., 108.5, 1..3),
            (141., 230., 2..3),
            (142., 230., 3..3),
        ] {
            let mut rows = BackgroundRows {
                top,
                bottom,
                next: 4.,
                margin: 4.,
            };
            let range = rows.assets(0, 3);
            assert_eq!(range, expected);
            let mut height = 34. + range.len() as f32 * (32. + 2.);
            for count in [range.start, 3 - range.end] {
                if let Some(spacer) = skipped_height(count) {
                    height += 2. + spacer;
                }
            }
            assert_eq!(height, 136.);
            assert_eq!(rows.next, 140.);
        }
        assert_eq!(skipped_height(0), None);
    }

    #[test]
    fn background_rows_count_collapsed_headers_nested_gaps_and_filtered_assets() {
        let mut rows = BackgroundRows {
            top: 175.,
            bottom: 200.,
            next: 3.5,
            margin: 3.5,
        };
        assert_eq!(rows.assets(0, 1), 1..1);
        assert_eq!(rows.next, 71.5);
        // A collapsed or empty subgroup contributes only its gap, header and margin.
        assert_eq!(rows.assets(1, 0), 0..0);
        rows.next += rows.margin;
        assert_eq!(rows.next, 111.);
        // Searching forces expansion and uses the filtered list of direct matches.
        assert_eq!(rows.assets(1, 2), 0..2);
        rows.next += rows.margin * 2.;
        assert_eq!(rows.next, 222.);
        assert_eq!(rows.assets(0, 1_000), 0..0);
        assert_eq!(rows.next, 34_256.);
    }
}
