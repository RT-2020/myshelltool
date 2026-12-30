use std::{path::PathBuf, rc::Rc};

use gpui_kit::component::{Sizable, WindowExt, button::ButtonVariants, dialog::DialogId};
use gpui_kit::{
    App, AppContext, Context, Entity, ExternalPaths, Focusable, InteractiveElement, IntoElement,
    ParentElement, PathPromptOptions, Render, StatefulInteractiveElement, Styled, Subscription,
    Task, Window, div, px,
};
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;

use crate::theme::{ButtonCursorExt, WorkspaceTheme, pointer_button};

use super::opening::{EditorLocalFileDrag, EditorRemoteContext};
use super::{DocumentKey, EditorStorage, EditorTarget, EditorView, Loaded, editor_dialog};
use crate::editor::storage::Draft;

struct DirtyDraft {
    tab: usize,
    target: EditorTarget,
    key: DocumentKey,
    draft: Draft,
    expected: Option<String>,
}

impl PartialEq for DirtyDraft {
    fn eq(&self, other: &Self) -> bool {
        self.tab == other.tab
            && self.target.same_document(&other.target)
            && self.key == other.key
            && self.draft == other.draft
            && self.expected == other.expected
    }
}

struct Tab {
    id: usize,
    editor: Entity<EditorView>,
    _updates: Subscription,
}

type CopyTargetGuard = Rc<dyn Fn(&EditorTarget, &App) -> bool>;

#[derive(Debug, PartialEq, Eq)]
pub struct CloseDocument {
    tab: usize,
    digest: [u8; 32],
}

pub struct EditorWorkspace {
    pub(super) runtime: Handle,
    storage: Option<EditorStorage>,
    tabs: Vec<Tab>,
    active: Option<usize>,
    next_tab: usize,
    pub(super) dialog: Option<DialogId>,
    pub(super) remote: Option<EditorRemoteContext>,
    pub(super) remote_copy_scope: CancellationToken,
    copy_target_guard: Option<CopyTargetGuard>,
    pub(super) opening_drop: Option<Task<()>>,
    saving_drafts: Option<Task<()>>,
    pub(super) notice: Option<&'static str>,
    #[cfg(feature = "mcp")]
    pub(super) mcp_editor_scope: Option<super::McpEditorScope>,
}

impl EditorWorkspace {
    pub fn new(runtime: Handle, profile: Option<PathBuf>) -> Self {
        Self {
            runtime,
            storage: profile.and_then(|root| EditorStorage::new(root).ok()),
            tabs: Vec::new(),
            active: None,
            next_tab: 0,
            dialog: None,
            remote: None,
            remote_copy_scope: CancellationToken::new(),
            copy_target_guard: None,
            opening_drop: None,
            saving_drafts: None,
            notice: None,
            #[cfg(feature = "mcp")]
            mcp_editor_scope: None,
        }
    }

    #[cfg(feature = "mcp")]
    pub fn set_mcp_editor_scope(
        &mut self,
        scope: Option<super::McpEditorScope>,
        cx: &mut Context<Self>,
    ) {
        if let Some(old) = self.mcp_editor_scope.take() {
            old.revoke();
        }
        self.mcp_editor_scope = scope;
        cx.notify();
    }

    #[cfg(feature = "mcp")]
    pub fn revoke_mcp_editor_suggestion(&mut self, cx: &mut Context<Self>) {
        if let Some(scope) = &self.mcp_editor_scope {
            scope.revoke();
        }
        cx.notify();
    }

    pub fn has_unsaved(&self, cx: &App) -> bool {
        self.saving_drafts.is_some()
            || self.tabs.iter().any(|tab| {
                let editor = tab.editor.read(cx);
                editor.dirty || editor.busy
            })
    }

    pub fn has_pending_operations(&self, cx: &App) -> bool {
        self.saving_drafts.is_some()
            || self.opening_drop.is_some()
            || self.tabs.iter().any(|tab| tab.editor.read(cx).busy)
    }

    /// Compare approved unsaved edits across asynchronous confirmation without
    /// returning the document text to workbench state.
    pub fn close_documents(&self, cx: &App) -> Option<Vec<CloseDocument>> {
        use sha2::{Digest, Sha256};
        self.tabs
            .iter()
            .filter(|tab| tab.editor.read(cx).dirty)
            .map(|tab| {
                let editor = tab.editor.read(cx);
                let draft = editor.draft(cx);
                let bytes = zeroize::Zeroizing::new(serde_json::to_vec(&draft).ok()?);
                Some(CloseDocument {
                    tab: tab.id,
                    digest: Sha256::digest(bytes).into(),
                })
            })
            .collect()
    }

