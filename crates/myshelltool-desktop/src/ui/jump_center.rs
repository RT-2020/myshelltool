pub(super) mod presentation;

use gpui_kit::assets::IconName;
use gpui_kit::base::{Dialog, DialogBackdrop, DialogPopup};
use gpui_kit::component::{
    button::ButtonVariants,
    input::{Input, InputEvent, InputState},
    label::Label,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    AnyElement, AppContext, Context, Entity, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, ParentElement, ScrollHandle, StatefulInteractiveElement,
    Styled, Window, div, point, px,
};
use myshelltool_core::{ConnectionAsset, ConnectionAssetStore};
use myshelltool_desktop::theme::{ButtonCursorExt, WorkspaceTheme};

use super::{
    Target, Workbench,
    asset_editor::{JumpChoice, Operation},
    controls::*,
    jump,
    jump_batch::Batch,
};
use crate::jump_settings::{
    EntryIdentity, GroupRoute, JumpRole, JumpSettings, group_exists, jump_only, unique_asset,
};
use presentation::{empty, endpoint, label, status, warning};

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Page {
    Entries,
    Choose,
    Role(String),
    Group(String),
    Batch,
    #[cfg(all(feature = "gateway", windows))]
    Discover,
    #[cfg(all(feature = "gateway", windows))]
    Repair(String),
}

impl Page {
    fn has_search(&self) -> bool {
        matches!(self, Self::Entries | Self::Choose | Self::Group(_))
    }
}

pub(super) struct JumpCenter {
    pub(super) page: Option<Page>,
    pub(super) error: Option<String>,
    pub(super) batch: Option<Batch>,
    query: Entity<InputState>,
    focus: FocusHandle,
    restore: Option<FocusHandle>,
    scroll: ScrollHandle,
    #[cfg(all(feature = "gateway", windows))]
    repair: super::relay_discovery::ScopeFields,
}

