mod surface;
mod title_search;

use std::cell::Cell;

use gpui_kit::component::{WindowExt, dialog::DialogId};
use gpui_kit::{
    App, AppContext, Context, Entity, InputPreference, KeyDownEvent, Modifiers, ParentElement,
    Styled, Subscription, Window, px,
};
use myshelltool_desktop::{
    file_panel::LoadedFileMatch,
    terminal::{TerminalAction, TerminalView},
};

use super::{
    ConnectSelected, OpenWorkbenchWindow, SearchMatch, Session, SessionState, Target, Workbench,
};
use surface::PaletteView;
pub(super) use title_search::TitleSearch;

const RESULT_LIMIT: usize = 60;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Search,
    Commands,
    Shortcuts,
}

impl Mode {
    fn title(self) -> &'static str {
        match self {
            Self::Search => "全局搜索",
            Self::Commands => "命令面板",
            Self::Shortcuts => "快捷键速查",
        }
    }
}

pub(super) struct PaletteOverlay {
    id: DialogId,
    view: Entity<PaletteView>,
    _escape: Subscription,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Command {
    Terminal(TerminalAction),
    GrowFont,
    ShrinkFont,
    ResetFont,
    Connect,
    Editor,
    NewWindow,
    Shortcuts,
}

struct CommandEntry {
    action: Command,
    title: &'static str,
    keys: &'static str,
    aliases: &'static str,
}

const COMMANDS: &[CommandEntry] = &[
    CommandEntry {
        action: Command::Terminal(TerminalAction::Find),
        title: "搜索终端内容",
        keys: "Ctrl+F",
        aliases: "search find",
    },
    CommandEntry {
        action: Command::Terminal(TerminalAction::Copy),
        title: "复制选中",
        keys: "Ctrl+Shift+C",
        aliases: "copy",
    },
    CommandEntry {
        action: Command::Terminal(TerminalAction::Paste),
        title: "粘贴",
        keys: "Ctrl+Shift+V",
        aliases: "paste",
    },
    CommandEntry {
        action: Command::GrowFont,
        title: "字体增大",
        keys: "Ctrl+=",
        aliases: "font larger zoom in",
    },
    CommandEntry {
        action: Command::ShrinkFont,
        title: "字体减小",
        keys: "Ctrl+-",
        aliases: "font smaller zoom out",
    },
    CommandEntry {
        action: Command::ResetFont,
        title: "字体重置",
        keys: "Ctrl+0",
        aliases: "font reset",
    },
    CommandEntry {
        action: Command::Terminal(TerminalAction::Clear),
        title: "清屏",
        keys: "Ctrl+Shift+L",
        aliases: "clear",
    },
    CommandEntry {
        action: Command::Connect,
        title: "连接所选主机",
        keys: "Ctrl+Shift+T",
        aliases: "connect ssh",
    },
    CommandEntry {
        action: Command::Editor,
        title: "打开文本编辑器",
        keys: "",
        aliases: "editor text",
    },
    CommandEntry {
        action: Command::NewWindow,
        title: "新建窗口",
        keys: "Ctrl+Shift+N",
        aliases: "new window",
    },
    CommandEntry {
        action: Command::Shortcuts,
        title: "查看快捷键速查",
        keys: "?",
        aliases: "help shortcut",
    },
];

struct Row {
    label: String,
    detail: String,
    score: u8,
    item: Item,
}

enum Item {
    Command(Command, Option<usize>),
    Session(usize),
    Connection(SearchMatch),
    Prepare(Target),
    File(usize, LoadedFileMatch),
}

impl Workbench {
    fn show_palette(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            return;
        }
        let owner = cx.weak_entity();
        let rows = self.palette_rows(mode, "", cx);
        let view = cx.new(|cx| PaletteView::new(owner, mode, rows, window, cx));
        let window_id = window.window_handle().window_id();
        let focus_scope = view.read(cx).focus_scope.clone();
        let weak_view = view.downgrade();
        let escape = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle().window_id() == window_id
                && focus_scope.contains_focused(window, cx)
                && event.input_preference == InputPreference::KeyBindings
                && event.keystroke.key == "escape"
                && !event.keystroke.modifiers.control
                && !event.keystroke.modifiers.alt
                && !event.keystroke.modifiers.platform
                && weak_view
                    .update(cx, |view, cx| view.cancel(window, cx))
                    .is_ok()
            {
                window.prevent_default();
                cx.stop_propagation();
            }
        });
        let content = view.clone();
        let opened = Cell::new(false);
        let id = window.open_dialog(cx, move |dialog, window, cx| {
            if !opened.replace(true) {
                if mode == Mode::Shortcuts {
                    let focus = content.read(cx).close_focus.clone();
                    focus.focus(window, cx);
                } else {
                    let commands = content.read(cx).commands.clone();
                    commands.update(cx, |commands, cx| commands.focus(window, cx));
                }
            }
            myshelltool_desktop::dialog_style::workbench_dialog(
                dialog,
                (window.viewport_size().width - px(72.)).min(px(660.)),
                myshelltool_desktop::theme::WorkspaceTheme::read(cx),
            )
            .h(px(540.))
            .title(mode.title())
            .keyboard(false)
            .close_button(false)
            .overlay_closable(false)
            .child(content.clone())
        });
        self.palette = Some(PaletteOverlay {
            id,
            view,
            _escape: escape,
        });
        cx.notify();
    }

    fn close_palette(
        &mut self,
        from: &Entity<PaletteView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self
            .palette
            .as_ref()
            .is_some_and(|overlay| &overlay.view == from)
        {
            return false;
        }
        if let Some(overlay) = self.palette.take() {
            window.close_dialog_by_id(overlay.id, cx);
        }
        cx.notify();
        true
    }

    pub(super) fn palette_text_input_focused(&self, window: &mut Window, cx: &mut App) -> bool {
        window.has_focused_input(cx)
    }

    pub(super) fn palette_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.shortcuts_blocked(window, cx) || self.palette_text_input_focused(window, cx) {
            return;
        }
        let in_terminal = self
            .active_palette_session()
            .is_some_and(|session| session.terminal.read(cx).has_terminal_focus(window));
        if in_terminal
            && self
                .active_palette_session()
                .is_some_and(|session| !session.terminal.read(cx).accepts_workbench_shortcut())
        {
            return;
        }
        let stroke = &event.keystroke;
        let Some(action) = palette_key(
            &stroke.key,
            stroke.key_char.as_deref(),
            stroke.modifiers,
            in_terminal,
        ) else {
            return;
        };
        if !event.is_held {
            match action {
                KeyAction::Open(mode) => self.show_palette(mode, window, cx),
                KeyAction::Command(command) => {
                    self.run_palette_command(command, self.active_id, window, cx)
                }
            }
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn zoom_terminal_font(&mut self, delta: i8, cx: &mut Context<Self>) {
        let next = adjusted_font_size(self.preferences.terminal_font_size, delta);
        self.set_palette_font(next, cx);
    }

    fn set_palette_font(&mut self, size: u8, cx: &mut Context<Self>) {
        if self.preferences.terminal_font_size == size {
            return;
        }
        let mut preferences = self.preferences.clone();
        preferences.terminal_font_size = size;
        let result = self.asset_book.data_directory().and_then(|directory| {
            crate::preferences::save(directory, &self.preferences, &preferences)
                .map_err(|_| "终端字号无法保存。")
        });
        if result.is_err() {
            self.window_notice = Some("终端字号无法保存，请重新打开设置核对当前配置。");
            cx.notify();
            return;
        }
        for session in &self.sessions {
            session.terminal.update(cx, |terminal, cx| {
                terminal.set_preferences(preferences.terminal(), cx)
            });
        }
        self.preferences = preferences;
        self.broadcast_preferences(cx);
        self.window_notice = None;
        cx.notify();
    }

    fn active_palette_session(&self) -> Option<&Session> {
        self.sessions
            .iter()
            .find(|session| self.active_id == Some(session.id))
    }

    fn run_palette_command(
        &mut self,
        action: Command,
        session: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            Command::GrowFont => self.zoom_terminal_font(1, cx),
            Command::ShrinkFont => self.zoom_terminal_font(-1, cx),
            Command::ResetFont => self.set_palette_font(
                crate::preferences::Preferences::default().terminal_font_size,
                cx,
            ),
            Command::Connect => self.connect_selected_shortcut(&ConnectSelected, window, cx),
            Command::Editor => self.open_editor_workspace(window, cx),
            Command::NewWindow => self.new_window_shortcut(&OpenWorkbenchWindow, window, cx),
            Command::Shortcuts => self.show_palette(Mode::Shortcuts, window, cx),
            Command::Terminal(action) => {
                if let Some(terminal) = self.command_terminal(action, session) {
                    terminal.update(cx, |terminal, cx| {
                        terminal.run_terminal_action(action, window, cx)
                    });
                }
            }
        }
    }

    fn command_terminal(
        &self,
        action: TerminalAction,
        expected: Option<usize>,
    ) -> Option<Entity<TerminalView>> {
        let session = self
            .active_palette_session()
            .filter(|session| Some(session.id) == expected)?;
        if !matches!(session.state, SessionState::Connected)
            || (matches!(action, TerminalAction::Paste)
                && !session
                    .transport
                    .as_ref()
                    .is_some_and(|transport| transport.is_active()))
        {
            return None;
        }
        Some(session.terminal.clone())
    }

    fn apply_palette_item(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        if self.shortcuts_blocked(window, cx) {
            return;
        }
        match item {
            Item::Command(action, session) => self.run_palette_command(action, session, window, cx),
            Item::Session(id) => self.activate(id, window, cx),
            Item::Connection(hit) => self.select_search_result(&hit, window, cx),
            Item::Prepare(target) => {
                self.fill_target(&target, window, cx);
                self.show_connection_form(window, cx);
            }
            Item::File(id, hit) => {
                let Some(session) = self.sessions.iter().find(|session| {
                    session.id == id
                        && session.files_attached
                        && matches!(session.state, SessionState::Connected)
                        && session
                            .transport
                            .as_ref()
                            .is_some_and(|transport| transport.is_active())
                        && session.files.read(cx).has_loaded_file(&hit)
                }) else {
                    self.window_notice = Some("已加载文件列表发生变化，请重新搜索。");
                    cx.notify();
                    return;
                };
                let files = session.files.clone();
                let open = session.files_open;
                self.activate(id, window, cx);
                if !open {
                    self.toggle_files(id, window, cx);
                }
                files.update(cx, |panel, cx| panel.reveal_loaded_file(&hit, window, cx));
            }
        }
    }

    fn palette_rows(&self, mode: Mode, query: &str, cx: &App) -> Vec<Row> {
        let raw_query = query.trim();
        let query = raw_query.to_lowercase();
        let mut rows = Vec::new();
        if mode == Mode::Shortcuts {
            return rows;
        }
        if mode == Mode::Search {
            if let Some(target) = prepare_query_target(raw_query) {
                rows.push(Row {
                    label: format!("准备连接 {}", target.title()),
                    detail: "连接表单".into(),
                    score: 3,
                    item: Item::Prepare(target),
                });
            }
            rows.extend(
                self.search_connections(&query)
                    .into_iter()
                    .take(RESULT_LIMIT)
                    .map(|hit| Row {
                        label: hit.label.clone(),
                        detail: "连接".into(),
                        score: 2,
                        item: Item::Connection(hit),
                    }),
            );
        }
        for session in &self.sessions {
            let target = session.target.title();
            let asset = session.asset_id.as_ref().and_then(|id| {
                self.asset_book
                    .entries()
                    .assets
                    .iter()
                    .find(|asset| &asset.id == id)
            });
            let description = asset.map_or_else(
                || target.clone(),
                |asset| format!("{} · {target}", asset.name),
            );
            let score = score_text(&description, &query, mode == Mode::Commands);
            if score > 0 {
                rows.push(Row {
                    label: description,
                    detail: session.state.label().into(),
                    score,
                    item: Item::Session(session.id),
                });
            }
            if mode == Mode::Search
                && !query.is_empty()
                && session.files_attached
                && matches!(session.state, SessionState::Connected)
                && session
                    .transport
                    .as_ref()
                    .is_some_and(|transport| transport.is_active())
            {
                let matches = session.files.read(cx).search_loaded_files(&query, 15);
                rows.extend(matches.into_iter().map(|hit| Row {
                    label: hit.entry.path.clone(),
                    detail: match hit.side {
                        myshelltool_desktop::file_panel::LoadedFileSide::Local => "本机文件".into(),
                        myshelltool_desktop::file_panel::LoadedFileSide::Remote => {
                            format!("远程文件 · {target}")
                        }
                    },
                    score: 2,
                    item: Item::File(session.id, hit),
                }));
            }
        }
        if mode == Mode::Commands {
            rows.extend(COMMANDS.iter().filter_map(|entry| {
                if let Command::Terminal(action) = entry.action {
                    self.command_terminal(action, self.active_id)?;
                }
                let score = score_text(
                    &format!("{} {} {}", entry.title, entry.keys, entry.aliases),
                    &query,
                    true,
                );
                (score > 0).then(|| Row {
                    label: entry.title.into(),
                    detail: entry.keys.into(),
                    score,
                    item: Item::Command(entry.action, self.active_id),
                })
            }));
        }
        rows.sort_by_key(|row| std::cmp::Reverse(row.score));
        rows.truncate(RESULT_LIMIT);
        rows
    }
}

