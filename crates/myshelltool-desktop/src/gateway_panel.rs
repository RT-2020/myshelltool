//! Offline setup only. Opening this panel never connects to a relay or starts a gateway.
mod service;
mod surface;

use std::{path::PathBuf, pin::Pin, sync::Arc};

use gpui_kit::component::{WindowExt, dialog::DialogId, input::InputState};
use gpui_kit::{
    AppContext, ClipboardItem, Context, Entity, EventEmitter, ParentElement, PathPromptOptions,
    PromptButton, PromptLevel, ScrollHandle, Styled, Window, point, px,
};
use tokio::runtime::Handle;
use zeroize::Zeroizing;

use crate::{dialog_style::workbench_dialog, gateway_cli::profile::status, theme::WorkspaceTheme};

pub use service::{gateway_scope, review_legacy_gateway_scope, verify_jump_target};
use crate::gateway_discovery::Candidate;

use service::{Deployment, Export, Import, JumpDraft, Overview, PROFILE_DIRECTORY, Secret, Setup};

pub enum GatewayPanelEvent {
    AssetSaved { id: String, select_for_editor: bool, source: Option<Candidate> },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Export,
    Secret,
    Import,
}

enum Review {
    Export(Export),
    Secret(Secret),
    Import(Import),
}

impl Review {
    fn overview(&self) -> &Overview {
        match self {
            Self::Export(export) => &export.overview,
            Self::Secret(secret) => &secret.overview,
            Self::Import(import) => &import.overview,
        }
    }

    fn jump(&self) -> Option<&JumpDraft> {
        match self {
            Self::Export(export) => Some(&export.jump),
            Self::Secret(secret) => Some(&secret.jump),
            Self::Import(_) => None,
        }
    }

    fn set_operator_host(&mut self, host: &str) -> Result<(), String> {
        if host.is_empty() { return Ok(()); }
        match self {
            Self::Export(export) => export.jump.set_operator_host(host),
            Self::Secret(secret) => secret.jump.set_operator_host(host),
            Self::Import(_) => Ok(()),
        }
    }
}

#[derive(Default)]
struct Saved {
    main: bool,
    public_key: bool,
    trust: bool,
    asset: bool,
}

#[derive(Clone, Copy)]
enum Save {
    Main,
    PublicKey,
    Trust,
    Asset,
    Forget,
}

pub struct GatewayPanel {
    runtime: Handle,
    root: PathBuf,
    dialog: Option<DialogId>,
    mode: Mode,
    scroll: ScrollHandle,
    host: Entity<InputState>,
    operator_host: Entity<InputState>,
    separate_operator_host: bool,
    source: Option<Candidate>,
    select_for_editor: bool,
    relay_port: Entity<InputState>,
    mount_port: Entity<InputState>,
    targets: Entity<InputState>,
    relay_key: Entity<InputState>,
    use_relay_secret: bool,
    relay_secret: Entity<InputState>,
    deployment: Option<Arc<Deployment>>,
    path: Entity<InputState>,
    password: Entity<InputState>,
    repeat: Entity<InputState>,
    review: Option<Arc<Review>>,
    saved: Saved,
    notice: Option<(String, bool)>,
    can_start: bool,
    busy: bool,
    confirming: bool,
}

impl EventEmitter<GatewayPanelEvent> for GatewayPanel {}

impl GatewayPanel {
    pub fn new(
        runtime: Handle,
        native_profile: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut input =
            |placeholder| cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let host = input("relay.example.org");
        let operator_host = input("与跳板机地址相同可留空");
        let targets = input("192.0.2.10:22, 192.0.2.16/28:22");
        let relay_key = input("OpenSSH 公钥单行文本");
        let path = input("选择文件或粘贴本机绝对路径");
        let password = secret_input("输入口令", window, cx);
        let repeat = secret_input("再次输入口令", window, cx);
        let relay_port =
            cx.new(|cx| InputState::new(window, cx).default_value(service::DEFAULT_RELAY_PORT));
        let mount_port =
            cx.new(|cx| InputState::new(window, cx).default_value(service::DEFAULT_MOUNT_PORT));
        Self {
            runtime,
            root: native_profile,
            dialog: None,
            mode: Mode::Export,
            scroll: ScrollHandle::new(),
            host,
            operator_host,
            separate_operator_host: false,
            source: None,
            select_for_editor: false,
            relay_port,
            mount_port,
            targets,
            relay_key,
            use_relay_secret: false,
            relay_secret: secret_input("已有 relay 的口令", window, cx),
            deployment: None,
            path,
            password,
            repeat,
            review: None,
            saved: Saved::default(),
            notice: None,
            can_start: false,
            busy: false,
            confirming: false,
        }
    }

