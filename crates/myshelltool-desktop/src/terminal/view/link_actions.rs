use std::ops::RangeInclusive;

use gpui_kit::component::{WindowExt, button::ButtonVariants, label::Label};
use gpui_kit::{
    App, Context, InteractiveElement, Modifiers, ParentElement, Pixels, Point, Role,
    StatefulInteractiveElement, Styled, Window, div, px,
};

use crate::{
    dialog_style::{dialog_body, dialog_footer, workbench_dialog},
    theme::{MONO_FONT, WorkspaceTheme, pointer_button},
};

use super::{Geometry, Link, TerminalView};

#[derive(Clone, PartialEq)]
pub(super) struct Target {
    link: Link,
    point: alacritty_terminal::index::Point,
    geometry: Geometry,
    revision: u64,
    offset: usize,
}

pub(super) struct Click {
    pub(super) target: Target,
    pub(super) position: Point<Pixels>,
    pub(super) dragged: bool,
}

#[cfg(feature = "test-support")]
pub type TestOpener = std::rc::Rc<dyn Fn(&str)>;

pub(super) fn link_modifiers(modifiers: Modifiers) -> bool {
    modifiers.control
        && !(modifiers.shift || modifiers.alt || modifiers.platform || modifiers.function)
}

impl TerminalView {
    pub fn invalidate_web_links(&mut self) {
        self.web_revision = self.web_revision.wrapping_add(1);
        self.web_click = None;
    }

    #[cfg(feature = "test-support")]
    pub fn set_web_link_test_opener(&mut self, opener: TestOpener) {
        self.web_test_opener = Some(opener);
    }

    #[cfg(feature = "test-support")]
    pub fn web_link_exists_at_for_test(&self, position: Point<Pixels>, window: &Window) -> bool {
        self.web_target(position, window).is_some()
    }

    pub(super) fn web_target(&self, position: Point<Pixels>, window: &Window) -> Option<Target> {
        if !self.focus.is_focused(window)
            || !window.is_window_active()
            || self.web_dialog.is_some()
            || !self.accepts_workbench_shortcut()
            || self.middle_scroll_anchor.is_some()
            || self.search.as_ref().is_some_and(|search| search.visible)
        {
            return None;
        }
        let geometry = self.geometry.get()?;
        let point = geometry.link_cell(position, &self.terminal)?;
        let link = self.terminal.web_link_at(point)?;
        Some(Target {
            link,
            point,
            geometry,
            revision: self.web_revision,
            offset: self.terminal.grid.grid().display_offset(),
        })
    }

    pub(super) fn review_web_target(
        &mut self,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.web_dialog.is_some()
            || !self.focus.is_focused(window)
            || !self.web_target_current(&target, window)
        {
            return;
        }
        let entity = cx.weak_entity();
        let address = target.link.url.to_string();
        let width = (window.viewport_size().width - px(32.)).min(px(620.));
        let id = window.open_dialog(cx, move |dialog, _, cx| {
            let theme = WorkspaceTheme::read(cx);
            let cancel = entity.clone();
            let approve = entity.clone();
            let target = target.clone();
            workbench_dialog(dialog, width, theme)
                .title("在默认浏览器中打开网页？")
                .keyboard(false)
                .close_button(false)
                .child(
                    dialog_body(theme)
                        .child(Label::new("请核对终端中显示的目标地址。"))
                        .child(
                            div()
                                .id("terminal-link-address")
                                .role(Role::Label)
                                .aria_value(address.clone())
                                .max_h(px(190.))
                                .overflow_y_scroll()
                                .rounded(px(6.))
                                .bg(theme.panel_alt)
                                .px_3()
                                .py_2()
                                .font_family(MONO_FONT)
                                .text_sm()
                                .children(address.as_bytes().chunks(42).filter_map(|chunk| {
                                    std::str::from_utf8(chunk)
                                        .ok()
                                        .map(|chunk| div().child(chunk.to_owned()))
                                })),
                        ),
                )
                .footer(
                    dialog_footer(theme)
                        .child(
                            pointer_button("terminal-link-cancel")
                                .label("取消")
                                .outline()
                                .on_click(move |_, window, cx| {
                                    if cancel
                                        .update(cx, |view, cx| view.finish_web_dialog(window, cx))
                                        .is_err()
                                    {
                                        window.close_dialog(cx);
                                    }
                                }),
                        )
                        .child(
                            pointer_button("terminal-link-accept")
                                .label("打开网页")
                                .primary()
                                .on_click(move |_, window, cx| {
                                    if approve
                                        .update(cx, |view, cx| {
                                            view.finish_web_dialog(window, cx);
                                            if view.web_target_current(&target, window) {
                                                view.open_web_url(target.link.url.as_str(), cx);
                                            }
                                        })
                                        .is_err()
                                    {
                                        window.close_dialog(cx);
                                    }
                                }),
                        ),
                )
        });
        self.web_dialog = Some(id);
    }

    fn finish_web_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.web_dialog.take() {
            window.close_dialog_by_id(dialog, cx);
        }
    }

    fn web_target_current(&self, target: &Target, window: &Window) -> bool {
        window.is_window_active()
            && self.accepts_workbench_shortcut()
            && self.web_revision == target.revision
            && self.geometry.get() == Some(target.geometry)
            && self.terminal.grid.grid().display_offset() == target.offset
            && self.terminal.web_link_at(target.point).as_ref() == Some(&target.link)
    }

    fn open_web_url(&self, url: &str, cx: &App) {
        #[cfg(feature = "test-support")]
        {
            let _ = cx;
            if let Some(open) = &self.web_test_opener {
                open(url);
            }
        }
        #[cfg(not(feature = "test-support"))]
        {
            let _ = cx;
            open_default_browser(url);
        }
    }

    pub(super) fn hovered_web_link(
        &self,
        window: &Window,
    ) -> Option<RangeInclusive<alacritty_terminal::index::Point>> {
        if !link_modifiers(window.modifiers())
            || self.selection_dragging
            || self.remote_mouse_button.is_some()
            || (self.mouse_reporting
                && self.terminal.grid.grid().display_offset() == 0
                && self
                    .terminal
                    .grid
                    .mode()
                    .intersects(alacritty_terminal::term::TermMode::MOUSE_MODE))
        {
            return None;
        }
        self.web_target(window.mouse_position(), window)
            .map(|target| target.link.first..=target.link.last)
    }
}

#[cfg(all(windows, not(feature = "test-support")))]
fn open_default_browser(url: &str) {
    let url: Vec<_> = url.encode_utf16().chain(Some(0)).collect();
    let operation = [111u16, 112, 101, 110, 0];
    // The target is a revalidated http(s) URL with no NULs. ShellExecute uses
    // the registered default browser; unlike GPUI's wrapper, no URL is logged.
    unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            url.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
        );
    }
}

#[cfg(all(not(windows), not(feature = "test-support")))]
fn open_default_browser(url: &str) {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    // Use one literal argument, no shell expansion or diagnostic echo.
    let _ = std::process::Command::new(opener)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|mut child| {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        });
}
