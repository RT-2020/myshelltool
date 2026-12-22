use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonCustomVariant};
use gpui_kit::component::{ActiveTheme, Disableable, Icon, Theme, ThemeMode};
use gpui_kit::{
    App, Div, ElementId, FontWeight, Hsla, InteractiveElement, ParentElement, Role, Stateful,
    StatefulInteractiveElement, Styled, div, px, rgb,
};

use crate::terminal::{DEFAULT_TERMINAL_BG, DEFAULT_TERMINAL_FG};

pub const UI_FONT: &str = "Segoe UI";
pub const MONO_FONT: &str = "Consolas";

pub fn pointer_button(id: impl Into<ElementId>) -> Button {
    Button::new(id).cursor_pointer()
}

pub fn settings_card(theme: WorkspaceTheme) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .min_w_0()
        .p_3()
        .rounded(px(6.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.panel)
}

pub fn settings_heading(
    title: &'static str,
    symbol: IconName,
    theme: WorkspaceTheme,
) -> Stateful<Div> {
    div()
        .id(title)
        .role(Role::Heading)
        .aria_label(title)
        .aria_level(2)
        .flex()
        .items_center()
        .gap_1p5()
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(px(12.))
        .text_color(theme.text)
        .child(Icon::new(symbol).size(px(12.)).text_color(theme.muted))
        .child(title)
}

pub trait ButtonCursorExt {
    fn disabled_with_cursor(self, disabled: bool) -> Self;
}

impl ButtonCursorExt for Button {
    fn disabled_with_cursor(self, disabled: bool) -> Self {
        // Kit applies caller style after its own default cursor, including when disabled.
        let button = self.disabled(disabled);
        if disabled {
            button.cursor_default()
        } else {
            button.cursor_pointer()
        }
    }
}

/// Native equivalents of the workbench tokens in `src/styles/_tokens.scss`.
#[derive(Clone, Copy)]
pub struct WorkspaceTheme {
    pub background: Hsla,
    pub chrome: Hsla,
    pub panel: Hsla,
    pub panel_alt: Hsla,
    pub control: Hsla,
    pub border: Hsla,
    pub border_soft: Hsla,
    pub border_strong: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub accent: Hsla,
    pub accent_on: Hsla,
    pub accent_hover: Hsla,
    pub accent_active: Hsla,
    pub accent_soft: Hsla,
    pub accent_focus: Hsla,
    pub info: Hsla,
    pub success: Hsla,
    pub warn: Hsla,
    pub warn_soft: Hsla,
    pub danger: Hsla,
    pub danger_soft: Hsla,
    pub hover: Hsla,
    pub active: Hsla,
    pub button_hover: Hsla,
    pub button_active: Hsla,
    pub scrim: Hsla,
    pub terminal_bg: Hsla,
    pub terminal_fg: Hsla,
    pub terminal_muted: Hsla,
    pub terminal_border: Hsla,
    pub terminal_overlay: Hsla,
    pub terminal_hover: Hsla,
    pub terminal_focus: Hsla,
}

impl WorkspaceTheme {
    pub fn light() -> Self {
        Self {
            background: color(0xfafafa),
            chrome: color(0xf6f6f6),
            panel: color(0xffffff),
            panel_alt: color(0xf7f7f8),
            control: color(0xffffff),
            border: color(0xe7e7e8),
            border_soft: color(0xeeeeef),
            border_strong: color(0xd4d4d6),
            text: color(0x111114),
            muted: color(0x6b6b72),
            accent: color(0x2c5fe5),
            accent_on: color(0xffffff),
            accent_hover: color(0x1e4fd4),
            accent_active: color(0x1845c4),
            accent_soft: color(0xe8efff),
            accent_focus: color(0xcfdaff),
            info: color(0x0a7b9c),
            success: color(0x15a34a),
            warn: color(0xc8780c),
            warn_soft: color(0xfbeed1),
            danger: color(0xd43a3a),
            danger_soft: color(0xfae0e0),
            hover: color(0).opacity(0.04),
            active: color(0).opacity(0.07),
            button_hover: color(0).opacity(0.08),
            button_active: color(0).opacity(0.12),
            scrim: color(0x111111).opacity(0.45),
            terminal_bg: color(DEFAULT_TERMINAL_BG),
            terminal_fg: color(DEFAULT_TERMINAL_FG),
            terminal_muted: color(0xffffff).opacity(0.49),
            terminal_border: color(0xffffff).opacity(0.08),
            terminal_overlay: color(0x11151f),
            terminal_hover: color(0xffffff).opacity(0.07),
            terminal_focus: color(0x6cb6ff),
        }
    }