fn prepare_query_target(query: &str) -> Option<Target> {
    if !query.contains('@') {
        return None;
    }
    Target::parse_quick(
        if query.starts_with("ssh ") {
            query.to_owned()
        } else {
            format!("ssh {query}")
        }
        .as_str(),
    )
    .ok()
}

#[derive(Clone, Copy)]
enum KeyAction {
    Open(Mode),
    Command(Command),
}

fn palette_key(
    key: &str,
    character: Option<&str>,
    modifiers: Modifiers,
    in_terminal: bool,
) -> Option<KeyAction> {
    if modifiers.alt || modifiers.platform {
        return None;
    }
    if !modifiers.control {
        return (!in_terminal && (key == "?" || character == Some("?")))
            .then_some(KeyAction::Open(Mode::Shortcuts));
    }
    Some(match (key, modifiers.shift) {
        ("p", true) => KeyAction::Open(Mode::Commands),
        ("l", true) => KeyAction::Command(Command::Terminal(TerminalAction::Clear)),
        ("=" | "+", _) => KeyAction::Command(Command::GrowFont),
        ("-", false) => KeyAction::Command(Command::ShrinkFont),
        ("0", false) => KeyAction::Command(Command::ResetFont),
        _ => return None,
    })
}

fn adjusted_font_size(size: u8, delta: i8) -> u8 {
    size.saturating_add_signed(delta).clamp(9, 28)
}