    pub fn show(&mut self, select_for_editor: bool, source: Option<Candidate>, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        self.select_for_editor = select_for_editor;
        self.separate_operator_host = source.is_some();
        if let Some(candidate) = &source {
            self.mode = Mode::Export;
            self.host.update(cx, |input, cx| input.set_value("", window, cx));
            self.operator_host.update(cx, |input, cx| input.set_value(candidate.address.to_string(), window, cx));
            self.relay_port.update(cx, |input, cx| input.set_value(candidate.port.to_string(), window, cx));
            self.mount_port.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.source = source;
        let panel = cx.entity();
        self.dialog = Some(window.open_dialog(cx, move |dialog, window, cx| {
            let panel = panel.clone();
            let height = (window.viewport_size().height - px(80.)).clamp(px(0.), px(560.));
            workbench_dialog(dialog, px(760.), WorkspaceTheme::read(cx))
                .h(height)
                .title("离线网关向导")
                .keyboard(false)
                .close_button(false)
                .content(move |content, _, _| {
                    content
                        .px_0()
                        .min_h_0()
                        .overflow_hidden()
                        .child(panel.clone())
                })
        }));
        cx.notify();
    }

    fn clear_secrets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Replace the entities as well as their contents, so undo history and
        // native input/accessibility handles cannot restore the old value.
        for input in [&self.password, &self.repeat, &self.relay_secret] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.password = secret_input("输入口令", window, cx);
        self.repeat = secret_input("再次输入口令", window, cx);
        self.relay_secret = secret_input("已有 relay 的口令", window, cx);
    }

    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_secrets(window, cx);
        self.review = None;
        self.saved = Saved::default();
        self.notice = None;
        self.can_start = false;
        self.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn select(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == mode || self.busy || self.confirming || self.review.is_some() {
            return;
        }
        if self.deployment.is_some() {
            return self.confirm_discard(
                UNEXPORTED_DEPLOYMENT,
                window,
                cx,
                move |panel, window, cx| {
                    panel.select(mode, window, cx);
                },
            );
        }
        self.reset(window, cx);
        self.path
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.mode = mode;
    }

    fn select_relay(&mut self, secret: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.use_relay_secret != secret
            && !self.busy
            && !self.confirming
            && self.review.is_none()
        {
            if self.deployment.is_some() {
                return self.confirm_discard(
                    UNEXPORTED_DEPLOYMENT,
                    window,
                    cx,
                    move |panel, window, cx| {
                        panel.select_relay(secret, window, cx);
                    },
                );
            }
            self.use_relay_secret = secret;
            self.clear_secrets(window, cx);
            self.notice = None;
            cx.notify();
        }
    }

