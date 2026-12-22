mod backups;
mod conflict;
mod copy_overwrite;
mod drafts;
mod folding;
mod highlight;
#[cfg(feature = "mcp")]
mod mcp_suggestion;
mod opening;
mod operations;
mod preview;
mod remote_copy;
#[cfg(feature = "mcp")]
pub use mcp_suggestion::McpEditorScope;
mod replacement;
mod surface;
mod tools;
mod workspace;

pub use opening::{EditorLocalFileDrag, EditorRemoteContext};
pub use workspace::{CloseDocument, EditorWorkspace};

use std::path::{Path, PathBuf};

use gpui_kit::component::{
    dialog::Dialog,
    input::{EditorState, InputEvent, InputState},
};
use gpui_kit::{
    App, AppContext, Context, Entity, FocusHandle, Focusable, Styled, Subscription, Task,
    WeakEntity, Window, px,
};
use tokio::runtime::Handle;

use crate::{
    dialog_style::workbench_dialog,
    files::{FileClient, FileError, FileSnapshot, read_local_snapshot, write_local_snapshot},
    theme::WorkspaceTheme,
};

use super::{
    TextSettings,
    storage::{DocumentKey, EditorStorage},
};

#[derive(Clone)]
pub enum EditorTarget {
    Local(PathBuf),
    Remote {
        path: String,
        client: FileClient,
        identity: Option<String>,
    },
}

impl EditorTarget {
    fn path(&self) -> String {
        match self {
            Self::Local(path) => path.to_string_lossy().into_owned(),
            Self::Remote { path, .. } => path.clone(),
        }
    }

    fn local(&self) -> bool {
        matches!(self, Self::Local(_))
    }

    fn same_document(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Local(a), Self::Local(b)) => a == b,
            (
                Self::Remote {
                    path: a,
                    client: caller,
                    ..
                },
                Self::Remote {
                    path: b,
                    client: active,
                    ..
                },
            ) => a == b && caller.same_session(active),
            _ => false,
        }
    }

    fn key(&self) -> Option<DocumentKey> {
        match self {
            Self::Local(path) => path
                .to_str()
                .map(|path| DocumentKey::Local(path.to_string())),
            Self::Remote {
                path,
                identity: Some(server),
                ..
            } => Some(DocumentKey::Remote {
                server: server.clone(),
                path: path.clone(),
            }),
            Self::Remote { identity: None, .. } => None,
        }
    }

    async fn read(&self) -> Result<FileSnapshot, FileError> {
        match self {
            Self::Local(path) => read_local_snapshot(path).await,
            Self::Remote { client, path, .. } => client.read_editor_snapshot(path).await,
        }
    }

    async fn write(
        &self,
        bytes: Vec<u8>,
        expected: Option<&FileSnapshot>,
    ) -> Result<FileSnapshot, FileError> {
        match self {
            Self::Local(path) => write_local_snapshot(path, bytes, expected).await,
            Self::Remote { client, path, .. } if expected.is_none() => {
                client.write_editor_new(path, bytes).await
            }
            Self::Remote { client, path, .. } => {
                let expected = expected.ok_or(FileError::Conflict)?;
                client.replace_editor_snapshot(path, bytes, expected).await
            }
        }
    }
}

pub fn open_editor(
    target: EditorTarget,
    runtime: Handle,
    profile: Option<PathBuf>,
    window: &mut Window,
    cx: &mut gpui_kit::App,
) {
    let workspace = cx.new(|_| EditorWorkspace::new(runtime, profile));
    workspace.update(cx, |workspace, cx| workspace.open(target, window, cx));
}

fn editor_dialog(dialog: Dialog, window: &Window, has_document: bool, cx: &App) -> Dialog {
    let viewport = window.viewport_size();
    let width = (viewport.width - px(80.)).min(px(1000.));
    let dialog = workbench_dialog(dialog, width, WorkspaceTheme::read(cx))
        .pb_4()
        .title("文本编辑器")
        .keyboard(false)
        .close_button(false);
    if has_document {
        // The dialog owns the height budget. Its title and padding come out of
        // that budget before the document layout divides the space that remains.
        dialog.h((viewport.height - px(64.)).max(px(0.)).min(px(820.)))
    } else {
        dialog
    }
}

struct Loaded {
    snapshot: FileSnapshot,
    text: String,
    settings: TextSettings,
}

struct EditorView {
    target: EditorTarget,
    runtime: Handle,
    storage: Option<EditorStorage>,
    engine: Entity<EditorState>,
    _events: Subscription,
    _cursor_updates: Subscription,
    cursor_report: (u32, u32, usize),
    jump: Entity<InputState>,
    jump_focus: FocusHandle,
    jump_open: bool,
    _jump_events: Subscription,
    _jump_blur: Subscription,
    preview: preview::Preview,
    preview_work: Option<Task<()>>,
    replacement: replacement::Replacement,
    workspace: Option<(WeakEntity<EditorWorkspace>, usize)>,
    copy_identity: Option<EditorTarget>,
    loaded: Option<Loaded>,
    backup_label: Option<String>,
    settings: TextSettings,
    busy: bool,
    dirty: bool,
    status: Option<String>,
    failed: bool,
    conflict: Option<conflict::SaveConflict>,
    document_generation: u64,
    draft_binding: Option<drafts::DraftBinding>,
    draft_offer: bool,
    #[cfg(feature = "mcp")]
    suggestion: mcp_suggestion::Suggestion,
}

