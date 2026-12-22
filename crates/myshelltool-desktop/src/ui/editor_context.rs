use std::rc::Rc;

use gpui_kit::{AnyWindowHandle, Context, Entity, Window};
use myshelltool_desktop::editor::{EditorRemoteContext, EditorWorkspace};

use super::{Desktop, SessionState, Workbench};

pub(super) fn register_copy_target_guard(
    editor: &Entity<EditorWorkspace>,
    desktop: &Rc<Desktop>,
    source: AnyWindowHandle,
    cx: &mut Context<Workbench>,
) {
    let desktop = Rc::downgrade(desktop);
    editor.update(cx, |editor, _| {
        editor.set_copy_target_guard(Rc::new(move |target, cx| {
            desktop
                .upgrade()
                .is_none_or(|desktop| desktop.other_window_has_copy_target(source, target, cx))
        }));
    });
}

impl Workbench {
    pub(super) fn revoke_editor_copy(&self, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, _| editor.revoke_copy_authorization());
    }

    #[cfg(feature = "mcp")]
    pub(super) fn revoke_editor_suggestion(&self, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.revoke_mcp_editor_suggestion(cx));
    }

    pub(super) fn update_editor_context(&self, cx: &mut Context<Self>) {
        let current = self
            .sessions
            .iter()
            .find(|session| {
                Some(session.id) == self.active_id
                    && matches!(session.state, SessionState::Connected)
            })
            .and_then(|session| {
                let transport = session
                    .transport
                    .as_ref()
                    .filter(|transport| transport.is_active())?;
                let identity = transport
                    .accepted_host_key()
                    .map(|key| format!("{}\n{}", session.target.title(), key.fingerprint));
                Some(EditorRemoteContext::new(
                    transport.file_client(),
                    identity,
                    session.target.title(),
                ))
            });
        self.editor
            .update(cx, |editor, cx| editor.set_remote_context(current, cx));
    }

    pub(super) fn open_editor_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.update_editor_context(cx);
        self.editor.update(cx, |editor, cx| editor.show(window, cx));
    }
}
