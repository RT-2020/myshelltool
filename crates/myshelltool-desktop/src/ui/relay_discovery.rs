use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    input::{Input, InputState},
    label::Label,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    AnyElement, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Styled, Window, div, px,
};
use myshelltool_desktop::{
    dialog_style::labeled_field,
    gateway_discovery::{self, BrowseResult, Candidate, Interface},
    gateway_panel::{gateway_scope, review_legacy_gateway_scope},
    theme::{ButtonCursorExt, WorkspaceTheme},
};

use super::{
    Target, Workbench,
    controls::{TEXT_BODY, icon, primary, quiet, secondary},
    jump_center::{
        Page, jump_note,
        presentation::{empty, endpoint, label, status, warning},
    },
};
use crate::jump_settings::{EntryIdentity, RelayLink, unique_asset};

#[derive(Default)]
pub(super) struct Discovery {
    interfaces: Vec<Interface>,
    preferred: Option<Interface>,
    active: Option<Arc<AtomicBool>>,
    entries: Vec<Candidate>,
    finished_round: bool,
    unknown_version: bool,
    error: Option<String>,
    link: Option<Candidate>,
}

impl Discovery {
    pub fn stop(&mut self) {
        if let Some(active) = self.active.take() {
            active.store(true, Ordering::Relaxed);
        }
        self.entries.clear();
        self.error = None;
        self.link = None;
        self.finished_round = false;
        self.unknown_version = false;
    }

    fn merge(&mut self, result: BrowseResult, now: Instant) {
        self.finished_round = true;
        self.unknown_version = result.unknown_version;
        self.entries.retain(|entry| {
            entry.expires > now
                && !result
                    .withdrawn
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&entry.instance))
        });
        for current in result
            .candidates
            .into_iter()
            .filter(|candidate| candidate.expires > now)
        {
            if let Some(entry) = self
                .entries
                .iter_mut()
                .find(|entry| same_candidate(entry, &current))
            {
                *entry = current;
            } else if self.entries.len() < 128 {
                self.entries.push(current);
            }
        }
        self.entries.sort_by(|a, b| {
            (&a.instance, a.address, a.port).cmp(&(&b.instance, b.address, b.port))
        });
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.stop();
    }
}

fn same_candidate(a: &Candidate, b: &Candidate) -> bool {
    a.instance.eq_ignore_ascii_case(&b.instance) && a.address == b.address && a.port == b.port
}

