use std::{cell::RefCell, ops::Range};

use gpui_kit::component::button::Button;
use gpui_kit::{
    Bounds, ElementInputHandler, EntityInputHandler, FocusHandle, MouseButton, Pixels, Point,
    UTF16Selection, canvas,
};
use zeroize::{Zeroize, Zeroizing};

use crate::theme::{ButtonCursorExt, pointer_button};

use super::*;
use crate::transport::{MAX_SUDO_PASSWORD_BYTES, validate_sudo_password};

#[derive(Default)]
struct PasswordEntry {
    bytes: Zeroizing<Vec<u8>>,
    invalid: bool,
}

impl PasswordEntry {
    fn append(&mut self, text: &str) {
        if text.is_empty() || self.invalid {
            return;
        }
        let remaining = MAX_SUDO_PASSWORD_BYTES - self.bytes.len();
        if text.len() > remaining || validate_sudo_password(text).is_err() {
            self.bytes.zeroize();
            self.invalid = true;
            return;
        }
        // Reserve once so incremental typing cannot leave copies in old allocations.
        self.bytes.reserve_exact(remaining);
        self.bytes.extend_from_slice(text.as_bytes());
        self.invalid = false;
    }

    fn backspace(&mut self) {
        if let Some((start, _)) = std::str::from_utf8(&self.bytes)
            .ok()
            .and_then(|text| text.char_indices().next_back())
        {
            self.bytes[start..].zeroize();
            self.bytes.truncate(start);
        }
        self.invalid = false;
    }

    fn valid(&self) -> bool {
        !self.invalid && !self.bytes.is_empty()
    }

    fn into_password(mut self) -> Option<Zeroizing<String>> {
        if !self.valid() {
            return None;
        }
        // Only complete UTF-8 strings enter the buffer, and Backspace removes a whole scalar.
        let bytes = std::mem::take(&mut *self.bytes);
        match String::from_utf8(bytes) {
            Ok(password) => Some(Zeroizing::new(password)),
            Err(error) => {
                error.into_bytes().zeroize();
                None
            }
        }
    }
}

pub(super) struct SudoDraft {
    pub(super) id: u64,
    input: Entity<PasswordInput>,
    entry: Rc<RefCell<Option<PasswordEntry>>>,
    _notify_panel: Subscription,
}

impl Drop for SudoDraft {
    fn drop(&mut self) {
        // A platform input handler may retain the input entity until the next frame.
        self.entry.borrow_mut().take();
    }
}

struct PasswordInput {
    focus: FocusHandle,
    entry: Rc<RefCell<Option<PasswordEntry>>>,
}

