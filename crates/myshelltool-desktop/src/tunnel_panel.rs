use std::{rc::Rc, time::Duration};

use crate::tunnel_config::{TunnelBinding, TunnelKind, TunnelTemplate, TunnelTemplateStore};
use gpui_kit::component::{
    Sizable, WindowExt,
    button::ButtonVariants,
    dialog::DialogId,
    input::{Input, InputState},
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, StatefulInteractiveElement, Styled, Task, Window, div, px,
};
use tokio::runtime::Handle;

use crate::{
    dialog_style::workbench_dialog,
    theme::{ButtonCursorExt, MONO_FONT, WorkspaceTheme, pointer_button},
    transport::{
        LocalForwardOptions, RemoteForwardConfig, RemoteForwardOptions, TunnelClient, TunnelHandle,
        TunnelState,
    },
};

type RemoteConfigProvider = Rc<dyn Fn() -> Result<RemoteForwardConfig, String>>;

#[derive(Clone, Copy, Eq, PartialEq)]
enum ForwardMode {
    Local,
    Remote,
    Socks5,
}

impl ForwardMode {
    fn label(self) -> &'static str {
        match self {
            Self::Local => "本机转发",
            Self::Remote => "远程转发",
            Self::Socks5 => "动态 SOCKS5",
        }
    }
}

struct TunnelRow {
    id: usize,
    destination: String,
    handle: TunnelHandle,
    last_state: TunnelState,
    mode: ForwardMode,
}

pub struct TunnelPanel {
    dialog: Option<DialogId>,
    runtime: Handle,
    client: TunnelClient,
    mode: ForwardMode,
    remote_provider: Option<RemoteConfigProvider>,
    bind_port: Entity<InputState>,
    destination_host: Entity<InputState>,
    destination_port: Entity<InputState>,
    name: Entity<InputState>,
    rows: Vec<TunnelRow>,
    next_id: usize,
    error: Option<String>,
    pending: Option<Task<()>>,
    template_store: Option<TunnelTemplateStore>,
    template_asset_id: Option<String>,
    template_binding: Option<TunnelBinding>,
    templates: Vec<TunnelTemplate>,
    auto_start_on_create: bool,
    selected_template_id: Option<String>,
    _tick: Task<()>,
}