    pub fn save_dirty_drafts(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(Result<usize, String>, &mut Window, &mut App) + 'static,
    ) {
        if self.saving_drafts.is_some() {
            done(Err("正在保存草稿，请稍候。".into()), window, cx);
            return;
        }
        let drafts = match self.dirty_drafts(cx) {
            Ok(drafts) if drafts.is_empty() => {
                done(Ok(0), window, cx);
                return;
            }
            Ok(drafts) => drafts,
            Err(error) => {
                done(Err(error), window, cx);
                return;
            }
        };
        let Some(storage) = self.storage.clone() else {
            done(Err("编辑器草稿目录不可用。".into()), window, cx);
            return;
        };
        let write = self.runtime.spawn(async move {
            for item in &drafts {
                if !item.target.matches_draft_key(&item.key).await? {
                    return Err("文档身份发生变化，窗口保留。".into());
                }
            }
            tokio::task::spawn_blocking(move || {
                storage.save_draft_set(
                    drafts
                        .iter()
                        .map(|item| (&item.key, &item.draft, item.expected.as_deref())),
                )?;
                Ok::<_, String>(drafts)
            })
            .await
            .map_err(|_| "批量草稿保存任务中断。")?
        });
        self.saving_drafts = Some(cx.spawn_in(window, async move |workspace, cx| {
            let saved = write
                .await
                .unwrap_or_else(|_| Err("草稿写入任务已中断。".into()));
            let _ = workspace.update_in(cx, |workspace, window, cx| {
                workspace.saving_drafts = None;
                let outcome = saved.and_then(|saved| {
                    if workspace.dirty_drafts(cx)? != saved {
                        return Err("保存草稿期间编辑内容发生变化，窗口将保持打开。".into());
                    }
                    Ok(saved.len())
                });
                cx.notify();
                done(outcome, window, cx);
            });
        }));
        cx.notify();
    }

    fn dirty_drafts(&self, cx: &App) -> Result<Vec<DirtyDraft>, String> {
        let mut drafts = Vec::new();
        for tab in &self.tabs {
            let editor = tab.editor.read(cx);
            if editor.busy {
                return Err("还有编辑器操作未完成，请稍候。".into());
            }
            if editor.dirty {
                let key = editor
                    .draft_binding
                    .as_ref()
                    .map(|binding| binding.key.clone())
                    .ok_or_else(|| "有未保存的标签缺少可信文件身份，无法保存为草稿。".to_owned())?;
                drafts.push(DirtyDraft {
                    tab: tab.id,
                    target: editor.target.clone(),
                    key,
                    draft: editor.draft(cx),
                    expected: editor
                        .draft_binding
                        .as_ref()
                        .filter(|binding| binding.owned)
                        .and_then(|binding| binding.record.as_ref())
                        .map(|record| record.version.clone()),
                });
            }
        }
        Ok(drafts)
    }

    pub(super) fn shows(&self, id: usize) -> bool {
        self.dialog.is_some() && self.active == Some(id)
    }

    pub fn set_copy_target_guard(&mut self, guard: CopyTargetGuard) {
        self.copy_target_guard = Some(guard);
    }

    #[cfg(feature = "mcp")]
    pub fn mcp_path_open(&self, path: &str, cx: &App) -> bool {
        let matches = |target: &EditorTarget| match target {
            EditorTarget::Local(local) => crate::files::transfer_targets::local_targets_overlap(
                local,
                std::path::Path::new(path),
            ),
            EditorTarget::Remote { path: remote, .. } => {
                crate::files::transfer_targets::remote_targets_overlap(remote, path)
            }
        };
        self.tabs.iter().any(|tab| {
            let view = tab.editor.read(cx);
            view.backup_label.is_none()
                && (matches(&view.target) || view.copy_identity.as_ref().is_some_and(matches))
        })
    }

    pub fn copy_target_is_open(&self, target: &EditorTarget, cx: &App) -> bool {
        self.copy_target_is_open_except(target, None, cx)
    }

