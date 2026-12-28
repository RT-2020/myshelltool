use myshelltool_core::ConnectionAsset;
use std::net::IpAddr;

use super::Target;
pub(super) use myshelltool_desktop::gateway_asset::is_gateway_asset;

pub(super) fn is_gateway_target(asset: &ConnectionAsset, target: &Target) -> bool {
    if !is_gateway_asset(asset) || asset.port != target.port || asset.username != target.username {
        return false;
    }
    let lhs = asset.host.parse::<IpAddr>();
    let rhs = target.host.parse::<IpAddr>();
    match (lhs, rhs) {
        (Ok(lhs), Ok(rhs)) => lhs == rhs,
        (Err(_), Err(_)) => asset.host.eq_ignore_ascii_case(&target.host),
        _ => false,
    }
}

#[cfg(all(feature = "gateway", windows))]
impl super::Workbench {
    pub(super) fn open_gateway_for_jump(
        &mut self,
        select_for_editor: bool,
        source: Option<myshelltool_desktop::gateway_discovery::Candidate>,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Self>,
    ) {
        use gpui_kit::AppContext;
        use myshelltool_desktop::gateway_panel::{GatewayPanel, GatewayPanelEvent};

        if self.gateway_panel.is_none() {
            let Ok(directory) = self
                .asset_book
                .data_directory()
                .map(std::path::Path::to_path_buf)
            else {
                self.window_notice = Some("无法打开原生资产目录，网关向导未启动。");
                cx.notify();
                return;
            };
            let runtime = self.runtime.handle().clone();
            let panel = cx.new(|cx| GatewayPanel::new(runtime, directory, window, cx));
            self.gateway_events = Some(cx.subscribe(&panel, |view, _, event, cx| match event {
                GatewayPanelEvent::AssetSaved { id, select_for_editor, source } => {
                    if view.asset_book.refresh().is_err() {
                        view.window_notice = Some("网关资产已保存，但无法刷新当前工作台。");
                    } else {
                        if let Some(candidate) = source
                            && let Err(error) = view.link_discovered_relay(id, candidate)
                        {
                            view.jump_center.error = Some(error);
                            view.window_notice = Some("入口已保存，局域网网关关联未写入。可在发现页重新关联。");
                        }
                        if *select_for_editor
                            && let Some(asset) = crate::jump_settings::unique_asset(&view.asset_book.entries().assets, id)
                        {
                            let entry = crate::jump_settings::EntryIdentity::of(asset);
                            view.set_editor_jump(super::asset_editor::JumpChoice::Entry(entry), cx);
                        }
                        view.publish_assets_changed(cx);
                    }
                    cx.notify();
                }
            }));
            self.gateway_panel = Some(panel);
        }
        if let Some(panel) = &self.gateway_panel {
            panel.update(cx, |view, cx| view.show(select_for_editor, source, window, cx));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_guard_only_matches_the_full_known_connection_identity() {
        let mut asset = crate::assets::asset_metadata(
            "gateway-fixture".into(),
            "synthetic gateway".into(),
            "2001:0db8::1".into(),
            4123,
            "jump-role".into(),
            String::new(),
        );
        asset.tags.push("gateway".into());
        let mut address = Target {
            host: "2001:db8::1".into(),
            port: 4123,
            username: "jump-role".into(),
        };
        assert!(is_gateway_target(&asset, &address));
        address.port = 22;
        assert!(!is_gateway_target(&asset, &address));
        address.port = 4123;
        address.username = "different-role".into();
        assert!(!is_gateway_target(&asset, &address));
        address.username = "jump-role".into();
        asset.tags = vec!["gateway-backup".into()];
        assert!(!is_gateway_target(&asset, &address));
    }
}
