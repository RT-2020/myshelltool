use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use gpui_kit::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Role,
    StatefulInteractiveElement, Styled, Subscription, Task, Window,
    assets::IconName,
    component::{
        Selectable, Sizable,
        button::ButtonVariants,
        input::{Input, InputEvent, InputState},
    },
    div,
    prelude::FluentBuilder,
    px,
};
use myshelltool_core::{ConnectionAssetStore, mcp_scope::McpScope};
use tokio::runtime::Handle;

use super::{McpPanel, safe_label};
use crate::{
    mcp::{AgentGrant, McpScopeSnapshot, McpScopeState, McpScopeStore, SudoPolicy},
    theme::{ButtonCursorExt, WorkspaceTheme, pointer_button, settings_card, settings_heading},
};

#[derive(Clone, Default, PartialEq, Eq)]
pub struct McpPolicyCatalog {
    groups: BTreeSet<String>,
    tags: BTreeSet<String>,
    assets: BTreeMap<String, String>,
}

impl McpPolicyCatalog {
    pub fn from_store(store: &ConnectionAssetStore) -> Self {
        let mut result = Self::default();
        for group in store
            .groups
            .iter()
            .chain(store.assets.iter().map(|asset| &asset.group))
        {
            let group = if group.is_empty() { "未分组" } else { group };
            for (index, _) in group
                .match_indices('/')
                .chain(std::iter::once((group.len(), "")))
            {
                if index > 0 {
                    result.groups.insert(group[..index].to_owned());
                }
            }
        }
        for asset in &store.assets {
            result.tags.extend(asset.tags.iter().cloned());
            let name = safe_label(&asset.name);
            let name = if name.is_empty()
                || name.contains(&asset.id) && asset.id.len() >= 8
                || name == asset.id
            {
                "资产名称已隐藏".to_owned()
            } else {
                name
            };
            result.assets.insert(asset.id.clone(), name);
        }
        result
    }
}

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

const PER_PAGE: usize = 12;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Save,
    Reset,
    Recover,
}

fn loosens(previous: &McpScope, next: &McpScope) -> bool {
    let before_has_allow = !previous.allowed_groups.is_empty() || !previous.allowed_tags.is_empty();
    let next_has_allow = !next.allowed_groups.is_empty() || !next.allowed_tags.is_empty();
    let allow_expands = before_has_allow
        && (!next_has_allow
            || next.allowed_groups.iter().any(|group| {
                !previous
                    .allowed_groups
                    .iter()
                    .any(|before| myshelltool_core::mcp_scope::group_matches(before, group))
            })
            || next
                .allowed_tags
                .iter()
                .any(|tag| !previous.allowed_tags.contains(tag)));
    let excludes_less = previous
        .denied_asset_ids
        .iter()
        .any(|id| !next.denied_asset_ids.contains(id));
    allow_expands || excludes_less || (!previous.allow_local_fs && next.allow_local_fs)
}

struct Editing {
    reviewed: McpScopeSnapshot,
    draft: McpScope,
    grants: Vec<AgentGrant>,
    all_assets: bool,
    expanded: Option<String>,
    advanced: bool,
    confirmation: Option<Action>,
    stale: bool,
    catalog: McpPolicyCatalog,
}

pub(super) struct PolicyEditor {
    pub store: McpScopeStore,
    snapshot: Option<McpScopeSnapshot>,
    catalog: McpPolicyCatalog,
    editing: Option<Editing>,
    work: Option<Task<()>>,
    _watch: Task<()>,
    target_filter: Entity<InputState>,
    _target_filter: Subscription,
    filter: Entity<InputState>,
    _filter: Subscription,
    kind: Kind,
    page: usize,
    status: Option<(String, bool)>,
    edit_generation: u64,
}

