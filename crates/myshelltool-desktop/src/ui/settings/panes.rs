use gpui_kit::assets::IconName;
use gpui_kit::component::Selectable;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    AnyElement, ClipboardItem, Context, Div, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Role, StatefulInteractiveElement, Styled, div, img, px,
};
use myshelltool_desktop::theme::{MONO_FONT, WorkspaceTheme, settings_card, settings_heading};

use super::{SettingsTab, Workbench, diagnostics};
use crate::preferences::{AppearancePreference, Preferences};
use crate::ui::controls::*;

impl Workbench {
    pub(super) fn settings_pane(&self, draft: &Preferences, cx: &mut Context<Self>) -> AnyElement {
        match self.settings.tab {
            SettingsTab::About => self.about_settings(cx).into_any_element(),
            SettingsTab::Appearance => self.appearance_settings(draft, cx).into_any_element(),
            SettingsTab::Transfer => self.transfer_settings(draft, cx).into_any_element(),
            SettingsTab::Sync => {
                #[cfg(feature = "sync")]
                if let Some(content) = self.settings_sync_content(cx) {
                    return content;
                }
                hint("当前无法打开同步面板。", WorkspaceTheme::read(cx)).into_any_element()
            }
            SettingsTab::Mcp => {
                #[cfg(feature = "mcp")]
                if let Some(content) = self.settings_mcp_content(cx) {
                    return content;
                }
                hint("当前无法打开 MCP 面板。", WorkspaceTheme::read(cx)).into_any_element()
            }
            SettingsTab::Assets => self.asset_settings(draft, cx).into_any_element(),
        }
    }

