use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::{Context, WeakEntity, Window};

use super::{TerminalAction, TerminalEvent, TerminalView};

pub(super) fn fill(
    menu: PopupMenu,
    terminal: WeakEntity<TerminalView>,
    window: &Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(view) = terminal.upgrade() else {
        return menu;
    };
    let state = view.read(cx);
    let can_act = state.accepts_workbench_shortcut();
    let has_selection = state
        .terminal
        .grid
        .selection_to_string()
        .is_some_and(|selection| !selection.is_empty());
    let item = |label, action, enabled: bool| {
        let terminal = terminal.clone();
        PopupMenuItem::new(label)
            .disabled(!enabled)
            .on_click(move |_, window, cx| {
                let _ = terminal.update(cx, |view, cx| {
                    view.run_terminal_action(action, window, cx);
                });
            })
    };
    let target = state.web_target(window.mouse_position(), window);
    let web_terminal = terminal.clone();
    let menu = menu
        .item(item(
            "复制选中",
            TerminalAction::Copy,
            can_act && has_selection,
        ))
        .item(item("粘贴", TerminalAction::Paste, can_act))
        .item(item("清屏", TerminalAction::Clear, can_act))
        .item(item("搜索终端内容", TerminalAction::Find, can_act))
        .separator()
        .item(
            PopupMenuItem::new("复制主机地址")
                .disabled(!can_act)
                .on_click(move |_, _, cx| {
                    let _ = terminal.update(cx, |view, cx| {
                        if view.accepts_workbench_shortcut() {
                            cx.emit(TerminalEvent::CopyHost);
                        }
                    });
                }),
        );
    if let Some(target) = target {
        menu.separator()
            .item(
                PopupMenuItem::new("核对并打开网页…").on_click(move |_, window, cx| {
                    let terminal = web_terminal.clone();
                    let target = target.clone();
                    // The popup restores terminal focus during dismiss, after this handler.
                    window.defer(cx, move |window, cx| {
                        let _ = terminal
                            .update(cx, |view, cx| view.review_web_target(target, window, cx));
                    });
                }),
            )
    } else {
        menu
    }
}
