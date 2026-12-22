use gpui_kit::{App, Context, KeyDownEvent, Window};

use super::FilePanel;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ListKeyAction {
    SelectAll,
    Rename,
    Recycle,
    Refresh,
    ClearSelection,
}

fn list_key_action(
    key: &str,
    modifiers: gpui_kit::Modifiers,
    prefer_character_input: bool,
    is_held: bool,
) -> Option<ListKeyAction> {
    if prefer_character_input || is_held {
        return None;
    }
    let command = modifiers.control || modifiers.platform;
    match key.to_ascii_lowercase().as_str() {
        "a" if command && !modifiers.alt && !modifiers.shift => Some(ListKeyAction::SelectAll),
        "f2" if !modifiers.modified() => Some(ListKeyAction::Rename),
        "delete" if !modifiers.modified() => Some(ListKeyAction::Recycle),
        "f5" if !modifiers.modified() => Some(ListKeyAction::Refresh),
        "escape" if !modifiers.modified() => Some(ListKeyAction::ClearSelection),
        _ => None,
    }
}

fn focused_list_action(
    event: &KeyDownEvent,
    focus_is_within_list: bool,
    blocked: bool,
) -> Option<ListKeyAction> {
    (focus_is_within_list && !blocked).then_some(())?;
    list_key_action(
        event.keystroke.key.as_str(),
        event.keystroke.modifiers,
        event.prefer_character_input,
        event.is_held,
    )
}

fn list_is_blocked(panel: &FilePanel, local: bool, cx: &App) -> bool {
    cx.has_active_drag()
        || panel.picker.is_some()
        || panel.drop_preparation.is_some()
        || panel.initial_drop.is_some()
        || panel.link_probe.is_some()
        || panel.mutation_busy
        || panel.local.picker_open()
        || (local && panel.local.request.is_some())
        || (!local && panel.directory_task.is_some())
        || panel
            .transfers
            .iter()
            .any(|transfer| transfer.state.active())
}

impl FilePanel {
    pub(super) fn remote_list_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(action) = focused_list_action(
            event,
            self.remote_list_focus.contains_focused(window, cx),
            list_is_blocked(self, false, cx),
        ) else {
            return;
        };
        if !self.can_handle_list_key(action, false, cx) {
            return;
        }
        self.apply_list_key(action, false, window, cx);
    }

    pub(super) fn local_list_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(action) = focused_list_action(
            event,
            self.local.list_focus.contains_focused(window, cx),
            list_is_blocked(self, true, cx),
        ) else {
            return;
        };
        if !self.can_handle_list_key(action, true, cx) {
            return;
        }
        self.apply_list_key(action, true, window, cx);
    }

    fn can_handle_list_key(&self, action: ListKeyAction, local: bool, cx: &App) -> bool {
        match action {
            ListKeyAction::SelectAll => {
                let listing = if local {
                    self.local.listing.as_ref()
                } else {
                    self.listing.as_ref()
                };
                let Some(listing) = listing else {
                    return false;
                };
                let ready = if local {
                    self.local.request.is_none()
                } else {
                    self.directory_task.is_none()
                };
                ready
                    && (if local {
                        !self.local.view.visible(&listing.entries, cx).is_empty()
                    } else {
                        !self.remote_view.visible(&listing.entries, cx).is_empty()
                    })
            }
            ListKeyAction::Rename | ListKeyAction::Recycle => self.can_mutate(local),
            ListKeyAction::Refresh => {
                if local {
                    self.local.listing.is_some()
                        && self.local.request.is_none()
                        && self.local.current_path().is_some()
                } else {
                    self.client.is_some()
                        && self.listing.is_some()
                        && self.directory_task.is_none()
                        && self.current_path().is_some()
                }
            }
            ListKeyAction::ClearSelection => {
                if local {
                    !self.local.selected.is_empty()
                } else {
                    !self.selected.is_empty()
                }
            }
        }
    }

    fn apply_list_key(
        &mut self,
        action: ListKeyAction,
        local: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ListKeyAction::SelectAll => {
                let Some(listing) = (if local {
                    self.local.listing.as_ref()
                } else {
                    self.listing.as_ref()
                }) else {
                    return;
                };
                let visible = if local {
                    self.local.view.visible(&listing.entries, cx)
                } else {
                    self.remote_view.visible(&listing.entries, cx)
                };
                let paths = visible
                    .into_iter()
                    .map(|index| listing.entries[index].path.clone())
                    .collect::<std::collections::BTreeSet<_>>();
                if local {
                    self.local.selected = paths;
                    self.local.view.anchor = None;
                } else {
                    self.selected = paths;
                    self.remote_view.anchor = None;
                }
            }
            ListKeyAction::Rename => self.request_rename(local, window, cx),
            ListKeyAction::Recycle => self.request_recycle(local, window, cx),
            ListKeyAction::Refresh => {
                if local {
                    self.refresh_local(window, cx);
                } else {
                    self.refresh(window, cx);
                }
            }
            ListKeyAction::ClearSelection => {
                if local {
                    self.local.selected.clear();
                    self.local.view.anchor = None;
                } else {
                    self.selected.clear();
                    self.remote_view.anchor = None;
                }
            }
        }
        cx.stop_propagation();
        window.prevent_default();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{ListKeyAction, focused_list_action, list_key_action};
    use gpui_kit::{KeyDownEvent, Keystroke, Modifiers};

    fn event(key: &'static str) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: Keystroke::parse(key).unwrap(),
            is_held: false,
            prefer_character_input: false,
        }
    }

    #[test]
    fn file_list_shortcuts_are_literal_and_respect_text_input_and_modifiers() {
        let plain = Modifiers::default();
        assert_eq!(
            list_key_action("f2", plain, false, false),
            Some(ListKeyAction::Rename)
        );
        assert_eq!(
            list_key_action("delete", plain, false, false),
            Some(ListKeyAction::Recycle)
        );
        assert_eq!(
            list_key_action("f5", plain, false, false),
            Some(ListKeyAction::Refresh)
        );
        assert_eq!(
            list_key_action("escape", plain, false, false),
            Some(ListKeyAction::ClearSelection)
        );
        assert_eq!(
            list_key_action(
                "a",
                Modifiers {
                    control: true,
                    ..plain
                },
                false,
                false
            ),
            Some(ListKeyAction::SelectAll)
        );
        assert_eq!(
            list_key_action(
                "A",
                Modifiers {
                    platform: true,
                    ..plain
                },
                false,
                false
            ),
            Some(ListKeyAction::SelectAll)
        );
        assert_eq!(
            list_key_action(
                "a",
                Modifiers {
                    control: true,
                    ..plain
                },
                true,
                false
            ),
            None
        );
        assert_eq!(list_key_action("delete", plain, false, true), None);
        assert_eq!(
            list_key_action("f2", Modifiers { alt: true, ..plain }, false, false),
            None
        );
        assert_eq!(
            list_key_action(
                "escape",
                Modifiers {
                    shift: true,
                    ..plain
                },
                false,
                false
            ),
            None
        );
    }

    #[test]
    fn file_list_shortcuts_require_this_column_to_hold_focus_and_no_modal_or_drag() {
        let key = event("f5");
        assert_eq!(focused_list_action(&key, false, false), None);
        assert_eq!(focused_list_action(&key, true, true), None);
        assert_eq!(
            focused_list_action(&key, true, false),
            Some(ListKeyAction::Refresh)
        );
    }
}