impl PolicyEditor {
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
                panel.policy.page = 0;
                cx.notify();
            }
        });
        let target_filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("搜索资产名称、地址或账号"));
        let _target_filter = cx.subscribe(&target_filter, |_, _, _: &InputEvent, cx| cx.notify());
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
            work,
            _watch,
            target_filter,
            _target_filter,
            filter,
            _filter,
            kind: Kind::Groups,
            page: 0,
            status: None,
            edit_generation: 0,
        }
    }
}

impl McpPanel {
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
            self.policy.catalog = catalog;
            self.policy.page = 0;
            if let Some(edit) = &mut self.policy.editing {
                edit.stale = true;
            }
            cx.notify();
        }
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
        self.policy.edit_generation = self.policy.edit_generation.wrapping_add(1);
        self.policy.editing = None;
        cx.notify();
    }

    fn reload_policy(&mut self, edit: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.policy.work.is_some() {
            return;
        }
        self.policy.editing = None;
        self.policy.status = None;
        let generation = self.policy.edit_generation;
        let catalog = self.policy.catalog.clone();
        let store = self.policy.store.clone();
        let work = self.runtime.spawn(async move { store.read().await });
        self.policy.work = Some(cx.spawn_in(window, async move |panel, cx| {
            let result = work.await;
            let _ = panel.update_in(cx, |panel, window, cx| {
                panel.policy.work = None;
                match result {
                    Ok(snapshot) => {
                        if edit && generation == panel.policy.edit_generation {
                            let draft = match &snapshot.state {
                                McpScopeState::Configured(scope) => scope.clone(),
                                _ => McpScope::default(),
                            };
                            panel
                                .policy
                                .target_filter
                                .update(cx, |field, cx| field.set_value("", window, cx));
                            panel.policy.editing = Some(Editing {
                                all_assets: snapshot
                                    .all_assets
                                    .unwrap_or(matches!(snapshot.state, McpScopeState::Missing)),
                                expanded: None,
                                advanced: draft.is_restricted()
                                    || matches!(snapshot.state, McpScopeState::Invalid),
                                reviewed: snapshot.clone(),
                                grants: snapshot.grants.clone(),
                                draft,
                                confirmation: None,
                                stale: panel.policy.catalog != catalog
                                    || panel.policy.store.current() != snapshot,
                                catalog,
                            });
                            panel.policy.page = 0;
                            panel.policy.kind = Kind::Groups;
                            panel
                                .policy
                                .filter
                                .update(cx, |filter, cx| filter.set_value("", window, cx));
                        }
                        panel.policy_changed(cx);
                    }
                    Err(_) => {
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
        if edit.stale {
            return;
        }
        let invalid = matches!(edit.reviewed.state, McpScopeState::Invalid);
        if invalid != (action == Action::Recover) {
            return;
        }
        if invalid && !edit.reviewed.can_recover() {
            return;
        }
        let mut draft = if action == Action::Reset {
            McpScope::default()
        } else {
            edit.draft.clone()
        };
        if !draft.is_restricted() {
            draft.allow_local_fs = false;
        }
        if action == Action::Save
            && edit.confirmation != Some(Action::Save)
            && ((edit.all_assets && edit.reviewed.all_assets != Some(true))
                || edit
                    .grants
                    .iter()
                    .any(|grant| !edit.reviewed.grants.contains(grant))
                || matches!(&edit.reviewed.state, McpScopeState::Configured(before) if loosens(before, &draft)))
        {
            edit.confirmation = Some(Action::Save);
            cx.notify();
            return;
        }
        if action == Action::Recover && !draft.is_restricted() {
            self.policy.status = Some((
                "恢复损坏配置前，请至少选择一个分组、标签或排除项。".into(),
                true,
            ));
            cx.notify();
            return;
        }
        if action != Action::Save && edit.confirmation != Some(action) {
            edit.confirmation = Some(action);
            cx.notify();
            return;
        }
        let all_assets = action == Action::Save && edit.all_assets;
        let reviewed = edit.reviewed.clone();
        let grants = if action == Action::Save {
            edit.grants.clone()
        } else {
            vec![]
        };
        edit.confirmation = None;
        let store = self.policy.store.clone();
        let work = self.runtime.spawn(async move {
            match action {
                Action::Recover => store.recover(&reviewed, draft).await,
                Action::Save | Action::Reset => {
                    store
                        .save_mode(&reviewed, draft, grants, Some(all_assets))
                        .await
                }
            }
        });
        self.policy.work = Some(cx.spawn_in(window, async move |panel, cx| {
            let result = work.await;
            let _ = panel.update(cx, |panel, cx| {
                panel.policy.work = None;
                panel.policy_changed(cx);
                match result {
                    Ok(Ok(snapshot)) => {
                        panel.policy.snapshot = Some(snapshot);
                        panel.policy.editing = None;
                        panel.policy.status = Some((
                            "已保存范围。以前的审批和本机文件许可均已撤销。".into(),
                            false,
                        ));
                    }
                    _ => {
                        panel.policy.status = Some((
                            "无法保存。范围可能已变化，或原配置无法安全保留。请重新读取后核对。"
                                .into(),
                            true,
                        ));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn toggle_option(&mut self, kind: Kind, value: &str, cx: &mut Context<Self>) {
        if let Some(edit) = &mut self.policy.editing
            && !edit.stale
            && edit.confirmation.is_none()
            && self.policy.work.is_none()
        {
            let options = match kind {
                Kind::Groups => &mut edit.draft.allowed_groups,
                Kind::Tags => &mut edit.draft.allowed_tags,
                Kind::Exclusions => &mut edit.draft.denied_asset_ids,
            };
            if let Some(index) = options.iter().position(|item| item == value) {
                options.remove(index);
            } else {
                options.push(value.to_owned());
            }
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
            Some(McpScopeState::Missing) => "尚无附加资产限制。".into(),
            Some(McpScopeState::Configured(scope)) => format!(
                "允许分组 {} 个、标签 {} 个，显式排除 {} 项。持久化本机文件传输设置{}。",
                scope.allowed_groups.len(),
                scope.allowed_tags.len(),
                scope.denied_asset_ids.len(),
                if !scope.is_restricted() {
                    "未启用"
                } else if scope.allow_local_fs {
                    "允许"
                } else {
                    "关闭"
                },
            ),
        };
        let active = if self.scope.is_none() {
            "当前没有可共享的 SSH 会话。"
        } else if self.policy_preview_allows(false, cx) {
            "当前会话符合范围，仍需逐次审批。"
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
            .child(div().text_color(theme.muted).child(format!(
                "{} · 已授权 {} 台 · 普通权限不含 sudo",
                if self.policy.store.current().all_assets == Some(true) {
                    "全部可用资产"
                } else {
                    "按资产授权"
                },
                self.authorized.len()
            )))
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
            .children(
                self.policy
                    .editing
                    .as_ref()
                    .map(|edit| self.render_policy_edit(edit, cx)),
            )
    }

    fn render_grants(&self, edit: &Editing, busy: bool, cx: &Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let missing = edit
            .grants
            .iter()
            .filter(|grant| !self.targets.iter().any(|t| t.identity == grant.identity))
            .count();
        let query = self
            .policy
            .target_filter
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let mut list = div()
            .id("mcp-agent-targets")
            .max_h(px(240.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2();
        let mut count = 0;
        for (index, target) in self.targets.iter().enumerate() {
            let key = &target.identity;
            let name = safe_label(&target.metadata.name);
            let address = format!(
                "{}@{}:{}",
                safe_label(&target.username),
                safe_label(&target.host),
                target.port
            );
            if !format!("{name} {address}").to_lowercase().contains(&query) {
                continue;
            }
            count += 1;
            let selected = edit
                .grants
                .iter()
                .find(|g| &g.identity == key)
                .map(|g| g.sudo);
            let enabled = edit.all_assets || selected.is_some();
            let mode = selected.unwrap_or(SudoPolicy::Disabled);
            let expanded = edit.expanded.as_ref() == Some(key);
            let identity = key.clone();
            let toggle = key.clone();
            let modes = [
                (SudoPolicy::Disabled, "不提权"),
                (SudoPolicy::Passwordless, "仅免密"),
                (SudoPolicy::Server, "服务器认证"),
                (SudoPolicy::Once, "单次密码"),
                (SudoPolicy::Saved, "本机代用"),
            ];
            let label = modes.iter().find(|(m, _)| *m == mode).unwrap().1;
            list = list.child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .rounded(px(6.))
                    .bg(theme.panel)
                    .child(
                        row()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(div().truncate().child(name))
                                    .child(div().truncate().text_color(theme.muted).child(address)),
                            )
                            .when(!edit.all_assets, |r| {
                                r.child(
                                    pointer_button(("mcp-agent-enable", index))
                                        .small()
                                        .outline()
                                        .selected(enabled)
                                        .label(if enabled { "已允许" } else { "允许" })
                                        .disabled_with_cursor(busy)
                                        .on_click(cx.listener(move |panel, _, _, cx| {
                                            if let Some(e) = &mut panel.policy.editing
                                                && !e.stale
                                                && e.confirmation.is_none()
                                            {
                                                e.grants.retain(|g| g.identity != toggle);
                                                if !enabled {
                                                    e.grants.push(AgentGrant {
                                                        identity: toggle.clone(),
                                                        sudo: SudoPolicy::Disabled,
                                                    });
                                                }
                                                e.expanded = None;
                                                cx.notify();
                                            }
                                        })),
                                )
                            })
                            .when(enabled, |r| {
                                r.child(
                                    pointer_button(("mcp-agent-sudo", index))
                                        .small()
                                        .outline()
                                        .selected(expanded)
                                        .label(format!("sudo · {label}"))
                                        .disabled_with_cursor(busy)
                                        .on_click(cx.listener(move |panel, _, _, cx| {
                                            if let Some(e) = &mut panel.policy.editing {
                                                e.expanded = (!expanded).then(|| identity.clone());
                                                cx.notify();
                                            }
                                        })),
                                )
                            }),
                    )
                    .when(enabled && expanded, |r| {
                        r.child(row().children(modes.into_iter().enumerate().map(
                            |(option, (value, label))| {
                                let identity = key.clone();
                                pointer_button(("mcp-agent-mode", index * 5 + option))
                                    .label(label)
                                    .small()
                                    .outline()
                                    .selected(mode == value)
                                    .disabled_with_cursor(busy)
                                    .on_click(cx.listener(move |panel, _, _, cx| {
                                        if let Some(e) = &mut panel.policy.editing
                                            && !e.stale
                                            && e.confirmation.is_none()
                                        {
                                            e.grants.retain(|g| g.identity != identity);
                                            if !e.all_assets
                                                || value != SudoPolicy::Disabled
                                                || selected.is_some()
                                            {
                                                e.grants.push(AgentGrant {
                                                    identity: identity.clone(),
                                                    sudo: value,
                                                });
                                            }
                                            cx.notify();
                                        }
                                    }))
                            },
                        )))
                        .child(div().text_color(theme.muted).child(match mode {
                            SudoPolicy::Disabled => "仅使用登录账号权限。",
                            SudoPolicy::Server => "使用服务器仍有效的 sudo 认证。",
                            SudoPolicy::Passwordless => "仅执行服务器允许免密运行的操作。",
                            SudoPolicy::Once => "仅限指定服务操作，每次审批时输入密码。",
                            SudoPolicy::Saved => "自动管理资产中指定的服务，无需逐次确认。请先在编辑资产中设置密码和服务清单。",
                        }))
                    }),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded(px(8.))
            .bg(theme.panel_alt)
            .child(
                row()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("后台资产访问"),
                    )
                    .child(
                        pointer_button("mcp-all-assets")
                            .small()
                            .outline()
                            .selected(edit.all_assets)
                            .label(if edit.all_assets {
                                "全部授权 · 开"
                            } else {
                                "全部授权 · 关"
                            })
                            .disabled_with_cursor(busy)
                            .on_click(cx.listener(|panel, _, _, cx| {
                                if let Some(e) = &mut panel.policy.editing
                                    && !e.stale
                                    && e.confirmation.is_none()
                                {
                                    e.all_assets = !e.all_assets;
                                    e.expanded = None;
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .child(div().text_color(theme.muted).child(if edit.all_assets {
                "当前和新增可用资产均允许普通访问。单独设置 sudo 会加入白名单。"
            } else {
                "仅允许白名单中的资产。点击「允许」加入，点击「已允许」移除。"
            }))
            .child("自动允许资产查询、服务状态和四条只读命令。除已指定的代管服务外，提权仍需审批。")
            .when(!self.targets.is_empty(), |r| {
                r.child(
                    Input::new(&self.policy.target_filter)
                        .small()
                        .aria_label("搜索可用资产"),
                )
            })
            .children((count == 0).then_some(if self.targets.is_empty() {
                "暂无可用资产。请保存登录凭据并核实、记住主机指纹。"
            } else {
                "未找到匹配的资产。"
            }))
            .child(list)
            .children((missing > 0).then(|| {
                pointer_button("mcp-grants-remove-missing")
                    .label(format!("移除 {missing} 项已失效的授权"))
                    .small()
                    .ghost()
                    .disabled_with_cursor(busy)
                    .on_click(cx.listener(|panel, _, _, cx| {
                        if let Some(edit) = &mut panel.policy.editing
                            && !edit.stale
                            && edit.confirmation.is_none()
                        {
                            edit.grants.retain(|grant| {
                                panel.targets.iter().any(|t| t.identity == grant.identity)
                            });
                            cx.notify();
                        }
                    }))
            }))
    }

    fn render_policy_edit(&self, edit: &Editing, cx: &Context<Self>) -> impl IntoElement {
        let busy = self.policy.work.is_some() || edit.stale || edit.confirmation.is_some();
        let draft = &edit.draft;
        let invalid = matches!(edit.reviewed.state, McpScopeState::Invalid);
        let kind = self.policy.kind;
        let options = options(&edit.catalog, draft, kind);
        let query = self.policy.filter.read(cx).value().trim().to_lowercase();
        let visible: Vec<_> = options
            .iter()
            .filter(|option| option.label.to_lowercase().contains(&query))
            .collect();
        let page_count = visible.len().div_ceil(PER_PAGE).max(1);
        let page = self.policy.page.min(page_count - 1);
        let summary = format!(
            "符合筛选 {} 项，共 {} 项 · 第 {} / {} 页",
            visible.len(),
            options.len(),
            page + 1,
            page_count
        );
        let missing = draft
            .denied_asset_ids
            .iter()
            .filter(|id| !self.policy.catalog.assets.contains_key(*id))
            .count();
        div().flex().flex_col().gap_2()
            .children(edit.confirmation.map(|action| {
                let (notice, label) = match action {
                    Action::Reset => ("清空将关闭全部授权并移除白名单、附加筛选和临时文件许可。", "确认清空附加限制"),
                    Action::Recover => ("将保留原损坏配置，并用当前选择恢复范围。以前的授权和本机文件许可全部撤销。", "确认恢复授权范围"),
                    Action::Save if edit.all_assets => ("当前和以后新增的可用资产都将允许普通访问，排除规则仍生效。","确认保存范围变更"),
                    Action::Save => ("保存后将按下方选择变更后台访问、sudo 和文件权限。", "确认保存范围变更"),
                };
                let outcome = if action == Action::Reset {
                    "白名单将为空，MCP 无法操作任何资产。"
                } else if draft.allowed_groups.is_empty() && draft.allowed_tags.is_empty() {
                    "未设置分组或标签。除明确排除项外，按上方访问模式授权。"
                } else {
                    "只有符合分组或标签要求且未被排除的资产可以使用。"
                };
                let file_notice = if action != Action::Reset && draft.allow_local_fs {
                    "持久化范围允许本机文件传输。仍需单独开启当前会话的临时许可，逐次确认。"
                } else {
                    "本次临时文件许可会关闭。文件工具仍需逐次确认。"
                };
                div().id("mcp-policy-confirmation").role(Role::Group)
                    .aria_label(format!("{notice} {outcome} {file_notice}"))
                    .flex().flex_col().gap_1().child(notice).child(outcome).child(file_notice)
                    .children(self.targets.iter().filter(|target|action==Action::Save && edit.grants.iter().any(|grant|grant.identity==target.identity && grant.sudo==SudoPolicy::Saved))
                        .map(|target|div().text_color(WorkspaceTheme::read(cx).danger).child(format!("允许自动提权管理指定服务 · {} · {}@{}:{}",safe_label(&target.metadata.name),safe_label(&target.username),safe_label(&target.host),target.port))))
                    .child(row()
                    .child(pointer_button("mcp-policy-confirm").label(label).danger().small().disabled_with_cursor(edit.stale)
                        .on_click(cx.listener(move |panel, _, window, cx| panel.save_policy(action, window, cx))))
                    .child(pointer_button("mcp-policy-cancel-confirm").label("取消本次确认").outline().small()
                        .on_click(cx.listener(|panel, _, _, cx| {
                            if let Some(edit) = &mut panel.policy.editing { edit.confirmation = None; cx.notify(); }
                        }))))
            }))
            .children(edit.stale.then(|| {
                let message = "授权范围或资产清单已经变化，本次修改不能保存。请取消后重新读取。";
                div().id("mcp-policy-stale").role(Role::Status).aria_label(message).child(message)
            }))
            .children((invalid && !edit.reviewed.can_recover()).then_some("无法安全保留现有配置，请先恢复文件的访问权限，再重新读取。"))
            .when(!invalid && edit.confirmation.is_none(),|body|body.child(self.render_grants(edit,busy,cx)))
            .when(!invalid && edit.confirmation.is_none(), |body| body.child(pointer_button("mcp-advanced").small().ghost()
                .label(if edit.advanced {"收起分组、排除与文件权限"} else {"展开分组、排除与文件权限"})
                .disabled_with_cursor(busy).on_click(cx.listener(|panel,_,_,cx|{
                    if let Some(e)=&mut panel.policy.editing {e.advanced=!e.advanced;cx.notify();}
                }))))
            .child(row()
                .child(pointer_button("mcp-policy-cancel-edit").small().outline().label("取消范围编辑")
                    .disabled_with_cursor(self.policy.work.is_some()).on_click(cx.listener(|panel, _, _, cx| panel.cancel_policy_edit(cx))))
                .children((!invalid).then(|| pointer_button("mcp-policy-reset").small().ghost().label("清空附加限制")
                    .disabled_with_cursor(busy).on_click(cx.listener(|panel, _, window, cx| panel.save_policy(Action::Reset, window, cx)))))
                .child(pointer_button("mcp-policy-save").small().primary().label(if invalid { "审阅恢复授权范围" } else { "保存授权范围" })
                    .disabled_with_cursor(busy || (invalid && !edit.reviewed.can_recover())).on_click(cx.listener(move |panel, _, window, cx| panel.save_policy(if invalid { Action::Recover } else { Action::Save }, window, cx)))))
            .when(edit.advanced && edit.confirmation.is_none(),|body|body
            .child("分组包含子组，分组和标签满足任意一项即可。两项都空时不按分组或标签限制。显式排除优先。")
            .child("「未分组」包括未填写分组和显式使用该名称的资产。")
            .children((missing > 0).then(|| format!("排除项中有 {missing} 项已删除或无法显示，仍生效。可在排除清单里按序号单独移除。")))
            .child(row().children(Kind::ALL.into_iter().enumerate().map(|(index, (kind, name))| {
                pointer_button(("mcp-policy-kind", index)).label(name).small().outline().selected(kind == self.policy.kind)
                    .on_click(cx.listener(move |panel, _, window, cx| {
                        panel.policy.kind = kind;
                        panel.policy.page = 0;
                        panel.policy.filter.update(cx, |filter, cx| filter.set_value("", window, cx));
                        cx.notify();
                    }))
            })))
            .child(Input::new(&self.policy.filter).small().aria_label("筛选授权范围"))
            .child(div().id("mcp-policy-page").role(Role::Status).aria_label(summary.clone()).child(summary))
            .children(visible.is_empty().then_some("没有符合条件的条目。"))
            .child(div().id("mcp-policy-choices").max_h(px(170.)).overflow_y_scroll().flex().flex_col().gap_1()
                .children(visible.iter().skip(page * PER_PAGE).take(PER_PAGE).enumerate().map(|(index, option)| {
                    let key = option.key.clone();
                    pointer_button(("mcp-policy-option", index)).label(option.label.clone()).outline().small().selected(option.selected).disabled_with_cursor(busy)
                        .on_click(cx.listener(move |panel, _, _, cx| panel.toggle_option(kind, &key, cx)))
                })))
            .child(row()
                .child(pointer_button("mcp-policy-prev").small().outline().label("上一页授权范围").disabled_with_cursor(page == 0)
                    .on_click(cx.listener(move |panel, _, _, cx| { panel.policy.page = page.saturating_sub(1); cx.notify(); })))
                .child(pointer_button("mcp-policy-next").small().outline().label("下一页授权范围").disabled_with_cursor(page + 1 >= page_count)
                    .on_click(cx.listener(move |panel, _, _, cx| { panel.policy.page = page + 1; cx.notify(); }))))
            .child(pointer_button("mcp-policy-local-fs").small().outline().selected(draft.allow_local_fs)
                .label(if draft.allow_local_fs { "禁止本机文件传输" } else { "允许本机文件传输" })
                .disabled_with_cursor(busy || !draft.is_restricted()).on_click(cx.listener(|panel, _, _, cx| {
                    if let Some(edit) = &mut panel.policy.editing && !edit.stale && edit.confirmation.is_none() {
                        edit.draft.allow_local_fs = !edit.draft.allow_local_fs;
                        cx.notify();
                    }
                })))
            .child("持久化设置只控制附加范围。仍需开启当前会话的临时许可、选择文件并逐次确认。")
            )
    }
}

struct Choice {
    key: String,
    label: String,
    selected: bool,
}

fn options(catalog: &McpPolicyCatalog, draft: &McpScope, kind: Kind) -> Vec<Choice> {
    let (catalog_values, selected) = match kind {
        Kind::Groups => (Some(&catalog.groups), &draft.allowed_groups),
        Kind::Tags => (Some(&catalog.tags), &draft.allowed_tags),
        Kind::Exclusions => (None, &draft.denied_asset_ids),
    };
    if let Some(values) = catalog_values {
        return values
            .iter()
            .chain(selected.iter())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|key| Choice {
                key: key.clone(),
                label: safe_label(key),
                selected: selected.contains(key),
            })
            .collect();
    }
    let selected_set: BTreeSet<_> = selected.iter().collect();
    let mut existing: Vec<_> = catalog.assets.iter().collect();
    existing.sort_by_key(|(_, a)| *a);
    existing
        .into_iter()
        .enumerate()
        .map(|(index, (id, name))| Choice {
            key: id.clone(),
            label: format!("{name} · 资产 {}", index + 1),
            selected: selected_set.contains(id),
        })
        .chain(
            selected_set
                .iter()
                .filter(|id| !catalog.assets.contains_key(**id))
                .enumerate()
                .map(|(index, id)| Choice {
                    key: (*id).clone(),
                    label: format!("已删除或无法显示的排除项 {}", index + 1),
                    selected: true,
                }),
        )
        .collect()
}

fn row() -> gpui_kit::Div {
    div().flex().flex_wrap().gap_2()
}