impl Render for PasswordInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let focused = self.focus.is_focused(window);
        let entry = self.entry.borrow();
        let (invalid, mask) = entry.as_ref().map_or((false, String::new()), |entry| {
            let length = entry
                .bytes
                .iter()
                .filter(|byte| *byte & 0xc0 != 0x80)
                .count();
            (entry.invalid, "•".repeat(length))
        });
        let view = cx.entity();
        let focus = self.focus.clone();
        let input = canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                if focus.is_focused(window) {
                    window.handle_input(&focus, ElementInputHandler::new(bounds, view.clone()), cx);
                }
            },
        );
        div()
            .id("mcp-sudo-password")
            .track_focus(&self.focus)
            .tab_stop(true)
            .role(Role::PasswordInput)
            .aria_label("本次 sudo 密码")
            .relative()
            .flex()
            .items_center()
            .h(px(30.))
            .px_2()
            .border_1()
            .rounded(px(4.))
            .border_color(if invalid {
                theme.danger
            } else if focused {
                theme.accent
            } else {
                theme.border_strong
            })
            .bg(theme.control)
            .overflow_hidden()
            .capture_key_down(
                cx.listener(|view, event: &gpui_kit::KeyDownEvent, window, cx| {
                    let key = event.keystroke.key.as_str();
                    let mods = event.keystroke.modifiers;
                    if key == "backspace" {
                        if let Some(entry) = view.entry.borrow_mut().as_mut() {
                            entry.backspace();
                        }
                        cx.notify();
                    } else if !matches!(key, "enter" | "return")
                        && !(mods.control
                            || mods.platform
                            || mods.shift && matches!(key, "insert" | "delete"))
                    {
                        return;
                    }
                    window.prevent_default();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    view.focus.focus(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(input.absolute().top_0().left_0().size_full())
            .child(if mask.is_empty() {
                if invalid {
                    "密码须为 1 至 512 字节且不含换行或空字符。请按退格后重新输入。".to_owned()
                } else {
                    "本次 sudo 密码".to_owned()
                }
            } else {
                mask
            })
    }
}

impl EntityInputHandler for PasswordInput {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        None
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        None
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {}

    fn paste(&mut self, _: ClipboardItem, _: &mut Window, _: &mut Context<Self>) {}

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Accept committed input only. The field has no surrounding editable text.
        if range.is_none_or(|range| range == (0..0))
            && let Some(entry) = self.entry.borrow_mut().as_mut()
        {
            entry.append(text);
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        _: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(bounds)
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl McpPanel {
    pub fn has_local_sudo_draft(&self) -> bool {
        self.sudo.is_some()
    }

    pub(super) fn can_enter_sudo(&self, prompt: &ApprovalPrompt) -> bool {
        if self.sudo_policy(prompt) != Some(mcp::SudoPolicy::Once) {
            return false;
        }
        let Some(id) = prompt.asset_id.as_deref() else {
            return false;
        };
        let (host, port, user) = if let Some((target, _)) = self.agent_target(id) {
            (&target.host, target.port, &target.username)
        } else if let Some(scope) = self.scope.as_ref().filter(|s| s.id == id) {
            (
                &scope.source.host,
                scope.source.port,
                &scope.source.username,
            )
        } else {
            return false;
        };
        !host.is_empty()
            && !user.is_empty()
            && port != 0
            && !host
                .chars()
                .chain(user.chars())
                .any(mcp::unsafe_display_char)
            && (prompt.operation == Operation::ServiceControl
                && prompt.service.as_ref().zip(prompt.service_action).is_some()
                || prompt
                    .shell
                    .as_ref()
                    .is_some_and(|shell| shell.sudo && shell.service().is_some()))
    }

    pub(super) fn clear_sudo(&mut self) {
        self.sudo = None;
    }

    fn toggle_sudo(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.approvals.pending().filter(|prompt| prompt.id == id) else {
            return;
        };
        if self.sudo.as_ref().is_some_and(|draft| draft.id == id) {
            self.clear_sudo();
            cx.notify();
            return;
        }
        self.clear_sudo();
        if !window.is_window_active()
            || !self.can_enter_sudo(&prompt)
            || !prompt
                .asset_id
                .as_deref()
                .is_some_and(|id| self.diagnostic_allowed(id, cx))
        {
            return;
        }
        let entry = Rc::new(RefCell::new(Some(PasswordEntry::default())));
        self.sudo_notice = None;
        let input = cx.new(|cx| PasswordInput {
            focus: cx.focus_handle(),
            entry: entry.clone(),
        });
        input.read(cx).focus.clone().focus(window, cx);
        self.sudo = Some(SudoDraft {
            id,
            _notify_panel: cx.observe(&input, |_, _, cx| cx.notify()),
            input,
            entry,
        });
        cx.notify();
    }

    pub(super) fn answer_sudo(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_window_active() || self.sudo.as_ref().is_none_or(|draft| draft.id != id) {
            return;
        }
        let Some(prompt) = self.approvals.pending().filter(|prompt| prompt.id == id) else {
            self.clear_sudo();
            cx.notify();
            return;
        };
        if !self.sudo.as_ref().is_some_and(|draft| {
            draft
                .entry
                .borrow()
                .as_ref()
                .is_some_and(PasswordEntry::valid)
        }) {
            return;
        }
        let password = self
            .sudo
            .take()
            .and_then(|draft| draft.entry.borrow_mut().take())
            .and_then(PasswordEntry::into_password);
        if let Some(password) = password {
            self.answer_diagnostic(prompt, true, Some(password), window, cx);
        }
    }

    pub(super) fn cancel_sudo_draft(&mut self, cx: &mut Context<Self>) {
        if let Some(draft) = self.sudo.take() {
            let _ = self
                .approvals
                .respond(draft.id, Err("本次 sudo 审批已取消。"));
            self.request = None;
            cx.notify();
        }
    }

    pub fn dismiss_approval_panel(&mut self, cx: &mut Context<Self>) {
        self.cancel_sudo_draft(cx);
        if let Some((id, cancel)) = self.sudo_dispatch.take() {
            cancel.cancel();
            let _ = self.approvals.respond(id, Err("本次 sudo 审批已取消。"));
            self.sudo_notice = Some("本机已取消等待。远端操作可能已经执行，请查看服务当前状态。");
        }
        self.revoke_file_access(cx);
    }

    pub(super) fn render_sudo_review(
        &self,
        prompt: &ApprovalPrompt,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        if !self.can_enter_sudo(prompt) {
            return None;
        }
        let id = prompt.asset_id.as_deref()?;
        let (host, port, user) = if let Some((target, _)) = self.agent_target(id) {
            (&target.host, target.port, &target.username)
        } else {
            let source = &self.scope.as_ref()?.source;
            (&source.host, source.port, &source.username)
        };
        let host = if host.contains(':') {
            format!("[{host}]")
        } else {
            host.clone()
        };
        let target = format!("目标主机 {host}:{port} · 登录用户 {user}");
        let id = prompt.id;
        let armed = self.sudo.as_ref().filter(|draft| draft.id == id);
        let theme = WorkspaceTheme::read(cx);
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .children(prompt.shell.is_none().then(|| {
                    div()
                        .id("mcp-service-control-target")
                        .role(Role::Status)
                        .aria_label(target.clone())
                        .child(target)
                }))
                .child(
                    div().child(
                        pointer_button("mcp-use-sudo")
                            .small()
                            .outline()
                            .label(if armed.is_some() {
                                "取消使用 sudo"
                            } else {
                                "使用 sudo"
                            })
                            .on_click(cx.listener(move |panel, _, window, cx| {
                                panel.toggle_sudo(id, window, cx)
                            })),
                    ),
                )
                .children(armed.map(|draft| {
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_color(theme.muted)
                                .child("密码仅用于本次服务操作。"),
                        )
                        .child(draft.input.clone())
                }))
                .into_any_element(),
        )
    }

    pub(super) fn sudo_confirmation(&self, id: u64, cx: &mut Context<Self>) -> Option<Button> {
        let draft = self.sudo.as_ref().filter(|draft| draft.id == id)?;
        let valid = draft
            .entry
            .borrow()
            .as_ref()
            .is_some_and(PasswordEntry::valid);
        Some(
            pointer_button("mcp-confirm-sudo")
                .small()
                .danger()
                .label("确认以 sudo 执行")
                .disabled_with_cursor(!valid)
                .on_click(cx.listener(move |panel, event, window, cx| {
                    if matches!(event, gpui_kit::ClickEvent::Keyboard(key)
                        if key.button == gpui_kit::KeyboardButton::Enter)
                    {
                        return;
                    }
                    panel.answer_sudo(id, window, cx);
                })),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sudo_input_preserves_whitespace_and_utf8_and_rejects_invalid_attempts() {
        let mut input = PasswordEntry::default();
        input.append(" abc ");
        input.append("密");
        input.backspace();
        input.append("码");
        assert_eq!(input.into_password().unwrap().as_str(), " abc 码");

        for invalid in ["\r", "\n", "\0", &"密".repeat(171)] {
            let mut input = PasswordEntry::default();
            input.append("prefix");
            input.append(invalid);
            input.append("ignored suffix");
            assert!(!input.valid());
            input.backspace();
            input.append("retyped");
            assert_eq!(input.into_password().unwrap().as_str(), "retyped");
        }
        let mut input = PasswordEntry::default();
        input.append(&"x".repeat(512));
        assert_eq!(input.into_password().unwrap().len(), 512);
        assert!(PasswordEntry::default().into_password().is_none());
    }
}
