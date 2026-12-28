use gpui_kit::{Context, KeyBinding, Window, component::WindowExt};

use super::{
    CloseSession, ConnectSelected, FocusConnectionSearch, MoveSessionWindow, NextSession,
    OpenWorkbenchWindow, PreviousSession, SessionState, ShiftSessionLeft, ShiftSessionRight,
    Workbench,
};

pub fn workbench_shortcuts() -> [KeyBinding; 9] {
    const CONTEXT: Option<&str> = Some("Workbench");
    [
        KeyBinding::new("ctrl-k", FocusConnectionSearch, CONTEXT),
        KeyBinding::new("ctrl-tab", NextSession, CONTEXT),
        KeyBinding::new("ctrl-shift-tab", PreviousSession, CONTEXT),
        KeyBinding::new("ctrl-w", CloseSession, CONTEXT),
        KeyBinding::new("ctrl-shift-t", ConnectSelected, CONTEXT),
        KeyBinding::new("ctrl-shift-n", OpenWorkbenchWindow, CONTEXT),
        KeyBinding::new("ctrl-alt-m", MoveSessionWindow, CONTEXT),
        KeyBinding::new("ctrl-alt-left", ShiftSessionLeft, CONTEXT),
        KeyBinding::new("ctrl-alt-right", ShiftSessionRight, CONTEXT),
    ]
}

fn next_tab(current: Option<usize>, count: usize, backwards: bool) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let selected = current.filter(|&index| index < count);
    Some(match (selected, backwards) {
        (Some(index), false) => (index + 1) % count,
        (Some(0) | None, true) => count - 1,
        (Some(index), true) => index - 1,
        (None, false) => 0,
    })
}

impl Workbench {
    pub(super) fn shortcuts_blocked(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.closing_prompt.is_some()
            || self.closing_drafts
            || self.asset_editor.is_open()
            || self.jump_center.page.is_some()
            || self.asset_import.is_open()
            || self.trusted_hosts.is_open()
            || self.settings.is_open()
            || window.has_active_prompt()
            || window.has_active_dialog(cx)
            || self.sessions.iter().any(|session| {
                Some(session.id) == self.active_id
                    && matches!(
                        session.state,
                        SessionState::AwaitingHostKey(_) | SessionState::AwaitingKeyboard(_)
                    )
            })
    }

    fn session_shortcuts_blocked(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.shortcuts_blocked(window, cx) || self.palette_text_input_focused(window, cx)
    }

    pub(super) fn next_session_shortcut(
        &mut self,
        _: &NextSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cycle_session(false, window, cx);
    }

    pub(super) fn previous_session_shortcut(
        &mut self,
        _: &PreviousSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cycle_session(true, window, cx);
    }

    fn cycle_session(&mut self, backwards: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.session_shortcuts_blocked(window, cx) {
            return;
        }
        let current = self
            .sessions
            .iter()
            .position(|session| Some(session.id) == self.active_id);
        if let Some(index) = next_tab(current, self.sessions.len(), backwards) {
            self.activate(self.sessions[index].id, window, cx);
        }
    }

    pub(super) fn close_session_shortcut(
        &mut self,
        _: &CloseSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.session_shortcuts_blocked(window, cx)
            && let Some(id) = self.active_id
        {
            self.close_tab(id, window, cx);
        }
    }

    pub(super) fn connect_selected_shortcut(
        &mut self,
        _: &ConnectSelected,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.shortcuts_blocked(window, cx) {
            return;
        }
        if self.selected_target.is_some() {
            self.connect(window, cx);
            if self.form_error.is_some() {
                self.show_connection_form(window, cx);
            }
        } else {
            self.show_connection_form(window, cx);
        }
    }

    pub(super) fn new_window_shortcut(
        &mut self,
        _: &OpenWorkbenchWindow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.session_shortcuts_blocked(window, cx) {
            self.cancel_tab_drag(window, cx);
            self.open_additional_window(cx);
        }
    }

    pub(super) fn move_window_shortcut(
        &mut self,
        _: &MoveSessionWindow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.session_shortcuts_blocked(window, cx)
            && let Some(id) = self.active_id
        {
            self.cancel_tab_drag(window, cx);
            self.handoff_session(id, window, cx);
        }
    }

    pub(super) fn shift_session_left_shortcut(
        &mut self,
        _: &ShiftSessionLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shift_active_tab(-1, window, cx);
    }

    pub(super) fn shift_session_right_shortcut(
        &mut self,
        _: &ShiftSessionRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shift_active_tab(1, window, cx);
    }

    fn shift_active_tab(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.session_shortcuts_blocked(window, cx) {
            return;
        }
        self.cancel_tab_drag(window, cx);
        if let Some(current) = self
            .sessions
            .iter()
            .position(|session| Some(session.id) == self.active_id)
            && let Some(target) = current
                .checked_add_signed(step)
                .and_then(|index| self.sessions.get(index))
        {
            self.place_tab(self.sessions[current].id, target.id, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::next_tab;

    #[test]
    fn workbench_shortcuts_wrap_and_handle_an_empty_tab_strip() {
        assert_eq!(next_tab(None, 0, false), None);
        assert_eq!(next_tab(None, 3, false), Some(0));
        assert_eq!(next_tab(None, 3, true), Some(2));
        assert_eq!(next_tab(Some(2), 3, false), Some(0));
        assert_eq!(next_tab(Some(0), 3, true), Some(2));
    }
}
