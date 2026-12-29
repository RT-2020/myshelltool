use gpui_kit::assets::IconName;
use gpui_kit::base::{Dialog, DialogBackdrop, DialogPopup};
use gpui_kit::component::{
    Sizable,
    button::ButtonVariants,
    checkbox::Checkbox,
    input::{Input, InputContentType, InputEvent, InputState},
    menu::{DropdownMenu, PopupMenuItem},
    scroll::ScrollableElement,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    Anchor, AnyElement, AppContext, Context, Entity, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, ParentElement, PathPromptOptions, Role, ScrollHandle,
    StatefulInteractiveElement, Styled, Task, Window, div, point, px,
};
use myshelltool_core::asset_edit::AssetEdit;
use myshelltool_core::{
    AuthMethod, ConnectionAsset, dissolve_asset_group, ensure_asset_group, rename_asset_group,
};
use myshelltool_desktop::auth::asset_secrets::{AssetSecrets, PrivateKeySource};
use myshelltool_desktop::dialog_style::{labeled_field, section_heading};
use myshelltool_desktop::theme::{ButtonCursorExt, WorkspaceTheme};

use super::asset_tree::{edited_tags, favorite, tag_input};
use super::controls::*;
use super::{Target, Workbench};
use crate::assets::{UNGROUPED, asset_metadata};
use crate::jump_settings::{EntryIdentity, GroupRoute};

const CREATE_FIELD_HEIGHT: f32 = 32.;
const ASSET_FORM_MAX_HEIGHT: f32 = 680.;
const AUTH_METHODS: [(AuthMethod, &str); 3] = [
    (AuthMethod::Password, "Password"),
    (AuthMethod::PrivateKey, "PrivateKey"),
    (AuthMethod::Agent, "Agent"),
];

fn parse_optional_seconds(value: &str) -> Result<Option<u32>, ()> {
    let text = value.trim();
    if text.is_empty() {
        return Ok(None);
    }
    text.parse::<u32>()
        .ok()
        .filter(|seconds| *seconds != 0)
        .map(Some)
        .ok_or(())
}

#[derive(Clone)]
pub(super) enum Operation {
    SaveAsset(Option<String>),
    AddAssetInGroup(String),
    CreateJump(String),
    MoveAsset(String),
    RemoveAsset { id: String, name: String },
    CreateGroup,
    CreateSubgroup(String),
    RenameGroup(String),
    DissolveGroup(String),
}

impl Operation {
    fn title(&self) -> &'static str {
        match self {
            Self::SaveAsset(Some(_)) => "编辑连接资产",
            Self::SaveAsset(None) | Self::AddAssetInGroup(_) => "新增连接资产",
            Self::CreateJump(_) => "新增 SSH 跳板",
            Self::MoveAsset(_) => "移动连接资产",
            Self::RemoveAsset { .. } => "删除连接资产",
            Self::CreateGroup => "新建分组",
            Self::CreateSubgroup(_) => "新建子分组",
            Self::RenameGroup(_) => "重命名分组",
            Self::DissolveGroup(_) => "解散分组",
        }
    }

    fn destructive(&self) -> bool {
        matches!(self, Self::RemoveAsset { .. } | Self::DissolveGroup(_))
    }

    fn creates_asset(&self) -> bool {
        matches!(self, Self::SaveAsset(None) | Self::AddAssetInGroup(_) | Self::CreateJump(_))
    }
}

#[derive(Clone)]
pub(super) enum JumpChoice {
    Saved(Option<String>),
    Direct,
    GroupDefault,
    Entry(EntryIdentity),
}

pub(super) struct AssetEditor {
    operation: Option<Operation>,
    advanced_expanded: bool,
    name: Entity<InputState>,
    address: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    username: Entity<InputState>,
    group: Entity<InputState>,
    tags: Entity<InputState>,
    favorite: bool,
    private_key_path: Entity<InputState>,
    managed_private_key: Entity<InputState>,
    key_picker: Option<Task<()>>,
    jump: JumpChoice,
    connect_timeout: Entity<InputState>,
    keepalive: Entity<InputState>,
    passphrase: Entity<InputState>,
    password: Entity<InputState>,
    sudo_password: Entity<InputState>,
    sudo_units: Entity<InputState>,
    secrets: AssetSecrets,
    method: AuthMethod,
    previous: Option<ConnectionAsset>,
    error: Option<String>,
    #[cfg(feature = "mcp")]
    protection: Option<(String, String)>,
    modal_focus: FocusHandle,
    close_focus: FocusHandle,
    cancel_focus: FocusHandle,
    save_focus: FocusHandle,
    restore_focus: Option<FocusHandle>,
    scroll: ScrollHandle,
}

impl AssetEditor {
    pub(super) fn is_open(&self) -> bool {
        self.operation.is_some()
    }

    pub(super) fn new(window: &mut Window, cx: &mut Context<Workbench>) -> Self {
        let editor = Self {
            operation: None,
            advanced_expanded: false,
            name: cx.new(|cx| InputState::new(window, cx)),
            address: cx.new(|cx| InputState::new(window, cx).placeholder("ssh user@host[:port]")),
            host: cx.new(|cx| InputState::new(window, cx)),
            port: cx.new(|cx| InputState::new(window, cx)),
            username: cx.new(|cx| InputState::new(window, cx)),
            group: cx.new(|cx| InputState::new(window, cx).placeholder("例如 运维/数据库")),
            tags: cx.new(|cx| InputState::new(window, cx).placeholder("逗号、空格或中点分隔")),
            favorite: false,
            private_key_path: cx
                .new(|cx| InputState::new(window, cx).placeholder("本机私钥绝对路径")),
            managed_private_key: cx.new(|cx| InputState::new(window, cx)),
            key_picker: None,
            jump: JumpChoice::Direct,
            connect_timeout: cx.new(|cx| InputState::new(window, cx).placeholder("默认")),
            keepalive: cx.new(|cx| InputState::new(window, cx).placeholder("30")),
            passphrase: cx.new(|cx| InputState::new(window, cx).masked(true)),
            sudo_password: cx.new(|cx| InputState::new(window, cx).masked(true)),
            sudo_units: cx.new(|cx| {
                InputState::new(window, cx).placeholder("例如 nginx.service，多个服务用逗号分隔")
            }),
            password: cx.new(|cx| InputState::new(window, cx).masked(true)),
            secrets: AssetSecrets::default(),
            method: AuthMethod::Password,
            previous: None,
            error: None,
            #[cfg(feature = "mcp")]
            protection: None,
            modal_focus: cx.focus_handle(),
            close_focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
            save_focus: cx.focus_handle(),
            restore_focus: None,
            scroll: ScrollHandle::new(),
        };
        for field in [&editor.group, &editor.address, &editor.host, &editor.port, &editor.username] {
            cx.subscribe(field, |_, _, _: &InputEvent, cx| cx.notify()).detach();
        }
        editor
    }
}