    fn copy_target_is_open_except(
        &self,
        target: &EditorTarget,
        source: Option<usize>,
        cx: &App,
    ) -> bool {
        self.tabs
            .iter()
            .filter(|tab| Some(tab.id) != source)
            .any(|tab| {
                let view = tab.editor.read(cx);
                view.backup_label.is_none()
                    && (super::copy_overwrite::same_copy_target(&view.target, target)
                        || view.copy_identity.as_ref().map_or_else(
                            || {
                                (view.busy || view.loaded.is_some())
                                    && view.target.local() == target.local()
                            },
                            |identity| super::copy_overwrite::same_copy_target(identity, target),
                        ))
            })
    }

    pub(super) fn can_copy_to(&self, source: usize, target: &EditorTarget, cx: &App) -> bool {
        !self.copy_target_is_open_except(target, Some(source), cx)
            && self
                .copy_target_guard
                .as_ref()
                .is_none_or(|guard| !guard(target, cx))
    }

    #[cfg(feature = "test-support")]
    pub fn copy_authorization_for_test(&self) -> CancellationToken {
        self.remote_copy_scope.clone()
    }

    pub(super) fn revoke_remote_copies(&mut self) {
        std::mem::take(&mut self.remote_copy_scope).cancel();
    }

    pub fn revoke_copy_authorization(&mut self) {
        self.revoke_remote_copies();
    }

    pub fn open(&mut self, target: EditorTarget, window: &mut Window, cx: &mut Context<Self>) {
        super::copy_overwrite::CopyWrite::cancel_for_opening(&target);
        if let Some(id) = self
            .tabs
            .iter()
            .find(|tab| {
                let editor = tab.editor.read(cx);
                editor.backup_label.is_none() && editor.target.same_document(&target)
            })
            .map(|tab| tab.id)
        {
            self.show(window, cx);
            self.activate(id, window, cx);
            return;
        }
        let (id, editor) = self.create_tab(target, self.storage.clone(), window, cx);
        self.show(window, cx);
        self.activate(id, window, cx);
        editor.update(cx, |editor, cx| editor.load("utf-8".into(), window, cx));
    }

    pub(super) fn open_backup(
        &mut self,
        origin: EditorTarget,
        label: String,
        loaded: Loaded,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (id, editor) = self.create_tab(origin, None, window, cx);
        editor.update(cx, |editor, _| editor.backup_label = Some(label));
        self.activate(id, window, cx);
        window.defer(cx, move |window, cx| {
            editor.update(cx, |editor, cx| {
                editor.install(loaded.snapshot, loaded.text, loaded.settings, window, cx);
            });
        });
    }

    fn create_tab(
        &mut self,
        target: EditorTarget,
        storage: Option<EditorStorage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (usize, Entity<EditorView>) {
        let id = self.next_tab;
        self.next_tab += 1;
        let workspace = cx.weak_entity();
        let editor = cx.new(|cx| {
            let mut editor = EditorView::new(target, self.runtime.clone(), storage, window, cx);
            editor.workspace = Some((workspace, id));
            editor
        });
        let _updates = cx.observe(&editor, |_, _, cx| cx.notify());
        self.tabs.push(Tab {
            id,
            editor: editor.clone(),
            _updates,
        });
        (id, editor)
    }

    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        let workspace = cx.entity();
        self.dialog = Some(window.open_dialog(cx, move |dialog, window, cx| {
            editor_dialog(dialog, window, !workspace.read(cx).tabs.is_empty(), cx).content({
                let workspace = workspace.clone();
                move |body, _, _| body.min_h_0().overflow_hidden().child(workspace.clone())
            })
        }));
        cx.notify();
    }