fn score_text(text: &str, query: &str, fuzzy: bool) -> u8 {
    if query.is_empty() {
        return 1;
    }
    let text = text.to_lowercase();
    if text.contains(query) {
        return 2;
    }
    if !fuzzy {
        return 0;
    }
    let mut characters = text.chars();
    u8::from(
        query
            .chars()
            .all(|needle| characters.any(|character| character == needle)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_does_not_take_shell_question_mark_or_altgr() {
        let none = Modifiers::default();
        assert!(matches!(
            palette_key("/", Some("?"), none, false),
            Some(KeyAction::Open(Mode::Shortcuts))
        ));
        assert!(palette_key("?", Some("?"), none, true).is_none());
        let ctrl_alt = Modifiers {
            control: true,
            alt: true,
            ..none
        };
        assert!(palette_key("p", Some("?"), ctrl_alt, false).is_none());
        let ctrl_shift = Modifiers {
            control: true,
            shift: true,
            ..none
        };
        assert!(matches!(
            palette_key("p", None, ctrl_shift, true),
            Some(KeyAction::Open(Mode::Commands))
        ));
        assert!(matches!(
            palette_key("l", None, ctrl_shift, true),
            Some(KeyAction::Command(Command::Terminal(TerminalAction::Clear)))
        ));
        assert!(
            palette_key(
                "c",
                None,
                Modifiers {
                    control: true,
                    ..none
                },
                true
            )
            .is_none()
        );
    }

    #[test]
    fn search_ranking_preserves_cjk_and_requires_an_explicit_fuzzy_mode() {
        assert_eq!(score_text("调试主机 / Main host", "主机", true), 2);
        assert_eq!(score_text("Main host", "mht", true), 1);
        assert_eq!(score_text("Main host", "mht", false), 0);
    }

    #[test]
    fn free_text_cannot_create_an_action_or_become_a_shell_command() {
        assert!(prepare_query_target("ordinary search").is_none());
        assert!(prepare_query_target("ssh demo@host command").is_none());
        assert!(prepare_query_target("demo@host; other").is_none());
        let target = prepare_query_target("Demo@host:2222").unwrap();
        assert_eq!(target.port, 2222);
        assert_eq!(target.username, "Demo");
        assert_eq!(adjusted_font_size(9, -1), 9);
        assert_eq!(adjusted_font_size(28, 1), 28);
    }
}