impl Workbench {
    pub(super) fn enter_relay_discovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.relay_discovery.stop();
        match gateway_discovery::interfaces() {
            Ok(interfaces) => {
                self.relay_discovery.interfaces = interfaces;
                if self.allow_remote
                    && let Some(interface) = self.relay_discovery.preferred.clone()
                    && self.relay_discovery.interfaces.contains(&interface)
                {
                    self.start_relay_discovery(interface, window, cx);
                }
            }
            Err(error) => {
                self.relay_discovery.interfaces.clear();
                self.relay_discovery.error = Some(error);
            }
        }
    }

    fn start_relay_discovery(
        &mut self,
        interface: Interface,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.allow_remote {
            self.relay_discovery.error = Some("回环测试配置未启用局域网访问。".into());
            cx.notify();
            return;
        }
        self.relay_discovery.stop();
        self.relay_discovery.preferred = Some(interface.clone());
        let stop = Arc::new(AtomicBool::new(false));
        self.relay_discovery.active = Some(stop.clone());
        let (sender, mut events) = tokio::sync::mpsc::channel(2);
        let worker_stop = stop.clone();
        self.runtime.spawn_blocking(move || {
            while !worker_stop.load(Ordering::Relaxed) {
                let result = gateway_discovery::browse(&interface, &worker_stop);
                let failed = result.is_err();
                if worker_stop.load(Ordering::Relaxed)
                    || sender.blocking_send(result).is_err()
                    || failed
                {
                    break;
                }
            }
        });
        cx.spawn_in(window, async move |view, cx| {
            while let Some(result) = events.recv().await {
                let active = view.update_in(cx, |view, _, cx| {
                    if view
                        .relay_discovery
                        .active
                        .as_ref()
                        .is_none_or(|current| !Arc::ptr_eq(current, &stop))
                    {
                        return false;
                    }
                    match result {
                        Ok(result) => view.relay_discovery.merge(result, Instant::now()),
                        Err(error) => {
                            view.relay_discovery.stop();
                            view.relay_discovery.error = Some(error);
                        }
                    }
                    cx.notify();
                    view.relay_discovery.active.is_some()
                });
                if active.ok() != Some(true) {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn link_discovered_relay(
        &mut self,
        id: &str,
        candidate: &Candidate,
    ) -> Result<(), String> {
        let identities = self.identity_store.as_ref().map_err(Clone::clone)?;
        self.asset_book.change_jump_settings(|assets, settings| {
            let asset = unique_asset(&assets.assets, id).ok_or("入口已不存在或有歧义。")?;
            if !super::gateway::is_gateway_asset(asset) {
                return Err("请选择已经核对过的专用网关入口。".into());
            }
            gateway_scope(asset)?;
            let mut target = Target::from_asset(asset);
            target.host = super::jump::normalized_host(&target.host);
            if !identities
                .trusted_hosts()?
                .iter()
                .any(|pin| pin.endpoint == target.endpoint())
            {
                return Err("请先核对本机挂载入口的主机指纹。".into());
            }
            settings.link_relay(RelayLink {
                entry: EntryIdentity::of(asset),
                instance: candidate.instance.clone(),
                address: candidate.address,
                control_port: candidate.port,
            });
            Ok(())
        })
    }

    pub(super) fn relay_discovery_view(
        &self,
        compact: bool,
        theme: WorkspaceTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let discovery = &self.relay_discovery;
        let assets = &self.asset_book.entries().assets;
        let settings = self.asset_book.jump_settings().ok();
        let now = Instant::now();
        let active = discovery.active.is_some();
        let can_browse = self.allow_remote;
        let mut body =
            div().flex().flex_col().gap_3().child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .rounded(px(8.))
                    .bg(theme.panel_alt)
                    .p_3()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(icon(IconName::Monitor, 16., theme.accent))
                                    .child(
                                        Label::new("本机网卡")
                                            .text_size(px(TEXT_BODY))
                                            .font_weight(FontWeight::SEMIBOLD),
                                    )
                                    .child(status(
                                        if active {
                                            "发现中"
                                        } else {
                                            "未开始发现"
                                        },
                                        active,
                                        theme,
                                    )),
                            )
                            .child(
                                quiet("refresh-relay-discovery", theme.text, cx)
                                    .label("刷新网卡")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.enter_relay_discovery(window, cx);
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(div().flex().flex_wrap().gap_2().children(
                        discovery.interfaces.iter().map(|interface| {
                            let interface = interface.clone();
                            let selected =
                                active && discovery.preferred.as_ref() == Some(&interface);
                            secondary(("relay-discovery-interface", interface.index as usize), cx)
                                .label(interface.name.clone())
                                .aria_selected(selected)
                                .when(selected, |button| button.bg(theme.accent_soft))
                                .disabled_with_cursor(!can_browse)
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.start_relay_discovery(interface.clone(), window, cx)
                                }))
                        }),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                secondary("manual-relay-setup", cx)
                                    .label("手动配置或导入")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.close_jump_center(window, cx);
                                        view.open_gateway_for_jump(false, None, window, cx);
                                    })),
                            )
                            .child(
                                quiet("stop-relay-discovery", theme.text, cx)
                                    .label("停止发现")
                                    .disabled_with_cursor(!active)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.relay_discovery.stop();
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        if let Some(error) = &discovery.error {
            body = body.child(warning(error.clone(), theme));
        } else if !can_browse {
            body = body.child(empty(
                "隔离测试模式",
                "当前窗口可查看本机配置。",
                IconName::Network,
                theme,
            ));
        } else if discovery.interfaces.is_empty() {
            body = body.child(empty(
                "没有可用的网卡",
                "接入 IPv4 局域网，刷新网卡后重试，或手动配置入口。",
                IconName::Network,
                theme,
            ));
        } else if !active {
            body = body.child(empty(
                "选择网卡开始发现",
                "网关启用局域网公告后会出现在这里。",
                IconName::Network,
                theme,
            ));
        } else if discovery.entries.is_empty() {
            let (title, hint) = if discovery.finished_round {
                ("暂未发现网关", "确认网关已启用公告，你也可以手动配置入口。")
            } else {
                ("正在查找网关", "正在接收所选网卡上的局域网公告。")
            };
            body = body.child(empty(title, hint, IconName::Network, theme));
        }
        if discovery.unknown_version {
            body = body.child(warning(
                "收到不兼容的 relay 公告。可核对服务端版本或手动配置。".into(),
                theme,
            ));
        }
        let visible = discovery
            .entries
            .iter()
            .filter(|entry| entry.expires > now)
            .collect::<Vec<_>>();
        for (index, entry) in visible.iter().enumerate() {
            let candidate = (*entry).clone();
            let chosen = candidate.clone();
            let conflict = visible.iter().any(|other| {
                other.instance.eq_ignore_ascii_case(&entry.instance)
                    && !same_candidate(other, entry)
            });
            let received = now.saturating_duration_since(entry.seen).as_secs();
            let interface_name = discovery
                .preferred
                .as_ref()
                .map_or("", |item| item.name.as_str());
            let linked = assets
                .iter()
                .filter(|asset| {
                    settings
                        .and_then(|settings| settings.relay(asset))
                        .is_some_and(|link| {
                            link.instance.eq_ignore_ascii_case(&entry.instance)
                                && link.address == entry.address
                                && link.control_port == entry.port
                        })
                })
                .collect::<Vec<_>>();
            body = body.child(
                div()
                    .id(("discovered-relay-row", index))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .justify_between()
                            .items_start()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        label(entry.instance.clone(), theme)
                                            .text_size(px(TEXT_BODY))
                                            .font_weight(FontWeight::SEMIBOLD),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .items_center()
                                            .gap_x_2()
                                            .child(label("控制地址", theme).text_color(theme.muted))
                                            .child(endpoint(
                                                format!("{}:{}", entry.address, entry.port),
                                                theme,
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_1()
                                    .child(status("身份待核对", false, theme))
                                    .when(conflict, |row| {
                                        row.child(warning("同名冲突".into(), theme))
                                    }),
                            ),
                    )
                    .child(jump_note(
                        format!("{interface_name} · {received} 秒前收到公告"),
                        theme.muted,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .border_t_1()
                            .border_color(theme.border)
                            .pt_2()
                            .child(label("本机入口", theme).font_weight(FontWeight::SEMIBOLD))
                            .when(linked.is_empty(), |list| {
                                list.child(jump_note(
                                    "本机尚未配置或关联跳板入口。".into(),
                                    theme.muted,
                                ))
                            })
                            .children(linked.into_iter().enumerate().map(|(index, asset)| {
                                div()
                                    .id(("discovered-relay-entry", index))
                                    .child(self.linked_entry(asset, theme))
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                secondary(("configure-discovered-relay", index), cx)
                                    .label("带入向导")
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        if candidate.expires <= Instant::now() {
                                            return;
                                        }
                                        view.close_jump_center(window, cx);
                                        view.open_gateway_for_jump(
                                            false,
                                            Some(candidate.clone()),
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                quiet(("associate-local-jump", index), theme.text, cx)
                                    .label("关联本机已有入口")
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.relay_discovery.link = Some(chosen.clone());
                                        cx.notify();
                                    })),
                            ),
                    )
                    .children(
                        discovery
                            .link
                            .as_ref()
                            .filter(|selected| {
                                selected.expires > now && same_candidate(selected, entry)
                            })
                            .map(|selected| self.relay_association(selected, compact, theme, cx)),
                    ),
            );
        }
        for (index, asset) in assets.iter().enumerate() {
            if let Some(link) = settings.and_then(|settings| settings.relay(asset))
                && !visible.iter().any(|entry| {
                    entry.instance.eq_ignore_ascii_case(&link.instance)
                        && entry.address == link.address
                        && entry.port == link.control_port
                })
            {
                body = body.child(
                    div()
                        .id(("configured-relay-not-found", index))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_3()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(
                                    label(link.instance.clone(), theme)
                                        .font_weight(FontWeight::SEMIBOLD),
                                )
                                .child(status("当前未发现", false, theme)),
                        )
                        .child(self.linked_entry(asset, theme)),
                );
            }
        }
        body.into_any_element()
    }

    fn relay_association(
        &self,
        candidate: &Candidate,
        compact: bool,
        theme: WorkspaceTheme,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded(px(6.))
            .bg(theme.panel_alt)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(label("关联本机入口", theme).font_weight(FontWeight::SEMIBOLD))
                    .child(
                        quiet("close-relay-association", theme.text, cx)
                            .label("取消关联")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.relay_discovery.link = None;
                                view.jump_center.error = None;
                                cx.notify();
                            })),
                    ),
            )
            .child(jump_note(
                "请用管理员提供的资料核对该服务器与本机挂载入口。".into(),
                theme.muted,
            ));
        let mut entries = self
            .asset_book
            .entries()
            .assets
            .iter()
            .filter(|asset| super::gateway::is_gateway_asset(asset))
            .enumerate()
            .peekable();
        if entries.peek().is_none() {
            return panel.child(label("本机暂无可关联的入口。", theme));
        }
        for (index, asset) in entries {
            let candidate = candidate.clone();
            let id = asset.id.clone();
            panel = panel.child(
                div()
                    .id(("relay-association-row", index))
                    .flex()
                    .gap_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .pt_2()
                    .when(compact, |row| row.flex_col().items_start())
                    .when(!compact, |row| row.justify_between().items_center())
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                label(asset.name.clone(), theme).font_weight(FontWeight::SEMIBOLD),
                            )
                            .child(endpoint(Target::from_asset(asset).title(), theme)),
                    )
                    .child(
                        secondary(("confirm-relay-link", index), cx)
                            .label("已核对，关联此入口")
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if candidate.expires <= Instant::now() {
                                    view.jump_center.error =
                                        Some("发现记录已过期，请重新选择。".into());
                                } else {
                                    view.jump_center.error =
                                        view.link_discovered_relay(&id, &candidate).err();
                                    if view.jump_center.error.is_none() {
                                        view.relay_discovery.link = None;
                                        view.publish_jump_view_changed(cx);
                                    }
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        panel
    }

    fn linked_entry(
        &self,
        asset: &myshelltool_core::ConnectionAsset,
        theme: WorkspaceTheme,
    ) -> gpui_kit::Div {
        let refs = super::jump::dependents(&self.asset_book.entries().assets, asset).len();
        let group = if asset.group.is_empty() {
            "未分组"
        } else {
            &asset.group
        };
        let status = if asset.last_connected.is_empty() {
            "暂无连接记录"
        } else {
            &asset.last_connected
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x_2()
                    .child(label(asset.name.clone(), theme))
                    .child(label("挂载地址", theme).text_color(theme.muted))
                    .child(endpoint(Target::from_asset(asset).endpoint(), theme)),
            )
            .child(jump_note(
                format!("{group} · {refs} 台主机引用 · {status}"),
                theme.muted,
            ))
    }
}

