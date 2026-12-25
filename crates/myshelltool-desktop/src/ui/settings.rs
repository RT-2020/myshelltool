use gpui_kit::assets::IconName;
use gpui_kit::base::{Dialog, DialogBackdrop, DialogPopup};
use gpui_kit::component::Selectable;
use gpui_kit::component::input::InputState;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Pixels, Role, ScrollHandle, Size, StatefulInteractiveElement,
    Styled, Window, div, point, px,
};
use myshelltool_desktop::theme::WorkspaceTheme;

use super::{Workbench, controls::*};
use crate::preferences::{self, Preferences};

mod diagnostics;
mod panes;

const PANEL_WIDTH: f32 = 760.;
const PANEL_HEIGHT: f32 = 560.;
const SETTINGS_NAV_WIDTH: f32 = 172.;

fn settings_dialog_size(viewport: Size<Pixels>) -> Size<Pixels> {
    Size {
        width: (viewport.width - px(32.)).min(px(PANEL_WIDTH)).max(px(0.)),
        height: (viewport.height - px(40.))
            .min(px(PANEL_HEIGHT))
            .max(px(0.)),
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum SettingsTab {
    About,
    Appearance,
    Transfer,
    Sync,
    Mcp,
    Assets,
}

impl SettingsTab {
    const ALL: [Self; 6] = [
        Self::About,
        Self::Appearance,
        Self::Transfer,
        Self::Sync,
        Self::Mcp,
        Self::Assets,
    ];

    fn item(self) -> (&'static str, &'static str, IconName) {
        match self {
            Self::About => ("settings-about", "关于与更新", IconName::Info),
            Self::Appearance => ("settings-appearance", "外观", IconName::Palette),
            Self::Transfer => ("settings-transfer", "传输", IconName::ArrowUpDown),
            Self::Sync => ("settings-sync", "同步", IconName::RefreshCw),
            Self::Mcp => ("settings-mcp", "MCP", IconName::Plug),
            Self::Assets => ("settings-assets", "资产", IconName::Server),
        }
    }
}

pub(super) struct SettingsView {
    draft: Option<Preferences>,
    baseline: Option<Preferences>,
    font: Entity<InputState>,
    size: Entity<InputState>,
    line_height: Entity<InputState>,
    scrollback: Entity<InputState>,
    tab: SettingsTab,
    scroll: ScrollHandle,
    focus: FocusHandle,
    navigation_focus: [FocusHandle; SettingsTab::ALL.len()],
    error: Option<String>,
    navigation_notice: Option<&'static str>,
    diagnostics_copied: bool,
    layout_status: Option<Result<&'static str, String>>,
    workspace_status: Option<Result<&'static str, String>>,
}

impl SettingsView {
    pub(super) fn is_open(&self) -> bool {
        self.draft.is_some()
    }

    pub(super) fn allows_upgrade(&self, requested_here: bool, cx: &App) -> bool {
        if !self.is_open() {
            return true;
        }
        if !requested_here || self.tab != SettingsTab::About {
            return false;
        }
        let Some(baseline) = &self.baseline else {
            return false;
        };
        // The terminal inputs keep their text separately until Save Settings.
        self.draft.as_ref() == Some(baseline)
            && self.font.read(cx).value() == baseline.terminal_font.as_deref().unwrap_or_default()
            && self.size.read(cx).value() == baseline.terminal_font_size.to_string()
            && self.line_height.read(cx).value()
                == format_line_height(baseline.terminal_line_height_tenths)
            && self.scrollback.read(cx).value() == baseline.scrollback_lines.to_string()
    }

    #[cfg(test)]
    pub(super) fn scroll_offset_for_test(&self) -> Pixels {
        self.scroll.offset().y
    }

    pub(super) fn new(window: &mut Window, cx: &mut Context<Workbench>) -> Self {
        Self {
            draft: None,
            baseline: None,
            font: cx.new(|cx| InputState::new(window, cx).placeholder("自动选择等宽字体")),
            size: cx.new(|cx| InputState::new(window, cx)),
            line_height: cx.new(|cx| InputState::new(window, cx)),
            scrollback: cx.new(|cx| InputState::new(window, cx)),
            tab: SettingsTab::About,
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            navigation_focus: SettingsTab::ALL.map(|_| cx.focus_handle()),
            error: None,
            navigation_notice: None,
            diagnostics_copied: false,
            layout_status: None,
            workspace_status: None,
        }
    }
}

impl Workbench {
    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_open() {
            return;
        }
        #[cfg(feature = "update")]
        self.desktop.about_panel(cx);
        let mut draft = self.preferences.clone();
        draft.theme = self.appearance;
        self.settings.font.update(cx, |input, cx| {
            input.set_value(draft.terminal_font.clone().unwrap_or_default(), window, cx)
        });
        self.settings.size.update(cx, |input, cx| {
            input.set_value(draft.terminal_font_size.to_string(), window, cx)
        });
        self.settings.line_height.update(cx, |input, cx| {
            input.set_value(
                format_line_height(draft.terminal_line_height_tenths),
                window,
                cx,
            );
        });
        self.settings.scrollback.update(cx, |input, cx| {
            input.set_value(draft.scrollback_lines.to_string(), window, cx)
        });
        self.settings.draft = Some(draft);
        self.settings.baseline = Some(self.preferences.clone());
        self.settings.tab = SettingsTab::About;
        self.settings.scroll.set_offset(point(px(0.), px(0.)));
        self.settings.error = self.preferences_error.clone();
        self.settings.navigation_notice = None;
        self.settings.diagnostics_copied = false;
        self.settings.layout_status = None;
        self.settings.workspace_status = None;
        self.settings.focus.focus(window, cx);
        cx.notify();
    }

    fn leave_settings_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        #[cfg(not(any(feature = "sync", feature = "mcp")))]
        let _ = &window;
        let allowed = match self.settings.tab {
            #[cfg(feature = "sync")]
            SettingsTab::Sync => self.hide_settings_sync(window, cx),
            #[cfg(feature = "mcp")]
            SettingsTab::Mcp => self.hide_settings_mcp(window, cx),
            _ => true,
        };
        self.settings.navigation_notice = (!allowed).then_some("请等待当前操作结束后再离开此页。");
        if !allowed {
            cx.notify();
        }
        allowed
    }

    fn select_settings_tab(
        &mut self,
        tab: SettingsTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings.tab == tab || !self.leave_settings_tab(window, cx) {
            return;
        }
        self.settings.tab = tab;
        self.settings.scroll.set_offset(point(px(0.), px(0.)));
        self.focus_settings_tab(window, cx);
        match tab {
            #[cfg(feature = "sync")]
            SettingsTab::Sync => self.show_settings_sync(window, cx),
            #[cfg(feature = "mcp")]
            SettingsTab::Mcp => self.show_settings_mcp(window, cx),
            _ => {}
        }
        cx.notify();
    }

    pub(super) fn focus_settings_tab(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_open() {
            self.settings.navigation_focus[self.settings.tab as usize].focus(window, cx);
        }
    }

    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.leave_settings_tab(window, cx) {
            return false;
        }
        self.finish_settings(window, cx);
        true
    }

    fn finish_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.draft = None;
        self.settings.baseline = None;
        self.settings.error = None;
        self.workbench_focus.focus(window, cx);
        if let Some(id) = self.active_id {
            self.activate(id, window, cx);
        }
        cx.notify();
    }

    fn apply_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.leave_settings_tab(window, cx) {
            return;
        }
        if let Err(error) = self.save_settings(window, cx) {
            self.settings.error = Some(error);
            // Reopen a service pane after failed validation or persistence so its normal controls remain available.
            match self.settings.tab {
                #[cfg(feature = "sync")]
                SettingsTab::Sync => self.show_settings_sync(window, cx),
                #[cfg(feature = "mcp")]
                SettingsTab::Mcp => self.show_settings_mcp(window, cx),
                _ => {}
            }
            cx.notify();
        }
    }

    fn save_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        if let Some(error) = &self.preferences_error {
            return Err(error.clone());
        }
        let mut draft = self.settings.draft.clone().ok_or("没有待保存的设置。")?;
        let font = self.settings.font.read(cx).value();
        let name = font.trim();
        if !name.is_empty()
            && !cx
                .text_system()
                .all_font_names()
                .iter()
                .any(|installed| installed.eq_ignore_ascii_case(name))
        {
            return Err("未找到该字体，请输入已安装的字体名称。".into());
        }
        draft.terminal_font = (!name.is_empty()).then(|| name.to_owned());
        draft.terminal_font_size = self
            .settings
            .size
            .read(cx)
            .value()
            .trim()
            .parse()
            .map_err(|_| "请输入 9 到 28 的终端字号。")?;
        draft.terminal_line_height_tenths =
            parse_line_height(&self.settings.line_height.read(cx).value())?;
        draft.scrollback_lines = self
            .settings
            .scrollback
            .read(cx)
            .value()
            .trim()
            .parse()
            .map_err(|_| "请输入 1000 到 50000 的滚动历史行数。")?;
        let baseline = self
            .settings
            .baseline
            .as_ref()
            .ok_or("没有可校验的设置基线。")?;
        preferences::save(self.asset_book.data_directory()?, baseline, &draft)?;
        self.publish_preferences(draft, window, cx);
        self.finish_settings(window, cx);
        Ok(())
    }

    pub(super) fn render_settings(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let draft = self.settings.draft.as_ref()?;
        let theme = WorkspaceTheme::read(cx);
        let entity = cx.weak_entity();
        let viewport = window.viewport_size();
        let size = settings_dialog_size(viewport);
        let compact = viewport.width < px(800.) || viewport.height < px(600.);
        let navigation_width = if compact {
            (viewport.width * 0.30).min(px(136.))
        } else {
            px(SETTINGS_NAV_WIDTH)
        };
        let (_, title, symbol) = self.settings.tab.item();
        Some(
            Dialog::new(cx)
                .open(true)
                .focus_handle(self.settings.focus.clone())
                .accessibility_label("设置")
                .close_on_backdrop_press(false)
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, window, cx| {
                    entity
                        .update(cx, |view, cx| view.close_settings(window, cx))
                        .unwrap_or(false)
                })
                .backdrop(DialogBackdrop::new().absolute().inset_0().bg(theme.scrim))
                .popup(
                    DialogPopup::new()
                        .w(size.width)
                        .h(size.height)
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .border_1()
                        .border_color(theme.border)
                        .rounded(px(12.))
                        .bg(theme.panel)
                        .shadow_lg()
                        .child(
                            div()
                                .flex()
                                .flex_shrink_0()
                                .justify_between()
                                .items_center()
                                .px_4()
                                .py_3()
                                .border_b_1()
                                .border_color(theme.border)
                                .text_size(px(TEXT_SMALL))
                                .text_color(theme.muted)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("设置")
                                .child(
                                    icon_button("settings-close-icon", IconName::X, "关闭设置", cx)
                                        .w(px(24.))
                                        .h(px(24.))
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.close_settings(window, cx);
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_1()
                                .min_h_0()
                                .overflow_hidden()
                                .child(self.settings_navigation(navigation_width, compact, cx))
                                .child(
                                    div()
                                        .id("native-settings-content")
                                        .role(Role::Region)
                                        .aria_label(title)
                                        .track_scroll(&self.settings.scroll)
                                        .flex_1()
                                        .min_w_0()
                                        .min_h_0()
                                        .overflow_y_scroll()
                                        .px_6()
                                        .py_5()
                                        .when(compact, |pane| pane.p_2())
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_4()
                                                .child(
                                                    div()
                                                        .id("settings-page-title")
                                                        .role(Role::Heading)
                                                        .aria_level(1)
                                                        .aria_label(title)
                                                        .flex()
                                                        .gap_2()
                                                        .items_center()
                                                        .text_size(px(TEXT_BODY))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .child(icon(symbol, 15., theme.muted))
                                                        .child(title),
                                                )
                                                .child(self.settings_pane(draft, cx)),
                                        ),
                                ),
                        )
                        .child(self.settings_footer(cx)),
                )
                .into_any_element(),
        )
    }

    fn settings_navigation(
        &self,
        width: Pixels,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        div()
            .id("settings-navigation")
            .role(Role::Navigation)
            .aria_label("设置分类")
            .w(width)
            .flex_shrink_0()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(2.))
            .px_2()
            .py_3()
            .when(compact, |navigation| navigation.py_2())
            .border_r_1()
            .border_color(theme.border_soft)
            .bg(theme.chrome)
            .children(SettingsTab::ALL.map(|tab| {
                let (id, label, symbol) = tab.item();
                let selected = self.settings.tab == tab;
                let color = if selected { theme.accent } else { theme.muted };
                div()
                    .relative()
                    .flex_shrink_0()
                    .w_full()
                    .child(
                        quiet(id, color, cx)
                            .track_focus(&self.settings.navigation_focus[tab as usize])
                            .h(px(CONTROL_HEIGHT))
                            .w_full()
                            .accessibility_label(label)
                            .aria_selected(selected)
                            .selected(selected)
                            .when(selected, |button| button.bg(theme.accent_soft))
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .gap_2()
                                    .items_center()
                                    .child(icon(symbol, 14., color))
                                    .child(label),
                            )
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.select_settings_tab(tab, window, cx);
                            })),
                    )
                    .when(selected, |row| {
                        row.child(
                            div()
                                .absolute()
                                .left(px(-8.))
                                .top(px(6.))
                                .bottom(px(6.))
                                .w(px(3.))
                                .rounded_full()
                                .bg(theme.accent),
                        )
                    })
            }))
    }

    fn settings_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        div()
            .flex()
            .flex_shrink_0()
            .justify_end()
            .items_center()
            .gap_2()
            .px_4()
            .py_3()
            .border_t_1()
            .border_color(theme.border)
            .children(
                self.settings
                    .navigation_notice
                    .or(self.settings.error.as_deref())
                    .map(|error| {
                        div()
                            .id("settings-error")
                            .role(Role::Status)
                            .aria_label(error.to_owned())
                            .flex_1()
                            .text_size(px(TEXT_SMALL))
                            .text_color(theme.danger)
                            .child(error.to_owned())
                    }),
            )
            .child(
                secondary("close-settings", cx)
                    .label("取消")
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.close_settings(window, cx);
                    })),
            )
            .child(
                primary("save-settings")
                    .label("保存设置")
                    .on_click(cx.listener(|view, _, window, cx| view.apply_settings(window, cx))),
            )
    }
}
fn format_line_height(tenths: u8) -> String {
    format!("{}.{}", tenths / 10, tenths % 10)
}

fn parse_line_height(value: &str) -> Result<u8, &'static str> {
    let error = "行间距须为 1.0 到 2.0，最多一位小数。";
    let value = value.trim();
    let (whole, decimal) = value.split_once('.').unwrap_or((value, "0"));
    if !matches!(whole, "1" | "2") || decimal.len() != 1 || !decimal.as_bytes()[0].is_ascii_digit()
    {
        return Err(error);
    }
    let tenths = (whole.as_bytes()[0] - b'0') * 10 + (decimal.as_bytes()[0] - b'0');
    (10..=20).contains(&tenths).then_some(tenths).ok_or(error)
}

#[cfg(test)]
mod tests {
    use super::parse_line_height;

    #[test]
    fn terminal_line_height_accepts_only_supported_decimal_values() {
        for (input, expected) in [("1", 10), (" 1.7 ", 17), ("2.0", 20)] {
            assert_eq!(parse_line_height(input), Ok(expected));
        }
        for input in ["", "1.", "1.00", "1.05", "1,2", "2.1", "0.9", "NaN", "-1.2"] {
            assert!(
                parse_line_height(input).is_err(),
                "unexpected valid input {input}"
            );
        }
    }
}
