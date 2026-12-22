use std::{
    cell::Cell,
    ops::Range,
    ops::RangeInclusive,
    time::{Duration, Instant},
};

use alacritty_terminal::{
    grid::Scroll,
    index::{Direction, Point as CellPoint},
    selection::{Selection, SelectionType},
    term::TermMode,
};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::ContextMenuExt;
use gpui_kit::{
    App, AppContext, Bounds, ClipboardItem, Context, ElementInputHandler, Entity,
    EntityInputHandler, EventEmitter, FocusHandle, Font, InteractiveElement, IntoElement,
    KeyDownEvent, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement, Pixels, Point, PromptButton, PromptLevel, Render, ScrollEvent,
    StatefulInteractiveElement, Styled, Subscription, Task, UTF16Selection, Window, canvas, div,
    px,
};

use super::{
    input::{
        KeyModifiers, PASTE_FRAME_BYTES, PasteDisposition, classify_paste, encode_key,
        encode_mouse, encode_paste,
    },
    model::{SearchError, SearchMatches, SearchOptions, TerminalModel, TerminalSize},
    overlays::{SearchToggle, open_paste_confirmation, search_overlay},
    paint::{Geometry, PaintState, paint_grid, terminal_font},
    web_links::Link,
};
use crate::theme::WorkspaceTheme;

const MAX_PASTE_BYTES: usize = crate::transport::MAX_INPUT_BYTES - PASTE_FRAME_BYTES;
const CURSOR_BLINK_INTERVAL: Duration = Duration::from_millis(600);

pub enum TerminalEvent {
    /// Text, paste and key input.
    Input(Vec<u8>),
    /// Terminal protocol replies and mouse reports.
    ProtocolReport(Vec<u8>),
    CopyHost,
    Resize {
        columns: u16,
        rows: u16,
    },
    FontZoom(i8),
}

#[derive(PartialEq, Eq)]
pub struct TerminalPreferences<'a> {
    pub font_family: Option<&'a str>,
    pub font_size: u8,
    pub line_height_tenths: u8,
    pub scrollback_lines: usize,
    pub mouse_reporting: bool,
    pub middle_scroll: bool,
}

struct Search {
    input: Entity<InputState>,
    _subscription: Subscription,
    visible: bool,
    options: SearchOptions,
    results: Option<Result<SearchMatches, SearchError>>,
    index: Option<usize>,
}

impl Search {
    fn invalidate(&mut self) {
        self.results = None;
        self.index = None;
    }

    fn matched(&self) -> Option<&RangeInclusive<CellPoint>> {
        self.results
            .as_ref()?
            .as_ref()
            .ok()?
            .ranges
            .get(self.index?)
    }

    fn status(&self, cx: &App) -> (String, bool) {
        match self.results.as_ref() {
            Some(Ok(matches)) if !matches.ranges.is_empty() => (
                format!(
                    "{}/{}{}",
                    self.index.map_or(0, |index| index + 1),
                    matches.ranges.len(),
                    if matches.truncated { "+" } else { "" },
                ),
                false,
            ),
            Some(Ok(_)) if !self.input.read(cx).value().is_empty() => ("未匹配".into(), true),
            Some(Err(SearchError::TooLong)) => ("查询过长".into(), true),
            Some(Err(SearchError::InvalidRegex)) => ("正则无效或过于复杂".into(), true),
            None if !self.input.read(cx).value().is_empty() => ("按回车刷新".into(), false),
            _ => (String::new(), false),
        }
    }
}

#[derive(Default)]
struct Composition {
    text: String,
    selection: Range<usize>,
}