    pub fn dark() -> Self {
        // sRGB equivalents of the app's OKLCH surface levels.
        Self {
            background: color(0x0d1218),
            chrome: color(0x151b21),
            panel: color(0x1a2026),
            panel_alt: color(0x1f252b),
            control: color(0x232a30),
            border: color(0xffffff).opacity(0.10),
            border_soft: color(0xffffff).opacity(0.06),
            border_strong: color(0xffffff).opacity(0.18),
            text: color(0xffffff).opacity(0.95),
            muted: color(0xffffff).opacity(0.55),
            accent: color(0x4d7cff),
            accent_hover: color(0x6691ff),
            accent_active: color(0x4070ec),
            accent_soft: color(0x4d7cff).opacity(0.16),
            accent_focus: color(0x4d7cff).opacity(0.28),
            info: color(0x4cb8d6),
            success: color(0x4cc77d),
            warn: color(0xe6a33a),
            warn_soft: color(0xe6a33a).opacity(0.16),
            danger: color(0xef6660),
            danger_soft: color(0xef6660).opacity(0.16),
            hover: color(0xffffff).opacity(0.05),
            active: color(0xffffff).opacity(0.08),
            button_hover: color(0xffffff).opacity(0.10),
            button_active: color(0xffffff).opacity(0.15),
            scrim: color(0).opacity(0.55),
            terminal_overlay: color(0x0c1018),
            ..Self::light()
        }
    }

    pub fn read(cx: &App) -> Self {
        if cx.theme().is_dark() {
            Self::dark()
        } else {
            Self::light()
        }
    }

    pub fn button_style(self, cx: &App) -> ButtonCustomVariant {
        ButtonCustomVariant::new(cx)
            .foreground(self.text)
            .hover(self.button_hover)
            .active(self.button_active)
    }

    pub fn apply(mode: ThemeMode, cx: &mut App) {
        Theme::change(mode, None, cx);
        let palette = Self::read(cx);
        Theme::update(cx, |theme| {
            theme.font_family = UI_FONT.into();
            theme.mono_font_family = MONO_FONT.into();
            theme.colors.title_bar = palette.chrome;
            theme.colors.title_bar_border = palette.border;
            theme.colors.background = palette.panel;
            theme.colors.foreground = palette.text;
            theme.colors.overlay = palette.scrim;
            theme.colors.border = palette.border;
            theme.colors.input = palette.border;
            theme.colors.ring = palette.accent;
            theme.colors.caret = palette.accent;
            theme.colors.selection = palette.accent_focus;
            theme.colors.accent = palette.accent_soft;
            theme.colors.accent_foreground = palette.text;
            theme.colors.muted = palette.panel_alt;
            theme.colors.muted_foreground = palette.muted;
            theme.colors.primary = palette.accent;
            theme.colors.primary_foreground = palette.accent_on;
            theme.colors.primary_hover = palette.accent_hover;
            theme.colors.primary_active = palette.accent_active;
            theme.colors.button_primary = palette.accent;
            theme.colors.button_primary_foreground = palette.accent_on;
            theme.colors.button_primary_hover = palette.accent_hover;
            theme.colors.button_primary_active = palette.accent_active;
            theme.colors.button_danger = palette.danger;
            theme.colors.button_danger_foreground = palette.accent_on;
            theme.colors.button_danger_hover = palette.danger.opacity(0.86);
            theme.colors.button_danger_active = palette.danger.opacity(0.76);
            theme.colors.secondary = palette.panel_alt;
            theme.colors.secondary_foreground = palette.text;
            theme.colors.secondary_hover = palette.hover;
            theme.colors.secondary_active = palette.active;
        });
    }
}

fn color(hex: u32) -> Hsla {
    rgb(hex).into()
}
