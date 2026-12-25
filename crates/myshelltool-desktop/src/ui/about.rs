use std::rc::Rc;

use gpui_kit::{App, AppContext, Entity};
use myshelltool_desktop::update_panel::{UpdatePanel, UpdatePanelEvent};

use super::Desktop;

impl Desktop {
    pub(super) fn about_panel(self: &Rc<Self>, cx: &mut App) -> Entity<UpdatePanel> {
        if let Some(panel) = self.update_panel.borrow().clone() {
            return panel;
        }
        let isolated = self.profile.is_some();
        let installed = !isolated && crate::installation::is_managed_install();
        let runtime = self.runtime.handle().clone();
        let panel = cx.new(|cx| UpdatePanel::new(runtime, installed, isolated, cx));
        let desktop = Rc::downgrade(self);
        let subscription = cx.subscribe(&panel, move |panel, event, cx| {
            let UpdatePanelEvent::InstallRequested { installer, window } = event;
            let Some(desktop) = desktop.upgrade() else {
                return;
            };
            if desktop.upgrading.get()
                || desktop.profile.is_some()
                || !crate::installation::is_managed_install()
                || !desktop.idle_for_upgrade(*window, cx)
            {
                panel.update(cx, |panel, cx| {
                    panel.report_install_blocked(
                        "请断开所有工作区的会话，等待传输和同步结束，保存编辑与设置修改。关闭其他窗口的设置页后，再安装更新。",
                        cx,
                    )
                });
                return;
            }
            desktop.upgrading.set(true);
            match installer.launch_verified() {
                Ok(_child) => cx.quit(),
                Err(error) => {
                    desktop.upgrading.set(false);
                    panel.update(cx, |panel, cx| {
                        panel.report_install_blocked(error.to_string(), cx)
                    });
                }
            }
        });
        *self.update_events.borrow_mut() = Some(subscription);
        *self.update_panel.borrow_mut() = Some(panel.clone());
        panel.update(cx, UpdatePanel::start_silent_check);
        panel
    }
}