pub struct TerminalView {
    terminal: TerminalModel,
    focus: FocusHandle,
    font: Font,
    preferred_font: Option<String>,
    font_size: gpui_kit::Pixels,
    line_height: f32,
    scrollback_lines: Option<usize>,
    geometry: Cell<Option<Geometry>>,
    composition: Composition,
    search: Option<Search>,
    paste_pending: bool,
    sync_task: Option<Task<()>>,
    cursor_visible: bool,
    cursor_blink: Option<Task<()>>,
    selection_dragging: bool,
    remote_mouse_button: Option<MouseButton>,
    last_mouse_cell: Option<CellPoint>,
    scroll_remainder: f32,
    mouse_reporting: bool,
    middle_scroll: bool,
    middle_scroll_anchor: Option<Pixels>,
    web_revision: u64,
    web_click: Option<link_actions::Click>,
    web_dialog: Option<gpui_kit::component::dialog::DialogId>,
    #[cfg(feature = "test-support")]
    web_test_opener: Option<link_actions::TestOpener>,
}

impl EventEmitter<TerminalEvent> for TerminalView {}

impl TerminalView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            terminal: TerminalModel::new(),
            focus: cx.focus_handle(),
            font: terminal_font(None, cx),
            preferred_font: None,
            font_size: px(12.),
            line_height: 1.,
            scrollback_lines: None,
            geometry: Cell::new(None),
            composition: Composition::default(),
            search: None,
            paste_pending: false,
            sync_task: None,
            cursor_visible: true,
            cursor_blink: None,
            selection_dragging: false,
            remote_mouse_button: None,
            last_mouse_cell: None,
            scroll_remainder: 0.0,
            mouse_reporting: true,
            middle_scroll: false,
            middle_scroll_anchor: None,
            web_revision: 0,
            web_click: None,
            web_dialog: None,
            #[cfg(feature = "test-support")]
            web_test_opener: None,
        }
    }

    pub fn set_preferences(&mut self, preference: TerminalPreferences<'_>, cx: &mut Context<Self>) {
        self.invalidate_web_links();
        if self.preferred_font.as_deref() != preference.font_family {
            self.font = terminal_font(preference.font_family, cx);
            self.preferred_font = preference.font_family.map(str::to_owned);
        }
        self.font_size = px(f32::from(preference.font_size.clamp(9, 28)));
        self.line_height = f32::from(preference.line_height_tenths.clamp(10, 20)) / 10.;
        self.mouse_reporting = preference.mouse_reporting;
        self.middle_scroll = preference.middle_scroll;
        if !self.middle_scroll {
            self.middle_scroll_anchor = None;
        }
        let scrollback_lines = preference.scrollback_lines.clamp(1000, 50_000);
        if self.scrollback_lines != Some(scrollback_lines) {
            self.terminal.set_history_limit(scrollback_lines);
            self.scrollback_lines = Some(scrollback_lines);
            if let Some(search) = self.search.as_mut() {
                search.invalidate();
            }
        }
        cx.notify();
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    pub fn can_detach_for_handoff(&self) -> bool {
        !self.paste_pending
            && !self.selection_dragging
            && self.middle_scroll_anchor.is_none()
            && self.composition.text.is_empty()
    }

    pub fn finish_handoff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.invalidate_web_links();
        if self.search.is_some() {
            self.close_search(window, cx);
        }
        self.remote_mouse_button = None;
        self.last_mouse_cell = None;
        self.scroll_remainder = 0.;
        self.middle_scroll_anchor = None;
    }

    pub fn dimensions(&self) -> (u16, u16) {
        (self.terminal.size.columns, self.terminal.size.rows)
    }

    pub fn write(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        let reply = self.terminal.write(bytes);
        self.output_changed(reply, cx);
        self.sync_task = self.terminal.sync_deadline().map(|deadline| {
            let wait = deadline.saturating_duration_since(Instant::now());
            let timer = cx.background_executor().timer(wait);
            cx.spawn(async move |view, cx| {
                timer.await;
                let _ = view.update(cx, |view, cx| {
                    let reply = view.terminal.stop_sync();
                    view.output_changed(reply, cx);
                });
            })
        });
    }

    fn output_changed(&mut self, reply: Vec<u8>, cx: &mut Context<Self>) {
        self.invalidate_web_links();
        if let Some(search) = self.search.as_mut() {
            // Output can reflow or scroll the searched coordinates out of history.
            search.invalidate();
        }
        if !reply.is_empty() {
            cx.emit(TerminalEvent::ProtocolReport(reply));
        }
        cx.notify();
    }

    fn resize(&mut self, size: TerminalSize, cx: &mut Context<Self>) {
        self.invalidate_web_links();
        if self.terminal.resize(size) {
            if let Some(search) = self.search.as_mut() {
                search.invalidate();
            }
            cx.emit(TerminalEvent::Resize {
                columns: size.columns,
                rows: size.rows,
            });
            cx.notify();
        }
    }

    fn send_user_input(&mut self, data: Vec<u8>, cx: &mut Context<Self>) {
        if data.is_empty() {
            return;
        }
        self.invalidate_web_links();
        self.terminal.grid.selection = None;
        self.terminal.scroll(Scroll::Bottom);
        self.cursor_visible = true;
        self.cursor_blink = None;
        cx.emit(TerminalEvent::Input(data));
        cx.notify();
    }

    fn copy(&self, cx: &mut Context<Self>) -> bool {
        if let Some(text) = self
            .terminal
            .grid
            .selection_to_string()
            .filter(|text| !text.is_empty())
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            return true;
        }
        false
    }

    fn request_paste(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if text.is_empty() || self.paste_pending {
            return;
        }
        let cancel = PromptButton::Cancel("取消".into());
        if text.len() > MAX_PASTE_BYTES {
            let notice = window.prompt(
                PromptLevel::Warning,
                "粘贴内容超出单次输入上限。",
                None,
                &[cancel],
                cx,
            );
            cx.spawn(async move |_, _| {
                let _ = notice.await;
            })
            .detach();
            return;
        }
        match classify_paste(&text) {
            PasteDisposition::RejectControlCharacters => {
                let notice = window.prompt(
                    PromptLevel::Warning,
                    "剪贴板包含终端控制字符。",
                    None,
                    &[cancel],
                    cx,
                );
                cx.spawn(async move |_, _| {
                    let _ = notice.await;
                })
                .detach();
            }
            PasteDisposition::Send => self.send_paste(&text, cx),
            PasteDisposition::Confirm => {
                self.paste_pending = true;
                open_paste_confirmation(text, window, cx);
                cx.notify();
            }
        }
    }

    pub(super) fn finish_paste(&mut self, text: Option<&str>, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.paste_pending) {
            return;
        }
        if let Some(text) = text {
            self.send_paste(text, cx);
        } else {
            cx.notify();
        }
    }

    fn send_paste(&mut self, text: &str, cx: &mut Context<Self>) {
        self.send_user_input(encode_paste(text, *self.terminal.grid.mode()), cx);
    }

    fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.invalidate_web_links();
        let search = self.search.get_or_insert_with(|| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("查找终端输出"));
            let subscription =
                cx.subscribe_in(&input, window, |view, _, event, _, cx| match event {
                    InputEvent::Change => {
                        if let Some(search) = view.search.as_mut() {
                            search.invalidate();
                        }
                        view.find(Direction::Right, cx);
                    }
                    InputEvent::PressEnter { shift, .. } => {
                        view.find(
                            if *shift {
                                Direction::Left
                            } else {
                                Direction::Right
                            },
                            cx,
                        );
                    }
                    _ => {}
                });
            Search {
                input,
                _subscription: subscription,
                visible: false,
                options: SearchOptions::default(),
                results: None,
                index: None,
            }
        });
        let newly_opened = !search.visible;
        search.visible = true;
        search.input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        if newly_opened {
            self.find(Direction::Right, cx);
        }
        cx.notify();
    }

    pub(super) fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(search) = self.search.as_mut() {
            search.visible = false;
            search.invalidate();
        }
        self.focus(window, cx);
        cx.notify();
    }

    pub(super) fn find(&mut self, direction: Direction, cx: &mut Context<Self>) {
        self.invalidate_web_links();
        let Some(search) = self.search.as_mut().filter(|search| search.visible) else {
            return;
        };
        let results = search.results.get_or_insert_with(|| {
            self.terminal
                .find_all(&search.input.read(cx).value(), search.options)
        });
        if let Ok(matches) = results {
            search.index = match (search.index, direction, matches.ranges.len()) {
                (_, _, 0) => None,
                (None, Direction::Right, _) => Some(0),
                (None | Some(0), Direction::Left, count) => Some(count - 1),
                (Some(index), Direction::Left, _) => Some(index - 1),
                (Some(index), Direction::Right, count) => Some((index + 1) % count),
            };
            if let Some(found) = search.matched() {
                self.terminal.grid.scroll_to_point(*found.start());
            }
        }
        cx.notify();
    }

    pub(super) fn toggle_search(
        &mut self,
        toggle: SearchToggle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(search) = self.search.as_mut().filter(|search| search.visible) else {
            return;
        };
        let target = match toggle {
            SearchToggle::Case => &mut search.options.case_sensitive,
            SearchToggle::Word => &mut search.options.whole_word,
            SearchToggle::Regex => &mut search.options.regex,
        };
        *target = !*target;
        search.invalidate();
        search.input.update(cx, |input, cx| input.focus(window, cx));
        self.find(Direction::Right, cx);
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.prefer_character_input {
            return;
        }
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        let control = modifiers.control && !modifiers.alt && !modifiers.platform;
        if !modifiers.platform
            && modifiers.control
            && super::input::is_workbench_shortcut(key, modifiers.shift, modifiers.alt)
        {
            return;
        }
        let searching = self.search.as_ref().is_some_and(|search| search.visible);
        let alternate = self.terminal.grid.mode().contains(TermMode::ALT_SCREEN);
        if searching && key == "escape" {
            self.close_search(window, cx);
        } else if control && key == "f" && (!alternate || modifiers.shift) {
            if !event.is_held {
                self.open_search(window, cx);
            }
        } else if !self.focus.is_focused(window) || !self.composition.text.is_empty() {
            return;
        } else if self.paste_pending {
            // The pending prompt owns the decision and any input while it is open.
        } else if control && key == "c" && modifiers.shift {
            self.copy(cx);
        } else if control && key == "v" && (!alternate || modifiers.shift)
            || modifiers.shift && !modifiers.control && !modifiers.alt && key == "insert"
        {
            if !event.is_held
                && let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
            {
                self.request_paste(text, window, cx);
            }
        } else if modifiers.shift
            && !modifiers.control
            && !modifiers.alt
            && matches!(key, "pageup" | "pagedown")
        {
            self.invalidate_web_links();
            self.terminal.scroll(if key == "pageup" {
                Scroll::PageUp
            } else {
                Scroll::PageDown
            });
            cx.notify();
        } else if let Some(data) = encode_key(
            key,
            event.keystroke.key_char.as_deref(),
            terminal_modifiers(modifiers),
            *self.terminal.grid.mode(),
        )
        .filter(|_| !modifiers.platform)
        {
            self.send_user_input(data, cx);
        } else {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(geometry) = self.geometry.get() else {
            return;
        };
        let delta = event.delta.pixel_delta(geometry.cell_height);
        if event.modifiers.control && !event.modifiers.alt && !event.modifiers.platform {
            if delta.y != px(0.) && !self.paste_pending && self.composition.text.is_empty() {
                cx.emit(TerminalEvent::FontZoom(if delta.y > px(0.) {
                    1
                } else {
                    -1
                }));
            }
            cx.stop_propagation();
            return;
        }
        let vertical = if event.modifiers.shift && delta.y == px(0.) {
            delta.x
        } else {
            delta.y
        };
        self.scroll_remainder += vertical / geometry.cell_height;
        let lines = self.scroll_remainder.trunc() as i32;
        self.scroll_remainder -= lines as f32;
        if lines == 0 {
            return;
        }
        let mode = *self.terminal.grid.mode();
        if self.mouse_reporting
            && mode.intersects(TermMode::MOUSE_MODE)
            && !event.modifiers.shift
            && self.terminal.grid.grid().display_offset() == 0
        {
            let code = if lines > 0 { 64 } else { 65 };
            let (point, _) = geometry.locate(event.position, &self.terminal);
            if let Some(report) = self.mouse_report(point, code, false, event.modifiers) {
                cx.emit(TerminalEvent::ProtocolReport(
                    report.repeat(lines.unsigned_abs().min(32) as usize),
                ));
            }
        } else if self.mouse_reporting
            && mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL)
            && !event.modifiers.shift
        {
            let key = if lines > 0 { "up" } else { "down" };
            if let Some(data) = encode_key(key, None, KeyModifiers::default(), mode) {
                self.send_user_input(data.repeat(lines.unsigned_abs().min(32) as usize), cx);
            }
        } else {
            self.invalidate_web_links();
            self.terminal.scroll(Scroll::Delta(lines));
            cx.notify();
        }
        cx.stop_propagation();
    }

    fn mouse_report(
        &self,
        point: CellPoint,
        code: u8,
        release: bool,
        modifiers: Modifiers,
    ) -> Option<Vec<u8>> {
        if !self.mouse_reporting || self.terminal.grid.grid().display_offset() != 0 {
            return None;
        }
        encode_mouse(
            *self.terminal.grid.mode(),
            point.column.0,
            usize::try_from(point.line.0).ok()?,
            code,
            release,
            terminal_modifiers(modifiers),
        )
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(geometry) = self.geometry.get() else {
            return;
        };
        self.focus(window, cx);
        let (point, side) = geometry.locate(event.position, &self.terminal);
        if event.button == MouseButton::Left {
            self.web_click = None;
        }
        if !event.modifiers.shift
            && let Some(code) = mouse_button_code(event.button)
            && let Some(report) = self.mouse_report(point, code, false, event.modifiers)
        {
            self.remote_mouse_button = Some(event.button);
            self.last_mouse_cell = Some(point);
            cx.emit(TerminalEvent::ProtocolReport(report));
            // The enclosing menu opens only for clicks left unclaimed by the application.
            cx.stop_propagation();
        } else if event.button == MouseButton::Middle && self.middle_scroll {
            self.middle_scroll_anchor = Some(event.position.y);
            cx.stop_propagation();
        } else if event.button == MouseButton::Left {
            if link_actions::link_modifiers(event.modifiers)
                && event.click_count == 1
                && let Some(candidate) = self.web_target(event.position, window)
            {
                self.web_click = Some(link_actions::Click {
                    target: candidate,
                    position: event.position,
                    dragged: false,
                });
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            let kind = match event.click_count {
                2 => SelectionType::Semantic,
                3.. => SelectionType::Lines,
                _ => SelectionType::Simple,
            };
            self.terminal.grid.selection = Some(Selection::new(kind, point, side));
            self.selection_dragging = true;
        }
        window.prevent_default();
        cx.notify();
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(geometry) = self.geometry.get() else {
            return;
        };
        if let Some(anchor) = self.middle_scroll_anchor {
            if event.pressed_button == Some(MouseButton::Middle) {
                let lines = middle_scroll_lines(anchor, event.position.y, geometry.cell_height);
                if lines != 0 {
                    self.middle_scroll_anchor = Some(anchor - geometry.cell_height * lines as f32);
                    self.invalidate_web_links();
                    self.terminal.scroll(Scroll::Delta(lines));
                    cx.notify();
                }
                cx.stop_propagation();
                return;
            }
            self.middle_scroll_anchor = None;
        }
        let (point, side) = geometry.locate(event.position, &self.terminal);
        if link_actions::link_modifiers(event.modifiers) && event.pressed_button.is_none() {
            cx.notify();
        }
        if let Some(click) = self.web_click.as_mut()
            && event.pressed_button == Some(MouseButton::Left)
        {
            let delta = event.position - click.position;
            if !click.dragged && (f32::from(delta.x).abs() > 3. || f32::from(delta.y).abs() > 3.) {
                click.dragged = true;
                let (start, side) = geometry.locate(click.position, &self.terminal);
                self.terminal.grid.selection =
                    Some(Selection::new(SelectionType::Simple, start, side));
                self.selection_dragging = true;
            }
        }
        if self.selection_dragging && event.pressed_button == Some(MouseButton::Left) {
            if let Some(selection) = self.terminal.grid.selection.as_mut() {
                selection.update(point, side);
                cx.notify();
            }
            return;
        }
        let mode = *self.terminal.grid.mode();
        let pressing = self
            .remote_mouse_button
            .filter(|button| Some(*button) == event.pressed_button);
        if event.modifiers.shift
            || self.last_mouse_cell == Some(point)
            || (!mode.contains(TermMode::MOUSE_MOTION)
                && !(pressing.is_some() && mode.contains(TermMode::MOUSE_DRAG)))
        {
            return;
        }
        let code = pressing.and_then(mouse_button_code).unwrap_or(3) + 32;
        if let Some(report) = self.mouse_report(point, code, false, event.modifiers) {
            self.last_mouse_cell = Some(point);
            cx.emit(TerminalEvent::ProtocolReport(report));
        }
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.button == MouseButton::Middle && self.middle_scroll_anchor.take().is_some() {
            cx.stop_propagation();
            return;
        }
        if event.button == MouseButton::Left {
            self.selection_dragging = false;
            if let Some(click) = self.web_click.take()
                && !click.dragged
                && link_actions::link_modifiers(event.modifiers)
                && self
                    .web_target(event.position, window)
                    .is_some_and(|target| target == click.target)
            {
                self.review_web_target(click.target, window, cx);
                cx.stop_propagation();
                return;
            }
        }
        if self.remote_mouse_button != Some(event.button) {
            return;
        }
        self.remote_mouse_button = None;
        self.last_mouse_cell = None;
        if let Some(geometry) = self.geometry.get()
            && let Some(code) = mouse_button_code(event.button)
        {
            let (point, _) = geometry.locate(event.position, &self.terminal);
            if let Some(report) = self.mouse_report(point, code, true, event.modifiers) {
                cx.emit(TerminalEvent::ProtocolReport(report));
            }
        }
    }

    fn update_cursor_blink(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !window.is_window_active()
            || !self.focus.is_focused(window)
            || !self.terminal.grid.mode().contains(TermMode::SHOW_CURSOR)
            || !self.terminal.grid.cursor_style().blinking
            || self.terminal.grid.grid().display_offset() != 0
            || !self.composition.text.is_empty()
        {
            self.cursor_blink = None;
            self.cursor_visible = true;
        } else if self.cursor_blink.is_none() {
            let timer = cx.background_executor().timer(CURSOR_BLINK_INTERVAL);
            self.cursor_blink = Some(cx.spawn(async move |view, cx| {
                timer.await;
                let _ = view.update(cx, |view, cx| {
                    view.cursor_blink = None;
                    view.cursor_visible = !view.cursor_visible;
                    cx.notify();
                });
            }));
        }
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !window.is_window_active() {
            self.middle_scroll_anchor = None;
            self.invalidate_web_links();
        }
        self.update_cursor_blink(window, cx);
        let theme = WorkspaceTheme::read(cx);
        let font = self.font.clone();
        let font_size = self.font_size;
        let line_height = self.line_height;
        let measure = cx.weak_entity();
        let paint_view = cx.entity();
        let terminal = canvas(
            move |bounds, window, cx| {
                let geometry = Geometry::measure(bounds, &font, font_size, line_height, window);
                if let Some(view) = measure.upgrade() {
                    let terminal = view.read(cx);
                    terminal.geometry.set(Some(geometry));
                    let size = geometry.terminal_size(window.scale_factor());
                    if size != terminal.terminal.size {
                        window.defer(cx, move |_, cx| {
                            view.update(cx, |view, cx| view.resize(size, cx))
                        });
                    }
                }
                geometry
            },
            move |bounds, geometry, window, cx| {
                paint_view.update(cx, |view, cx| {
                    let focused = view.focus.is_focused(window);
                    if focused && !view.paste_pending {
                        window.handle_input(
                            &view.focus,
                            ElementInputHandler::new(bounds, paint_view.clone()),
                            cx,
                        );
                    }
                    let found = view
                        .search
                        .as_ref()
                        .filter(|search| search.visible)
                        .and_then(Search::matched);
                    let link = view.hovered_web_link(window);
                    paint_grid(
                        &view.terminal,
                        geometry,
                        PaintState {
                            font: &view.font,
                            found,
                            link: link.as_ref(),
                            focused: focused && window.is_window_active(),
                            cursor_visible: view.cursor_visible,
                            composition: &view.composition.text,
                        },
                        window,
                        cx,
                    );
                });
            },
        )
        .size_full();

        let search = self
            .search
            .as_ref()
            .filter(|search| search.visible)
            .map(|search| {
                let width = self
                    .geometry
                    .get()
                    .map(Geometry::search_width)
                    .unwrap_or(px(390.));
                search_overlay(
                    &search.input,
                    search.options,
                    search.status(cx),
                    width,
                    theme,
                    cx,
                )
                .into_any_element()
            });

        let weak_view = cx.weak_entity();
        div()
            .id("native-terminal")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(theme.terminal_bg)
            .text_color(theme.terminal_fg)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_modifiers_changed(cx.listener(|_, _, _, cx| cx.notify()))
            .on_scroll(cx.listener(Self::scroll))
            .on_any_mouse_down(cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_hover(cx.listener(|_, _, _, cx| cx.notify()))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Right, cx.listener(Self::mouse_up))
            .child(terminal)
            .children(search)
            .context_menu(move |menu, window, cx| {
                context_menu::fill(menu, weak_view.clone(), window, cx)
            })
    }
}