pub(super) struct ScopeFields {
    fingerprint: Entity<InputState>,
    key: Entity<InputState>,
    targets: Entity<InputState>,
}

impl ScopeFields {
    pub fn new(window: &mut Window, cx: &mut Context<Workbench>) -> Self {
        let mut input = |prompt| cx.new(|cx| InputState::new(window, cx).placeholder(prompt));
        Self {
            fingerprint: input("管理员核对的 SHA256 主机指纹"),
            key: input("客户跳板机已授权的运维端 OpenSSH 公钥"),
            targets: input("管理员确认的允许目标，例如 192.0.2.10:22"),
        }
    }

    pub fn render(
        &self,
        id: &str,
        theme: WorkspaceTheme,
        cx: &mut Context<Workbench>,
    ) -> AnyElement {
        let id = id.to_owned();
        let back = id.clone();
        let fields = (
            self.fingerprint.clone(),
            self.key.clone(),
            self.targets.clone(),
        );
        div().flex().flex_col().gap_3()
            .child(jump_note("请从管理员处取得现有跳板配置的指纹、运维端授权公钥和允许目标。核对成功后仅补录本机缺少的范围。".into(), theme.muted))
            .child(labeled_field("SSH 主机指纹", Input::new(&self.fingerprint)))
            .child(labeled_field("运维端公钥", Input::new(&self.key)))
            .child(labeled_field("允许目标", Input::new(&self.targets)))
            .child(div().flex().flex_wrap().gap_2()
                .child(secondary("cancel-legacy-gateway-review", cx).label("返回")
                    .on_click(cx.listener(move |view, _, window, cx| view.open_jump_center(Page::Role(back.clone()), window, cx))))
                .child(primary("confirm-legacy-gateway-scope").label("核对并补录范围")
                    .on_click(cx.listener(move |view, _, window, cx| {
                        let (fingerprint, key, targets) = (&fields.0.read(cx).value(), &fields.1.read(cx).value(), &fields.2.read(cx).value());
                        let result = view.identity_store.as_ref().map_err(Clone::clone).and_then(|identity| {
                            view.asset_book.change(|book| {
                                let index = super::asset_tree::unique_asset_index(book, &id).ok_or("未找到唯一的网关入口。")?;
                                review_legacy_gateway_scope(&mut book.assets[index], identity, fingerprint, key, targets)
                            })
                        });
                        match result {
                            Ok(()) => {
                                view.publish_assets_changed(cx);
                                view.open_jump_center(Page::Role(id.clone()), window, cx);
                            }
                            Err(error) => view.jump_center.error = Some(error),
                        }
                        cx.notify();
                    }))))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::Ipv4Addr, time::Duration};

    #[test]
    fn refreshed_relay_records_keep_conflicts_distinct_and_expire() {
        let start = Instant::now();
        let candidate = |octet| Candidate {
            instance: "Office".into(),
            address: Ipv4Addr::new(192, 0, 2, octet),
            port: 24576,
            seen: start,
            expires: start + Duration::from_secs(20),
        };
        let mut view = Discovery::default();
        view.merge(
            BrowseResult {
                candidates: vec![candidate(5), candidate(5), candidate(6)],
                ..Default::default()
            },
            start,
        );
        assert_eq!(view.entries.len(), 2);
        view.merge(
            BrowseResult {
                withdrawn: vec!["No such relay".into()],
                ..Default::default()
            },
            start + Duration::from_secs(21),
        );
        assert!(view.entries.is_empty());
    }
}
