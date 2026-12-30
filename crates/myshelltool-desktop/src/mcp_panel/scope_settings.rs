use std::{
    cell::Cell,
    collections::BTreeSet,
    path::Path,
    rc::Rc,
    sync::{Arc, OnceLock},
};

use gpui_kit::{
    AppContext, Context, Div, Entity, FocusHandle, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Role, StatefulInteractiveElement, Styled, Subscription, Task, Window,
    assets::IconName,
    component::{
        Selectable, Sizable, WindowExt,
        button::ButtonVariants,
        dialog::DialogId,
        input::{Input, InputEvent, InputState},
    },
    div,
    prelude::FluentBuilder,
    px,
};
use myshelltool_core::mcp_scope::McpScope;
use tokio::runtime::Handle;

use super::{McpPanel, safe_label};
use crate::{
    dialog_style::{dialog_footer, workbench_dialog},
    mcp::{AgentGrant, McpScopeSnapshot, McpScopeState, McpScopeStore, SudoPolicy},
    theme::{ButtonCursorExt, WorkspaceTheme, pointer_button, settings_card, settings_heading},
};

mod catalog;
mod draft;
mod pages;
mod rules;
#[cfg(test)]
mod tests;
mod tree;

pub use catalog::McpPolicyCatalog;
use draft::{Editing, Page};
use rules::{Projection, Rules};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Groups,
    Tags,
    Exclusions,
}

impl Kind {
    const ALL: [(Self, &'static str); 3] = [
        (Self::Groups, "允许的分组"),
        (Self::Tags, "允许的标签"),
        (Self::Exclusions, "排除的资产"),
    ];
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Save,
    Reset,
    Recover,
    RevertV1,
    BlockV1,
}

impl Action {
    fn rules(self, edit: &Editing) -> Rules {
        match self {
            Self::Reset => Rules {
                scope: McpScope::default(),
                grants: vec![],
                all_assets: Some(false),
            },
            Self::Recover => Rules {
                scope: edit.draft.scope.clone(),
                grants: vec![],
                all_assets: Some(false),
            },
            Self::BlockV1 => Rules {
                scope: McpScope::deny_all(),
                grants: vec![],
                all_assets: Some(false),
            },
            _ => edit.draft.clone(),
        }
    }
}

pub(super) struct PolicyEditor {
    pub store: McpScopeStore,
    snapshot: Option<McpScopeSnapshot>,
    catalog: McpPolicyCatalog,
    editing: Option<Editing>,
    dialog: Option<DialogId>,
    work: Option<Task<()>>,
    _watch: Task<()>,
    target_filter: Entity<InputState>,
    _target_filter: Subscription,
    filter: Entity<InputState>,
    _filter: Subscription,
    kind: Kind,
    tree_focus: FocusHandle,
    future: Entity<InputState>,
    option_scroll: gpui_kit::UniformListScrollHandle,
    status: Option<(String, bool)>,
    edit_generation: u64,
}

/// This handle belongs to a single dialog opening. Reading it never waits for I/O.
struct Opening {
    ready: Arc<OnceLock<McpScopeSnapshot>>,
    changes: tokio::sync::watch::Receiver<u64>,
    catalog: McpPolicyCatalog,
    generation: u64,
}

impl PolicyEditor {
    fn try_open_ready(&mut self, opening: &Opening) {
        let Some(snapshot) = opening.ready.get() else {
            return;
        };
        // A changed policy must go through the normal notification and revocation path.
        if self.edit_generation == opening.generation
            && self.snapshot.as_ref() == Some(snapshot)
            && self.catalog == opening.catalog
            && matches!(opening.changes.has_changed(), Ok(false))
        {
            self.work = None;
            self.editing = Some(Editing::new(
                snapshot.clone(),
                opening.catalog.clone(),
                false,
            ));
        }
    }