fn terminal_modifiers(modifiers: Modifiers) -> KeyModifiers {
    KeyModifiers {
        control: modifiers.control,
        alt: modifiers.alt,
        shift: modifiers.shift,
    }
}

fn mouse_button_code(button: MouseButton) -> Option<u8> {
    match button {
        MouseButton::Left => Some(0),
        MouseButton::Middle => Some(1),
        MouseButton::Right => Some(2),
        _ => None,
    }
}

fn middle_scroll_lines(anchor: Pixels, y: Pixels, row_height: Pixels) -> i32 {
    ((anchor - y) / row_height) as i32
}

#[cfg(test)]
mod mouse_tests {
    use super::*;

    #[test]
    fn local_middle_drag_uses_whole_terminal_rows_and_signed_movement() {
        assert_eq!(middle_scroll_lines(px(150.), px(135.), px(16.)), 0);
        assert_eq!(middle_scroll_lines(px(150.), px(112.), px(16.)), 2);
        assert_eq!(middle_scroll_lines(px(150.), px(190.), px(16.)), -2);
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let utf16: Vec<_> = self.composition.text.encode_utf16().collect();
        let range = range.start.min(utf16.len())..range.end.min(utf16.len());
        let text = String::from_utf16(utf16.get(range.clone())?).ok()?;
        *adjusted = Some(range);
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.composition.selection.clone(),
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        (!self.composition.text.is_empty()).then(|| 0..self.composition.text.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.composition = Composition::default();
        cx.notify();
    }

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = item.text() {
            self.request_paste(text, window, cx);
        }
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.unmark_text(window, cx);
        if self.paste_pending {
            return;
        }
        // Some platform input paths pass a complete text replacement instead of calling paste.
        let single_printable = text
            .chars()
            .next()
            .is_some_and(|c| !c.is_control() && c.len_utf8() == text.len());
        if single_printable {
            self.send_user_input(text.as_bytes().to_vec(), cx);
            return;
        }
        match classify_paste(text) {
            PasteDisposition::Send => self.send_user_input(text.as_bytes().to_vec(), cx),
            _ => self.request_paste(text.to_string(), window, cx),
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        let len = text.encode_utf16().count();
        let selection = selection
            .map(|range| range.start.min(len)..range.end.min(len))
            .unwrap_or(len..len);
        self.composition = Composition { text, selection };
        self.invalidate_web_links();
        self.terminal.scroll(Scroll::Bottom);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let cursor = self.terminal.grid.renderable_content().cursor;
        self.geometry
            .get()
            .map(|geometry| geometry.cell(cursor.point, 0, 1))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.composition.selection.end)
    }
}
mod actions;
mod context_menu;
mod link_actions;
pub use actions::TerminalAction;