impl TunnelPanel {
    #[cfg(feature = "mcp")]
    pub fn mcp_tunnels(&self) -> Vec<crate::mcp_panel::McpTunnel> {
        self.rows
            .iter()
            .map(|row| {
                let bind = row.handle.bound_address();
                let state = row.handle.state();
                crate::mcp_panel::McpTunnel {
                    id: row.id,
                    kind: match row.mode {
                        ForwardMode::Local => "local",
                        ForwardMode::Remote => "remote",
                        ForwardMode::Socks5 => "dynamic",
                    },
                    bind_addr: *bind.ip(),
                    local_port: bind.port(),
                    active: state == TunnelState::Listening,
                    error: matches!(state, TunnelState::Failed(_))
                        .then_some("该隧道已失败，请在本机面板核对。"),
                }
            })
            .collect()
    }
    pub fn new(
        runtime: Handle,
        client: TunnelClient,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Only the session owns the panel and its forwarding handles. Losing the
        // session must also dismiss its dialog without closing another overlay.
        cx.on_release_in(window, |panel, window, cx| {
            if let Some(id) = panel.dialog.take() {
                window.close_dialog_by_id(id, cx);
            }
        })
        .detach();
        Self {
            dialog: None,
            runtime,
            client,
            mode: ForwardMode::Local,
            remote_provider: None,
            bind_port: cx.new(|cx| InputState::new(window, cx).default_value("0")),
            destination_host: cx.new(|cx| InputState::new(window, cx).placeholder("主机名或 IP")),
            destination_port: cx.new(|cx| InputState::new(window, cx).placeholder("端口")),
            name: cx.new(|cx| InputState::new(window, cx).placeholder("隧道名称")),
            rows: Vec::new(),
            next_id: 0,
            error: None,
            pending: None,
            template_store: None,
            template_asset_id: None,
            template_binding: None,
            templates: Vec::new(),
            auto_start_on_create: false,
            selected_template_id: None,
            _tick: cx.spawn_in(window, async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(600))
                        .await;
                    if this.update(cx, |this, cx| this.refresh(cx)).is_err() {
                        break;
                    }
                }
            }),
        }
    }

    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() || window.has_active_dialog(cx) {
            return;
        }
        let panel = cx.weak_entity();
        self.dialog = Some(window.open_dialog(cx, move |dialog, window, cx| {
            let owner = panel.clone();
            let content = panel.clone();
            let size = window.viewport_size();
            workbench_dialog(
                dialog,
                (size.width - px(64.)).min(px(580.)),
                WorkspaceTheme::read(cx),
            )
            .h((size.height - px(80.)).min(px(540.)))
            .title("SSH 隧道")
            .on_close(move |_, _, cx| {
                let _ = owner.update(cx, |panel, _| panel.dialog = None);
            })
            .content(move |body, _, _| {
                body.px_0()
                    .min_h_0()
                    .overflow_hidden()
                    .children(content.upgrade())
            })
        }));
    }

    pub fn set_remote_config(&mut self, provider: Option<RemoteConfigProvider>) {
        self.remote_provider = provider;
        if self.remote_provider.is_none() && self.mode == ForwardMode::Remote {
            self.mode = ForwardMode::Local;
        }
    }

    pub fn set_template_context(
        &mut self,
        store: TunnelTemplateStore,
        asset_id: Option<String>,
        binding: Option<TunnelBinding>,
        templates: Result<Vec<TunnelTemplate>, String>,
    ) {
        self.template_store = Some(store);
        self.template_asset_id = asset_id;
        self.template_binding = binding;
        match templates {
            Ok(templates) => self.templates = templates,
            Err(error) => {
                self.templates.clear();
                self.error = Some(error);
            }
        }
    }

    fn template_from_form(&self, cx: &Context<Self>) -> Result<TunnelTemplate, String> {
        let asset_id = self
            .template_asset_id
            .clone()
            .ok_or("隧道模板需要绑定已保存的连接资产。")?;
        let name = self.name.read(cx).value().trim().to_owned();
        let target_host = match self.mode {
            ForwardMode::Socks5 => String::new(),
            ForwardMode::Remote => "127.0.0.1".to_owned(),
            ForwardMode::Local => self.destination_host.read(cx).value().trim().to_owned(),
        };
        let target_port = if self.mode == ForwardMode::Socks5 {
            0
        } else {
            self.destination_port
                .read(cx)
                .value()
                .trim()
                .parse::<u16>()
                .map_err(|_| "请输入有效的目标端口。")?
        };
        let listen_port = self
            .bind_port
            .read(cx)
            .value()
            .trim()
            .parse::<u16>()
            .map_err(|_| "请输入有效的监听端口。")?;
        let template = TunnelTemplate {
            id: self
                .selected_template_id
                .clone()
                .unwrap_or_else(|| format!("tun-{:032x}", rand::random::<u128>())),
            name,
            kind: match self.mode {
                ForwardMode::Local => TunnelKind::Local,
                ForwardMode::Remote => TunnelKind::Remote,
                ForwardMode::Socks5 => TunnelKind::Dynamic,
            },
            asset_id,
            target_host,
            target_port,
            listen_port,
            auto_start: self.auto_start_on_create,
        };
        template.validate()?;
        Ok(template)
    }

    fn save_template(&mut self, cx: &mut Context<Self>) {
        let template = match self.template_from_form(cx) {
            Ok(template) => template,
            Err(error) => {
                self.error = Some(error);
                cx.notify();
                return;
            }
        };
        let Some(store) = self.template_store.as_ref() else {
            self.error = Some("当前会话未绑定可保存的连接资产。".into());
            cx.notify();
            return;
        };
        let Some(binding) = self.template_binding.as_ref() else {
            self.error = Some("无法核对隧道模板所属连接资产。".into());
            cx.notify();
            return;
        };
        if let Err(error) = store.verify_binding(binding) {
            self.error = Some(error);
            cx.notify();
            return;
        }
        match store.save(template.clone()) {
            Ok(()) => {
                self.selected_template_id = Some(template.id.clone());
                match store.for_asset(&template.asset_id) {
                    Ok(templates) => {
                        self.templates = templates;
                        self.error = None;
                    }
                    Err(error) => self.error = Some(error),
                }
            }
            Err(error) => self.error = Some(error),
        }
        cx.notify();
    }

    fn persist_selected_start_preference(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let Some(id) = self.selected_template_id.as_deref() else {
            return Ok(());
        };
        let Some(asset_id) = self.template_asset_id.as_deref() else {
            return Err("当前会话未绑定可保存的连接资产。".into());
        };
        let store = self
            .template_store
            .as_ref()
            .ok_or("当前 profile 未启用隧道模板保存。")?;
        let binding = self
            .template_binding
            .as_ref()
            .ok_or("无法核对隧道模板所属连接资产。")?;
        store.verify_binding(binding)?;
        store.set_auto_start(asset_id, id, self.auto_start_on_create)?;
        self.templates = store.for_asset(asset_id)?;
        cx.notify();
        Ok(())
    }

    fn select_template(
        &mut self,
        template: &TunnelTemplate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_template_id = Some(template.id.clone());
        self.mode = match template.kind {
            TunnelKind::Local => ForwardMode::Local,
            TunnelKind::Remote => ForwardMode::Remote,
            TunnelKind::Dynamic => ForwardMode::Socks5,
        };
        self.name.update(cx, |input, cx| {
            input.set_value(template.name.clone(), window, cx)
        });
        self.bind_port.update(cx, |input, cx| {
            input.set_value(template.listen_port.to_string(), window, cx)
        });
        self.destination_host.update(cx, |input, cx| {
            input.set_value(template.target_host.clone(), window, cx)
        });
        self.destination_port.update(cx, |input, cx| {
            input.set_value(template.target_port.to_string(), window, cx)
        });
        self.auto_start_on_create = template.auto_start;
        self.error = None;
        cx.notify();
    }

    fn toggle_template_auto_start(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(asset_id) = self.template_asset_id.as_deref() else {
            return;
        };
        let Some(store) = self.template_store.as_ref() else {
            return;
        };
        let Some(binding) = self.template_binding.as_ref() else {
            self.error = Some("无法核对隧道模板所属连接资产。".into());
            cx.notify();
            return;
        };
        if let Err(error) = store.verify_binding(binding) {
            self.error = Some(error);
            cx.notify();
            return;
        }
        let enabled = self
            .templates
            .iter()
            .find(|template| template.id == id)
            .is_some_and(|template| !template.auto_start);
        match store.set_auto_start(asset_id, id, enabled) {
            Ok(()) => match store.for_asset(asset_id) {
                Ok(templates) => {
                    self.templates = templates;
                    if self.selected_template_id.as_deref() == Some(id) {
                        self.auto_start_on_create = enabled;
                    }
                    self.error = None;
                }
                Err(error) => self.error = Some(error),
            },
            Err(error) => self.error = Some(error),
        }
        cx.notify();
    }

    fn remove_template(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(asset_id) = self.template_asset_id.as_deref() else {
            return;
        };
        let Some(store) = self.template_store.as_ref() else {
            return;
        };
        match store.remove(asset_id, id) {
            Ok(()) => match store.for_asset(asset_id) {
                Ok(templates) => {
                    self.templates = templates;
                    if self.selected_template_id.as_deref() == Some(id) {
                        self.selected_template_id = None;
                        self.auto_start_on_create = false;
                    }
                    self.error = None;
                }
                Err(error) => self.error = Some(error),
            },
            Err(error) => self.error = Some(error),
        }
        cx.notify();
    }

    pub fn can_detach_for_handoff(&self) -> bool {
        self.pending.is_none()
            && self
                .rows
                .iter()
                .all(|row| row.handle.state() != TunnelState::Listening)
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending.is_some() {
            return;
        }
        if let Some(template_id) = self.selected_template_id.as_deref() {
            let Some(store) = self.template_store.as_ref() else {
                self.error = Some("当前 profile 未启用隧道模板保存。".into());
                cx.notify();
                return;
            };
            let Some(binding) = self.template_binding.as_ref() else {
                self.error = Some("无法核对隧道模板所属连接资产。".into());
                cx.notify();
                return;
            };
            if let Err(error) = store.verify_binding(binding) {
                self.error = Some(error);
                cx.notify();
                return;
            }
            if !self
                .templates
                .iter()
                .any(|template| template.id == template_id && template.asset_id == binding.asset_id)
            {
                self.error = Some("隧道模板与当前资产不匹配。".into());
                cx.notify();
                return;
            }
        }
        if self.auto_start_on_create && self.selected_template_id.is_none() {
            self.save_template(cx);
            if self.error.is_some() {
                return;
            }
        }
        if let Some(id) = self.selected_template_id.as_deref() {
            let current = match self.template_from_form(cx) {
                Ok(template) => template,
                Err(error) => {
                    self.error = Some(error);
                    cx.notify();
                    return;
                }
            };
            let Some(store) = self.template_store.as_ref() else {
                self.error = Some("当前 profile 未启用隧道模板保存。".into());
                cx.notify();
                return;
            };
            let Some(asset_id) = self.template_asset_id.as_deref() else {
                self.error = Some("当前会话未绑定可保存的连接资产。".into());
                cx.notify();
                return;
            };
            let saved_templates = match store.for_asset(asset_id) {
                Ok(templates) => templates,
                Err(error) => {
                    self.error = Some(error);
                    cx.notify();
                    return;
                }
            };
            if !saved_templates
                .iter()
                .any(|template| template.id == id && template == &current)
            {
                self.error = Some("模板内容已改变或未保存，请先保存模板后再启动。".into());
                cx.notify();
                return;
            }
        }
        if let Err(error) = self.persist_selected_start_preference(cx) {
            self.error = Some(error);
            cx.notify();
            return;
        }
        let destination_host = self.destination_host.read(cx).value().trim().to_owned();
        let listen_port = self.bind_port.read(cx).value().trim().parse::<u16>();
        let destination_port = self.destination_port.read(cx).value().trim().parse::<u16>();
        let Ok(listen_port) = listen_port else {
            self.error = Some("请输入有效端口，监听端口可填 0。".into());
            cx.notify();
            return;
        };
        let mode = self.mode;
        let destination_port = if mode == ForwardMode::Socks5 {
            0
        } else {
            let Some(port) = destination_port.ok().filter(|port| *port > 0) else {
                self.error = Some("请输入有效的目标端口。".into());
                cx.notify();
                return;
            };
            port
        };
        let remote_config = if mode == ForwardMode::Remote {
            let config = self
                .remote_provider
                .as_ref()
                .ok_or_else(|| "需要已保存信任和凭据的资产。".to_owned())
                .and_then(|provider| provider());
            match config {
                Ok(config) => Some(config),
                Err(error) => {
                    self.error = Some(error);
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };
        if self.rows.len() >= 64 {
            self.error = Some("请先移除已停止的转发记录。".into());
            cx.notify();
            return;
        }
        let destination = match mode {
            ForwardMode::Socks5 => "SOCKS5 TCP CONNECT".to_owned(),
            ForwardMode::Remote => format!("本机 127.0.0.1:{destination_port}"),
            ForwardMode::Local if destination_host.contains(':') => {
                format!("[{destination_host}]:{destination_port}")
            }
            ForwardMode::Local => format!("{destination_host}:{destination_port}"),
        };
        let options = LocalForwardOptions {
            listen_port,
            destination_host,
            destination_port,
        };
        let client = self.client.clone();
        let work = self.runtime.spawn(async move {
            if let Some(config) = remote_config {
                client
                    .remote_forward(
                        config,
                        RemoteForwardOptions {
                            remote_listen_port: listen_port,
                            local_destination_port: destination_port,
                        },
                    )
                    .await
            } else if mode == ForwardMode::Socks5 {
                client.dynamic_forward(listen_port).await
            } else {
                client.local_forward(options).await
            }
        });
        self.error = None;
        self.pending = Some(cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.pending = None;
                match result {
                    Ok(Ok(handle)) => {
                        this.rows.push(TunnelRow {
                            id: this.next_id,
                            destination,
                            mode,
                            last_state: handle.state(),
                            handle,
                        });
                        this.next_id += 1;
                    }
                    Ok(Err(error)) => this.error = Some(error.to_string()),
                    Err(_) => this.error = Some("转发任务未完成。".into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        for row in &mut self.rows {
            let state = row.handle.state();
            if state != row.last_state {
                row.last_state = state;
                changed = true;
            }
        }
        if changed {
            cx.notify();
        }
    }
}

impl Render for TunnelPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        div()
            .id("ssh-tunnel-panel")
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .overflow_y_scroll()
            .bg(theme.panel)
            .text_size(px(13.))
            .text_color(theme.text)
            .child(
                div()
                    .text_color(theme.muted)
                    .child("关闭弹窗后转发继续运行，断开会话时停止。"),
            )
            .when(!self.templates.is_empty(), |panel| {
                panel.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child("已保存模板"))
                        .children(self.templates.iter().map(|template| {
                            let id = template.id.clone();
                            let toggle_id = id.clone();
                            let remove_id = id.clone();
                            let selected = self.selected_template_id.as_deref() == Some(&id);
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_1()
                                .child({
                                    let button = pointer_button(format!("tunnel-template-{id}"))
                                        .small()
                                        .label(match template.kind {
                                            TunnelKind::Dynamic => format!(
                                                "{} · SOCKS5 :{}",
                                                template.name, template.listen_port
                                            ),
                                            _ => format!(
                                                "{} · {}:{}",
                                                template.name,
                                                template.target_host,
                                                template.target_port
                                            ),
                                        });
                                    let button = if selected {
                                        button.primary()
                                    } else {
                                        button.outline()
                                    };
                                    button.on_click(cx.listener(move |view, _, window, cx| {
                                        if let Some(template) = view
                                            .templates
                                            .iter()
                                            .find(|template| template.id == id)
                                            .cloned()
                                        {
                                            view.select_template(&template, window, cx);
                                        }
                                    }))
                                })
                                .child(
                                    pointer_button(format!("toggle-template-auto-{toggle_id}"))
                                        .small()
                                        .outline()
                                        .label(if template.auto_start {
                                            "创建时启动：开"
                                        } else {
                                            "创建时启动：关"
                                        })
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.toggle_template_auto_start(&toggle_id, cx)
                                        })),
                                )
                                .child(
                                    pointer_button(format!("remove-template-{remove_id}"))
                                        .small()
                                        .outline()
                                        .label("移除")
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.remove_template(&remove_id, cx)
                                        })),
                                )
                        })),
                )
            })
            .child(crate::dialog_style::section_heading("转发设置", theme))
            .when(self.template_store.is_some(), |panel| {
                panel.child(form_field("名称", "tunnel-name", &self.name))
            })
            .child(
                div().flex().flex_wrap().gap_1().children(
                    [ForwardMode::Local, ForwardMode::Remote, ForwardMode::Socks5]
                        .into_iter()
                        .map(|mode| {
                            let button = pointer_button(mode.label()).small().label(mode.label());
                            let button = if self.mode == mode {
                                button.primary()
                            } else {
                                button.outline()
                            };
                            button
                                .disabled_with_cursor(
                                    self.pending.is_some()
                                        || (mode == ForwardMode::Remote
                                            && self.remote_provider.is_none()),
                                )
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.mode = mode;
                                    view.error = None;
                                    cx.notify();
                                }))
                        }),
                ),
            )
            .child(
                gpui_kit::component::label::Label::new(match self.mode {
                    ForwardMode::Local => "本机只监听 127.0.0.1。端口填写 0 时由系统分配。",
                    ForwardMode::Remote => "远端只监听 127.0.0.1。端口填写 0 时由远端系统分配。",
                    ForwardMode::Socks5 => {
                        "本机回环 SOCKS5，仅支持 TCP CONNECT。端口填写 0 时由系统分配。"
                    }
                })
                .id("tunnel-mode-hint")
                .text_sm()
                .text_color(theme.muted),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(
                        form_field(
                            if self.mode == ForwardMode::Remote {
                                "远端监听端口"
                            } else {
                                "本机监听端口"
                            },
                            "tunnel-listen",
                            &self.bind_port,
                        )
                        .flex_1()
                        .min_w(px(112.)),
                    )
                    .when(self.mode == ForwardMode::Local, |row| {
                        row.child(
                            form_field(
                                "转发目标主机",
                                "tunnel-target-host",
                                &self.destination_host,
                            )
                            .flex_1()
                            .min_w(px(156.)),
                        )
                    })
                    .when(self.mode != ForwardMode::Socks5, |row| {
                        row.child(
                            form_field(
                                if self.mode == ForwardMode::Remote {
                                    "本机服务端口"
                                } else {
                                    "转发目标端口"
                                },
                                "tunnel-target-port",
                                &self.destination_port,
                            )
                            .flex_1()
                            .min_w(px(112.)),
                        )
                    }),
            )
            .child(
                pointer_button("start-local-forward")
                    .small()
                    .primary()
                    .label(if self.pending.is_some() {
                        "正在启动…"
                    } else {
                        if self.auto_start_on_create && self.selected_template_id.is_none() {
                            "保存模板并启动"
                        } else {
                            "启动转发"
                        }
                    })
                    .disabled_with_cursor(self.pending.is_some())
                    .on_click(cx.listener(|view, _, window, cx| view.start(window, cx))),
            )
            .when(self.template_store.is_some(), |panel| {
                panel.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            pointer_button("template-auto-start")
                                .small()
                                .outline()
                                .label(if self.auto_start_on_create {
                                    "已勾选：创建时启动"
                                } else {
                                    "未勾选：创建时启动"
                                })
                                .toggled(self.auto_start_on_create)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    if let Some(id) = view.selected_template_id.clone() {
                                        view.toggle_template_auto_start(&id, cx);
                                    } else {
                                        view.auto_start_on_create = !view.auto_start_on_create;
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(
                            pointer_button("save-tunnel-template")
                                .small()
                                .outline()
                                .label(if self.selected_template_id.is_some() {
                                    "保存模板"
                                } else {
                                    "保存为模板"
                                })
                                .on_click(cx.listener(|view, _, _, cx| view.save_template(cx))),
                        ),
                )
            })
            .children(
                self.error
                    .clone()
                    .map(|error| div().text_color(theme.danger).child(error)),
            )
            .children(self.rows.iter().map(|row| {
                let id = row.id;
                let state = match &row.last_state {
                    TunnelState::Listening => "监听中".to_owned(),
                    TunnelState::Stopped => "已停止".to_owned(),
                    TunnelState::Failed(message) => message.clone(),
                };
                let running = row.last_state == TunnelState::Listening;
                div()
                    .border_t_1()
                    .border_color(theme.border)
                    .pt_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_color(theme.muted).child(row.mode.label()))
                    .child(
                        div()
                            .font_family(MONO_FONT)
                            .child(row.handle.bound_address().to_string()),
                    )
                    .child(
                        div()
                            .font_family(MONO_FONT)
                            .text_color(theme.muted)
                            .child(row.destination.clone()),
                    )
                    .child(
                        div()
                            .text_color(if running { theme.success } else { theme.muted })
                            .child(state),
                    )
                    .child(
                        pointer_button(("stop-forward", id))
                            .small()
                            .outline()
                            .label(if running { "停止" } else { "移除" })
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if running {
                                    if let Some(row) = view.rows.iter().find(|row| row.id == id) {
                                        row.handle.stop();
                                    }
                                } else {
                                    view.rows.retain(|row| row.id != id);
                                }
                                view.refresh(cx);
                                cx.notify();
                            })),
                    )
            }))
    }
}

fn form_field(label: &'static str, id: &'static str, input: &Entity<InputState>) -> gpui_kit::Div {
    crate::dialog_style::labeled_field(
        label,
        Input::new(input)
            .small()
            .accessibility_id(id)
            .aria_label(label),
    )
}