    fn hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.revoke_remote_copies();
        #[cfg(feature = "mcp")]
        self.revoke_mcp_editor_suggestion(cx);
        self.opening_drop.take();
        if let Some(dialog) = self.dialog.take() {
            window.close_dialog_by_id(dialog, cx);
        }
        cx.notify();
    }

    fn activate(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.active != Some(id) {
            self.revoke_remote_copies();
        }
        #[cfg(feature = "mcp")]
        if self.active != Some(id) {
            self.revoke_mcp_editor_suggestion(cx);
        }
        let Some(tab) = self.tabs.iter().find(|tab| tab.id == id) else {
            return;
        };
        self.active = Some(id);
        tab.editor
            .read(cx)
            .engine
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
        cx.notify();
    }

    pub(super) fn remove(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        self.tabs.remove(index);
        if self.active == Some(id) {
            self.revoke_remote_copies();
            self.active = None;
            if let Some(next) = self.tabs.get(index).or_else(|| self.tabs.last()) {
                self.activate(next.id, window, cx);
            }
        }
        if self.tabs.is_empty() {
            self.hide(window, cx);
        }
        cx.notify();
    }

    fn open_local_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reply = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("选择要编辑的本机文本文件".into()),
        });
        cx.spawn_in(window, async move |workspace, cx| {
            let reply = reply.await;
            let _ = workspace.update_in(cx, |workspace, window, cx| match reply {
                Ok(Ok(Some(paths))) => {
                    for path in paths {
                        workspace.open(EditorTarget::Local(path), window, cx);
                    }
                }
                Ok(Ok(None)) => {}
                _ => {
                    workspace.notice = Some("无法打开本机文件选择窗口。");
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

impl Drop for EditorWorkspace {
    fn drop(&mut self) {
        self.remote_copy_scope.cancel();
    }
}

impl Render for EditorWorkspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        div()
            .id("editor-workspace")
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(theme.accent_soft))
            .drag_over::<EditorLocalFileDrag>(move |style, _, _, _| style.bg(theme.accent_soft))
            .on_drop(cx.listener(|workspace, paths: &ExternalPaths, window, cx| {
                cx.stop_propagation();
                workspace.open_dropped_paths(paths.paths(), window, cx);
            }))
            .on_drop(
                cx.listener(|workspace, paths: &EditorLocalFileDrag, window, cx| {
                    cx.stop_propagation();
                    workspace.open_dropped_entries(paths, window, cx);
                }),
            )
            .flex()
            .flex_col()
            .flex_1()
            .gap(px(8.))
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .flex_wrap()
                    .flex_shrink_0()
                    .gap(px(8.))
                    .child(
                        pointer_button("editor-open-local")
                            .small()
                            .outline()
                            .label("打开本机文件…")
                            .on_click(cx.listener(|workspace, _, window, cx| {
                                workspace.open_local_files(window, cx)
                            })),
                    )
                    .child(
                        pointer_button("editor-open-local-path")
                            .small()
                            .outline()
                            .label("按本机路径…")
                            .on_click(cx.listener(|workspace, _, window, cx| {
                                workspace.prompt_path(false, window, cx)
                            })),
                    )
                    .child(
                        pointer_button("editor-open-remote-path")
                            .small()
                            .outline()
                            .label("按远程路径…")
                            .disabled_with_cursor(self.remote.is_none())
                            .on_click(cx.listener(|workspace, _, window, cx| {
                                workspace.prompt_path(true, window, cx)
                            })),
                    )
                    .child(
                        pointer_button("editor-hide")
                            .small()
                            .ghost()
                            .label("收起编辑器")
                            .on_click(
                                cx.listener(|workspace, _, window, cx| workspace.hide(window, cx)),
                            ),
                    ),
            )
            .children(
                self.notice
                    .map(|notice| div().text_color(theme.danger).child(notice)),
            )
            .child(
                div()
                    .id("editor-tabs")
                    .overflow_x_scroll()
                    .border_b_1()
                    .border_color(theme.border)
                    .flex()
                    .flex_shrink_0()
                    .min_w_0()
                    .gap(px(6.))
                    .children(self.tabs.iter().map(|tab| {
                        let editor = tab.editor.read(cx);
                        let name = editor.tab_name();
                        let label = if editor.dirty {
                            format!("{name}（未保存）")
                        } else {
                            name.clone()
                        };
                        let id = tab.id;
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .flex_shrink_0()
                            .rounded_sm()
                            .bg(if self.active == Some(id) {
                                theme.accent_soft
                            } else {
                                theme.panel_alt
                            })
                            .child(
                                pointer_button(("editor-select-tab", id))
                                    .small()
                                    .ghost()
                                    .label(label)
                                    .tooltip(editor.target.path())
                                    .on_click(cx.listener(move |workspace, _, window, cx| {
                                        workspace.activate(id, window, cx)
                                    })),
                            )
                            .child(
                                pointer_button(("editor-close-tab", id))
                                    .small()
                                    .ghost()
                                    .label("×")
                                    .accessibility_label(format!("关闭 {name}"))
                                    .on_click(cx.listener(move |workspace, _, window, cx| {
                                        if let Some(tab) =
                                            workspace.tabs.iter().find(|tab| tab.id == id)
                                        {
                                            tab.editor.update(cx, |editor, cx| {
                                                editor.request_close(window, cx)
                                            });
                                        }
                                    })),
                            )
                    })),
            )
            .children(
                self.active
                    .and_then(|id| self.tabs.iter().find(|tab| tab.id == id))
                    .map(|tab| tab.editor.clone()),
            )
    }
}