impl EditorView {
    fn new(
        target: EditorTarget,
        runtime: Handle,
        storage: Option<EditorStorage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let path = target.path();
        let engine = cx.new(|cx| {
            let language = highlight::language_for_path(Path::new(&path));
            let mut engine = EditorState::new(window, cx)
                .language(language)
                .searchable(false)
                .replaceable(false)
                .line_number(true)
                .folding(folding::supports(language));
            engine.set_highlighter_factory(highlight::factory(), cx);
            engine
        });
        let _events = cx.subscribe(&engine, |editor, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                editor.recheck_dirty(cx);
                editor.queue_preview(cx);
                editor.update_replace_query(cx);
                cx.notify();
            }
        });
        let _cursor_updates = cx.observe(&engine, |editor, state, cx| {
            use gpui_kit::component::input::RopeExt;
            let state = state.read(cx);
            let position = state.cursor_position();
            let report = (
                position.line + 1,
                position.character + 1,
                state.text().lines_len(),
            );
            if editor.cursor_report != report {
                editor.cursor_report = report;
                cx.notify();
            }
        });
        let jump = cx.new(|cx| InputState::new(window, cx).placeholder("行号"));
        let jump_focus = cx.focus_handle();
        let _jump_blur = cx.on_focus_out(&jump_focus, window, |editor, _, _, cx| {
            if editor.jump_open {
                editor.jump_open = false;
                cx.notify();
            }
        });
        let _jump_events = cx.subscribe_in(&jump, window, |editor, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                editor.submit_jump(window, cx);
            }
        });
        let replacement = replacement::Replacement::new(&engine, window, cx);
        Self {
            target,
            runtime,
            storage,
            engine,
            _events,
            _cursor_updates,
            cursor_report: (1, 1, 1),
            jump,
            jump_focus,
            jump_open: false,
            _jump_events,
            _jump_blur,
            preview: preview::Preview::new(&path),
            preview_work: None,
            replacement,
            workspace: None,
            copy_identity: None,
            loaded: None,
            backup_label: None,
            settings: TextSettings::default(),
            busy: false,
            dirty: false,
            status: None,
            failed: false,
            conflict: None,
            document_generation: 0,
            draft_binding: None,
            draft_offer: false,
            #[cfg(feature = "mcp")]
            suggestion: Default::default(),
        }
    }

    fn recheck_dirty(&mut self, cx: &Context<Self>) {
        if self.backup_label.is_some() {
            return;
        }
        if let Some(loaded) = &self.loaded {
            let value = self.engine.read(cx).text();
            self.dirty = loaded.settings != self.settings
                || value.len() != loaded.text.len()
                || !value.bytes().eq(loaded.text.bytes());
        }
    }

    fn install(
        &mut self,
        snapshot: FileSnapshot,
        text: String,
        settings: TextSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = self.target.path();
        let language = highlight::language_for_path(Path::new(&path));
        self.preview.retarget(&path);
        self.engine.update(cx, |engine, cx| {
            engine.set_highlighter(language, cx);
            engine.set_folding(folding::supports(language), window, cx);
            engine.close_search(cx);
            engine.set_value(text.clone(), window, cx);
        });
        self.reset_document_search(cx);
        self.settings = settings.clone();
        self.loaded = Some(Loaded {
            snapshot,
            text,
            settings,
        });
        self.dirty = false;
        self.conflict = None;
        self.document_generation = self.document_generation.wrapping_add(1);
        self.queue_preview(cx);
        let focused_document = self.workspace.as_ref().is_none_or(|(workspace, id)| {
            workspace
                .upgrade()
                .is_some_and(|workspace| workspace.read(cx).shows(*id))
        });
        if focused_document {
            let focus = self.engine.read(cx).focus_handle(cx);
            focus.focus(window, cx);
        }
    }

    fn message(&mut self, status: impl Into<String>, failed: bool, cx: &mut Context<Self>) {
        self.status = Some(status.into());
        self.failed = failed;
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((workspace, id)) = self.workspace.take() {
            window.defer(cx, move |window, cx| {
                let _ = workspace.update(cx, |workspace, cx| workspace.remove(id, window, cx));
            });
        }
    }

    fn persistence(&self) -> Option<(EditorStorage, DocumentKey)> {
        self.storage.clone().zip(self.target.key())
    }

    fn tab_name(&self) -> String {
        let path = self.target.path();
        let name = path.rsplit(['/', '\\']).next().unwrap_or(&path);
        self.backup_label
            .as_ref()
            .map_or_else(|| name.to_owned(), |label| format!("{name}（{label}）"))
    }
}