impl Workbench {
    pub(super) fn begin_new_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.suspended_asset_editor.is_some() {
            return;
        }
        if self.asset_editor.is_open() {
            let child = AssetEditor::new(window, cx);
            self.suspended_asset_editor = Some(std::mem::replace(&mut self.asset_editor, child));
        }
        self.show_asset_editor(
            Operation::CreateJump(format!("native-{:032x}", rand::random::<u128>())),
            window,
            cx,
        );
    }

    pub(super) fn set_editor_jump(&mut self, choice: JumpChoice, cx: &mut Context<Self>) {
        if self.asset_editor.is_open() {
            self.asset_editor.jump = choice;
            self.asset_editor.error = None;
            cx.notify();
        }
    }

    pub(super) fn editor_route_target(&self, cx: &gpui_kit::App) -> Option<ConnectionAsset> {
        let editor = &self.asset_editor;
        let target = if editor.operation.as_ref()?.creates_asset() {
            Target::validate(&editor.host.read(cx).value(), &editor.port.read(cx).value(), &editor.username.read(cx).value())
        } else {
            Target::parse_quick(&editor.address.read(cx).value())
        }.ok()?;
        Some(asset_metadata(
            editor.previous.as_ref().map_or_else(String::new, |asset| asset.id.clone()),
            editor.name.read(cx).value().to_string(),
            target.host, target.port, target.username, editor.group.read(cx).value().trim().to_owned(),
        ))
    }

    fn resolve_editor_jump(&self, asset: &ConnectionAsset) -> Result<Option<String>, String> {
        let assets = &self.asset_book.entries().assets;
        match &self.asset_editor.jump {
            JumpChoice::Saved(value) => Ok(value.clone()),
            JumpChoice::Direct => Ok(None),
            JumpChoice::GroupDefault => {
                match self.asset_book.jump_settings()?.default_for(&asset.group) {
                    Some((_, GroupRoute::Jump(entry))) => super::jump::checked_choice(assets, asset, entry).map(Some),
                    _ => Ok(None),
                }
            }
            JumpChoice::Entry(entry) => super::jump::checked_choice(assets, asset, entry).map(Some),
        }
    }

    fn asset_route_field(&self, theme: WorkspaceTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let choice = &self.asset_editor.jump;
        let label = match choice {
            JumpChoice::Saved(None) | JumpChoice::Direct => "直连".to_owned(),
            JumpChoice::Saved(Some(value)) => format!("已保存 · {value}"),
            JumpChoice::GroupDefault => {
                let group = self.asset_editor.group.read(cx).value();
                match self.asset_book.jump_settings() {
                    Ok(settings) => settings.default_for(group.trim()).map_or_else(
                        || "分组未设默认跳板 · 直连".into(),
                        |(source, _)| format!("沿用「{source}」的默认路径"),
                    ),
                    Err(_) => "无法读取分组默认值".into(),
                }
            }
            JumpChoice::Entry(entry) => entry.resolve(&self.asset_book.entries().assets)
                .map_or_else(|| "所选跳板已变更，请重新选择".into(), |asset| asset.name.clone()),
        };
        div().flex().min_w_0().flex_1().flex_wrap().items_center().gap_2()
            .child(div().flex().items_center().gap_2()
                .child(icon(IconName::Network, 16., theme.accent))
                .child(super::jump_center::presentation::label("连接路径", theme).font_weight(FontWeight::SEMIBOLD)))
            .child(super::jump_center::presentation::label(label, theme).text_color(theme.muted))
            .child(secondary("choose-asset-jump", cx).label("选择跳板")
                .on_click(cx.listener(|view, _, window, cx| view.open_jump_center(super::jump_center::Page::Choose, window, cx))))
    }

    fn editor_path_preview(&self, theme: WorkspaceTheme, cx: &gpui_kit::App) -> Option<gpui_kit::Div> {
        use super::jump_center::presentation::{route_track, warning};
        self.editor_route_target(cx).and_then(|mut asset| {
            asset.jump_host = match self.resolve_editor_jump(&asset) {
                Ok(path) => path,
                Err(error) => return Some(warning(error, theme).mx_3().mb_2()),
            };
            asset.jump_host.as_ref()?;
            Some(match super::jump::preview_hops(&self.asset_book.entries().assets, &asset) {
                Ok(hops) => div().mx_3().mb_2().px_3().py_2().rounded(px(6.)).bg(theme.panel)
                    .child(route_track(&asset, &hops, theme)),
                Err(error) => warning(error, theme).mx_3().mb_2(),
            })
        })
    }

    pub(super) fn show_asset_editor(
        &mut self,
        operation: Operation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = &mut self.asset_editor;
        editor.key_picker = None;
        let existing = match &operation {
            Operation::SaveAsset(Some(id))
            | Operation::RemoveAsset { id, .. }
            | Operation::MoveAsset(id) => self
                .asset_book
                .entries()
                .assets
                .iter()
                .find(|asset| asset.id == *id),
            _ => None,
        };
        if matches!(operation, Operation::SaveAsset(Some(_)))
            && existing.is_some_and(super::gateway::is_gateway_asset)
        {
            self.window_notice = Some("请通过网关向导维护网关资产。");
            cx.notify();
            return;
        }
        let name = existing.map_or_else(String::new, |asset| asset.name.clone());
        let creating = operation.creates_asset();
        let destination = (creating && !matches!(operation, Operation::CreateJump(_)))
            .then(|| self.form.target(cx).ok()).flatten();
        let address = existing
            .map(Target::from_asset)
            .map_or_else(String::new, |target| format!("ssh {}", target.title()));
        if creating {
            let (host, port, username) = destination.map_or_else(
                || (String::new(), "22".to_owned(), String::new()),
                |target| (target.host, target.port.to_string(), target.username),
            );
            editor
                .host
                .update(cx, |input, cx| input.set_value(host, window, cx));
            editor
                .port
                .update(cx, |input, cx| input.set_value(port, window, cx));
            editor
                .username
                .update(cx, |input, cx| input.set_value(username, window, cx));
        }
        let group = match &operation {
            Operation::RenameGroup(group) | Operation::AddAssetInGroup(group) => group.clone(),
            Operation::CreateSubgroup(group) => format!("{group}/"),
            _ => existing.map_or_else(String::new, |asset| asset.group.clone()),
        };
        editor.previous = existing.cloned();
        let tags = existing.map_or_else(String::new, |asset| tag_input(&asset.tags));
        editor.tags.update(cx, |input, cx| {
            input.set_placeholder(
                if creating {
                    "prod, app"
                } else {
                    "逗号、空格或中点分隔"
                },
                window,
                cx,
            );
            input.set_value(tags, window, cx);
        });
        editor.favorite = existing.is_some_and(favorite);
        editor.method = existing.map_or(AuthMethod::Password, |asset| asset.auth_method.clone());
        let services = match (existing, &self.identity_store) {
            (Some(asset), Ok(store)) if matches!(operation, Operation::SaveAsset(_)) => {
                match myshelltool_desktop::auth::ServiceCredential::for_asset(store, asset)
                    .services()
                {
                    Ok(units) => units,
                    Err(_) => {
                        self.window_notice =
                            Some("本机 sudo 配置无法读取，已保留原数据并停止编辑。".into());
                        cx.notify();
                        return;
                    }
                }
            }
            _ => String::new(),
        };
        editor.sudo_password.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.set_placeholder(
                if services.is_empty() {
                    "独立密码，不使用 SSH 登录密码"
                } else {
                    "已保存，留空保留原密码"
                },
                window,
                cx,
            );
        });
        editor
            .sudo_units
            .update(cx, |input, cx| input.set_value(services, window, cx));
        editor.secrets = AssetSecrets::load(existing);
        let private_key = existing
            .and_then(|asset| asset.private_key_path.clone())
            .unwrap_or_default();
        editor
            .private_key_path
            .update(cx, |input, cx| input.set_value(private_key, window, cx));
        editor
            .secrets
            .set_local_private_key_path(editor.private_key_path.read(cx).value().to_string());
        editor.jump = if matches!(operation, Operation::CreateJump(_)) {
            JumpChoice::Direct
        } else if creating {
            JumpChoice::GroupDefault
        } else {
            JumpChoice::Saved(existing.and_then(|asset| asset.jump_host.clone()))
        };
        let timeout = existing
            .and_then(|asset| asset.connect_timeout_secs)
            .map(|value| value.to_string())
            .unwrap_or_default();
        let keepalive = existing
            .and_then(|asset| asset.keepalive_interval_secs)
            .map(|value| value.max(1).to_string())
            .unwrap_or_default();
        editor.connect_timeout.update(cx, |input, cx| {
            input.set_placeholder(
                if creating {
                    "空=不设；弱网建议 10-20"
                } else {
                    "默认"
                },
                window,
                cx,
            );
            input.set_value(timeout, window, cx);
        });
        editor.keepalive.update(cx, |input, cx| {
            input.set_placeholder(if creating { "空=默认 30" } else { "30" }, window, cx);
            input.set_value(keepalive, window, cx);
        });
        editor.secrets.clear_temporary_secrets();
        editor
            .managed_private_key
            .update(cx, |input, cx| input.set_value("", window, cx));
        editor
            .passphrase
            .update(cx, |input, cx| input.set_value("", window, cx));
        editor.password.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.set_masked(true, window, cx);
            input.set_placeholder(
                if creating {
                    "留空时连接时输入"
                } else {
                    ""
                },
                window,
                cx,
            );
        });
        editor
            .name
            .update(cx, |input, cx| input.set_value(name, window, cx));
        editor
            .address
            .update(cx, |input, cx| input.set_value(address, window, cx));
        editor.group.update(cx, |input, cx| {
            input.set_placeholder(
                if creating {
                    UNGROUPED
                } else {
                    "例如 运维/数据库"
                },
                window,
                cx,
            );
            input.set_value(group, window, cx);
        });
        editor.error = None;
        editor.restore_focus = creating.then(|| window.focused(cx)).flatten();
        editor.scroll.set_offset(point(px(0.), px(0.)));
        let focus = match operation {
            Operation::SaveAsset(_) | Operation::AddAssetInGroup(_) | Operation::CreateJump(_) => editor.name.focus_handle(cx),
            Operation::CreateGroup
            | Operation::CreateSubgroup(_)
            | Operation::RenameGroup(_)
            | Operation::MoveAsset(_) => editor.group.focus_handle(cx),
            _ => editor.cancel_focus.clone(),
        };
        editor.advanced_expanded = false;
        editor.operation = Some(operation);
        focus.focus(window, cx);
        cx.notify();
    }

    fn close_asset_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.asset_editor.key_picker = None;
        self.asset_editor.secrets.clear_temporary_secrets();
        self.asset_editor
            .managed_private_key
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.asset_editor
            .passphrase
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.asset_editor
            .password
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.asset_editor
            .sudo_password
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.asset_editor
            .sudo_units
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.asset_editor.operation = None;
        self.asset_editor.error = None;
        #[cfg(feature = "mcp")]
        { self.asset_editor.protection = None; }
        if let Some(parent) = self.suspended_asset_editor.take() {
            self.asset_editor = parent;
            self.asset_editor.modal_focus.focus(window, cx);
        } else if let Some(focus) = self.asset_editor.restore_focus.take() {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    fn commit_asset_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.asset_editor.key_picker.is_some() {
            return;
        }
        let Some(operation) = self.asset_editor.operation.clone() else {
            return;
        };
        match self.apply_asset_operation(operation.clone(), cx) {
            Ok(()) => {
                self.publish_assets_changed(cx);
                self.close_asset_editor(window, cx);
                if let Operation::CreateJump(id) = operation
                    && let Some(asset) = crate::jump_settings::unique_asset(&self.asset_book.entries().assets, &id)
                {
                    if self.asset_editor.is_open() {
                        self.asset_editor.jump = JumpChoice::Entry(EntryIdentity::of(asset));
                    } else {
                        self.open_jump_center(super::jump_center::Page::Entries, window, cx);
                    }
                }
            }
            Err(error) => {
                self.asset_editor.error = Some(error);
                cx.notify();
            }
        }
    }

    fn choose_asset_private_key(
        &mut self,
        managed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.asset_editor.key_picker.is_some()
            || self.asset_editor.method != AuthMethod::PrivateKey
            || !matches!(
                self.asset_editor.operation,
                Some(Operation::SaveAsset(_) | Operation::AddAssetInGroup(_) | Operation::CreateJump(_))
            )
        {
            return;
        }
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(if managed {
                "选择要托管保存的 SSH 私钥文件".into()
            } else {
                "选择此资产的本机私钥文件".into()
            }),
        });
        self.asset_editor.key_picker = Some(cx.spawn_in(window, async move |owner, cx| {
            let result = selection.await;
            let _ = owner.update_in(cx, |view, window, cx| {
                let editor = &mut view.asset_editor;
                editor.key_picker = None;
                if editor.method != AuthMethod::PrivateKey {
                    return;
                }
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths
                            .first()
                            .filter(|path| path.is_absolute())
                            .and_then(|path| path.to_str())
                        {
                            if managed {
                                match editor
                                    .secrets
                                    .import_managed_key(std::path::Path::new(path))
                                {
                                    Ok(()) => {
                                        let key = editor.secrets.managed_private_key().to_owned();
                                        editor.managed_private_key.update(cx, |state, cx| {
                                            state.set_value(key, window, cx)
                                        });
                                    }
                                    Err(error) => editor.error = Some(error.to_owned()),
                                }
                            } else {
                                editor.private_key_path.update(cx, |state, cx| {
                                    state.set_value(path.to_owned(), window, cx)
                                });
                                editor.secrets.set_local_private_key_path(path.to_owned());
                                editor.secrets.select_local_key();
                            }
                            editor.error = None;
                        } else {
                            editor.error =
                                Some("无法使用所选路径。请选择有效的本机私钥文件。".into());
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ => editor.error = Some("无法选择本机私钥文件。".into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn apply_asset_operation(
        &mut self,
        operation: Operation,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let group = self.asset_editor.group.read(cx).value().trim().to_owned();
        match operation {
            operation @ (Operation::SaveAsset(_) | Operation::AddAssetInGroup(_) | Operation::CreateJump(_)) => {
                let creating = operation.creates_asset();
                let as_jump_only = matches!(operation, Operation::CreateJump(_));
                let id = match operation {
                    Operation::SaveAsset(id) => id,
                    Operation::CreateJump(id) => Some(id),
                    _ => None,
                };
                let name = self.asset_editor.name.read(cx).value().trim().to_owned();
                if name.is_empty() || name.chars().any(char::is_control) {
                    return Err("请输入有效的资产名称。".into());
                }
                validate_group(&group, true)?;
                let previous = self.asset_editor.previous.clone();
                if !creating && previous.is_none() {
                    return Err("资产已删除，请刷新后重试。".into());
                }
                if previous
                    .as_ref()
                    .is_some_and(super::gateway::is_gateway_asset)
                {
                    return Err("请通过网关向导维护网关资产。".into());
                }
                let editor = &self.asset_editor;
                let target = if creating {
                    Target::validate(
                        &editor.host.read(cx).value(),
                        &editor.port.read(cx).value(),
                        &editor.username.read(cx).value(),
                    )?
                } else {
                    let address = editor.address.read(cx).value();
                    match previous.as_ref().map(Target::from_asset) {
                        Some(original) if address == format!("ssh {}", original.title()) => {
                            Target::validate(
                                &original.host,
                                &original.port.to_string(),
                                &original.username,
                            )?
                        }
                        _ => Target::parse_quick(&address)?,
                    }
                };
                let resets_credentials = previous
                    .as_ref()
                    .is_some_and(|old| Target::from_asset(old) != target);
                if resets_credentials {
                    self.asset_editor.secrets.clear_all_credentials();
                }
                let id = id.unwrap_or_else(|| format!("native-{:032x}", rand::random::<u128>()));
                let mut asset =
                    asset_metadata(id, name, target.host, target.port, target.username, group);
                let previous_tags = previous
                    .as_ref()
                    .map(|asset| asset.tags.as_slice())
                    .unwrap_or_default();
                asset.tags = edited_tags(
                    &self.asset_editor.tags.read(cx).value(),
                    previous_tags,
                    self.asset_editor.favorite,
                )?;
                if let Some(previous) = &previous
                    && !resets_credentials
                {
                    asset.last_connected.clone_from(&previous.last_connected);
                    asset.status = previous.status.clone();
                }
                asset.auth_method = self.asset_editor.method.clone();
                asset.jump_host = self.resolve_editor_jump(&asset)?;
                asset.connect_timeout_secs =
                    parse_optional_seconds(&self.asset_editor.connect_timeout.read(cx).value())
                        .map_err(|_| "连接超时请留空或填写大于 0 的秒数。")?;
                asset.keepalive_interval_secs =
                    parse_optional_seconds(&self.asset_editor.keepalive.read(cx).value())
                        .map_err(|_| "保活间隔请留空或填写大于 0 的秒数。")?;
                let path_changed = previous.as_ref().is_none_or(|old|
                    Target::from_asset(old) != Target::from_asset(&asset) || old.jump_host != asset.jump_host);
                if path_changed {
                    if let Some(previous) = &previous {
                        self.guard_jump_change(previous, false)?;
                    }
                    super::jump::validate_jump_setting(&self.asset_book.entries().assets, &asset)?;
                }
                if creating || resets_credentials {
                    super::jump_center::guard_duplicate_jump_endpoint(self.asset_book.entries(), &asset)?;
                }
                if asset.auth_method == AuthMethod::PrivateKey {
                    let value = self.asset_editor.private_key_path.read(cx).value();
                    let path = value.trim();
                    if self.asset_editor.secrets.source() == PrivateKeySource::LocalPath
                        && !path.is_empty()
                    {
                        if !std::path::Path::new(path).is_absolute() {
                            return Err("请输入本机私钥绝对路径。".into());
                        }
                        asset.private_key_path = Some(path.into());
                    }
                    if self.asset_editor.secrets.source() == PrivateKeySource::Managed {
                        asset.private_key_path = None;
                    }
                }
                self.asset_editor.secrets.set_managed_private_key(
                    self.asset_editor
                        .managed_private_key
                        .read(cx)
                        .text()
                        .to_string(),
                );
                self.asset_editor
                    .secrets
                    .set_passphrase(self.asset_editor.passphrase.read(cx).text().to_string());
                self.asset_editor
                    .secrets
                    .set_password(self.asset_editor.password.read(cx).text().to_string());
                self.asset_editor
                    .secrets
                    .validate_for_save()
                    .map_err(str::to_owned)?;
                let credentials = self
                    .asset_editor
                    .secrets
                    .credential_changes(&asset.auth_method);
                let identity = self.identity_store.as_ref().map_err(Clone::clone)?;
                self.asset_book.save_asset(
                    identity,
                    asset,
                    AssetEdit {
                        previous,
                        credentials,
                    },
                    &self.asset_editor.sudo_units.read(cx).value(),
                    &zeroize::Zeroizing::new(
                        self.asset_editor.sudo_password.read(cx).text().to_string(),
                    ),
                    as_jump_only,
                    (!creating && path_changed) || matches!(self.asset_editor.jump, JumpChoice::GroupDefault),
                )
            }
            Operation::RemoveAsset { id, .. } => {
                let previous = self
                    .asset_editor
                    .previous
                    .as_ref()
                    .filter(|asset| asset.id == id)
                    .ok_or("未找到要删除的资产。")?;
                let identity = self.identity_store.as_ref().map_err(Clone::clone)?;
                self.guard_jump_change(previous, true)?;
                self.asset_book.delete_asset(identity, previous)
            }
            Operation::MoveAsset(id) => {
                let expected = self
                    .asset_editor
                    .previous
                    .as_ref()
                    .filter(|asset| asset.id == id)
                    .ok_or("未找到要移动的资产。")?;
                self.asset_book.change(|book| {
                    super::asset_tree::move_asset_group(book, &id, Some(expected), &group)
                })
            }
            Operation::CreateGroup | Operation::CreateSubgroup(_) => {
                validate_group(&group, false)?;
                if let Operation::CreateSubgroup(parent) = &operation
                    && group
                        .strip_prefix(parent)
                        .and_then(|suffix| suffix.strip_prefix('/'))
                        .is_none_or(str::is_empty)
                {
                    return Err("子分组须位于所选的父分组内。".into());
                }
                self.asset_book.change(move |book| {
                    ensure_asset_group(book, &group).map_err(|_| "无法新建分组。".into())
                })
            }
            ref operation @ (Operation::RenameGroup(ref old) | Operation::DissolveGroup(ref old)) => {
                let rename = matches!(operation, Operation::RenameGroup(_));
                if rename {
                    validate_group(&group, false)?;
                }
                #[cfg(feature = "mcp")]
                let root = self.asset_book.data_directory()?.to_path_buf();
                #[cfg(feature = "mcp")]
                { self.asset_editor.protection = None; }
                self.asset_book.change_with_jump_settings(|book, settings| {
                    super::jump_center::guard_group_change(settings, old)?;
                    #[cfg(feature = "mcp")]
                    if let Err(conflict) = myshelltool_desktop::mcp::directory::guard_group_change(
                        &root, book, old, rename.then_some(group.as_str()),
                    ) {
                        self.asset_editor.protection = conflict.protect.map(|path| (group.clone(), path));
                        return Err(conflict.message);
                    }
                    if rename {
                        rename_asset_group(book, old, &group)
                            .map_err(|_| "无法重命名分组，请检查新路径。".into())
                    } else {
                        dissolve_asset_group(book, old).map_err(|_| "无法解散分组。".into())
                    }
                })
            }
        }
    }

    pub(super) fn render_asset_editor(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let editor = &self.asset_editor;
        let operation = editor.operation.as_ref()?;
        #[cfg(feature = "mcp")]
        let protection = editor.protection.as_ref()
            .filter(|(input, _)| input == editor.group.read(cx).value().trim())
            .map(|(_, path)| {
                let path = path.clone();
                myshelltool_desktop::theme::pointer_button("mcp-protect-destination")
                    .outline().label("先保护目标分组")
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if let Some(panel) = view.prepare_mcp_panel(window, cx) {
                            panel.update(cx, |panel, cx| panel.protect_group(path.clone(), window, cx));
                        }
                    }))
            });
        #[cfg(not(feature = "mcp"))]
        let protection = None::<gpui_kit::Div>;
        let theme = WorkspaceTheme::read(cx);
        let weak = cx.weak_entity();
        let keyboard_view = weak.clone();
        let save_focus = editor.save_focus.clone();
        let cancel_focus = editor.cancel_focus.clone();
        let close_focus = editor.close_focus.clone();
        let destructive = operation.destructive();
        let creating = operation.creates_asset();
        let asset_form = creating || matches!(operation, Operation::SaveAsset(Some(_)));
        let viewport = window.viewport_size();
        let size = dialog_size(viewport, DIALOG_WIDTH);
        let form_height = (viewport.height - px(32.))
            .min(px(ASSET_FORM_MAX_HEIGHT))
            .max(px(0.));
        let (close_id, close_label) = if creating {
            ("close-new-asset", if matches!(operation, Operation::CreateJump(_)) { "关闭新增 SSH 跳板" } else { "关闭新增连接资产" })
        } else {
            ("close-asset-editor", "关闭资产操作")
        };
        let save = if destructive {
            primary("apply-asset-change").danger()
        } else {
            primary("apply-asset-change")
        };
        let cancel = if asset_form {
            quiet("cancel-asset-change", theme.muted, cx)
        } else {
            secondary("cancel-asset-change", cx)
        };
        Some(
            Dialog::new(cx)
                .open(true)
                .focus_handle(editor.modal_focus.clone())
                .accessibility_label(operation.title())
                .close_on_backdrop_press(false)
                .on_cancel(move |_, window, cx| {
                    let _ = weak.update(cx, |view, cx| view.close_asset_editor(window, cx));
                    true
                })
                .on_ok(move |_, window, cx| {
                    let _ = keyboard_view.update(cx, |view, cx| {
                        if cancel_focus.is_focused(window) || close_focus.is_focused(window) {
                            view.close_asset_editor(window, cx);
                        } else if !destructive || save_focus.is_focused(window) {
                            view.commit_asset_editor(window, cx);
                        }
                    });
                    false
                })
                .backdrop(DialogBackdrop::new().absolute().inset_0().bg(theme.scrim))
                .popup(
                    DialogPopup::new()
                        .w(size.width)
                        .max_w_full()
                        .when(asset_form, |popup| popup.h(form_height))
                        .when(!asset_form, |popup| popup.h(size.height.min(px(280.))))
                        .overflow_hidden()
                        .border_1()
                        .border_color(theme.border)
                        .flex()
                        .flex_col()
                        .rounded(px(12.))
                        .shadow_lg()
                        .bg(theme.panel)
                        .text_color(theme.text)
                        .child(
                            dialog_header(operation.title(), theme).child(
                                icon_button(close_id, IconName::X, close_label, cx)
                                    .size(px(24.))
                                    .track_focus(&editor.close_focus)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.close_asset_editor(window, cx);
                                    })),
                            ),
                        )
                        .child(
                            div()
                                .id("asset-editor-fields")
                                .flex_1()
                                .when(asset_form, |body| {
                                    body.role(Role::Region).aria_label("连接资产表单")
                                })
                                .min_h_0()
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .px_5()
                                .py_4()
                                .when(creating, |body| {
                                    body.gap_3()
                                        .child(self.new_asset_fields(size.width < px(460.), cx))
                                })
                                .when(!creating, |body| {
                                    body.child(self.existing_asset_fields(
                                        operation,
                                        size.width < px(460.),
                                        cx,
                                    ))
                                })
                                .when(!asset_form, |body| {
                                    body.children(editor.error.clone().map(|error| {
                                        div()
                                            .id("asset-operation-error")
                                            .role(Role::Alert)
                                            .aria_label(error.clone())
                                            .text_size(px(TEXT_SMALL))
                                            .text_color(theme.danger)
                                            .child(error)
                                    }))
                                })
                                .vertical_scrollbar(&editor.scroll),
                        )
                        .when(asset_form, |popup| {
                            popup.children(editor.error.clone().map(|error| {
                                div()
                                    .id("asset-form-error")
                                    .role(Role::Alert)
                                    .aria_label(error.clone())
                                    .flex_shrink_0()
                                    .border_t_1()
                                    .border_color(theme.border)
                                    .px_4()
                                    .py_2()
                                    .text_size(px(TEXT_SMALL))
                                    .text_color(theme.danger)
                                    .child(error)
                            }))
                        })
                        .child(
                            dialog_footer(theme)
                                .when(asset_form, |footer| footer.justify_between())
                                .children(protection)
                                .child(
                                    cancel
                                        .label("取消")
                                        .h(px(DIALOG_ACTION_HEIGHT))
                                        .px_4()
                                        .track_focus(&editor.cancel_focus)
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.close_asset_editor(window, cx)
                                        })),
                                )
                                .child(
                                    save.label(match operation {
                                        Operation::RemoveAsset { .. } => "删除",
                                        Operation::DissolveGroup(_) => "解散",
                                        _ if creating => "确认",
                                        _ => "保存",
                                    })
                                    .h(px(DIALOG_ACTION_HEIGHT))
                                    .px_4()
                                    .when(asset_form, |button| button.min_w(px(100.)))
                                    .track_focus(&editor.save_focus)
                                    .on_click(cx.listener(
                                        |view, _, window, cx| view.commit_asset_editor(window, cx),
                                    )),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn existing_asset_fields(
        &self,
        operation: &Operation,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let editor = &self.asset_editor;
        let theme = WorkspaceTheme::read(cx);
        let body = div().flex().flex_col().gap_3().flex_shrink_0();
        let note = |text: String| {
            div()
                .text_size(px(TEXT_SMALL))
                .text_color(theme.muted)
                .child(text)
        };
        match operation {
            Operation::SaveAsset(Some(_)) => {
                let credential_hint = match editor.method {
                    AuthMethod::PrivateKey => {
                        if editor
                            .previous
                            .as_ref()
                            .is_some_and(|asset| asset.private_key_credential_id.is_some())
                        {
                            "私钥已在本机安全保管箱托管。"
                        } else {
                            "可使用本机私钥文件，或导入私钥到安全保管箱。"
                        }
                    }
                    AuthMethod::Password => {
                        if editor
                            .previous
                            .as_ref()
                            .is_some_and(|asset| asset.credential_id.is_some())
                        {
                            "密码已保存在本机。留空保留，重新输入可覆盖。"
                        } else {
                            "尚未保存密码。保存的密码仅写入本机安全保管箱。"
                        }
                    }
                    _ => "使用 SSH Agent 提供的身份进行认证。",
                };
                let favorite = self.asset_favorite_button(cx);
                body.child(section_heading("连接信息", theme))
                    .child(asset_field_row(
                        compact,
                        editor_field("名称", &editor.name, theme),
                        editor_field("连接地址", &editor.address, theme),
                    ))
                    .child(asset_field_row(
                        compact,
                        editor_input(
                            "分组",
                            self.asset_group_input("edit-asset-groups", cx),
                            theme,
                        ),
                        editor_field("标签", &editor.tags, theme),
                    ))
                    .child(section_heading("身份验证", theme))
                    .child(asset_field_row(
                        compact,
                        self.asset_auth_menu("edit-asset-auth", cx),
                        div().h_full().flex().items_end().child(favorite),
                    ))
                    .child(self.asset_auth_fields(false, cx))
                    .child(note(credential_hint.into()))
                    .child(self.advanced_asset_fields(compact, theme, cx))
            }
            Operation::CreateGroup => body
                .child(note(
                    "输入分组路径，可用「/」创建多级分组，如「生产/数据库」。".into(),
                ))
                .child(editor_field("分组路径", &editor.group, theme)),
            Operation::CreateSubgroup(parent) => body
                .child(note(format!(
                    "在「{parent}」内新建子分组，可用「/」创建多级分组。"
                )))
                .child(editor_field("分组路径", &editor.group, theme)),
            Operation::RenameGroup(path) => body
                .child(note(format!(
                    "输入分组「{path}」的新完整路径，可用「/」调整层级。子级分组与资产会一同移动。"
                )))
                .child(editor_field("新路径", &editor.group, theme)),
            Operation::MoveAsset(_) => body
                .child(format!(
                    "将连接「{}」移动到分组。",
                    editor
                        .previous
                        .as_ref()
                        .map_or("", |asset| asset.name.as_str())
                ))
                .child(editor_input(
                    "目标分组",
                    self.asset_group_input("move-asset-groups", cx),
                    theme,
                )),
            Operation::RemoveAsset { name, .. } => body
                .child(format!("将删除连接「{name}」的本地资产记录。"))
                .child(note("删除后无法恢复。当前会话会保持连接。".into())),
            Operation::DissolveGroup(path) => body
                .child(format!("将解散「{path}」及其子分组。"))
                .child(note("资产会移至上一级分组。".into())),
            _ => body,
        }
    }

    fn asset_group_input(&self, id: &'static str, cx: &mut Context<Self>) -> Input {
        let group_owner = cx.weak_entity();
        Input::new(&self.asset_editor.group).suffix(
            icon_button(id, IconName::ChevronDown, "选择分组", cx)
                .size(px(18.))
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, cx| {
                    let Some(owner) = group_owner.upgrade() else {
                        return menu;
                    };
                    let book = owner.read(cx).asset_book.entries();
                    let group = owner.read(cx).asset_editor.group.clone();
                    let selected = group.read(cx).value();
                    let mut paths = std::collections::BTreeSet::new();
                    for path in book
                        .groups
                        .iter()
                        .chain(book.assets.iter().map(|asset| &asset.group))
                    {
                        if path != UNGROUPED && !path.is_empty() {
                            paths.insert(path.clone());
                        }
                    }
                    std::iter::once(UNGROUPED.to_owned()).chain(paths).fold(
                        menu.min_w(px(180.)).max_w(px(320.)).scrollable(true),
                        |menu, path| {
                            let value = if path == UNGROUPED {
                                String::new()
                            } else {
                                path.clone()
                            };
                            let group = group.clone();
                            menu.item(
                                PopupMenuItem::new(path)
                                    .checked(selected == value)
                                    .on_click(move |_, window, cx| {
                                        group.update(cx, |input, cx| {
                                            input.set_value(value.clone(), window, cx)
                                        });
                                    }),
                            )
                        },
                    )
                }),
        )
    }

    fn new_asset_fields(&self, compact: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let editor = &self.asset_editor;
        let theme = WorkspaceTheme::read(cx);
        let group = self.asset_group_input("new-asset-groups", cx);
        let favorite = div().h_full().flex().items_end().pb_2().child(
            Checkbox::new("new-asset-favorite")
                .small()
                .label("加入收藏")
                .checked(editor.favorite)
                .on_change(cx.listener(|view, checked, _, cx| {
                    view.asset_editor.favorite = *checked;
                    cx.notify();
                })),
        );
        let credentials = if editor.method == AuthMethod::Password {
            let masked = editor.password.read(cx).presentation().is_masked();
            let visibility = icon_button(
                "new-asset-password-visibility",
                if masked {
                    IconName::Eye
                } else {
                    IconName::EyeOff
                },
                if masked {
                    "显示密码"
                } else {
                    "隐藏密码"
                },
                cx,
            )
            .size(px(18.))
            .on_click(cx.listener(|view, _, window, cx| {
                view.asset_editor
                    .password
                    .update(cx, |input, cx| input.toggle_masked(window, cx));
                cx.notify();
            }));
            let field = create_asset_input(
                "密码（可选，仅保存到本地安全存储）",
                Input::new(&editor.password)
                    .content_type(InputContentType::Password)
                    .suffix(visibility),
                theme,
            );
            div().child(field)
        } else {
            div()
                .when(editor.method == AuthMethod::PrivateKey, |section| {
                    section.child(self.asset_auth_fields(true, cx))
                })
                .when(editor.method == AuthMethod::Agent, |section| {
                    section
                        .text_color(theme.muted)
                        .text_size(px(TEXT_SMALL))
                        .child("使用本机 SSH Agent 中的身份。")
                })
        };
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_3()
            .child(section_heading("连接信息", theme))
            .child(asset_field_row(
                compact,
                create_asset_input("名称", Input::new(&editor.name), theme),
                create_asset_input("用户名", Input::new(&editor.username), theme),
            ))
            .child(asset_field_row(
                compact,
                create_asset_input("主机", Input::new(&editor.host), theme),
                create_asset_input("端口", Input::new(&editor.port), theme),
            ))
            .child(asset_field_row(
                compact,
                create_asset_input("分组", group, theme),
                create_asset_input("标签", Input::new(&editor.tags), theme),
            ))
            .child(section_heading("身份验证", theme))
            .child(asset_field_row(
                compact,
                self.asset_auth_menu("new-asset-auth", cx),
                favorite,
            ))
            .child(credentials)
            .child(self.advanced_asset_fields(compact, theme, cx))
    }

    fn advanced_asset_fields(
        &self,
        compact: bool,
        theme: WorkspaceTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let expanded = self.asset_editor.advanced_expanded;
        let chevron = if expanded {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .rounded(px(RADIUS))
            .border_1()
            .border_color(theme.border)
            .bg(theme.panel_alt)
            .child(div().flex().flex_wrap().items_center().px_2().gap_2().min_h(px(44.))
                .child(self.asset_route_field(theme, cx))
                .child(secondary("asset-advanced-settings", cx)
                    .flex_shrink_0()
                    .accessibility_label("高级设置")
                    .aria_expanded(expanded)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(icon(chevron, 14., theme.muted)),
                    )
                    .label("高级设置")
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.asset_editor.advanced_expanded = !view.asset_editor.advanced_expanded;
                        cx.notify();
                    })),
            ))
            .children(self.editor_path_preview(theme, cx))
            .when(expanded, |section| {
                section.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .border_t_1()
                        .border_color(theme.border)
                        .p_3()
                        .child(self.sudo_fields(theme))
                        .child(self.network_fields(compact, theme)),
                )
            })
    }

    fn sudo_fields(&self, theme: WorkspaceTheme) -> impl IntoElement {
        div().flex().flex_col().gap_2().flex_shrink_0()
            .child(section_heading("MCP 服务管理（可选）",theme))
            .child(editor_input("sudo 密码",Input::new(&self.asset_editor.sudo_password).content_type(InputContentType::Password),theme))
            .child(editor_field("允许自动管理的服务",&self.asset_editor.sudo_units,theme))
            .child(div().text_color(theme.muted).child("仅本机加密保存。MCP 授权中选择「本机代用」后，可自动启停、重启或重载指定服务。清空服务和密码后保存可移除凭据。"))
    }

    fn network_fields(&self, compact: bool, theme: WorkspaceTheme) -> impl IntoElement {
        let editor = &self.asset_editor;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .flex_shrink_0()
            .child(section_heading("网络设置（可选）", theme))
            .child(asset_field_row(
                compact,
                editor_field("连接超时（秒）", &editor.connect_timeout, theme),
                editor_field("保活间隔（秒）", &editor.keepalive, theme),
            ))
    }

    fn asset_favorite_button(&self, cx: &mut Context<Self>) -> gpui_kit::component::button::Button {
        let theme = WorkspaceTheme::read(cx);
        let favorite = self.asset_editor.favorite;
        quiet("asset-editor-favorite", theme.text, cx)
            .label(if favorite {
                "已收藏"
            } else {
                "加入收藏"
            })
            .aria_selected(favorite)
            .on_click(cx.listener(|view, _, _, cx| {
                view.asset_editor.favorite = !view.asset_editor.favorite;
                cx.notify();
            }))
    }

    fn asset_auth_menu(&self, id: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let selected = self.asset_editor.method.clone();
        let label = AUTH_METHODS
            .iter()
            .find(|(method, _)| method == &selected)
            .map_or("Password", |(_, label)| *label);
        let owner = cx.weak_entity();
        let trigger = secondary(id, cx)
            .w_full()
            .h(px(CREATE_FIELD_HEIGHT))
            .px_2()
            .bg(theme.control)
            .accessibility_label(format!("认证方式，{label}"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .font_weight(FontWeight::NORMAL)
                    .text_size(px(TEXT_BODY))
                    .child(label)
                    .child(icon(IconName::ChevronDown, 13., theme.muted)),
            )
            .dropdown_menu(move |menu, _, _| {
                AUTH_METHODS
                    .into_iter()
                    .fold(menu.min_w(px(120.)), |menu, (method, label)| {
                        let owner = owner.clone();
                        menu.item(
                            PopupMenuItem::new(label)
                                .checked(method == selected)
                                .on_click(move |_, _, cx| {
                                    let _ = owner.update(cx, |view, cx| {
                                        if view.asset_editor.method != method {
                                            view.asset_editor.key_picker = None;
                                            view.asset_editor.method = method.clone();
                                            cx.notify();
                                        }
                                    });
                                }),
                        )
                    })
            });
        create_asset_field("认证方式", trigger, theme)
    }

    fn asset_auth_fields(&self, creating: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let editor = &self.asset_editor;
        let has_secret = editor.previous.as_ref().is_some_and(|asset| {
            asset.credential_id.is_some()
                || asset.private_key_credential_id.is_some()
                || asset.passphrase_credential_id.is_some()
        });
        let has_private_key = editor
            .previous
            .as_ref()
            .is_some_and(|asset| asset.private_key_credential_id.is_some());
        let has_passphrase = editor
            .previous
            .as_ref()
            .is_some_and(|asset| asset.passphrase_credential_id.is_some());
        let has_password = editor
            .previous
            .as_ref()
            .is_some_and(|asset| asset.credential_id.is_some());
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when(editor.method == AuthMethod::PrivateKey, |section| {
                section
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .child(
                                (if editor.secrets.source() == PrivateKeySource::LocalPath {
                                    primary("asset-key-source-local")
                                } else {
                                    secondary("asset-key-source-local", cx)
                                })
                                .label("本机私钥")
                                .on_click(cx.listener(
                                    |view, _, _, cx| {
                                        view.asset_editor.secrets.select_local_key();
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                (if editor.secrets.source() == PrivateKeySource::Managed {
                                    primary("asset-key-source-managed")
                                } else {
                                    secondary("asset-key-source-managed", cx)
                                })
                                .label("托管私钥")
                                .on_click(cx.listener(
                                    |view, _, _, cx| {
                                        view.asset_editor.secrets.select_managed_key();
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .when(
                        editor.secrets.source() == PrivateKeySource::LocalPath,
                        |section| {
                            section
                                .child(editor_field(
                                    "本机私钥文件",
                                    &editor.private_key_path,
                                    theme,
                                ))
                                .child(
                                    secondary("choose-asset-private-key", cx)
                                        .label("选择本机私钥文件…")
                                        .disabled_with_cursor(editor.key_picker.is_some())
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.choose_asset_private_key(false, window, cx)
                                        })),
                                )
                        },
                    )
                    .when(
                        editor.secrets.source() == PrivateKeySource::Managed,
                        |section| {
                            section
                                .child(editor_field(
                                    if has_private_key {
                                        "托管私钥 PEM（留空保留）"
                                    } else {
                                        "托管私钥 PEM"
                                    },
                                    &editor.managed_private_key,
                                    theme,
                                ))
                                .child(
                                    secondary("import-managed-private-key", cx)
                                        .label("从文件导入托管私钥…")
                                        .disabled_with_cursor(editor.key_picker.is_some())
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.choose_asset_private_key(true, window, cx)
                                        })),
                                )
                                .when(has_private_key, |section| {
                                    section.child(
                                        quiet("clear-managed-private-key", theme.danger, cx)
                                            .label(if editor.secrets.clears_managed_private_key() {
                                                "保留托管私钥"
                                            } else {
                                                "清除托管私钥"
                                            })
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                let editor = &mut view.asset_editor;
                                                if editor.secrets.clears_managed_private_key() {
                                                    editor.secrets.keep_managed_private_key();
                                                } else {
                                                    editor.secrets.clear_managed_private_key();
                                                    editor
                                                        .managed_private_key
                                                        .update(cx, |input, cx| {
                                                            input.set_value("", window, cx)
                                                        });
                                                }
                                                cx.notify();
                                            })),
                                    )
                                })
                        },
                    )
                    .child(editor_field(
                        "私钥 passphrase（留空不修改）",
                        &editor.passphrase,
                        theme,
                    ))
                    .when(has_passphrase, |section| {
                        section.child(
                            quiet("clear-key-passphrase", theme.danger, cx)
                                .label(if editor.secrets.clears_passphrase() {
                                    "保留私钥 passphrase"
                                } else {
                                    "清除私钥 passphrase"
                                })
                                .on_click(cx.listener(|view, _, window, cx| {
                                    let editor = &mut view.asset_editor;
                                    if editor.secrets.clears_passphrase() {
                                        editor.secrets.keep_passphrase();
                                    } else {
                                        editor.secrets.clear_passphrase();
                                        editor.passphrase.update(cx, |input, cx| {
                                            input.set_value("", window, cx)
                                        });
                                    }
                                    cx.notify();
                                })),
                        )
                    })
            })
            .when(
                matches!(editor.method, AuthMethod::Password | AuthMethod::PrivateKey)
                    && !(creating && editor.method == AuthMethod::Password),
                |section| {
                    let label = match (editor.method.clone(), has_password) {
                        (AuthMethod::PrivateKey, true) => "二次认证密码（留空保留）",
                        (AuthMethod::PrivateKey, false) => "二次认证密码（可选）",
                        (_, true) => "登录密码（留空保留）",
                        _ => "登录密码（可选）",
                    };
                    section
                        .child(create_asset_input(
                            label,
                            Input::new(&editor.password).content_type(InputContentType::Password),
                            theme,
                        ))
                        .when(has_password, |section| {
                            section.child(
                                quiet("clear-asset-password", theme.danger, cx)
                                    .label(if editor.secrets.clears_password() {
                                        "保留已保存密码"
                                    } else {
                                        "清除已保存密码"
                                    })
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        let editor = &mut view.asset_editor;
                                        if editor.secrets.clears_password() {
                                            editor.secrets.keep_password();
                                        } else {
                                            editor.secrets.clear_password();
                                            editor.password.update(cx, |input, cx| {
                                                input.set_value("", window, cx)
                                            });
                                        }
                                        cx.notify();
                                    })),
                            )
                        })
                },
            )
            .when(has_secret, |section| {
                section.child(
                    quiet("clear-stored-credentials", theme.danger, cx)
                        .label("移除已保存凭据")
                        .on_click(cx.listener(|view, _, window, cx| {
                            let editor = &mut view.asset_editor;
                            editor.secrets.clear_all_credentials();
                            editor
                                .managed_private_key
                                .update(cx, |input, cx| input.set_value("", window, cx));
                            editor
                                .passphrase
                                .update(cx, |input, cx| input.set_value("", window, cx));
                            editor
                                .password
                                .update(cx, |input, cx| input.set_value("", window, cx));
                            cx.notify();
                        })),
                )
            })
    }
}

