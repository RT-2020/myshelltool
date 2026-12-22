use gpui_kit::assets::IconName;
use gpui_kit::base::{Dialog, DialogBackdrop, DialogPopup};
use gpui_kit::component::{
    Sizable,
    button::ButtonVariants,
    checkbox::Checkbox,
    input::{Input, InputContentType, InputState},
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
use myshelltool_desktop::theme::{ButtonCursorExt, WorkspaceTheme};

use super::asset_tree::{edited_tags, favorite, tag_input};
use super::controls::{self, *};
use super::{Target, Workbench};
use crate::assets::{UNGROUPED, asset_metadata};

const CREATE_FIELD_HEIGHT: f32 = 35.;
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
        matches!(self, Self::SaveAsset(None) | Self::AddAssetInGroup(_))
    }
}

pub(super) struct AssetEditor {
    operation: Option<Operation>,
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
    jump: Entity<InputState>,
    connect_timeout: Entity<InputState>,
    keepalive: Entity<InputState>,
    passphrase: Entity<InputState>,
    password: Entity<InputState>,
    secrets: AssetSecrets,
    method: AuthMethod,
    previous: Option<ConnectionAsset>,
    error: Option<String>,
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
        Self {
            operation: None,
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
            jump: cx.new(|cx| InputState::new(window, cx).placeholder("已添加的跳板 host[:port]")),
            connect_timeout: cx.new(|cx| InputState::new(window, cx).placeholder("默认")),
            keepalive: cx.new(|cx| InputState::new(window, cx).placeholder("30")),
            passphrase: cx.new(|cx| InputState::new(window, cx).masked(true)),
            password: cx.new(|cx| InputState::new(window, cx).masked(true)),
            secrets: AssetSecrets::default(),
            method: AuthMethod::Password,
            previous: None,
            error: None,
            modal_focus: cx.focus_handle(),
            close_focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
            save_focus: cx.focus_handle(),
            restore_focus: None,
            scroll: ScrollHandle::new(),
        }
    }
}

