use gpui_kit::{Context, DragMoveEvent, Entity, ExternalPaths, Window};
use myshelltool_desktop::file_panel::{DropTarget, FilePanel, InitialDropState, InitialDropTarget};

use super::{SessionState, Workbench};

pub(super) struct FileDropCapture {
    ticket: DragTicket<Destination>,
}

struct Destination {
    session: usize,
    panel: Entity<FilePanel>,
    mode: DestinationMode,
}

enum DestinationMode {
    Directory(DropTarget),
    InitialHome,
    ConfirmingHome(InitialDropTarget),
}

struct DragTicket<T> {
    identity: usize,
    target: Option<T>,
}

impl<T> DragTicket<T> {
    fn new(identity: usize, target: Option<T>) -> Self {
        Self { identity, target }
    }

    fn invalidate(&mut self) {
        self.target = None;
    }

    fn claim(self, identity: usize) -> Option<T> {
        (self.identity == identity).then_some(self.target).flatten()
    }
}

fn drag_identity(paths: &ExternalPaths) -> usize {
    // GPUI passes the same Arc payload to both callbacks during the native drag.
    std::ptr::from_ref(paths).addr()
}

impl Workbench {
    pub(super) fn track_external_file_drag(
        &mut self,
        event: &DragMoveEvent<ExternalPaths>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(paths) = event.dragged_item().downcast_ref::<ExternalPaths>() else {
            return;
        };
        self.tab_drag = None;
        let identity = drag_identity(paths);
        if self
            .file_drop
            .as_ref()
            .is_some_and(|capture| capture.ticket.identity == identity)
        {
            return;
        }
        let destination = if self.shortcuts_blocked(window, cx) {
            None
        } else {
            self.sessions
                .iter()
                .find(|session| {
                    Some(session.id) == self.active_id
                        && matches!(session.state, SessionState::Connected)
                        && session
                            .transport
                            .as_ref()
                            .is_some_and(|transport| transport.is_active())
                })
                .and_then(|session| {
                    let files = session.files.read(cx);
                    let mode = if !session.files_attached {
                        DestinationMode::InitialHome
                    } else if let Some(ticket) = files.initial_drop_target() {
                        DestinationMode::ConfirmingHome(ticket)
                    } else {
                        DestinationMode::Directory(files.drop_target()?)
                    };
                    Some(Destination {
                        session: session.id,
                        panel: session.files.clone(),
                        mode,
                    })
                })
        };
        self.file_drop = Some(FileDropCapture {
            ticket: DragTicket::new(identity, destination),
        });
    }

    pub(super) fn invalidate_file_drop(&mut self) {
        if let Some(capture) = self.file_drop.as_mut() {
            capture.ticket.invalidate();
        }
    }

    pub(super) fn clear_external_file_drag(
        &mut self,
        _: &gpui_kit::FileDropEvent,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        self.file_drop = None;
    }

    pub(super) fn accept_external_files(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let destination = self
            .file_drop
            .take()
            .and_then(|capture| capture.ticket.claim(drag_identity(paths)));
        if self.editor.read(cx).is_open() {
            return;
        }
        let accepted = destination.filter(|destination| {
            !paths.paths().is_empty()
                && !self.shortcuts_blocked(window, cx)
                && self.active_id == Some(destination.session)
                && self.sessions.iter().any(|session| {
                    session.id == destination.session
                        && session.files == destination.panel
                        && matches!(session.state, SessionState::Connected)
                        && session
                            .transport
                            .as_ref()
                            .is_some_and(|transport| transport.is_active())
                        && match &destination.mode {
                            DestinationMode::Directory(expected) => {
                                session.files.read(cx).drop_target().as_ref() == Some(expected)
                            }
                            DestinationMode::InitialHome => !session.files_attached,
                            DestinationMode::ConfirmingHome(ticket) => session
                                .files
                                .read(cx)
                                .resolve_initial_drop(*ticket)
                                .is_some(),
                        }
                })
        });
        let Some(destination) = accepted else {
            self.window_notice = Some("会话或远程目录已变化，未上传拖入的文件。");
            cx.notify();
            return;
        };
        self.window_notice = None;
        if self
            .sessions
            .iter()
            .any(|session| session.id == destination.session && !session.files_open)
        {
            self.toggle_files(destination.session, window, cx);
        }
        destination
            .panel
            .update(cx, |panel, cx| match destination.mode {
                DestinationMode::Directory(target) => {
                    panel.upload_dropped_paths(target, paths.paths(), window, cx)
                }
                DestinationMode::InitialHome => {
                    panel.upload_dropped_paths_when_home_loaded(paths.paths(), window, cx)
                }
                DestinationMode::ConfirmingHome(ticket) => match panel.resolve_initial_drop(ticket)
                {
                    Some(InitialDropState::Waiting) => {
                        panel.upload_dropped_paths_when_home_loaded(paths.paths(), window, cx)
                    }
                    Some(InitialDropState::Ready(target)) => {
                        panel.upload_dropped_paths(target, paths.paths(), window, cx)
                    }
                    None => {}
                },
            });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::DragTicket;

    #[test]
    fn another_drag_or_session_change_cannot_claim_the_original_remote_target() {
        assert_eq!(DragTicket::new(42, Some("original")).claim(43), None);
        let mut ticket = DragTicket::new(42, Some("original"));
        ticket.invalidate();
        assert_eq!(ticket.claim(42), None);
        assert_eq!(
            DragTicket::new(42, Some("original")).claim(42),
            Some("original")
        );
    }
}