pub(super) fn validate_group(group: &str, optional: bool) -> Result<(), String> {
    if optional && (group.is_empty() || group == UNGROUPED) {
        return Ok(());
    }
    if group.trim().is_empty()
        || group.len() > 256
        || group.split('/').take(25).count() > 24
        || group.split('/').any(|segment| {
            segment.trim().is_empty()
                || segment.trim() != segment
                || segment == UNGROUPED
                || segment.chars().any(char::is_control)
        })
    {
        return Err("请输入有效分组路径，使用 / 分隔层级。".into());
    }
    Ok(())
}

fn editor_field(
    label: &'static str,
    state: &Entity<InputState>,
    theme: WorkspaceTheme,
) -> impl IntoElement {
    editor_input(label, Input::new(state), theme)
}

fn editor_input(label: &'static str, input: Input, theme: WorkspaceTheme) -> impl IntoElement {
    create_asset_input(label, input, theme)
}

fn asset_field_row(
    compact: bool,
    left: impl IntoElement,
    right: impl IntoElement,
) -> impl IntoElement {
    div()
        .flex()
        .when(compact, |row| row.flex_col())
        .gap_3()
        .child(
            div()
                .when(!compact, |item| item.flex_1())
                .min_w_0()
                .child(left),
        )
        .child(
            div()
                .when(!compact, |item| item.flex_1())
                .min_w_0()
                .child(right),
        )
}

fn create_asset_input(
    label: &'static str,
    input: Input,
    theme: WorkspaceTheme,
) -> impl IntoElement {
    create_asset_field(
        label,
        Styled::h(input, px(CREATE_FIELD_HEIGHT))
            .aria_label(label)
            .w_full()
            .rounded(px(RADIUS))
            .bg(theme.control)
            .text_size(px(TEXT_BODY)),
        theme,
    )
}

fn create_asset_field(
    label: &'static str,
    control: impl IntoElement,
    theme: WorkspaceTheme,
) -> impl IntoElement {
    let caption = match label {
        "私钥 passphrase（留空不修改）" => "私钥口令（可选）",
        _ => label,
    };
    labeled_field(caption, control).text_color(theme.text)
}