impl JumpCenter {
    pub fn new(window: &mut Window, cx: &mut Context<Workbench>) -> Self {
        let query =
            cx.new(|cx| InputState::new(window, cx).placeholder("搜索名称、地址、账号或分组"));
        cx.subscribe(&query, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        Self {
            page: None,
            error: None,
            batch: None,
            query,
            focus: cx.focus_handle(),
            restore: None,
            scroll: ScrollHandle::new(),
            #[cfg(all(feature = "gateway", windows))]
            repair: super::relay_discovery::ScopeFields::new(window, cx),
        }
    }
}

impl Workbench {
    pub(super) fn open_jump_center(
        &mut self,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.jump_center.page.is_none() {
            if self.asset_book.refresh().is_err() {
                self.window_notice = Some("无法读取资产，跳板管理未打开。");
                cx.notify();
                return;
            }
            self.jump_center.restore = window.focused(cx);
        }
        #[cfg(all(feature = "gateway", windows))]
        {
            if page == Page::Discover && self.jump_center.page.as_ref() != Some(&Page::Discover) {
                self.enter_relay_discovery(window, cx);
            } else if page != Page::Discover {
                self.relay_discovery.stop();
            }
            if matches!(page, Page::Repair(_)) {
                self.jump_center.repair = super::relay_discovery::ScopeFields::new(window, cx);
            }
        }
        let preserve_search = matches!(
            (&self.jump_center.page, &page),
            (Some(Page::Role(_)), Page::Entries) | (Some(Page::Batch), Page::Group(_))
        ) || self.jump_center.page.as_ref() == Some(&page);
        let has_search = page.has_search();
        self.jump_center.page = Some(page);
        self.jump_center.error = None;
        self.jump_center.scroll.set_offset(point(px(0.), px(0.)));
        if has_search && !preserve_search {
            self.jump_center
                .query
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        if has_search {
            self.jump_center.query.focus_handle(cx).focus(window, cx);
        } else {
            self.jump_center.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn back_from_jump_center(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = match self.jump_center.page.as_ref() {
            Some(Page::Role(_)) => Some(Page::Entries),
            Some(Page::Batch) => self
                .jump_center
                .batch
                .take()
                .map(|batch| Page::Group(batch.group)),
            #[cfg(all(feature = "gateway", windows))]
            Some(Page::Repair(id)) => Some(Page::Role(id.clone())),
            _ => None,
        };
        if let Some(next) = next {
            self.open_jump_center(next, window, cx);
        } else {
            self.close_jump_center(window, cx);
        }
    }

    pub(super) fn close_jump_center(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(all(feature = "gateway", windows))]
        self.relay_discovery.stop();
        self.jump_center.page = None;
        self.jump_center.batch = None;
        if let Some(focus) = self.jump_center.restore.take() {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn guard_jump_change(
        &self,
        asset: &ConnectionAsset,
        deleting: bool,
    ) -> Result<(), String> {
        deny_if_referenced(self.asset_book.entries(), asset)?;
        let settings = self.asset_book.jump_settings()?;
        let groups = settings.linked_groups(&asset.id).collect::<Vec<_>>();
        if !groups.is_empty() {
            return Err(format!(
                "请先解除以下分组对该入口的默认设置：{}",
                groups.join("、")
            ));
        }
        if deleting && settings.relay(asset).is_some() {
            return Err("请先解除该入口与局域网网关的关联。".into());
        }
        Ok(())
    }

    fn change_jump_role(&mut self, id: &str, role: Option<JumpRole>, cx: &mut Context<Self>) {
        let result = self.asset_book.change_jump_settings(|store, settings| {
            let asset = unique_asset(&store.assets, id).ok_or("未找到唯一的连接资产。")?;
            if super::gateway::is_gateway_asset(asset) {
                return Err("专用网关的角色由网关向导管理。".into());
            }
            if role.is_none() {
                deny_if_referenced(store, asset)?;
                if settings.linked_groups(id).next().is_some() {
                    return Err("该入口仍为分组默认跳板，请先解除默认设置。".into());
                }
            }
            settings.set_role(asset, role);
            Ok(())
        });
        self.complete_jump_change(result, cx);
    }

    fn set_group_route(&mut self, group: &str, route: Option<GroupRoute>, cx: &mut Context<Self>) {
        let result = self.asset_book.change_jump_settings(|store, settings| {
            if !group_exists(store, group) {
                return Err("找不到该分组，请刷新后重试。".into());
            }
            if let Some(GroupRoute::Jump(ref entry)) = route {
                let asset = entry
                    .resolve(&store.assets)
                    .ok_or("所选跳板已变化，请重新选择。")?;
                // Validate the selected endpoint and chain without imposing a synthetic target scope.
                let no_target = Target {
                    host: String::new(),
                    port: 0,
                    username: String::new(),
                };
                let chain =
                    jump::ordered_assets(&store.assets, &jump::reference(asset), &no_target)?;
                if chain.last().is_none_or(|hop| hop.id != entry.id) {
                    return Err("无法唯一识别该跳板。".into());
                }
            }
            settings.set_default(group, route);
            Ok(())
        });
        self.complete_jump_change(result, cx);
    }

    fn complete_jump_change(&mut self, result: Result<(), String>, cx: &mut Context<Self>) {
        self.jump_center.error = result.as_ref().err().cloned();
        if result.is_ok() {
            self.publish_jump_view_changed(cx);
        }
        cx.notify();
    }

    fn preview_jump_batch(&mut self, group: &str, window: &mut Window, cx: &mut Context<Self>) {
        let result = self
            .asset_book
            .jump_settings()
            .map_err(str::to_owned)
            .and_then(|settings| {
                Batch::preview(
                    self.asset_book.entries(),
                    settings,
                    group,
                    self.identity_store.as_ref().map_err(Clone::clone)?,
                )
            });
        match result {
            Ok(batch) => {
                self.jump_center.batch = Some(batch);
                self.open_jump_center(Page::Batch, window, cx);
            }
            Err(error) => {
                self.jump_center.error = Some(error);
                cx.notify();
            }
        }
    }

    fn apply_jump_batch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(batch) = &self.jump_center.batch else {
            return;
        };
        let group = batch.group.clone();
        let result = self
            .identity_store
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|identity| {
                self.asset_book
                    .change_with_jump_settings(|assets, settings| {
                        batch.apply(assets, settings, identity)
                    })
            });
        match result {
            Ok(()) => {
                self.publish_assets_changed(cx);
                self.jump_center.batch = None;
                self.open_jump_center(Page::Group(group), window, cx);
                self.window_notice = Some("已更新所选主机的连接路径。");
            }
            Err(error) => {
                self.jump_center.error = Some(error);
                cx.notify();
            }
        }
    }

    pub(super) fn render_jump_center(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = &self.jump_center;
        let page = state.page.as_ref()?;
        let theme = WorkspaceTheme::read(cx);
        let size = dialog_size(window.viewport_size(), 760.);
        let title = match page {
            Page::Entries => "网关与跳板",
            Page::Choose => "选择跳板",
            Page::Role(_) => "管理跳板角色",
            Page::Group(_) => "分组默认跳板",
            Page::Batch => "确认批量应用跳板",
            #[cfg(all(feature = "gateway", windows))]
            Page::Discover => "网关与跳板",
            #[cfg(all(feature = "gateway", windows))]
            Page::Repair(_) => "核对旧网关",
        };
        let compact = size.width < px(540.);
        let body = match page {
            Page::Entries | Page::Choose | Page::Group(_) => {
                self.jump_entries(page, compact, theme, cx)
            }
            Page::Role(id) => self.jump_role_view(id, theme, cx),
            Page::Batch => self.jump_batch_view(compact, theme, cx),
            #[cfg(all(feature = "gateway", windows))]
            Page::Discover => self.relay_discovery_view(compact, theme, cx),
            #[cfg(all(feature = "gateway", windows))]
            Page::Repair(id) => self.jump_center.repair.render(id, theme, cx),
        };
        let weak = cx.weak_entity();
        let header = self.jump_center_header(page, title, theme, cx);
        let footer = self.jump_center_footer(page, theme, cx);
        Some(
            Dialog::new(cx)
                .open(true)
                .focus_handle(state.focus.clone())
                .accessibility_label(title)
                .close_on_backdrop_press(false)
                .on_cancel(move |_, window, cx| {
                    let _ = weak.update(cx, |view, cx| view.back_from_jump_center(window, cx));
                    true
                })
                .backdrop(DialogBackdrop::new().absolute().inset_0().bg(theme.scrim))
                .popup(
                    DialogPopup::new()
                        .w(size.width)
                        .max_w_full()
                        .h((window.viewport_size().height - px(48.)).clamp(px(0.), px(540.)))
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .rounded(px(8.))
                        .bg(theme.panel)
                        .border_1()
                        .border_color(theme.border)
                        .text_color(theme.text)
                        .child(header)
                        .child(
                            div()
                                .id("jump-center-scroll")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .track_scroll(&state.scroll)
                                .px_4()
                                .py_3()
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap_3()
                                        .children(
                                            state
                                                .error
                                                .as_ref()
                                                .map(|error| warning(error.clone(), theme)),
                                        )
                                        .children(
                                            self.asset_book
                                                .jump_settings()
                                                .err()
                                                .map(|error| warning(error.into(), theme)),
                                        )
                                        .child(body),
                                ),
                        )
                        .child(footer),
                )
                .into_any_element(),
        )
    }

    fn jump_center_header(
        &self,
        page: &Page,
        title: &'static str,
        theme: WorkspaceTheme,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let mut header = div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.panel_alt)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_3()
                    .child(icon(IconName::Network, 18., theme.accent))
                    .child(
                        Label::new(title)
                            .text_size(px(18.))
                            .font_weight(FontWeight::SEMIBOLD),
                    ),
            );
        #[cfg(all(feature = "gateway", windows))]
        if matches!(page, Page::Entries | Page::Discover) {
            let tabs = [
                (Page::Entries, "本机入口", "jump-tab-entries"),
                (Page::Discover, "局域网网关", "browse-lan-relays"),
            ];
            header = header.child(div().flex().flex_wrap().gap_2().px_4().pb_2().children(
                tabs.into_iter().map(|(destination, name, id)| {
                    let active = *page == destination;
                    quiet(id, theme.text, cx)
                        .label(name)
                        .h(px(34.))
                        .aria_selected(active)
                        .when(active, |button| button.bg(theme.accent_soft))
                        .on_click(cx.listener(move |view, _, window, cx| {
                            if view.jump_center.page.as_ref() != Some(&destination) {
                                view.open_jump_center(destination.clone(), window, cx);
                            }
                        }))
                }),
            ));
        }
        if page.has_search() {
            header = header.child(
                div().w_full().max_w(px(392.)).px_4().pb_3().child(
                    Input::new(&self.jump_center.query)
                        .accessibility_id("search-jump-entries")
                        .prefix(icon(IconName::Search, 14., theme.muted)),
                ),
            );
        }
        header
    }

