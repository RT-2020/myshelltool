use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, ThemeStyled as _,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    AppContext, Context, Entity, FocusHandle, Focusable, FontWeight, InputPreference,
    InteractiveElement, IntoElement, Modifiers, MouseButton, MouseDownEvent, ParentElement, Role,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Subscription, Window, deferred,
    div, px,
};
use myshelltool_desktop::theme::{MONO_FONT, WorkspaceTheme};

use super::{Mode, Row, Workbench};
use crate::ui::controls::{CONTROL_HEIGHT, RADIUS, TEXT_SMALL};

const SEARCH_LABEL: &str = "全局搜索";
const SEARCH_PLACEHOLDER: &str = "搜索连接、会话与文件";
const TITLE_SEARCH_HEIGHT: f32 = 26.;

pub(in crate::ui) struct TitleSearch {
    input: Entity<InputState>,
    open: bool,
    return_focus: Option<FocusHandle>,
    query: SharedString,
    rows: Vec<Row>,
    selected: usize,
    scroll: ScrollHandle,
    _subscriptions: [Subscription; 2],
}

impl TitleSearch {
    pub(in crate::ui) fn new(window: &mut Window, cx: &mut Context<Workbench>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(SEARCH_LABEL));
        let window_id = window.window_handle().window_id();
        let owner = cx.weak_entity();
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle().window_id() != window_id
                || event.input_preference != InputPreference::KeyBindings
            {
                return;
            }
            if let Some(key) = search_key(&event.keystroke.key, event.keystroke.modifiers) {
                let _ = owner.update(cx, |view, cx| {
                    if view.handle_title_search_key(key, window, cx) {
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                });
            }
        });
        let editing = cx.subscribe_in(
            &input,
            window,
            |view, input, event, window, cx| match event {
                InputEvent::Focus if input.focus_handle(cx).is_focused(window) => {
                    view.begin_title_search(window, cx);
                }
                InputEvent::Change
                    if view.title_search.open && input.focus_handle(cx).is_focused(window) =>
                {
                    view.refresh_title_search(cx);
                }
                InputEvent::Blur if !input.focus_handle(cx).is_focused(window) => {
                    view.close_title_search(window, cx);
                }
                _ => {}
            },
        );
        Self {
            input,
            open: false,
            return_focus: None,
            query: SharedString::default(),
            rows: Vec::new(),
            selected: 0,
            scroll: ScrollHandle::new(),
            _subscriptions: [keys, editing],
        }
    }

    fn has_dropdown(&self) -> bool {
        !self.rows.is_empty() || !self.query.trim().is_empty()
    }
}