    fn choose_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.confirming || self.review.is_some() {
            return;
        }
        let selection: Pin<Box<dyn Future<Output = _>>> = if self.mode == Mode::Import {
            let open = cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("选择跳板机加密包".into()),
            });
            Box::pin(async move {
                open.await
                    .map(|answer| answer.map(|paths| paths.and_then(|mut paths| paths.pop())))
            })
        } else {
            Box::pin(cx.prompt_for_new_path(&self.root, Some("gateway-bundle.json")))
        };
        self.confirming = true;
        self.notice = None;
        cx.spawn_in(window, async move |panel, cx| {
            let result = selection.await;
            let _ = panel.update_in(cx, |panel, window, cx| {
                panel.confirming = false;
                match result {
                    Ok(Ok(Some(path))) => match path.to_str() {
                        Some(path) => panel
                            .path
                            .update(cx, |input, cx| input.set_value(path.to_owned(), window, cx)),
                        None => panel.error("文件路径无法无损显示，请更换目录。".into(), cx),
                    },
                    Ok(Ok(None)) => {}
                    _ => panel.error("无法打开文件选择窗口，可直接填写完整路径。".into(), cx),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn copy_deployment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.host.read(cx).value();
        let port = self.relay_port.read(cx).value();
        if let Some(draft) = &self.deployment {
            if !draft.matches(&host, &port) {
                return self.confirm_discard(
                    "relay 地址或控制端口已变更。重新生成会清除上一次部署的挂载密钥，原命令将无法配合新包使用。",
                    window, cx, |panel, window, cx| panel.copy_deployment(window, cx),
                );
            }
        } else {
            let draft = match Deployment::new(&host, &port, &self.mount_port.read(cx).value()) {
                Ok(draft) => draft,
                Err(error) => return self.error(error, cx),
            };
            self.deployment = Some(Arc::new(draft));
            self.relay_key
                .update(cx, |key, cx| key.set_value("", window, cx));
        }
        if let Some(draft) = &self.deployment {
            cx.write_to_clipboard(ClipboardItem::new_string(draft.command()));
            self.notice = Some((
                "已复制 Docker 命令。在 VPS 执行后，读取并粘贴主机公钥。请保持向导打开。".into(),
                false,
            ));
            cx.notify();
        }
    }

    fn copy_start(&mut self, cx: &mut Context<Self>) {
        match crate::gateway_cli::start_command(&self.root.join(PROFILE_DIRECTORY)) {
            Ok(command) => {
                cx.write_to_clipboard(ClipboardItem::new_string(command));
                self.notice = Some((
                    "已复制。请用当前 Windows 账号在 PowerShell 核对并运行，再查看本机状态。"
                        .into(),
                    false,
                ));
                cx.notify();
            }
            Err(error) => self.error(error, cx),
        }
    }

    fn close_or_edit(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.confirming {
            return;
        }
        let incomplete_export = self.saved.main
            && matches!(self.review.as_deref(),
            Some(Review::Export(export)) if !self.saved.asset || (export.public_output.is_some() && !self.saved.public_key));
        let reason = if incomplete_export {
            "已导出的加密包不含运维端私钥。结束后会清除尚未保存的密钥，可能需要重新生成加密包。"
        } else if close && self.deployment.is_some() && !self.saved.main {
            UNEXPORTED_DEPLOYMENT
        } else {
            return self.finish(close, window, cx);
        };
        self.confirm_discard(reason, window, cx, move |panel, window, cx| {
            panel.finish(close, window, cx)
        });
    }

    fn confirm_discard(
        &mut self,
        reason: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        proceed: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.confirming = true;
        let prompt = window.prompt(
            PromptLevel::Warning,
            "结束本次网关配置？",
            Some(reason),
            &[
                PromptButton::Cancel("继续配置".into()),
                PromptButton::Other("结束本次配置".into()),
            ],
            cx,
        );
        cx.spawn_in(window, async move |panel, cx| {
            let accepted = prompt.await.ok() == Some(1);
            let _ = panel.update_in(cx, |panel, window, cx| {
                panel.confirming = false;
                if accepted {
                    panel.clear_deployment(window, cx);
                    proceed(panel, window, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn clear_deployment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.deployment = None;
        self.relay_key
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    fn finish(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        if close || self.saved.main {
            self.clear_deployment(window, cx);
        }
        self.reset(window, cx);
        if close && let Some(dialog) = self.dialog.take() {
            if self.source.take().is_some() {
                self.host.update(cx, |input, cx| input.set_value("", window, cx));
                self.relay_port.update(cx, |input, cx| input.set_value(service::DEFAULT_RELAY_PORT, window, cx));
                self.mount_port.update(cx, |input, cx| input.set_value(service::DEFAULT_MOUNT_PORT, window, cx));
            }
            self.operator_host.update(cx, |input, cx| input.set_value("", window, cx));
            self.select_for_editor = false;
            window.close_dialog_by_id(dialog, cx);
        }
    }

    fn prepare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.confirming || self.review.is_some() {
            return;
        }
        let mode = self.mode;
        let operator_host = if self.separate_operator_host {
            self.operator_host.read(cx).value().trim().to_owned()
        } else {
            String::new()
        };
        let path = PathBuf::from(self.path.read(cx).value().trim());
        let setup = if mode == Mode::Import {
            None
        } else {
            match Setup::parse(
                &self.host.read(cx).value(),
                &self.relay_port.read(cx).value(),
                &self.mount_port.read(cx).value(),
                &self.targets.read(cx).value(),
            ) {
                Ok(setup) => Some(setup),
                Err(error) => return self.error(error, cx),
            }
        };
        if mode != Mode::Secret && path.as_os_str().is_empty() {
            return self.error(
                if mode == Mode::Import {
                    "请选择收到的加密包。"
                } else {
                    "请选择加密包保存位置。"
                }
                .into(),
                cx,
            );
        }
        let password = Zeroizing::new(self.password.read(cx).value().to_string());
        let repeat = Zeroizing::new(self.repeat.read(cx).value().to_string());
        if mode == Mode::Import {
            if !(1..=256).contains(&password.len()) {
                return self.error("请输入加密包口令，最多 256 字节。".into(), cx);
            }
        } else {
            let label = if mode == Mode::Secret {
                "relay 口令"
            } else {
                "加密包口令"
            };
            if let Err(error) = service::validate_new_password(&password, label) {
                return self.error(error, cx);
            }
        }
        if self.mode != Mode::Import && password.as_str() != repeat.as_str() {
            return self.error("两次输入的口令不一致。".into(), cx);
        }
        let relay_secret = Zeroizing::new(self.relay_secret.read(cx).value().to_string());
        let use_secret = self.use_relay_secret;
        let deployment = self.deployment.clone();
        let relay_key = Zeroizing::new(self.relay_key.read(cx).value().to_string());
        self.perform(
            move || {
                let mut review = match (mode, setup) {
                (Mode::Export, Some(setup)) if use_secret => {
                    Export::from_secret(setup, relay_secret, path, &password).map(Review::Export)
                }
                (Mode::Export, Some(setup)) => {
                    Export::prepare(setup, &relay_key, path, &password, deployment.as_deref())
                        .map(Review::Export)
                }
                (Mode::Secret, Some(setup)) => Secret::prepare(setup, password).map(Review::Secret),
                (Mode::Import, _) => Import::prepare(&path, &password).map(Review::Import),
                _ => Err("缺少网关预检参数。".into()),
                }?;
                review.set_operator_host(&operator_host)?;
                Ok(review)
            },
            |panel, review, window, cx| {
                panel.clear_secrets(window, cx);
                panel.can_start = false;
                panel.scroll.set_offset(point(px(0.), px(0.)));
                panel.review = Some(Arc::new(review));
            },
            window,
            cx,
        );
    }

    fn save(&mut self, action: Save, window: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = self.review.clone() else {
            return;
        };
        let reuse_matching = self.use_relay_secret && matches!(review.as_ref(), Review::Export(_));
        let root = self.root.clone();
        self.perform(
            move || match action {
                Save::Main => match review.as_ref() {
                    Review::Export(export) => {
                        export.write_bundle().map(|()| ("已保存加密网关引导包。", None))
                    }
                    Review::Secret(secret) => secret
                        .commit(&root)
                        .map(|()| ("已保存网关口令配置并完成离线校验。", None)),
                    Review::Import(import) => import
                        .commit(&root)
                        .map(|()| ("已导入独立运行配置并完成离线校验。", None)),
                },
                Save::PublicKey => match review.as_ref() {
                    Review::Export(export) => {
                        export.write_public_key().map(|()| ("已保存挂载公钥文件。", None))
                    }
                    _ => Err("当前没有待保存的挂载公钥。".into()),
                },
                Save::Trust => review
                    .jump()
                    .ok_or("当前没有待保存的网关身份。")?
                    .remember(&root)
                    .map(|()| ("已保存本机网关指纹。", None)),
                Save::Asset => review
                    .jump()
                    .ok_or("当前没有待保存的跳板资产。")?
                    .save_asset(&root, reuse_matching)
                    .map(|(result, id)| (match result {
                        service::AssetResult::Created => {
                            "已保存跳板资产。请在目标资产中明确指定该跳板。"
                        }
                        service::AssetResult::Reused => {
                            "已核对并沿用原跳板资产，未改动本机资产和凭据。"
                        }
                    }, Some(id))),
                Save::Forget => review
                    .jump()
                    .ok_or("当前没有可核对的网关身份。")?
                    .forget(&root)
                    .map(|removed| {
                        (if removed {
                            "已撤销所审阅的网关信任。"
                        } else {
                            "未找到该网关信任记录。"
                        }, None)
                    }),
            },
            move |panel, (message, asset_id), _, cx| {
                match action {
                    Save::Main => {
                        panel.saved.main = true;
                        panel.can_start = panel.mode != Mode::Export;
                    }
                    Save::PublicKey => panel.saved.public_key = true,
                    Save::Trust => panel.saved.trust = true,
                    Save::Asset => {
                        panel.saved.asset = true;
                        if let Some(id) = asset_id {
                            let source = panel.source.clone().filter(|candidate| {
                                panel.separate_operator_host && panel.operator_host.read(cx).value().trim() == candidate.address.to_string()
                                    && panel.relay_port.read(cx).value().trim() == candidate.port.to_string()
                            });
                            cx.emit(GatewayPanelEvent::AssetSaved { id, select_for_editor: panel.select_for_editor, source });
                        }
                    }
                    Save::Forget => panel.saved.trust = false,
                }
                panel.notice = Some((message.into(), false));
            },
            window,
            cx,
        );
    }

    fn confirm_forget(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.confirming || !self.saved.trust {
            return;
        }
        self.confirming = true;
        let prompt = window.prompt(
            PromptLevel::Warning,
            "撤销本机网关信任？",
            Some("只撤销当前已审阅的指纹。后续跳板连接会要求重新核对本机信任。"),
            &[
                PromptButton::Cancel("取消".into()),
                PromptButton::Other("撤销信任".into()),
            ],
            cx,
        );
        cx.spawn_in(window, async move |panel, cx| {
            let accepted = prompt.await.ok() == Some(1);
            let _ = panel.update_in(cx, |panel, window, cx| {
                panel.confirming = false;
                if accepted {
                    panel.save(Save::Forget, window, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn read_status(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.confirming {
            return;
        }
        self.can_start = false;
        self.scroll.set_offset(point(px(0.), px(0.)));
        let profile = self.root.join(PROFILE_DIRECTORY);
        self.perform(
            move || status(&profile),
            |panel, result, _, _| {
                panel.can_start =
                    panel.mode != Mode::Export && (panel.review.is_none() || panel.saved.main);
                panel.notice = Some((result.into(), false));
            },
            window,
            cx,
        );
    }

    fn error(&mut self, error: String, cx: &mut Context<Self>) {
        self.notice = Some((error, true));
        cx.notify();
    }

    fn perform<T: Send + 'static>(
        &mut self,
        operation: impl FnOnce() -> Result<T, String> + Send + 'static,
        completed: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.confirming {
            return;
        }
        self.busy = true;
        self.notice = None;
        let task = self.runtime.spawn_blocking(operation);
        cx.spawn_in(window, async move |panel, cx| {
            let result = task
                .await
                .unwrap_or_else(|_| Err("离线网关任务中断，请刷新并核对本机文件。".into()));
            let _ = panel.update_in(cx, |panel, window, cx| {
                panel.busy = false;
                match result {
                    Ok(value) => completed(panel, value, window, cx),
                    Err(error) => panel.error(error, cx),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

const UNEXPORTED_DEPLOYMENT: &str =
    "尚未导出加密包。结束配置会清除本次挂载私钥。如果已经执行部署命令，请继续完成导出。";

fn secret_input(
    placeholder: &'static str,
    window: &mut Window,
    cx: &mut Context<GatewayPanel>,
) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(window, cx)
            .masked(true)
            .placeholder(placeholder)
    })
}