    fn about_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        #[cfg(feature = "update")]
        let version = myshelltool_desktop::update::APP_VERSION;
        #[cfg(not(feature = "update"))]
        let version = env!("CARGO_PKG_VERSION");
        let panel = stack()
            .child(
                div()
                    .flex()
                    .gap_3()
                    .items_center()
                    .child(img(self.brand.clone()).size(px(40.)).flex_shrink_0())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(18.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("myshelltool"),
                            )
                            .child(
                                div()
                                    .id("settings-version")
                                    .role(Role::Label)
                                    .aria_label(format!("原生版本 v{version}"))
                                    .text_color(theme.muted)
                                    .text_size(px(TEXT_SMALL))
                                    .font_family(MONO_FONT)
                                    .child(format!("v{version}")),
                            ),
                    ),
            )
            .child(hint(
                "Windows 桌面 SSH 运维客户端。多主机连接、终端、文件、隧道、资源监控。",
                theme,
            ));
        #[cfg(feature = "update")]
        let panel = panel.children(
            self.desktop
                .update_panel
                .borrow()
                .clone()
                .map(|update| section("软件更新", IconName::RefreshCw, theme).child(update)),
        );
        panel
            .child(
                section("关于", IconName::Info, theme)
                    .child(
                        action_row()
                            .gap_3()
                            .child(detail_label("项目主页", theme))
                            .child(
                                quiet("settings-project-home", theme.accent, cx)
                                    .font_family(MONO_FONT)
                                    .icon(icon(IconName::ExternalLink, 12., theme.accent))
                                    .label("github.com/RT-2020/myshelltool")
                                    .on_click(|_, _, cx| {
                                        cx.open_url("https://github.com/RT-2020/myshelltool");
                                    }),
                            ),
                    )
                    .child(
                        action_row()
                            .gap_3()
                            .child(detail_label("许可", theme))
                            .child("MIT"),
                    ),
            )
            .child(
                section("诊断信息", IconName::Info, theme)
                    .child(
                        action_row()
                            .child(
                                secondary("copy-native-diagnostics", cx)
                                    .label("复制诊断信息")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        let text = diagnostics::report(view.test_profile);
                                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                                        view.settings.diagnostics_copied = true;
                                        cx.notify();
                                    })),
                            )
                            .child(hint("复制版本、系统、构建信息和已编译功能。", theme)),
                    )
                    .when(self.settings.diagnostics_copied, |block| {
                        block.child(hint("已复制诊断信息。", theme))
                    }),
            )
            .child(
                section("布局", IconName::LayoutGrid, theme)
                    .child(
                        action_row()
                            .child(
                                secondary("reset-workbench-layout", cx)
                                    .label("恢复默认布局")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.settings.layout_status = Some(
                                            view.reset_window_layout(window, cx)
                                                .map(|()| "已恢复当前窗口的默认布局。"),
                                        );
                                        cx.notify();
                                    })),
                            )
                            .child(hint("恢复当前窗口的侧栏、终端和文件分区。", theme)),
                    )
                    .children(status(&self.settings.layout_status, theme)),
            )
    }

    fn appearance_settings(&self, draft: &Preferences, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        stack()
            .child(settings_heading("主题", IconName::Palette, theme))
            .child(
                div().flex().gap_2().children(
                    [
                        (
                            "settings-theme-system",
                            AppearancePreference::System,
                            "跟随系统",
                            IconName::Monitor,
                        ),
                        (
                            "settings-theme-light",
                            AppearancePreference::Light,
                            "浅色",
                            IconName::Sun,
                        ),
                        (
                            "settings-theme-dark",
                            AppearancePreference::Dark,
                            "深色",
                            IconName::Moon,
                        ),
                    ]
                    .into_iter()
                    .map(|(id, preference, label, symbol)| {
                        let selected = draft.theme == preference;
                        let color = if selected { theme.accent } else { theme.muted };
                        choice(id, label, selected, cx)
                            .h(px(66.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap_2()
                                    .child(icon(symbol, 22., color))
                                    .child(label),
                            )
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if let Some(draft) = &mut view.settings.draft {
                                    draft.theme = preference;
                                    cx.notify();
                                }
                            }))
                    }),
                ),
            )
            .child(hint(
                match draft.theme {
                    AppearancePreference::System => "跟随 Windows 的浅色或深色设置。",
                    AppearancePreference::Light => "使用浅色主题。",
                    AppearancePreference::Dark => "使用深色主题。",
                },
                theme,
            ))
            .child(
                section("终端排版", IconName::SquareTerminal, theme)
                    .child(settings_field("终端字体", &self.settings.font, theme))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap_2()
                            .child(settings_field("字号（9–28）", &self.settings.size, theme))
                            .child(settings_field(
                                "行间距（1.0–2.0）",
                                &self.settings.line_height,
                                theme,
                            ))
                            .child(settings_field(
                                "历史行数（1000–50000）",
                                &self.settings.scrollback,
                                theme,
                            )),
                    ),
            )
            .child(self.mouse_settings(draft, cx))
    }

    fn mouse_settings(&self, draft: &Preferences, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        section("鼠标", IconName::Mouse, theme)
            .child(
                action_row()
                    .child(
                        toggle(
                            "settings-remote-mouse",
                            "允许远端应用接收鼠标操作",
                            draft.terminal_mouse_reporting,
                            cx,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            if let Some(draft) = &mut view.settings.draft {
                                draft.terminal_mouse_reporting = !draft.terminal_mouse_reporting;
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        toggle(
                            "settings-middle-scroll",
                            "终端中键滚动",
                            draft.terminal_middle_scroll,
                            cx,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            if let Some(draft) = &mut view.settings.draft {
                                draft.terminal_middle_scroll = !draft.terminal_middle_scroll;
                                cx.notify();
                            }
                        })),
                    ),
            )
            .child(hint(
                "按住中键拖动可滚动终端历史。远端应用接管鼠标时，按住 Shift 进行本地操作。",
                theme,
            ))
    }

    fn transfer_settings(&self, draft: &Preferences, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let default_limit = Preferences::default().transfer_limit;
        stack()
            .child(hint(
                "设置目录上传和多文件传输的并发数，选择后保存设置。",
                theme,
            ))
            .child(
                section("最大并发传输数", IconName::Gauge, theme)
                    .child(div().flex().gap_2().children((1..=5).map(|limit| {
                        let selected = draft.transfer_limit == limit;
                        let mode = if limit == 1 {
                            "串行"
                        } else if limit == default_limit {
                            "推荐"
                        } else {
                            "并发"
                        };
                        choice(
                            ("settings-transfer-limit", usize::from(limit)),
                            format!("传输并发 {limit}"),
                            selected,
                            cx,
                        )
                        .h(px(62.))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_size(px(17.))
                                        .child(limit.to_string()),
                                )
                                .child(div().text_size(px(TEXT_SMALL)).child(mode)),
                        )
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if let Some(draft) = &mut view.settings.draft {
                                draft.transfer_limit = limit;
                                cx.notify();
                            }
                        }))
                    })))
                    .child(hint(
                        match draft.transfer_limit {
                            1 => "串行传输占用较少资源，适合弱网或远端通道数受限时使用。",
                            2..=3 => "多文件并发能减少等待时间，适合日常传输。",
                            _ => "并发较高时，请确认远端 SSH 服务允许所需的通道数。",
                        },
                        theme,
                    )),
            )
            .child(
                section("传输保障机制", IconName::ShieldCheck, theme)
                    .child(feature_note("目录合并", "保留原有目录和无关文件。", theme))
                    .child(feature_note(
                        "同名冲突",
                        "可以另存为或跳过本批剩余冲突。覆盖前会核对并备份原件。",
                        theme,
                    ))
                    .child(feature_note(
                        "整批取消",
                        "可在传输队列中取消单项任务或整个批次。",
                        theme,
                    )),
            )
    }

    fn asset_settings(&self, draft: &Preferences, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let page = stack()
            .child(
                section("导入连接", IconName::HardDriveDownload, theme)
                    .child(hint(
                        "从 OpenSSH config、CSV 或已有资产 JSON 预览主机、端口、用户名和目标分组。导入仅包含连接元数据。",
                        theme,
                    ))
                    .child(
                        action_row().child(
                            primary("settings-import-assets")
                                .icon(icon(IconName::Server, 12., theme.accent_on))
                                .label("打开导入向导…")
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.choose_import_file(window, cx)
                                })),
                        ),
                    ),
            )
            .child(
                section("连接选项", IconName::Server, theme).child(
                    action_row().child(
                        toggle(
                            "settings-default-reconnect",
                            "新资产会话自动重连",
                            draft.auto_reconnect,
                            cx,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            if let Some(draft) = &mut view.settings.draft {
                                draft.auto_reconnect = !draft.auto_reconnect;
                                cx.notify();
                            }
                        })),
                    ),
                ),
            )
            .when(self.allow_remote, |page| {
                page.child(
                    section("主机信任", IconName::ShieldCheck, theme).child(
                        action_row().child(
                            secondary("trusted-hosts", cx)
                                .label("已知主机")
                                .on_click(cx.listener(|view, _, window, cx| {
                                    if view.close_settings(window, cx) {
                                        view.open_trusted_hosts(window, cx);
                                    }
                                })),
                        ),
                    ),
                )
            })
            .child(self.workspace_settings(draft, cx));
        let page = page.child(
            section("网关与跳板", IconName::Network, theme).child(
                action_row().child(
                    secondary("open-gateway-settings", cx)
                        .label("网关与跳板")
                        .on_click(cx.listener(|view, _, window, cx| {
                            if view.close_settings(window, cx) {
                                view.open_jump_center(super::super::jump_center::Page::Entries, window, cx);
                            }
                        })),
                ),
            ),
        );
        page
    }

    fn workspace_settings(&self, draft: &Preferences, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let assets: Vec<_> = self
            .restored_assets()
            .map(|asset| (asset.id.clone(), asset.name.clone()))
            .collect();
        section("工作区恢复", IconName::LayoutGrid, theme)
            .child(
                action_row().child(
                    toggle(
                        "settings-restore-asset-windows",
                        "启动恢复资产窗口",
                        draft.restore_asset_windows_on_start,
                        cx,
                    )
                    .on_click(cx.listener(|view, _, _, cx| {
                        if let Some(draft) = &mut view.settings.draft {
                            draft.restore_asset_windows_on_start =
                                !draft.restore_asset_windows_on_start;
                            cx.notify();
                        }
                    })),
                ),
            )
            .children(
                self.window_state_error
                    .as_ref()
                    .map(|error| div().text_color(theme.danger).child(error.clone())),
            )
            .child(hint(
                "启动时打开上次保留的资产窗口和布局。SSH 连接需手动发起。",
                theme,
            ))
            .child(
                action_row().child(
                    secondary("native-window-list", cx)
                        .label("原生窗口列表")
                        .on_click(cx.listener(|view, _, window, cx| {
                            if view.close_settings(window, cx) {
                                view.open_window_list(window, cx);
                            }
                        })),
                ),
            )
            .child(
                action_row().child(
                    secondary("save-workspace", cx)
                        .label("保存当前工作区")
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.settings.workspace_status =
                                Some(view.save_workspace().map(|()| "已保存当前工作区。"));
                            cx.notify();
                        })),
                ),
            )
            .children(status(&self.settings.workspace_status, theme))
            .when(self.settings.workspace_status.is_none(), |section| {
                section.children(
                    self.restore_plan
                        .as_ref()
                        .err()
                        .map(|error| div().text_color(theme.danger).child(error.clone())),
                )
            })
            .children(assets.into_iter().enumerate().map(|(index, (id, name))| {
                quiet(("restore-asset", index), theme.text, cx)
                    .justify_start()
                    .label(name)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if view.close_settings(window, cx) {
                            view.restore_saved_asset(&id, window, cx);
                        }
                    }))
            }))
    }
}