impl Workbench {
    pub(in crate::ui) fn open_global_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.shortcuts_blocked(window, cx) {
            return;
        }
        let focus = self.title_search.input.focus_handle(cx);
        if !focus.is_focused(window) {
            self.title_search.return_focus = window.focused(cx);
            focus.focus(window, cx);
        }
        self.begin_title_search(window, cx);
    }

    fn begin_title_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.title_search.open && !self.shortcuts_blocked(window, cx) {
            self.title_search.open = true;
            self.refresh_title_search(cx);
        }
    }

    fn refresh_title_search(&mut self, cx: &mut Context<Self>) {
        let query = self.title_search.input.read(cx).value();
        self.title_search.rows = self.palette_rows(Mode::Search, &query, cx);
        self.title_search.query = query;
        self.title_search.selected = 0;
        self.title_search.scroll.scroll_to_top_of_item(0);
        cx.notify();
    }

    fn close_title_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.title_search.open {
            return;
        }
        self.title_search.open = false;
        self.title_search.return_focus = None;
        self.title_search.rows.clear();
        self.title_search.query = SharedString::default();
        self.title_search.input.update(cx, |input, cx| {
            if !input.value().is_empty() {
                input.set_value("", window, cx);
            }
        });
        cx.notify();
    }

    pub(in crate::ui) fn dismiss_title_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.title_search.open && self.title_search.input.focus_handle(cx).is_focused(window) {
            let previous = self
                .title_search
                .return_focus
                .take()
                .unwrap_or_else(|| self.workbench_focus.clone());
            previous.focus(window, cx);
        }
        self.close_title_search(window, cx);
    }

    pub(in crate::ui) fn title_search_open(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.title_search.open && !self.shortcuts_blocked(window, cx)
    }

    fn handle_title_search_key(
        &mut self,
        key: SearchKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.title_search_open(window, cx)
            || !self.title_search.input.focus_handle(cx).is_focused(window)
            || self.title_search.input.read(cx).is_composing()
        {
            return false;
        }
        match key {
            SearchKey::Dismiss => self.dismiss_title_search(window, cx),
            SearchKey::Commands => {
                self.dismiss_title_search(window, cx);
                self.show_palette(Mode::Commands, window, cx);
            }
            SearchKey::Choose | SearchKey::Previous | SearchKey::Next => {
                if self.title_search.rows.is_empty() {
                    return false;
                }
                let index = self.title_search.selected;
                match key {
                    SearchKey::Choose => {
                        let query = self.title_search.query.clone();
                        self.choose_title_search_row(index, &query, window, cx);
                    }
                    SearchKey::Previous => {
                        self.select_title_search_row(index.saturating_sub(1), cx)
                    }
                    SearchKey::Next => self.select_title_search_row(
                        (index + 1).min(self.title_search.rows.len() - 1),
                        cx,
                    ),
                    _ => unreachable!(),
                }
            }
        }
        true
    }

    fn select_title_search_row(&mut self, index: usize, cx: &mut Context<Self>) {
        if index != self.title_search.selected {
            self.title_search.selected = index;
            self.title_search.scroll.scroll_to_item(index);
            cx.notify();
        }
    }

    fn choose_title_search_row(
        &mut self,
        index: usize,
        rendered_query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.title_search_open(window, cx)
            || self.title_search.input.read(cx).value().as_ref() != rendered_query
            || self.title_search.query.as_ref() != rendered_query
            || index >= self.title_search.rows.len()
        {
            return;
        }
        let row = self.title_search.rows.remove(index);
        self.dismiss_title_search(window, cx);
        self.apply_palette_item(row.item, window, cx);
    }

    pub(in crate::ui) fn render_title_search(
        &self,
        window: &mut Window,
        show_shortcut: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let open = self.title_search_open(window, cx);
        let dropdown = open && self.title_search.has_dropdown();
        let placeholder = if show_shortcut {
            SEARCH_PLACEHOLDER
        } else {
            SEARCH_LABEL
        };
        self.title_search.input.update(cx, |input, cx| {
            if input.presentation().placeholder().as_ref() != placeholder {
                input.set_placeholder(placeholder, window, cx);
            }
        });
        let input = Input::new(&self.title_search.input)
            .id("connection-search")
            .aria_label(SEARCH_LABEL)
            .small()
            .appearance(false)
            .focus_bordered(false)
            .cleanable(true)
            .text_size(px(TEXT_SMALL))
            .size_full()
            .prefix(
                Icon::new(IconName::Search)
                    .size(px(14.))
                    .text_color(if open { theme.accent } else { theme.muted }),
            )
            .when(show_shortcut && !open, |input| {
                input.suffix(
                    div()
                        .px_1()
                        .rounded(px(4.))
                        .border_1()
                        .border_color(theme.border)
                        .font_family(MONO_FONT)
                        .text_size(px(11.))
                        .text_color(theme.muted)
                        .child("Ctrl K"),
                )
            });
        div()
            .id("title-search")
            .role(Role::ComboBox)
            .aria_label(SEARCH_LABEL)
            .aria_expanded(dropdown)
            .aria_keyshortcuts("Ctrl+K")
            .relative()
            .w_full()
            .h(px(TITLE_SEARCH_HEIGHT))
            .rounded(px(RADIUS))
            .border_1()
            .border_color(if open { theme.accent } else { theme.border })
            .bg(if open { theme.panel } else { theme.panel_alt })
            .when(!open, |field| {
                field
                    .hover(move |style| style.border_color(theme.border_strong))
                    .capture_any_mouse_down(cx.listener(
                        |view, event: &MouseDownEvent, window, cx| {
                            if event.button == MouseButton::Left
                                && !view.title_search.input.focus_handle(cx).is_focused(window)
                            {
                                view.title_search.return_focus = window.focused(cx);
                            }
                        },
                    ))
            })
            .when(open, |field| {
                field.on_mouse_down_out(cx.listener(
                    move |view, event: &MouseDownEvent, window, cx| {
                        if !dropdown || !view.title_search.scroll.bounds().contains(&event.position)
                        {
                            view.dismiss_title_search(window, cx);
                        }
                    },
                ))
            })
            .child(input)
            .when(dropdown, |field| {
                // Keep suggestions anchored to the field while painting above the workspace.
                field.child(deferred(self.render_title_suggestions(theme, cx)))
            })
    }

    fn render_title_suggestions(
        &self,
        theme: WorkspaceTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id("title-search-suggestions")
            .role(Role::ListBox)
            .aria_label("搜索建议")
            .absolute()
            .top(px(TITLE_SEARCH_HEIGHT + 4.))
            .left_0()
            .w_full()
            .min_w(px(250.))
            .max_h(px(300.))
            .popover_style(cx)
            .occlude()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&self.title_search.scroll)
            .capture_any_mouse_down(|_, window, _| window.prevent_default())
            .p_1()
            .text_color(theme.text)
            .when(self.title_search.rows.is_empty(), |list| {
                let message = format!("未找到与「{}」匹配的结果", self.title_search.query.trim());
                list.child(
                    div()
                        .id("title-search-empty")
                        .role(Role::Status)
                        .aria_label(message.clone())
                        .p_2()
                        .text_color(theme.muted)
                        .child(message),
                )
            })
            .children(
                self.title_search
                    .rows
                    .iter()
                    .enumerate()
                    .map(|(index, row)| {
                        let selected = index == self.title_search.selected;
                        let query = self.title_search.query.clone();
                        div()
                            .id(("title-search-option", index))
                            .role(Role::ListBoxOption)
                            .aria_label(row.label.clone())
                            .aria_selected(selected)
                            .when(selected, |option| {
                                option.aria_active_descendant().bg(theme.hover)
                            })
                            .cursor_pointer()
                            .rounded(px(RADIUS))
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .min_h(px(CONTROL_HEIGHT))
                            .px_2()
                            .text_size(px(TEXT_SMALL))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(row.label.clone()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(theme.muted)
                                    .child(row.detail.clone()),
                            )
                            .on_hover(cx.listener(move |view, hovered, _, cx| {
                                if *hovered && index < view.title_search.rows.len() {
                                    view.select_title_search_row(index, cx);
                                }
                            }))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.choose_title_search_row(index, &query, window, cx);
                            }))
                    }),
            )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SearchKey {
    Previous,
    Next,
    Choose,
    Dismiss,
    Commands,
}

fn search_key(key: &str, modifiers: Modifiers) -> Option<SearchKey> {
    if modifiers.alt || modifiers.platform {
        return None;
    }
    if modifiers.control && modifiers.shift && key == "p" {
        return Some(SearchKey::Commands);
    }
    if modifiers.control || modifiers.shift {
        return None;
    }
    match key {
        "up" => Some(SearchKey::Previous),
        "down" => Some(SearchKey::Next),
        "enter" => Some(SearchKey::Choose),
        "escape" => Some(SearchKey::Dismiss),
        _ => None,
    }
}