    pub fn new(
        directory: &Path,
        runtime: &Handle,
        window: &mut Window,
        cx: &mut Context<McpPanel>,
    ) -> Self {
        let store = McpScopeStore::for_profile(directory);
        let mut changed = store.subscribe();
        let _watch = cx.spawn_in(window, async move |panel, cx| {
            while changed.changed().await.is_ok() {
                if panel
                    .update(cx, |panel, cx| panel.policy_changed(cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("筛选当前列表"));
        let _filter = cx.subscribe(&filter, |panel, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                panel.policy.option_scroll = gpui_kit::UniformListScrollHandle::new();
                cx.notify();
            }
        });
        let target_filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("搜索名称、地址、账号或分组"));
        let _target_filter = cx.subscribe(&target_filter, |panel, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                if let Some(edit) = &mut panel.policy.editing {
                    edit.search(
                        panel
                            .policy
                            .target_filter
                            .read(cx)
                            .value()
                            .trim()
                            .to_lowercase(),
                    );
                }
                cx.notify();
            }
        });
        let reader = store.clone();
        let loading = runtime.spawn(async move { reader.read().await });
        let work = Some(cx.spawn_in(window, async move |panel, cx| {
            let result = loading.await;
            let _ = panel.update(cx, |panel, cx| {
                panel.policy.work = None;
                match result {
                    Ok(_) => panel.policy_changed(cx),
                    Err(_) => {
                        panel.policy.status =
                            Some(("未能核实授权范围。已暂停共享，请重新读取。".into(), true))
                    }
                }
                cx.notify();
            });
        }));
        Self {
            store,
            snapshot: None,
            catalog: McpPolicyCatalog::default(),
            editing: None,
            dialog: None,
            work,
            _watch,
            target_filter,
            _target_filter,
            filter,
            _filter,
            kind: Kind::Groups,
            tree_focus: cx.focus_handle(),
            option_scroll: gpui_kit::UniformListScrollHandle::new(),
            future: cx.new(|cx| {
                InputState::new(window, cx).placeholder("预设分组路径，例如 生产/数据库")
            }),
            status: None,
            edit_generation: 0,
        }
    }
}

impl McpPanel {
    pub(super) fn mode_review_catalog(
        &self,
        reviewed: &McpScopeSnapshot,
    ) -> (Option<catalog::Validation>, Vec<String>) {
        let catalog = &self.policy.catalog;
        let excluded = match &reviewed.state {
            McpScopeState::Configured(scope) => catalog
                .data
                .assets
                .iter()
                .filter(|asset| scope.denied_asset_ids.contains(&asset.id))
                .take(6)
                .map(|asset| asset.name.clone())
                .collect(),
            _ => Vec::new(),
        };
        (catalog.guard.clone(), excluded)
    }

    /// A group rename can open the policy dialog without presenting the MCP panel.
    pub fn covers_asset_sidebar(&self) -> bool {
        self.is_presented() || self.policy.dialog.is_some()
    }