fn stack() -> Div {
    div().flex().flex_col().gap_3()
}

fn section(title: &'static str, symbol: IconName, theme: WorkspaceTheme) -> Div {
    settings_card(theme).child(settings_heading(title, symbol, theme))
}

fn hint(message: &'static str, theme: WorkspaceTheme) -> Div {
    div()
        .text_color(theme.muted)
        .text_size(px(TEXT_SMALL))
        .child(message)
}

fn detail_label(label: &'static str, theme: WorkspaceTheme) -> Div {
    hint(label, theme).w(px(64.)).flex_shrink_0()
}

fn feature_note(title: &'static str, description: &'static str, theme: WorkspaceTheme) -> Div {
    action_row()
        .child(
            div()
                .text_size(px(TEXT_SMALL))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(hint(description, theme))
}

fn action_row() -> Div {
    div().flex().items_center().flex_wrap().gap_2()
}

fn status(value: &Option<Result<&'static str, String>>, theme: WorkspaceTheme) -> Option<Div> {
    match value.as_ref()? {
        Ok(message) => Some(hint(message, theme)),
        Err(error) => Some(div().text_color(theme.danger).child(error.clone())),
    }
}

fn choice(
    id: impl Into<gpui_kit::ElementId>,
    label: impl Into<gpui_kit::SharedString>,
    selected: bool,
    cx: &gpui_kit::App,
) -> gpui_kit::component::button::Button {
    let theme = WorkspaceTheme::read(cx);
    let (text, border, fill) = if selected {
        (theme.accent, theme.accent, theme.accent_soft)
    } else {
        (theme.muted, theme.border, theme.panel_alt)
    };
    quiet(id, text, cx)
        .flex_1()
        .min_w_0()
        .border_1()
        .border_color(border)
        .bg(fill)
        .accessibility_label(label)
        .selected(selected)
        .aria_selected(selected)
}

fn toggle(
    id: &'static str,
    label: &'static str,
    checked: bool,
    cx: &gpui_kit::App,
) -> gpui_kit::component::button::Button {
    let theme = WorkspaceTheme::read(cx);
    let (symbol, color) = if checked {
        (IconName::SquareCheck, theme.accent)
    } else {
        (IconName::Square, theme.muted)
    };
    quiet(id, theme.text, cx)
        .label(label)
        .icon(icon(symbol, 14., color))
        .toggled(checked)
}

fn settings_field(label: &'static str, value: &Entity<InputState>, theme: WorkspaceTheme) -> Div {
    myshelltool_desktop::dialog_style::labeled_field(
        label,
        field(
            Input::new(value).aria_label(label),
            theme,
            theme.control,
            theme.border,
        ),
    )
    .flex_1()
}
