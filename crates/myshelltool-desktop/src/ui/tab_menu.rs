use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::{Context, PromptLevel, WeakEntity, Window};
use std::collections::HashSet;

use super::{Session, SessionState, Workbench};

#[derive(Clone, Copy)]
enum TabScope {
    Others,
    Right,
    Current,
}

pub(super) fn fill(
    menu: PopupMenu,
    owner: WeakEntity<Workbench>,
    id: usize,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(view) = owner.upgrade() else {
        return menu;
    };
    let sessions = &view.read(cx).sessions;
    let Some(index) = sessions.iter().position(|tab| tab.id == id) else {
        return menu;
    };
    let item = |label, scope, enabled: bool| {
        let owner = owner.clone();
        PopupMenuItem::new(label)
            .disabled(!enabled)
            .on_click(move |_, window, cx| {
                let _ = owner.update(cx, |view, cx| {
                    view.request_close_tabs(id, scope, window, cx);
                });
            })
    };
    let copy_owner = owner.clone();
    menu.item(
        PopupMenuItem::new("复制主机地址").on_click(move |_, _, cx| {
            let _ = copy_owner.update(cx, |view, cx| view.copy_session_address(id, cx));
        }),
    )
    .separator()
    .item(item("关闭其他标签", TabScope::Others, sessions.len() > 1))
    .item(item(
        "关闭右侧标签",
        TabScope::Right,
        index + 1 < sessions.len(),
    ))
    .item(item("关闭此标签", TabScope::Current, true).danger())
}

fn selected_tabs(
    tabs: impl IntoIterator<Item = usize>,
    anchor: usize,
    scope: TabScope,
) -> Vec<usize> {
    let tabs: Vec<_> = tabs.into_iter().collect();
    let Some(at) = tabs.iter().position(|id| *id == anchor) else {
        return Vec::new();
    };
    match scope {
        TabScope::Others => tabs.into_iter().filter(|id| *id != anchor).collect(),
        TabScope::Right => tabs[at + 1..].to_vec(),
        TabScope::Current => vec![anchor],
    }
}

fn live(tab: &Session) -> bool {
    tab.transport.is_some() || matches!(tab.state, SessionState::ReconnectWaiting(_))
}

impl Workbench {
    pub(super) fn request_close_current_tab(
        &mut self,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_close_tabs(id, TabScope::Current, window, cx);
    }

    fn request_close_tabs(
        &mut self,
        anchor: usize,
        scope: TabScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing_drafts || self.closing_prompt.is_some() {
            return;
        }
        let targets = selected_tabs(self.sessions.iter().map(|tab| tab.id), anchor, scope);
        if targets.is_empty() || self.tabs_blocked(&targets, cx) {
            return;
        }
        let approved_live: HashSet<_> = self
            .sessions
            .iter()
            .filter(|tab| targets.contains(&tab.id) && live(tab))
            .map(|tab| tab.id)
            .collect();
        if approved_live.is_empty() {
            for id in targets {
                self.close_tab(id, window, cx);
            }
            return;
        }
        let detail = format!(
            "将关闭 {} 个标签并断开其中 {} 个活跃连接。",
            targets.len(),
            approved_live.len()
        );
        let choice = window.prompt(
            PromptLevel::Warning,
            "关闭所选会话标签",
            Some(&detail),
            &["保留标签", "断开并关闭"],
            cx,
        );
        self.closing_prompt = Some(cx.spawn_in(window, async move |view, cx| {
            let answer = choice.await.ok();
            let _ = view.update_in(cx, |view, window, cx| {
                view.closing_prompt = None;
                if answer != Some(1) || view.tabs_blocked(&targets, cx) {
                    return;
                }
                let changed = view.sessions.iter().any(|tab| {
                    targets.contains(&tab.id) && live(tab) && !approved_live.contains(&tab.id)
                });
                if changed {
                    view.window_notice = Some("确认期间有标签开始连接。请核对后重新关闭。");
                    cx.notify();
                    return;
                }
                for id in targets {
                    view.close_tab(id, window, cx);
                }
            });
        }));
    }

    fn tabs_blocked(&mut self, targets: &[usize], cx: &mut Context<Self>) -> bool {
        let editor = self.editor.read(cx);
        let busy = self.handoff.is_some()
            || editor.has_unsaved(cx)
            || editor.has_pending_operations(cx)
            || self
                .sessions
                .iter()
                .filter(|tab| targets.contains(&tab.id))
                .any(|tab| {
                    !tab.files.read(cx).can_detach_for_handoff()
                        || !tab.terminal.read(cx).can_detach_for_handoff()
                        || tab
                            .tunnels
                            .as_ref()
                            .is_some_and(|panel| !panel.read(cx).can_detach_for_handoff())
                });
        if busy {
            self.window_notice = Some("请先结束文件或会话操作并保存编辑，再关闭这些标签。");
            cx.notify();
        }
        busy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_menu_uses_visual_order_and_a_stale_anchor_cannot_close_tabs() {
        let ordered = [42, 8, 17, 1];
        assert_eq!(selected_tabs(ordered, 8, TabScope::Right), [17, 1]);
        assert_eq!(selected_tabs(ordered, 8, TabScope::Others), [42, 17, 1]);
        assert_eq!(selected_tabs(ordered, 8, TabScope::Current), [8]);
        assert!(selected_tabs(ordered, 7, TabScope::Others).is_empty());
        assert!(selected_tabs(ordered, 1, TabScope::Right).is_empty());
    }
}
