//! Offline setup only. Opening this panel never connects to a relay or starts a gateway.
mod service;
mod surface;

use std::{path::PathBuf, sync::Arc};

use gpui_kit::component::{WindowExt, dialog::DialogId, input::InputState};
use gpui_kit::{
    AppContext, Context, Entity, EventEmitter, ParentElement, PromptButton, PromptLevel,
    ScrollHandle, Styled, Window, point, px,
};
use tokio::runtime::Handle;
use zeroize::Zeroizing;

use crate::{dialog_style::workbench_dialog, gateway_cli::profile::status, theme::WorkspaceTheme};

pub use service::verify_jump_target;

use service::{Export, Import, JumpDraft, Overview, PROFILE_DIRECTORY, Secret, Setup};

pub enum GatewayPanelEvent {
    AssetsChanged,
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
    relay_port: Entity<InputState>,
    mount_port: Entity<InputState>,
    targets: Entity<InputState>,
    relay_key: Entity<InputState>,
    path: Entity<InputState>,
    password: Entity<InputState>,
    repeat: Entity<InputState>,
    review: Option<Arc<Review>>,
    saved: Saved,
    notice: Option<(String, bool)>,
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
        let targets = input("192.0.2.10:22, 192.0.2.16/28:22");
        let relay_key = input("OpenSSH 公钥单行文本");
        let path = input("本机盘符下的绝对路径");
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
            relay_port,
            mount_port,
            targets,
            relay_key,
            path,
            password,
            repeat,
            review: None,
            saved: Saved::default(),
            notice: None,
            busy: false,
            confirming: false,
        }
    }

    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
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
        for input in [&self.password, &self.repeat] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.password = secret_input("输入口令", window, cx);
        self.repeat = secret_input("再次输入口令", window, cx);
    }

    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_secrets(window, cx);
        self.review = None;
        self.saved = Saved::default();
        self.notice = None;
        self.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn select(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == mode || self.busy || self.confirming || self.review.is_some() {
            return;
        }
        self.reset(window, cx);
        self.path
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.mode = mode;
    }

    fn close_or_edit(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.confirming {
            return;
        }
        let incomplete_export = self.mode == Mode::Export
            && self.saved.main
            && (!self.saved.asset || !self.saved.public_key);
        if !incomplete_export {
            return self.finish(close, window, cx);
        }
        self.confirming = true;
        let prompt = window.prompt(
            PromptLevel::Warning,
            "结束本次网关配置？",
            Some("已导出的引导包不含客户端私钥。结束后会清除尚未保存的密钥，可能需要重新生成引导包。"),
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
                    panel.finish(close, window, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn finish(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.reset(window, cx);
        if close && let Some(dialog) = self.dialog.take() {
            window.close_dialog_by_id(dialog, cx);
        }
    }

    fn prepare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.confirming || self.review.is_some() {
            return;
        }
        self.scroll.set_offset(point(px(0.), px(0.)));
        let password = Zeroizing::new(self.password.read(cx).value().to_string());
        let repeat = Zeroizing::new(self.repeat.read(cx).value().to_string());
        self.clear_secrets(window, cx);
        let min = if self.mode == Mode::Import { 1 } else { 16 };
        if !(min..=256).contains(&password.len())
            || (self.mode != Mode::Import
                && (password.trim() != password.as_str() || password.chars().any(char::is_control)))
        {
            return self.error(
                if self.mode == Mode::Import {
                    "请输入引导包口令，最多 256 字节。"
                } else {
                    "请使用至少 16 字节的强随机口令，首尾不能含空格。"
                }
                .into(),
                cx,
            );
        }
        if self.mode != Mode::Import && password.as_str() != repeat.as_str() {
            return self.error("两次输入的口令不一致。".into(), cx);
        }
        let path = PathBuf::from(self.path.read(cx).value().trim());
        let mode = self.mode;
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
        let relay_key = Zeroizing::new(self.relay_key.read(cx).value().to_string());
        self.perform(
            move || match (mode, setup) {
                (Mode::Export, Some(setup)) => {
                    Export::prepare(setup, &relay_key, path, &password).map(Review::Export)
                }
                (Mode::Secret, Some(setup)) => Secret::prepare(setup, password).map(Review::Secret),
                (Mode::Import, _) => Import::prepare(&path, &password).map(Review::Import),
                _ => Err("缺少网关预检参数。".into()),
            },
            |panel, review, _| panel.review = Some(Arc::new(review)),
            window,
            cx,
        );
    }

    fn save(&mut self, action: Save, window: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = self.review.clone() else {
            return;
        };
        let root = self.root.clone();
        self.perform(
            move || match action {
                Save::Main => match review.as_ref() {
                    Review::Export(export) => {
                        export.write_bundle().map(|()| "已保存加密网关引导包。")
                    }
                    Review::Secret(secret) => secret
                        .commit(&root)
                        .map(|()| "已保存网关口令配置并完成离线校验。"),
                    Review::Import(import) => import
                        .commit(&root)
                        .map(|()| "已导入独立运行配置并完成离线校验。"),
                },
                Save::PublicKey => match review.as_ref() {
                    Review::Export(export) => {
                        export.write_public_key().map(|()| "已保存挂载公钥文件。")
                    }
                    _ => Err("当前没有待保存的挂载公钥。".into()),
                },
                Save::Trust => review
                    .jump()
                    .ok_or("当前没有待保存的网关身份。")?
                    .remember(&root)
                    .map(|()| "已保存本机网关指纹。"),
                Save::Asset => review
                    .jump()
                    .ok_or("当前没有待保存的跳板资产。")?
                    .save_asset(&root)
                    .map(|()| "已保存跳板资产。请在目标资产中明确指定该跳板。"),
                Save::Forget => review
                    .jump()
                    .ok_or("当前没有可核对的网关身份。")?
                    .forget(&root)
                    .map(|removed| {
                        if removed {
                            "已撤销所审阅的网关信任。"
                        } else {
                            "未找到该网关信任记录。"
                        }
                    }),
            },
            move |panel, message, cx| {
                match action {
                    Save::Main => panel.saved.main = true,
                    Save::PublicKey => panel.saved.public_key = true,
                    Save::Trust => panel.saved.trust = true,
                    Save::Asset => {
                        panel.saved.asset = true;
                        cx.emit(GatewayPanelEvent::AssetsChanged);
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
        self.scroll.set_offset(point(px(0.), px(0.)));
        let profile = self.root.join(PROFILE_DIRECTORY);
        self.perform(
            move || status(&profile),
            |panel, result, _| panel.notice = Some((result.into(), false)),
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
        completed: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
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
            let _ = panel.update_in(cx, |panel, _, cx| {
                panel.busy = false;
                match result {
                    Ok(value) => completed(panel, value, cx),
                    Err(error) => panel.error(error, cx),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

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
