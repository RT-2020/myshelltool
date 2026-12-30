#[cfg(any(feature = "mcp", feature = "sync"))]
use gpui_kit::AnyElement;
use gpui_kit::Context;
#[cfg(feature = "mcp")]
use gpui_kit::Entity;
#[cfg(any(feature = "mcp", feature = "sync"))]
use gpui_kit::{AppContext, IntoElement, Window};

use super::Workbench;

#[cfg(feature = "sync")]
pub(super) fn owns_automatic_sync(is_main: bool, test_profile: bool) -> bool {
    is_main && !test_profile
}

#[cfg(feature = "mcp")]
pub(super) fn owns_automatic_mcp(is_main: bool, test_profile: bool) -> bool {
    is_main && !test_profile
}

#[cfg(feature = "mcp")]
fn mcp_connected_session(view: &Workbench, id: usize) -> Option<&super::Session> {
    if view.active_id != Some(id) {
        return None;
    }
    view.sessions.iter().find(|session| {
        session.id == id
            && matches!(session.state, super::SessionState::Connected)
            && session
                .transport
                .as_ref()
                .is_some_and(|transport| transport.is_active())
    })
}

#[cfg(feature = "mcp")]
fn current_mcp_session(view: &Workbench, id: usize) -> Option<&super::Session> {
    let session = mcp_connected_session(view, id)?;
    let proof = view.mcp_asset_proof.as_ref()?;
    (view.mcp_session == Some(id)
        && session.transport.as_ref()?.accepted_host_key().as_ref() == Some(&proof.host_key)
        && !proof.is_revoked())
    .then_some(session)
}

#[cfg(feature = "mcp")]
fn verified_mcp_session(view: &Workbench, id: usize) -> Option<&super::Session> {
    current_mcp_session(view, id).filter(|_| {
        view.mcp_asset_proof
            .as_ref()
            .is_some_and(|proof| proof.is_current())
    })
}