    pub fn refresh_policy_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.policy.editing.is_none() {
            self.reload_policy(false, window, cx);
        }
    }
    pub(super) fn policy_preview_allows(&self, local_files: bool, cx: &gpui_kit::App) -> bool {
        self.scope
            .as_ref()
            .is_some_and(|scope| (scope.source.is_current)(cx))
            && self.approvals.scope_preview_allows(None, local_files)
    }
    pub fn set_policy_catalog(&mut self, catalog: McpPolicyCatalog, cx: &mut Context<Self>) {
        if self.policy.catalog != catalog {
            if let Some(edit) = &mut self.policy.editing {
                edit.stale = true;
            }
            cx.notify();
        }
        self.policy.catalog = catalog;
    }

    fn policy_changed(&mut self, cx: &mut Context<Self>) {
        let current = self.policy.store.current();
        if self.policy.snapshot.as_ref() == Some(&current) {
            return;
        }
        if let Some(edit) = &mut self.policy.editing {
            edit.stale |= edit.reviewed != current;
        }
        self.policy.snapshot = Some(current);
        self.bind_targets();
        self.revoke_file_access(cx);
        self.approvals.clear();
        self.clear_sudo();
        self.request = None;
        self.file_revision = None;
        self.disk_task = None;
        if let Some(scope) = &mut self.scope {
            scope.selected = false;
            scope.directory = None;
            scope.disk = None;
        }
        cx.notify();
    }

    pub(super) fn cancel_policy_edit(&mut self, cx: &mut Context<Self>) {
        if self.policy.dialog.is_some() && self.policy.editing.is_none() {
            // Cancel only the pending editor read, never an unrelated refresh or save.
            self.policy.work = None;
        }
        self.policy.edit_generation = self.policy.edit_generation.wrapping_add(1);
        self.policy.editing = None;
        cx.notify();
    }

    fn show_policy_dialog(
        &mut self,
        opening: Option<Opening>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel = cx.entity();
        let active_id = Rc::new(Cell::new(None));
        let shown = active_id.clone();
        let id = window.open_dialog(cx, move |dialog, window, cx| {
            let width = (window.viewport_size().width - px(40.)).min(px(880.));
            let height = (window.viewport_size().height - px(40.)).min(px(680.));
            let theme = WorkspaceTheme::read(cx);
            let closing = panel.clone();
            let shown_id = shown.get();
            let (body, footer, saving) = panel.update(cx, |panel, cx| {
                if panel.policy.dialog == shown_id
                    && panel.policy.editing.is_none()
                    && let Some(opening) = &opening
                {
                    panel.policy.try_open_ready(opening);
                }
                let edit = panel
                    .policy
                    .editing
                    .as_ref()
                    .filter(|_| panel.policy.dialog == shown_id);
                let body = match edit {
                    Some(edit) => panel.policy_body(edit, width < px(760.), cx),
                    None => div().text_color(theme.muted).child("正在读取授权范围…"),
                };
                let footer = panel.policy_footer(edit, theme, cx);
                (
                    body.into_any_element(),
                    footer.into_any_element(),
                    edit.is_some() && panel.policy.work.is_some(),
                )
            });
            workbench_dialog(dialog, width, theme)
                .h(height)
                .keyboard(!saving)
                .title("编辑 MCP 授权范围")
                .close_button(false)
                .on_ok(|_, _, _| false)
                .on_close(move |_, _, cx| {
                    closing.update(cx, |panel, cx| {
                        if panel.policy.dialog == shown_id {
                            panel.cancel_policy_edit(cx);
                            panel.policy.dialog = None;
                        }
                    });
                })
                .child(body)
                .footer(footer)
        });
        active_id.set(Some(id));
        self.policy.dialog = Some(id);
    }

    pub(super) fn close_policy_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_policy_edit(cx);
        if let Some(id) = self.policy.dialog.take() {
            window.close_dialog_by_id(id, cx);
        }
    }

    fn reload_policy(&mut self, edit: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.load_policy(edit, None, window, cx);
    }

    /// Entry from rename/dissolve. Pre-fill the requested path but never commit it.
    pub fn protect_group(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.policy.dialog.is_some() || self.policy.editing.is_some() {
            return;
        }
        // A panel created for this operation may still be reading its initial snapshot.
        self.policy.work = None;
        self.load_policy(true, Some(path), window, cx);
    }

    fn load_policy(
        &mut self,
        edit: bool,
        proposed: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.policy.work.is_some() {
            return;
        }
        self.policy.editing = None;
        self.policy.status = None;
        let generation = self.policy.edit_generation;
        let catalog = self.policy.catalog.clone();
        let store = self.policy.store.clone();
        let opening = (edit && proposed.is_none()).then(|| Opening {
            ready: Arc::default(),
            changes: store.subscribe(),
            catalog: catalog.clone(),
            generation,
        });
        let ready = opening.as_ref().map(|op| op.ready.clone());
        let work = self.runtime.spawn(async move {
            let snapshot = store.read().await;
            if let Some(ready) = ready {
                let _ = ready.set(snapshot.clone());
            }
            snapshot
        });
        if edit {
            for (field, value) in [
                (&self.policy.target_filter, ""),
                (&self.policy.filter, ""),
                (&self.policy.future, proposed.as_deref().unwrap_or_default()),
            ] {
                if &*field.read(cx).value() != value {
                    field.update(cx, |field, cx| {
                        field.set_value(value.to_owned(), window, cx)
                    });
                }
            }
            self.policy.kind = Kind::Groups;
            self.policy.option_scroll = gpui_kit::UniformListScrollHandle::new();
            self.show_policy_dialog(opening, window, cx);
        }
        self.policy.work = Some(cx.spawn_in(window, async move |panel, cx| {
            let result = work.await;
            let _ = panel.update_in(cx, |panel, window, cx| {
                // A fast first frame may already have installed a draft or started saving it.
                if edit
                    && (generation != panel.policy.edit_generation
                        || panel.policy.editing.is_some())
                {
                    return;
                }
                panel.policy.work = None;
                match result {
                    Ok(snapshot) => {
                        if edit {
                            let stale = panel.policy.catalog != catalog
                                || panel.policy.store.current() != snapshot;
                            let mut editor = Editing::new(snapshot.clone(), catalog, stale);
                            if proposed.is_some() {
                                editor.page = Page::Advanced;
                            }
                            panel.policy.editing = Some(editor);
                        }
                        panel.policy_changed(cx);
                    }
                    Err(_) => {
                        if edit {
                            panel.close_policy_dialog(window, cx);
                        }
                        panel.policy.status = Some(("授权范围读取失败，未继续编辑。".into(), true))
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn save_policy(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if self.policy.work.is_some() {
            return;
        }
        let Some(edit) = &mut self.policy.editing else {
            return;
        };
        if edit.blocked() || edit.invalid() != (action == Action::Recover) {
            return;
        }
        let next = action.rules(edit);
        if action == Action::Save && next == edit.original {
            self.close_policy_dialog(window, cx);
            return;
        }
        if action == Action::Recover && !next.scope.is_restricted() {
            self.policy.status = Some(("请选择至少一条限制，再恢复授权。".to_owned(), true));
            cx.notify();
            return;
        }
        let v1 = matches!(action, Action::RevertV1 | Action::BlockV1);
        if v1 && (!next.scope.denied_groups.is_empty() || edit.reviewed.schema() != 2) {
            return;
        }
        let upgrade = edit.reviewed.schema() == 1 && !next.scope.denied_groups.is_empty();
        if edit.confirmation != Some(action)
            && (action != Action::Save || upgrade || next.needs_review(&edit.original))
        {
            edit.confirmation = Some(action);
            cx.notify();
            return;
        }
        let reviewed = edit.reviewed.clone();
        let Some(guard) = edit.catalog.guard.clone() else {
            return;
        };
        self.policy.status = None;
        let store = self.policy.store.clone();
        let work = self.runtime.spawn(async move {
            match action {
                Action::Recover => store.recover_reviewed(&reviewed, next.scope, guard).await,
                _ => {
                    store
                        .save_reviewed(
                            &reviewed,
                            next.scope,
                            next.grants,
                            next.all_assets,
                            v1,
                            guard,
                        )
                        .await
                }
            }
        });
        self.policy.work = Some(cx.spawn_in(window, async move |panel, cx| {
            let result = work.await;
            let _ = panel.update_in(cx, |panel, window, cx| {
                panel.policy.work = None;
                panel.policy_changed(cx);
                match result {
                    Ok(Ok(snapshot)) => {
                        panel.policy.snapshot = Some(snapshot);
                        panel.close_policy_dialog(window, cx);
                        panel.policy.status = Some((
                            "已保存范围。以前的审批和本机文件许可均已撤销。".into(),
                            false,
                        ));
                    }
                    failure => {
                        let message = match failure {
                            Ok(Err(message)) => message,
                            _ => "保存中断，请重新读取。".into(),
                        };
                        panel.policy.status = Some((message, true));
                        if let Some(edit) = &mut panel.policy.editing {
                            edit.confirmation = None;
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn change_policy(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Editing)) {
        self.update_policy(None, cx, f)
    }

    fn update_policy(
        &mut self,
        asset: Option<usize>,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Editing),
    ) {
        if let Some(edit) = &mut self.policy.editing
            && !edit.blocked()
            && edit.confirmation.is_none()
            && self.policy.work.is_none()
        {
            self.policy.status = None;
            f(edit);
            edit.modified(asset);
            cx.notify();
        }
    }

    fn policy_page(&mut self, page: Page, cx: &mut Context<Self>) {
        if let Some(edit) = &mut self.policy.editing
            && self.policy.work.is_none()
        {
            edit.page = page;
            edit.confirmation = None;
            cx.notify();
        }
    }

    pub(super) fn render_policy(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let summary = match self
            .policy
            .snapshot
            .as_ref()
            .map(|snapshot| &snapshot.state)
        {
            None => "尚未核实附加限制，等待读取。".into(),
            Some(McpScopeState::Invalid) => "范围配置损坏或不可核实。已拒绝全部共享。".into(),
            Some(McpScopeState::Missing) => "未设置附加限制，符合条件的资产可按需连接。".into(),
            Some(McpScopeState::Configured(scope)) => format!(
                "允许分组 {} 个、标签 {} 个，显式排除 {} 项、排除分组 {} 个。本机文件传输限制{}。",
                scope.allowed_groups.len(),
                scope.allowed_tags.len(),
                scope.denied_asset_ids.len(),
                scope.denied_groups.len(),
                if !scope.is_restricted() {
                    "未启用"
                } else if scope.allow_local_fs {
                    "已放行"
                } else {
                    "已启用"
                },
            ),
        };
        let active = if self.scope.is_none() {
            "当前没有可共享的 SSH 会话。"
        } else if self.policy_preview_allows(false, cx) {
            if self.mode_settings.store.current().mode.is_enabled() {
                "当前会话符合范围。"
            } else {
                "当前会话符合范围，仍需逐次审批。"
            }
        } else {
            "当前会话不符合范围，已阻止共享。"
        };
        let pending = self.policy.work.is_some();
        settings_card(theme)
            .child(settings_heading(
                "附加授权范围",
                IconName::ShieldCheck,
                theme,
            ))
            .child(
                div()
                    .id("mcp-policy-status")
                    .role(Role::Status)
                    .aria_label(summary.clone())
                    .child(summary),
            )
            .child(
                div()
                    .id("mcp-policy-current")
                    .role(Role::Status)
                    .aria_label(active)
                    .child(active),
            )
            .children(
                self.policy
                    .snapshot
                    .as_ref()
                    .filter(|snapshot| !matches!(snapshot.state, McpScopeState::Invalid))
                    .map(|snapshot| {
                        let mode = match snapshot.all_assets {
                            Some(true) => "全部授权已开启",
                            Some(false) => "仅授权指定资产",
                            None => "沿用旧会话授权",
                        };
                        let message = format!(
                            "{mode} · 共 {} 台，{} 台可后台连接 · 普通权限不含 sudo",
                            self.policy.catalog.data.assets.len(),
                            self.authorized.len()
                        );
                        div()
                            .id("mcp-effective-mode")
                            .role(Role::Status)
                            .aria_label(message.clone())
                            .text_color(theme.muted)
                            .child(message)
                    }),
            )
            .children(self.policy.status.as_ref().map(|(status, error)| {
                div()
                    .id("mcp-policy-message")
                    .role(Role::Status)
                    .aria_label(status.clone())
                    .text_color(if *error { theme.danger } else { theme.muted })
                    .child(status.clone())
            }))
            .child(
                row()
                    .child(
                        pointer_button("mcp-policy-edit")
                            .small()
                            .outline()
                            .label("编辑附加授权范围")
                            .disabled_with_cursor(pending || self.policy.editing.is_some())
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.reload_policy(true, window, cx)
                            })),
                    )
                    .child(
                        pointer_button("mcp-policy-refresh")
                            .small()
                            .ghost()
                            .label("重新读取授权范围")
                            .disabled_with_cursor(pending)
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.reload_policy(false, window, cx)
                            })),
                    ),
            )
    }
}
fn row() -> Div {
    div().flex().flex_wrap().items_center().gap_2()
}