impl Workbench {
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
        let destination = creating.then(|| self.form.target(cx).ok()).flatten();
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
        let jump = existing
            .and_then(|asset| asset.jump_host.clone())
            .unwrap_or_default();
        editor.jump.update(cx, |input, cx| {
            input.set_placeholder(
                if creating {
                    "host 或 host:port，留空直连"
                } else {
                    "已添加的跳板 host[:port]"
                },
                window,
                cx,
            );
            input.set_value(jump, window, cx);
        });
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
            Operation::SaveAsset(_) | Operation::AddAssetInGroup(_) => editor.name.focus_handle(cx),
            Operation::CreateGroup
            | Operation::CreateSubgroup(_)
            | Operation::RenameGroup(_)
            | Operation::MoveAsset(_) => editor.group.focus_handle(cx),
            _ => editor.cancel_focus.clone(),
        };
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
        self.asset_editor.operation = None;
        self.asset_editor.error = None;
        if let Some(focus) = self.asset_editor.restore_focus.take() {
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
        match self.apply_asset_operation(operation, cx) {
            Ok(()) => {
                self.publish_assets_changed(cx);
                self.close_asset_editor(window, cx);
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
                Some(Operation::SaveAsset(_) | Operation::AddAssetInGroup(_))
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
            operation @ (Operation::SaveAsset(_) | Operation::AddAssetInGroup(_)) => {
                let creating = operation.creates_asset();
                let id = if let Operation::SaveAsset(id) = operation {
                    id
                } else {
                    None
                };
                let name = self.asset_editor.name.read(cx).value().trim().to_owned();
                if name.is_empty() || name.chars().any(char::is_control) {
                    return Err("请输入有效的资产名称。".into());
                }
                validate_group(&group, true)?;
                let previous = self.asset_editor.previous.clone();
                if id.is_some() && previous.is_none() {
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
                let jump = self.asset_editor.jump.read(cx).value().trim().to_owned();
                asset.jump_host = (!jump.is_empty()).then_some(jump);
                asset.connect_timeout_secs =
                    parse_optional_seconds(&self.asset_editor.connect_timeout.read(cx).value())
                        .map_err(|_| "连接超时请留空或填写大于 0 的秒数。")?;
                asset.keepalive_interval_secs =
                    parse_optional_seconds(&self.asset_editor.keepalive.read(cx).value())
                        .map_err(|_| "保活间隔请留空或填写大于 0 的秒数。")?;
                super::jump::validate_jump_setting(&self.asset_book.entries().assets, &asset)?;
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
            Operation::RenameGroup(old) => {
                validate_group(&group, false)?;
                self.asset_book.change(move |book| {
                    rename_asset_group(book, &old, &group)
                        .map_err(|_| "无法重命名分组，请检查新路径。".into())
                })
            }
            Operation::DissolveGroup(old) => self.asset_book.change(move |book| {
                dissolve_asset_group(book, &old).map_err(|_| "无法解散分组。".into())
            }),
        }
    }

    pub(super) fn render_asset_editor(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let editor = &self.asset_editor;
        let operation = editor.operation.as_ref()?;
        let theme = WorkspaceTheme::read(cx);
        let weak = cx.weak_entity();
        let keyboard_view = weak.clone();
        let save_focus = editor.save_focus.clone();
        let cancel_focus = editor.cancel_focus.clone();
        let close_focus = editor.close_focus.clone();
        let destructive = operation.destructive();
        let creating = operation.creates_asset();
        let viewport = window.viewport_size();
        let size = dialog_size(viewport, DIALOG_WIDTH);
        let max_height = if creating {
            (viewport.height - px(32.)).max(px(0.))
        } else {
            size.height
        };
        let (close_id, close_label) = if creating {
            ("close-new-asset", "关闭新增连接资产")
        } else {
            ("close-asset-editor", "关闭资产操作")
        };
        let save = if destructive {
            primary("apply-asset-change").danger()
        } else {
            primary("apply-asset-change")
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
                        .max_h(max_height)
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
                                .min_h_0()
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .p_4()
                                .when(creating, |body| {
                                    body.gap_3()
                                        .role(Role::Region)
                                        .aria_label("连接资产表单")
                                        .child(self.new_asset_fields(size.width < px(460.), cx))
                                })
                                .when(!creating, |body| {
                                    body.child(self.existing_asset_fields(
                                        operation,
                                        size.width < px(460.),
                                        cx,
                                    ))
                                    .children(
                                        editor.error.clone().map(|error| {
                                            div()
                                                .id("asset-operation-error")
                                                .role(Role::Alert)
                                                .aria_label(error.clone())
                                                .text_size(px(TEXT_SMALL))
                                                .text_color(theme.danger)
                                                .child(error)
                                        }),
                                    )
                                })
                                .vertical_scrollbar(&editor.scroll),
                        )
                        .when(creating, |popup| {
                            popup.children(editor.error.clone().map(|error| {
                                div()
                                    .id("new-asset-error")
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
                                .child(
                                    secondary("cancel-asset-change", cx)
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
        let body = div().flex().flex_col().gap_2().flex_shrink_0();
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
                body.child(asset_field_row(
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
                .child(asset_field_row(
                    compact,
                    self.asset_auth_menu("edit-asset-auth", cx),
                    editor_field("跳板机（可选）", &editor.jump, theme),
                ))
                .child(asset_field_row(
                    compact,
                    editor_field("建连超时秒（可选）", &editor.connect_timeout, theme),
                    editor_field("Keepalive 间隔秒（可选）", &editor.keepalive, theme),
                ))
                .child(div().child(self.asset_favorite_button(cx)))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .px_3()
                        .py_2()
                        .rounded(px(RADIUS))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.panel_alt)
                        .text_size(px(TEXT_SMALL))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("凭据与密钥安全"),
                        )
                        .child(note(credential_hint.into())),
                )
                .child(self.asset_auth_fields(false, cx))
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
        let credentials_intro = div()
            .flex()
            .flex_col()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("凭据与密钥安全"),
            )
            .child(
                div()
                    .text_size(px(TEXT_SMALL))
                    .text_color(theme.muted)
                    .child("新连接，凭据与密钥将在保存时加密存储到安全保管箱"),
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
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(credentials_intro)
                .child(asset_field_row(compact, field, favorite))
        } else {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(asset_field_row(compact, credentials_intro, favorite))
                .when(editor.method == AuthMethod::PrivateKey, |section| {
                    section.child(self.asset_auth_fields(true, cx))
                })
        };
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(11.))
                    .child(asset_field_row(
                        compact,
                        create_asset_input("名称", Input::new(&editor.name), theme),
                        create_asset_input("主机", Input::new(&editor.host), theme),
                    ))
                    .child(asset_field_row(
                        compact,
                        create_asset_input("端口", Input::new(&editor.port), theme),
                        create_asset_input("用户名", Input::new(&editor.username), theme),
                    ))
                    .child(asset_field_row(
                        compact,
                        create_asset_input("分组", group, theme),
                        create_asset_input("标签", Input::new(&editor.tags), theme),
                    ))
                    .child(asset_field_row(
                        compact,
                        self.asset_auth_menu("new-asset-auth", cx),
                        create_asset_input("跳板机（可选）", Input::new(&editor.jump), theme),
                    ))
                    .child(asset_field_row(
                        compact,
                        create_asset_input(
                            "建连超时秒（可选）",
                            Input::new(&editor.connect_timeout),
                            theme,
                        ),
                        create_asset_input(
                            "Keepalive 间隔秒（可选）",
                            Input::new(&editor.keepalive),
                            theme,
                        ),
                    )),
            )
            .child(credentials)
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
                                quiet("asset-key-source-local", theme.text, cx)
                                    .label("本机私钥")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.asset_editor.secrets.select_local_key();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                quiet("asset-key-source-managed", theme.text, cx)
                                    .label("托管私钥")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.asset_editor.secrets.select_managed_key();
                                        cx.notify();
                                    })),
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
                                    "托管私钥 PEM（留空不修改）",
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
                    let label = "保存密码（私钥认证时用于二次认证，留空不修改）";
                    section
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .text_size(px(TEXT_SMALL))
                                .text_color(theme.muted)
                                .child(label)
                                .child(field(
                                    Input::new(&editor.password)
                                        .aria_label(label)
                                        .content_type(InputContentType::Password),
                                    theme,
                                    theme.control,
                                    theme.border,
                                )),
                        )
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
    div()
        .flex()
        .flex_col()
        .gap_1()
        .text_size(px(controls::TEXT_SMALL))
        .text_color(theme.muted)
        .child(label)
        .child(field(
            input.aria_label(label),
            theme,
            theme.control,
            theme.border,
        ))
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
        .child(div().flex_1().min_w_0().child(left))
        .child(div().flex_1().min_w_0().child(right))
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
    div()
        .flex()
        .flex_col()
        .gap(px(11.))
        .child(
            div()
                .text_size(px(TEXT_SMALL))
                .line_height(px(20.))
                .text_color(theme.muted)
                .child(label),
        )
        .child(control)
}