impl Workbench {
    #[cfg(feature = "sync")]
    pub(super) fn ensure_sync_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use myshelltool_desktop::sync_panel::{SyncPanel, SyncPanelEvent};
        if self.sync_panel.is_none() {
            let directory = self
                .asset_book
                .data_directory()
                .ok()
                .map(std::path::Path::to_path_buf);
            let desktop = std::rc::Rc::downgrade(&self.desktop);
            let owner = window.window_handle();
            let panel = cx.new(|cx| {
                SyncPanel::new(
                    self.runtime.handle().clone(),
                    directory,
                    !self.test_profile,
                    owns_automatic_sync(self.is_main, self.test_profile),
                    move |cx| {
                        desktop
                            .upgrade()
                            .is_none_or(|desktop| desktop.blocks_automatic_sync(owner, cx))
                    },
                    window,
                    cx,
                )
            });
            self.sync_events = Some(cx.subscribe(&panel, |view, _, event, cx| match event {
                SyncPanelEvent::AssetsChanged => {
                    if view.asset_book.refresh().is_err() {
                        #[cfg(feature = "mcp")]
                        view.refresh_mcp_asset_context(cx);
                        view.window_notice = Some("同步完成，但无法刷新本地资产。");
                    } else {
                        view.publish_assets_changed(cx);
                    }
                    cx.notify();
                }
            }));
            self.sync_panel = Some(panel);
        }
    }

    #[cfg(all(feature = "sync", test))]
    pub(super) fn open_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_sync_panel(window, cx);
        if let Some(panel) = &self.sync_panel {
            panel.update(cx, |panel, cx| panel.show(window, cx));
        }
    }

    #[cfg(feature = "sync")]
    pub(super) fn show_settings_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_sync_panel(window, cx);
        if let Some(panel) = &self.sync_panel {
            panel.update(cx, |panel, cx| panel.show_embedded(window, cx));
        }
    }

    #[cfg(feature = "sync")]
    pub(super) fn hide_settings_sync(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.sync_panel
            .as_ref()
            .is_none_or(|panel| panel.update(cx, |panel, cx| panel.hide_embedded(window, cx)))
    }

    #[cfg(feature = "sync")]
    pub(super) fn settings_sync_content(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let panel = self.sync_panel.as_ref()?;
        panel
            .read(cx)
            .is_embedded()
            .then(|| panel.clone().into_any_element())
    }

    #[cfg(feature = "mcp")]
    pub(super) fn ensure_mcp_running(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.prepare_mcp_panel(window, cx) {
            panel.update(cx, |panel, cx| panel.start_auto(window, cx));
        }
    }

    #[cfg(feature = "mcp")]
    pub(super) fn stop_mcp_for_shutdown(&mut self, cx: &mut Context<Self>) {
        self.revoke_mcp_session(cx);
        if let Some(panel) = &self.mcp_panel {
            panel.update(cx, |panel, cx| panel.stop_for_shutdown(cx));
        }
    }

    #[cfg(feature = "mcp")]
    pub(super) fn mcp_status_button(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::component::button::Button> {
        use super::controls::TEXT_CHROME;
        use gpui_kit::{ParentElement, Styled, component::button::ButtonVariants, div, px};
        use myshelltool_desktop::mcp_panel::McpAvailability;
        use myshelltool_desktop::theme::{MONO_FONT, WorkspaceTheme, pointer_button};

        let theme = WorkspaceTheme::read(cx);
        let state = self
            .mcp_panel
            .as_ref()
            .map_or(McpAvailability::Unavailable, |panel| {
                panel.read(cx).availability()
            });
        let (label, tip, dot_color) = match state {
            McpAvailability::Available => (
                "MCP 可用",
                "MCP 服务运行中，点击打开 MCP 面板",
                theme.success,
            ),
            McpAvailability::Starting => (
                "MCP 启停中",
                "MCP 服务正在启动或停止，点击打开 MCP 面板",
                theme.info,
            ),
            McpAvailability::Checking => (
                "MCP 检查中",
                "正在核对 MCP 回环服务健康状态，点击打开 MCP 面板",
                theme.info,
            ),
            McpAvailability::Unavailable => (
                "MCP 不可用",
                "MCP 服务未启动或健康检查未通过，点击打开 MCP 面板",
                theme.warn,
            ),
        };
        let style = theme
            .button_style(cx)
            .foreground(theme.muted)
            .hover_foreground(theme.text)
            .hover(theme.hover)
            .active(theme.active);
        Some(
            pointer_button("statusbar-mcp-status")
                .h(px(19.))
                .px_2()
                .flex_shrink_0()
                .rounded(px(4.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.panel_alt)
                .text_size(px(TEXT_CHROME))
                .font_family(MONO_FONT)
                .custom(style)
                .accessibility_label(label)
                .tooltip(tip)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(div().size(px(5.)).rounded_full().bg(dot_color))
                        .child(label),
                )
                .on_click(cx.listener(|view, _, window, cx| view.open_mcp(window, cx))),
        )
    }

    #[cfg(not(feature = "mcp"))]
    pub(super) fn mcp_status_button(
        &self,
        _cx: &mut Context<Self>,
    ) -> Option<gpui_kit::component::button::Button> {
        None
    }

    #[cfg(feature = "mcp")]
    pub(super) fn open_mcp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .mcp_panel
            .as_ref()
            .is_some_and(|panel| panel.read(cx).is_embedded())
        {
            return;
        }
        if let Some(panel) = self.prepare_mcp_panel(window, cx) {
            panel.update(cx, |panel, cx| panel.show(window, cx));
        }
    }

    #[cfg(feature = "mcp")]
    pub(super) fn show_settings_mcp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .mcp_panel
            .as_ref()
            .is_some_and(|panel| panel.read(cx).is_presented())
        {
            return;
        }
        if let Some(panel) = self.prepare_mcp_panel(window, cx) {
            panel.update(cx, |panel, cx| panel.show_embedded(cx));
        }
    }

    #[cfg(feature = "mcp")]
    pub(super) fn hide_settings_mcp(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(panel) = &self.mcp_panel {
            panel.update(cx, |panel, cx| panel.hide_embedded(window, cx));
        }
        true
    }

    #[cfg(feature = "mcp")]
    pub(super) fn settings_mcp_content(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let panel = self.mcp_panel.as_ref()?;
        panel
            .read(cx)
            .is_embedded()
            .then(|| panel.clone().into_any_element())
    }

    #[cfg(feature = "mcp")]
    pub(super) fn prepare_mcp_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<myshelltool_desktop::mcp_panel::McpPanel>> {
        use super::mcp_access::{HostTrustProof, McpAssetProof, SavedMcpIdentity};
        use myshelltool_desktop::mcp::{McpScopeAsset, McpScopeStore};
        use myshelltool_desktop::mcp_panel::{
            McpAssetMetadata, McpHostKey, McpPanel, McpSessionAccess,
        };
        let Ok(directory) = self
            .asset_book
            .data_directory()
            .map(std::path::Path::to_path_buf)
        else {
            self.revoke_mcp_session(cx);
            self.window_notice = Some("无法定位 MCP 的独立数据目录。");
            cx.notify();
            return None;
        };
        let panel = self
            .mcp_panel
            .get_or_insert_with(|| {
                cx.new(|cx| {
                    McpPanel::new(self.runtime.handle().clone(), directory.clone(), window, cx)
                })
            })
            .clone();
        if self.mcp_observer.is_none() {
            self.mcp_observer = Some(cx.observe(&panel, |_, _, cx| cx.notify()));
        }
        if self.mcp_scope_watch.is_none() {
            let mut policy = McpScopeStore::for_profile(&directory).subscribe();
            let mut previous = *policy.borrow_and_update();
            self.mcp_scope_watch = Some(cx.spawn(async move |owner, cx| {
                while policy.changed().await.is_ok() {
                    let current = *policy.borrow_and_update();
                    let initial_read = previous == 0 && current == 1;
                    previous = current;
                    if initial_read {
                        continue;
                    }
                    if owner
                        .update(cx, |view, cx| view.revoke_mcp_session(cx))
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
        let store = self.asset_book.reload().ok();
        let super::mcp_access::McpDirectory {
            catalog,
            targets,
            session_identity,
        } = store
            .as_ref()
            .map(|store| self.mcp_directory(store, cx))
            .unwrap_or_default();
        let desktop = std::rc::Rc::downgrade(&self.desktop);
        panel.update(cx, |panel, cx| {
            panel.set_agent_environment(
                self.preferences.transfer_limit,
                std::rc::Rc::new(move |path, cx| {
                    desktop
                        .upgrade()
                        .is_some_and(|app| app.mcp_path_available(path, cx))
                }),
            );
            panel.set_targets(targets, cx);
            panel.set_policy_catalog(catalog, cx);
            panel.refresh_policy_view(window, cx);
        });
        let access = self.active_id.and_then(|id| {
            let session = mcp_connected_session(self, id)?;
            let store = store.as_ref()?;
            let key = session.transport.as_ref()?.accepted_host_key()?;
            let require_persisted_host =
                matches!(session.host_trust, super::sessions::HostTrust::Remembered);
            let mut proof = McpAssetProof::new(
                directory,
                store,
                key,
                self.desktop.mcp_asset_generation.clone(),
                self.desktop.mcp_host_generation.clone(),
                HostTrustProof {
                    identity: self.identity_store.as_ref().ok().cloned(),
                    endpoint: {
                        let mut target = session.target.clone();
                        target.host = super::jump::normalized_host(&target.host);
                        target.endpoint()
                    },
                    require_persisted: require_persisted_host,
                },
            )?;
            let (asset, scope_asset) = match &session.asset_id {
                Some(asset_id) => {
                    let index = super::asset_tree::unique_asset_index(store, asset_id)?;
                    let saved = &store.assets[index];
                    let identity = SavedMcpIdentity::capture(store, saved)?;
                    if super::Target::from_asset(saved) != session.target
                        || session.mcp_identity.as_ref() != Some(&identity)
                    {
                        return None;
                    }
                    let mut scope_asset = McpScopeAsset::from_asset(saved);
                    if let Some((hash, check)) = session_identity {
                        scope_asset = scope_asset.with_identity(hash);
                        proof.catalog_check = Some(check);
                    }
                    let validation = proof.clone();
                    let scope_asset = scope_asset
                        .with_validation(std::sync::Arc::new(move || validation.is_current()));
                    (
                        Some((saved.name.clone(), saved.group.clone(), saved.tags.clone())),
                        Some(scope_asset),
                    )
                }
                None => (None, None),
            };
            let status_owner = cx.weak_entity();
            let verify_owner = status_owner.clone();
            let asset_owner = cx.weak_entity();
            let monitor_owner = cx.weak_entity();
            let diagnostic_owner = cx.weak_entity();
            let directory_owner = cx.weak_entity();
            let file_owner = cx.weak_entity();
            let disk_owner = cx.weak_entity();
            let key_owner = cx.weak_entity();
            let tunnel_owner = cx.weak_entity();
            let transfer_owner = cx.weak_entity();
            let queue_owner = cx.weak_entity();
            let recycle_owner = cx.weak_entity();
            let register_owner = cx.weak_entity();
            Some((
                id,
                proof,
                McpSessionAccess {
                    scope_asset,
                    label: session.target.title(),
                    host: session.target.host.clone(),
                    port: session.target.port,
                    username: session.target.username.clone(),
                    asset: std::rc::Rc::new(move |cx| {
                        let owner = asset_owner.upgrade()?;
                        current_mcp_session(owner.read(cx), id)?;
                        asset.as_ref().map(|(name, group, tags)| McpAssetMetadata {
                            name: name.clone(),
                            group: group.clone(),
                            tags: tags.clone(),
                        })
                    }),
                    is_current: std::rc::Rc::new(move |cx| {
                        status_owner
                            .upgrade()
                            .is_some_and(|owner| current_mcp_session(owner.read(cx), id).is_some())
                    }),
                    verify_current: std::rc::Rc::new(move |cx| {
                        verify_owner
                            .upgrade()
                            .is_some_and(|owner| verified_mcp_session(owner.read(cx), id).is_some())
                    }),
                    monitor: std::rc::Rc::new(move |cx| {
                        let owner = monitor_owner.upgrade()?;
                        current_mcp_session(owner.read(cx), id)?
                            .monitor
                            .read(cx)
                            .mcp_snapshot()
                    }),
                    diagnostic: std::rc::Rc::new(move |cx| {
                        let owner = diagnostic_owner.upgrade()?;
                        let session = current_mcp_session(owner.read(cx), id)?;
                        session
                            .transport
                            .as_ref()
                            .map(|transport| transport.diagnostic_client())
                    }),
                    host_key: std::rc::Rc::new(move |cx| {
                        let owner = key_owner.upgrade()?;
                        let session = current_mcp_session(owner.read(cx), id)?;
                        let key = session.transport.as_ref()?.accepted_host_key()?;
                        let remembered = match session.host_trust {
                            super::sessions::HostTrust::Once => Some(false),
                            super::sessions::HostTrust::Remembered => Some(true),
                            super::sessions::HostTrust::Unavailable => None,
                        };
                        Some(McpHostKey { key, remembered })
                    }),
                    tunnels: std::rc::Rc::new(move |cx| {
                        let owner = tunnel_owner.upgrade()?;
                        let session = current_mcp_session(owner.read(cx), id)?;
                        Some(
                            session
                                .tunnels
                                .as_ref()
                                .map_or_else(Vec::new, |panel| panel.read(cx).mcp_tunnels()),
                        )
                    }),
                    disk_source: std::rc::Rc::new(move |cx| {
                        let owner = disk_owner.upgrade()?;
                        let session = current_mcp_session(owner.read(cx), id)
                            .filter(|session| session.files_open)?;
                        session.files.read(cx).mcp_disk_source()
                    }),
                    directory: std::rc::Rc::new(move |cx| {
                        let owner = directory_owner.upgrade()?;
                        let session = current_mcp_session(owner.read(cx), id)
                            .filter(|session| session.files_open)?;
                        session.files.read(cx).mcp_listing()
                    }),
                    file: std::rc::Rc::new(move |cx| {
                        let owner = file_owner.upgrade()?;
                        let session = current_mcp_session(owner.read(cx), id)
                            .filter(|session| session.files_open)?;
                        session.files.read(cx).mcp_preview()
                    }),
                    transfer_pair: std::rc::Rc::new(move |direction, cx| {
                        let owner = transfer_owner.upgrade()?;
                        let view = owner.read(cx);
                        let session =
                            current_mcp_session(view, id).filter(|session| session.files_open)?;
                        session.files.read(cx).mcp_transfer_pair(direction)
                    }),
                    queue_transfer: std::rc::Rc::new(move |plan, job, window, cx| {
                        let Some(owner) = queue_owner.upgrade() else {
                            return false;
                        };
                        let view = owner.read(cx);
                        let Some(files) = verified_mcp_session(view, id)
                            .filter(|session| session.files_open)
                            .map(|session| session.files.clone())
                        else {
                            return false;
                        };
                        files.update(cx, |files, cx| {
                            files.enqueue_mcp_transfer(plan, job, window, cx)
                        })
                    }),
                    recycle_remote: std::rc::Rc::new(move |directory, path, generation, cx| {
                        let owner = recycle_owner.upgrade()?;
                        let view = owner.read(cx);
                        let session =
                            current_mcp_session(view, id).filter(|session| session.files_open)?;
                        let files = session.files.read(cx);
                        let snapshot = files.mcp_listing()?;
                        if snapshot.generation != generation || snapshot.listing.path != directory {
                            return None;
                        }
                        let entry = snapshot
                            .listing
                            .entries
                            .iter()
                            .find(|entry| entry.path == path)?;
                        if !matches!(
                            entry.kind,
                            myshelltool_desktop::files::EntryKind::File
                                | myshelltool_desktop::files::EntryKind::Directory
                        ) || !myshelltool_desktop::mcp::shareable_path(&entry.path)
                        {
                            return None;
                        }
                        Some((session.transport.as_ref()?.file_client(), entry.kind))
                    }),
                    register_remote_recycle: std::rc::Rc::new(move |receipt, window, cx| {
                        let Some(owner) = register_owner.upgrade() else {
                            return false;
                        };
                        let Some(files) = current_mcp_session(owner.read(cx), id)
                            .map(|session| session.files.clone())
                        else {
                            return false;
                        };
                        files.update(cx, |files, cx| {
                            files.register_mcp_remote_recycle(receipt, window, cx)
                        })
                    }),
                },
            ))
        });
        let active = access.as_ref().map(|(id, _, _)| *id);
        let unchanged = active.is_some_and(|id| verified_mcp_session(self, id).is_some())
            && panel.read(cx).has_session_scope();
        if !unchanged {
            self.revoke_mcp_session(cx);
            if let Some((id, proof, access)) = access {
                self.mcp_session = Some(id);
                self.mcp_asset_proof = Some(proof);
                panel.update(cx, |panel, cx| panel.set_session(Some(access), cx));
            }
        }
        let editor_scope = active.and_then(|id| {
            let session = verified_mcp_session(self, id)?;
            panel
                .read(cx)
                .editor_scope(session.transport.as_ref()?.file_client())
        });
        self.editor.update(cx, |editor, cx| {
            editor.set_mcp_editor_scope(editor_scope, cx)
        });
        #[cfg(all(windows, debug_assertions, feature = "mcp-native-acceptance"))]
        if let Some(fingerprint) = active.and_then(|id| self.mcp_acceptance_fingerprint(id)) {
            panel.update(cx, |panel, cx| {
                panel.enable_native_acceptance(fingerprint, cx)
            });
        }
        Some(panel)
    }

    #[cfg(all(windows, debug_assertions, feature = "mcp-native-acceptance"))]
    fn mcp_acceptance_fingerprint(&self, id: usize) -> Option<String> {
        if !self.is_main || !self.test_profile || self.allow_remote {
            return None;
        }
        let fixture = self.fixture.as_ref()?;
        let session = mcp_connected_session(self, id)?;
        if self.fixture_target().as_ref() != Some(&session.target) {
            return None;
        }
        let key = session.transport.as_ref()?.accepted_host_key()?;
        (key.fingerprint == fixture.fingerprint()).then_some(key.fingerprint)
    }

    #[cfg(feature = "mcp")]
    pub(super) fn revoke_inactive_mcp_session(&mut self, cx: &mut Context<Self>) {
        if self
            .mcp_session
            .is_some_and(|id| current_mcp_session(self, id).is_none())
        {
            self.revoke_mcp_session(cx);
        }
    }

    #[cfg(feature = "mcp")]
    pub(super) fn refresh_mcp_trust(&mut self, cx: &mut Context<Self>) {
        let generation = self.desktop.mcp_host_generation.load(std::sync::atomic::Ordering::Acquire);
        if self.observed_trust_generation != generation {
            self.observed_trust_generation = generation;
            self.refresh_mcp_asset_context(cx);
        }
    }

    #[cfg(feature = "mcp")]
    pub(super) fn refresh_mcp_asset_context(&mut self, cx: &mut Context<Self>) {
        if self.mcp_asset_proof.as_ref().is_some_and(|proof| {
            self.asset_book.load_error().is_some() || !proof.matches(self.asset_book.entries())
        }) {
            self.revoke_mcp_session(cx);
        }
        if let Some(panel) = &self.mcp_panel {
            let next = if self.asset_book.load_error().is_none() {
                self.mcp_directory(self.asset_book.entries(), cx)
            } else {
                Default::default()
            };
            panel.update(cx, |panel, cx| {
                panel.set_targets(next.targets, cx);
                panel.set_policy_catalog(next.catalog, cx)
            });
        }
    }

    #[cfg(feature = "mcp")]
    pub(super) fn revoke_mcp_session(&mut self, cx: &mut Context<Self>) {
        let active = self.mcp_session.take().is_some();
        if let Some(proof) = self.mcp_asset_proof.take() {
            proof.revoke();
        }
        if active {
            if let Some(panel) = &self.mcp_panel {
                panel.update(cx, |panel, cx| panel.set_session(None, cx));
            }
            self.editor
                .update(cx, |editor, cx| editor.set_mcp_editor_scope(None, cx));
        }
    }
}

#[cfg(all(any(feature = "sync", feature = "mcp"), test))]
mod tests {
    #[cfg(feature = "sync")]
    #[test]
    fn only_the_main_nonisolated_workbench_owns_automatic_sync() {
        use super::owns_automatic_sync;
        assert!(owns_automatic_sync(true, false));
        assert!(!owns_automatic_sync(true, true));
        assert!(!owns_automatic_sync(false, false));
        assert!(!owns_automatic_sync(false, true));
    }

    #[cfg(feature = "mcp")]
    #[test]
    fn only_the_main_nonisolated_workbench_owns_automatic_mcp() {
        use super::owns_automatic_mcp;
        assert!(owns_automatic_mcp(true, false));
        assert!(!owns_automatic_mcp(true, true));
        assert!(!owns_automatic_mcp(false, false));
        assert!(!owns_automatic_mcp(false, true));
    }
}