    fn jump_center_footer(
        &self,
        page: &Page,
        theme: WorkspaceTheme,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let mut footer = dialog_footer(theme);
        match page {
            Page::Batch => {
                let selected = self
                    .jump_center
                    .batch
                    .as_ref()
                    .map_or(0, |batch| batch.selected.len());
                footer =
                    footer
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .child(label(format!("已选 {selected} 台主机"), theme)),
                        )
                        .child(
                            secondary("cancel-jump-batch", cx)
                                .label("返回分组")
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.back_from_jump_center(window, cx)
                                })),
                        )
                        .child(
                            primary("apply-jump-batch")
                                .label("确认更新路径")
                                .disabled_with_cursor(selected == 0)
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.apply_jump_batch(window, cx)
                                })),
                        );
            }
            Page::Role(_) => {
                footer = footer.child(
                    secondary("jump-back-to-entries", cx)
                        .label("返回跳板列表")
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.back_from_jump_center(window, cx)
                        })),
                );
            }
            _ => {}
        }
        footer.child(
            secondary("close-jump-center", cx)
                .label(if *page == Page::Choose {
                    "取消"
                } else {
                    "关闭"
                })
                .on_click(cx.listener(|view, _, window, cx| view.close_jump_center(window, cx))),
        )
    }

    fn jump_entries(
        &self,
        page: &Page,
        compact: bool,
        theme: WorkspaceTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let book = self.asset_book.entries();
        let prefs = self.asset_book.jump_settings().ok();
        let query = self
            .jump_center
            .query
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let choosing = *page == Page::Choose;
        let grouping = matches!(page, Page::Group(_));
        let mut content = div().flex().flex_col().gap_3();
        let mut actions = div().flex().flex_wrap().items_center().gap_2();
        if choosing {
            let choice = |label, id, choice: JumpChoice| {
                secondary(id, cx)
                    .label(label)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.set_editor_jump(choice.clone(), cx);
                        view.close_jump_center(window, cx);
                    }))
            };
            actions = actions
                .child(choice("直连", "choose-direct", JumpChoice::Direct))
                .child(choice(
                    "使用分组默认跳板",
                    "choose-group-route",
                    JumpChoice::GroupDefault,
                ));
        }
        if !grouping {
            let add = if choosing {
                secondary("create-ssh-jump", cx)
            } else {
                primary("create-ssh-jump")
            };
            actions = actions.child(add.label("新增 SSH 跳板").on_click(cx.listener(
                |view, _, window, cx| {
                    view.close_jump_center(window, cx);
                    view.begin_new_jump(window, cx);
                },
            )));
            #[cfg(all(feature = "gateway", windows))]
            {
                actions = actions.child(
                    secondary("jump-gateway-wizard", cx)
                        .label("网关向导")
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.close_jump_center(window, cx);
                            view.open_gateway_for_jump(choosing, None, window, cx);
                        })),
                );
            }
        }
        if let Page::Group(group) = page {
            let current = prefs.and_then(|settings| settings.default_for(group));
            let summary = match current {
                Some((source, GroupRoute::Jump(entry))) => entry
                    .resolve(&book.assets)
                    .map_or(format!("「{source}」的默认跳板待核对"), |asset| {
                        format!("「{source}」默认使用 {}", asset.name)
                    }),
                Some((source, GroupRoute::Direct)) => format!("「{source}」默认直连"),
                None => "尚未设置默认路径".into(),
            };
            content = content.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .rounded(px(6.))
                    .bg(theme.panel_alt)
                    .p_3()
                    .child(
                        Label::new(group.clone())
                            .text_size(px(TEXT_BODY))
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(jump_note(summary, theme.muted))
                    .child(jump_note(
                        "默认值仅用于新增主机。立即调整已有主机时，可以预览后逐台勾选。".into(),
                        theme.muted,
                    )),
            );
            for (id, label, route) in [
                ("group-route-inherit", "沿用上级设置", None),
                ("group-route-direct", "设置为直连", Some(GroupRoute::Direct)),
            ] {
                let group = group.clone();
                actions = actions.child(secondary(id, cx).label(label).on_click(cx.listener(
                    move |view, _, _, cx| {
                        view.set_group_route(&group, route.clone(), cx);
                    },
                )));
            }
            let group = group.clone();
            actions = actions.child(
                primary("preview-group-jump")
                    .label("应用到所选主机")
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.preview_jump_batch(&group, window, cx)
                    })),
            );
        }
        content = content.child(actions);
        let target = choosing.then(|| self.editor_route_target(cx)).flatten();
        let dependencies = jump::Dependencies::new(&book.assets);
        let mut rows: Vec<_> = book.assets.iter()
            .filter(|asset| super::asset_tree::asset_matches(asset, &query))
            .filter_map(|asset| {
                let refs = dependencies.for_entry(asset);
                let listed = super::gateway::is_gateway_asset(asset)
                    || prefs.and_then(|prefs| prefs.role(asset)).is_some() || !refs.is_empty();
                if !listed && grouping {
                    return None;
                }
                let result = target.as_ref().map(|target| jump::checked_choice(&book.assets, target, &EntryIdentity::of(asset)));
                let recommendation = target.as_ref().and_then(|target| {
                    if !listed || result.as_ref().is_none_or(Result::is_err) { return None; }
                    let is_default = prefs.and_then(|prefs| prefs.default_for(&target.group))
                        .is_some_and(|(_, route)| matches!(route, GroupRoute::Jump(item) if item.id == asset.id));
                    let relation = book.assets.iter().any(|item| Target::from_asset(item) == Target::from_asset(target)
                        && item.group == target.group && myshelltool_core::jump_chain::jump_host_of(item).is_some_and(|value| {
                            myshelltool_core::jump_chain::parse_jump_host(value).ok().is_some_and(|(host, port)| host == asset.host && port == asset.port)
                        }));
                    if is_default {
                        Some("分组的默认跳板")
                    } else if relation {
                        Some("已有同身份、同分组的连接路径")
                    } else if super::gateway::is_gateway_asset(asset) {
                        Some("目标在已核对的网关范围内")
                    } else {
                        None
                    }
                });
                Some((asset, refs, listed, result, recommendation))
            }).collect();
        rows.sort_by_key(|(_, _, listed, _, recommendation)| (recommendation.is_none(), !*listed));
        let mut shown = 0usize;
        for (asset, refs, listed, result, recommendation) in rows {
            if !listed && !choosing && query.is_empty() {
                continue;
            }
            let name = asset.name.clone();
            let id = asset.id.clone();
            let asset_id = id.clone();
            let group = if let Page::Group(group) = page {
                Some(group.clone())
            } else {
                None
            };
            let entry = EntryIdentity::of(asset);
            let gateway = super::gateway::is_gateway_asset(asset);
            let role = if jump_only(asset, prefs) {
                "仅作跳板"
            } else if listed {
                "兼用"
            } else {
                "普通主机"
            };
            let mut metadata = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(status(role, gateway, theme))
                .child(label(format!("{} 台主机引用", refs.len()), theme).text_color(theme.muted));
            if !asset.group.is_empty() {
                metadata =
                    metadata.child(label(asset.group.clone(), theme).text_color(theme.muted));
            }
            let issue = result.and_then(Result::err);
            let action = secondary(("jump-entry", shown), cx)
                .label(if choosing {
                    "使用"
                } else if grouping {
                    "设为默认"
                } else {
                    "详情"
                })
                .disabled_with_cursor(choosing && issue.is_some())
                .on_click(cx.listener(move |view, _, window, cx| {
                    if choosing {
                        view.set_editor_jump(JumpChoice::Entry(entry.clone()), cx);
                        view.close_jump_center(window, cx);
                    } else if let Some(group) = &group {
                        view.set_group_route(group, Some(GroupRoute::Jump(entry.clone())), cx);
                    } else {
                        view.open_jump_center(Page::Role(asset_id.clone()), window, cx);
                    }
                }));
            let mark = if gateway {
                IconName::Network
            } else {
                IconName::Server
            };
            let identity = div()
                .min_w_0()
                .flex_1()
                .flex()
                .items_start()
                .gap_2()
                .child(
                    div()
                        .size(px(32.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .bg(if gateway {
                            theme.accent_soft
                        } else {
                            theme.panel_alt
                        })
                        .child(icon(
                            mark,
                            16.,
                            if gateway { theme.accent } else { theme.muted },
                        )),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            Label::new(name)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_size(px(TEXT_BODY)),
                        )
                        .child(
                            endpoint(Target::from_asset(asset).title(), theme)
                                .text_color(theme.muted),
                        ),
                );
            let row = div()
                .id(("jump-entry-row", shown))
                .flex()
                .flex_col()
                .min_w_0()
                .gap_2()
                .rounded(px(6.))
                .border_1()
                .border_color(theme.border)
                .px_3()
                .py_2();
            let headline = div().flex().items_center().gap_3().child(identity);
            let row = if compact {
                row.child(headline.child(action)).child(metadata)
            } else {
                row.child(headline.child(metadata.max_w(px(250.))).child(action))
            };
            let row = row
                .children(recommendation.map(|reason| jump_note(reason.into(), theme.muted)))
                .children(issue.map(|reason| warning(reason, theme)));
            content = content.child(row);
            shown += 1;
        }
        if shown == 0 {
            let (title, hint, symbol) = if !query.is_empty() {
                (
                    "没有匹配的入口",
                    "试试其他名称、连接地址或分组。",
                    IconName::Search,
                )
            } else if grouping {
                (
                    "暂无可用跳板",
                    "可以设置直连，或先在「网关与跳板」添加入口。",
                    IconName::Network,
                )
            } else {
                (
                    "暂无已保存的跳板",
                    "新增 SSH 跳板，或搜索现有的主机来设置跳板角色。",
                    IconName::Server,
                )
            };
            content = content.child(empty(title, hint, symbol, theme));
        }
        content.into_any_element()
    }

    fn jump_role_view(
        &self,
        id: &str,
        theme: WorkspaceTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let assets = &self.asset_book.entries().assets;
        let Some(asset) = unique_asset(assets, id) else {
            return jump_note("未找到唯一的入口，资产可能已修改。".into(), theme.warn)
                .into_any_element();
        };
        let prefs = self.asset_book.jump_settings().ok();
        let gateway = super::gateway::is_gateway_asset(asset);
        let role = if jump_only(asset, prefs) {
            "仅作跳板"
        } else if prefs.and_then(|s| s.role(asset)).is_some()
            || !jump::dependents(assets, asset).is_empty()
        {
            "兼用"
        } else {
            "普通主机"
        };
        let dependents: Vec<_> = jump::dependents(assets, asset)
            .iter()
            .map(|item| item.name.clone())
            .collect();
        let mut body = div().flex().flex_col().gap_3().child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .rounded(px(8.))
                .bg(theme.panel_alt)
                .p_4()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(icon(
                            if gateway {
                                IconName::Network
                            } else {
                                IconName::Server
                            },
                            20.,
                            theme.accent,
                        ))
                        .child(
                            div().flex_1().min_w_0().child(
                                Label::new(asset.name.clone())
                                    .text_size(px(18.))
                                    .font_weight(FontWeight::SEMIBOLD),
                            ),
                        )
                        .child(status(format!("当前角色 · {role}"), gateway, theme)),
                )
                .child(endpoint(Target::from_asset(asset).title(), theme))
                .child(jump_note(
                    if asset.last_connected.is_empty() {
                        "暂无连接记录".into()
                    } else {
                        format!("最近一次成功连接 · {}", asset.last_connected)
                    },
                    theme.muted,
                )),
        );
        if !dependents.is_empty() {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_1()
                    .child(
                        label(format!("引用此入口的主机（{}）", dependents.len()), theme)
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(jump_note(dependents.join("、"), theme.muted)),
            );
        }
        if let Some(settings) = prefs {
            let groups: Vec<_> = settings.linked_groups(id).collect();
            if !groups.is_empty() {
                body = body.child(jump_note(
                    format!("用于分组默认值 · {}", groups.join("、")),
                    theme.muted,
                ));
            }
        }
        let asset_id = id.to_owned();
        let mut actions = div().flex().flex_wrap().items_center().gap_2();
        if gateway {
            #[cfg(all(feature = "gateway", windows))]
            {
                let repair = myshelltool_desktop::gateway_panel::gateway_scope(asset).is_err();
                if repair {
                    body = body.child(warning("待核对允许目标，现有引用已保留。".into(), theme));
                }
                actions = actions.child(
                    secondary("manage-gateway-entry", cx)
                        .label(if repair {
                            "核对旧网关"
                        } else {
                            "网关向导"
                        })
                        .on_click(cx.listener(move |view, _, window, cx| {
                            if repair {
                                view.open_jump_center(Page::Repair(asset_id.clone()), window, cx);
                            } else {
                                view.close_jump_center(window, cx);
                                view.open_gateway_for_jump(false, None, window, cx);
                            }
                        })),
                );
                if let Some(link) = prefs.and_then(|settings| settings.relay(asset)) {
                    body = body.child(jump_note(
                        format!("关联网关 · {} · {}", link.instance, link.address),
                        theme.muted,
                    ));
                    let id = asset.id.clone();
                    actions = actions.child(
                        secondary("unlink-relay-entry", cx)
                            .label("解除网关关联")
                            .on_click(cx.listener(move |view, _, _, cx| {
                                let result = view.asset_book.change_jump_settings(|_, settings| {
                                    settings.unlink_relay(&id);
                                    Ok(())
                                });
                                view.complete_jump_change(result, cx);
                            })),
                    );
                }
            }
        } else {
            let current = prefs.and_then(|settings| settings.role(asset));
            for (button_id, label, role) in [
                ("jump-role-shared", "兼作跳板", Some(JumpRole::Shared)),
                ("jump-role-only", "仅作跳板", Some(JumpRole::JumpOnly)),
                ("jump-role-normal", "移除跳板角色", None),
            ] {
                let id = asset_id.clone();
                actions = actions.child(
                    secondary(button_id, cx)
                        .label(label)
                        .aria_selected(role.is_some() && role == current)
                        .when(role.is_some() && role == current, |button| {
                            button.bg(theme.accent_soft)
                        })
                        .on_click(
                            cx.listener(move |view, _, _, cx| view.change_jump_role(&id, role, cx)),
                        ),
                );
            }
            let id = asset.id.clone();
            actions = actions.child(secondary("edit-ssh-jump", cx).label("编辑连接").on_click(
                cx.listener(move |view, _, window, cx| {
                    view.close_jump_center(window, cx);
                    view.show_asset_editor(Operation::SaveAsset(Some(id.clone())), window, cx);
                }),
            ));
        }
        let id = asset.id.clone();
        let name = asset.name.clone();
        let delete = secondary("delete-jump-entry", cx)
            .label("删除资产")
            .danger()
            .on_click(cx.listener(move |view, _, window, cx| {
                view.close_jump_center(window, cx);
                view.show_asset_editor(
                    Operation::RemoveAsset {
                        id: id.clone(),
                        name: name.clone(),
                    },
                    window,
                    cx,
                );
            }));
        body.child(actions)
            .child(
                div()
                    .border_t_1()
                    .border_color(theme.border)
                    .pt_3()
                    .flex()
                    .justify_end()
                    .child(delete),
            )
            .into_any_element()
    }

    fn jump_batch_view(
        &self,
        compact: bool,
        theme: WorkspaceTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(batch) = &self.jump_center.batch else {
            return jump_note("请重新预览。".into(), theme.muted).into_any_element();
        };
        let available = batch.rows.iter().filter(|row| row.issue.is_none()).count();
        let mut content = div().flex().flex_col().gap_3().child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    Label::new(batch.group.clone())
                        .text_size(px(TEXT_BODY))
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .child(
                    label(
                        format!(
                            "{available} 台可更新 · {} 台无需更新或受限",
                            batch.rows.len() - available
                        ),
                        theme,
                    )
                    .text_color(theme.muted),
                ),
        );
        if batch.rows.is_empty() {
            content = content.child(empty(
                "分组内没有可预览的主机",
                "返回分组核对当前范围。",
                IconName::Server,
                theme,
            ));
        }
        for (index, row) in batch.rows.iter().enumerate() {
            let id = row.id.clone();
            let selected = batch.selected.contains(&id);
            let path = |title, value: &str, next| {
                div()
                    .id(if next { "proposed-jump-path" } else { "current-jump-path" })
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .rounded(px(6.))
                    .bg(if next {
                        theme.accent_soft
                    } else {
                        theme.panel_alt
                    })
                    .px_3()
                    .py_2()
                    .child(label(title, theme).font_weight(FontWeight::SEMIBOLD))
                    .child(
                        label(value.to_owned(), theme)
                            .font_family(myshelltool_desktop::theme::MONO_FONT),
                    )
            };
            let comparison = div()
                .flex()
                .gap_2()
                .when(compact || row.issue.is_some(), |row| row.flex_col())
                .child(path("当前路径", &row.old_path, false))
                .children(
                    row.issue
                        .is_none()
                        .then(|| path("拟用路径", &row.new_path, true)),
                );
            content = content.child(
                div()
                    .id(("jump-batch-row", index))
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .gap_2()
                    .p_3()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(if selected { theme.accent } else { theme.border })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(div().min_w_0().flex_1().child(
                                Label::new(row.name.clone()).font_weight(FontWeight::SEMIBOLD),
                            ))
                            .child(
                                secondary(("select-jump-batch", index), cx)
                                    .label(if row.issue.is_some() {
                                        "不可选择"
                                    } else if selected {
                                        "取消选择"
                                    } else {
                                        "选择"
                                    })
                                    .aria_selected(selected)
                                    .disabled_with_cursor(row.issue.is_some())
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        if let Some(batch) = view.jump_center.batch.as_mut() {
                                            if !batch.selected.remove(&id) {
                                                batch.selected.insert(id.clone());
                                            }
                                            cx.notify();
                                        }
                                    })),
                            ),
                    )
                    .child(comparison)
                    .children(
                        row.issue
                            .as_ref()
                            .map(|issue| warning(issue.clone(), theme)),
                    )
                    .when(!row.affected.is_empty(), |card| {
                        card.child(warning(
                            format!("此路径还会影响 · {}", row.affected.join("、")),
                            theme,
                        ))
                    }),
            );
        }
        content.into_any_element()
    }
}

#[track_caller]
pub(super) fn jump_note(text: String, color: gpui_kit::Hsla) -> gpui_kit::Div {
    div()
        .min_w_0()
        .child(Label::new(text).text_size(px(TEXT_SMALL)).text_color(color))
}

fn deny_if_referenced(book: &ConnectionAssetStore, asset: &ConnectionAsset) -> Result<(), String> {
    let refs = jump::dependents(&book.assets, asset);
    if refs.is_empty() {
        return Ok(());
    }
    let names = refs
        .iter()
        .map(|asset| asset.name.as_str())
        .collect::<Vec<_>>();
    Err(format!(
        "仍有主机引用该入口，请先改绑：{}",
        names.join("、")
    ))
}

pub(super) fn guard_group_change(settings: &JumpSettings, group: &str) -> Result<(), String> {
    let groups = settings.groups_under(group).collect::<Vec<_>>();
    if groups.is_empty() {
        return Ok(());
    }
    Err(format!(
        "请先清除或改绑以下分组的默认路径：{}",
        groups.join("、")
    ))
}

pub(super) fn guard_duplicate_jump_endpoint(
    book: &ConnectionAssetStore,
    next: &ConnectionAsset,
) -> Result<(), String> {
    deny_if_referenced(book, next)
}
