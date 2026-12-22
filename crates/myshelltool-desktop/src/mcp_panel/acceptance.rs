use gpui_kit::{AnyElement, Context, Task, Window};
use tokio_util::task::AbortOnDropHandle;

use crate::theme::{ButtonCursorExt, pointer_button};

use crate::{
    files::EntryKind,
    mcp::{FixtureReply, FixtureRequest, is_fixture_profile, shareable_path},
};

use super::*;

pub(super) struct State {
    fingerprint: String,
    worker: Option<Task<()>>,
    last_label: Option<&'static str>,
    result: Option<FixtureReply>,
}

impl McpPanel {
    /// The workbench calls this only after a live SSH session proves the key
    /// of its own loopback fixture in a local-only isolated profile.
    pub fn enable_native_acceptance(&mut self, fingerprint: String, cx: &mut Context<Self>) {
        if self.acceptance.is_none()
            && self.instance.is_none()
            && self.pending.is_none()
            && is_fixture_profile(&self.directory)
        {
            self.acceptance = Some(State {
                fingerprint,
                worker: None,
                last_label: None,
                result: None,
            });
            cx.notify();
        }
    }

    fn fixture_scope_is_current(&self, cx: &App) -> bool {
        let Some(state) = &self.acceptance else {
            return false;
        };
        self.scope.as_ref().is_some_and(|scope| {
            scope.source.host == "127.0.0.1"
                && (scope.source.is_current)(cx)
                && (scope.source.host_key)(cx)
                    .is_some_and(|host| host.key.fingerprint == state.fingerprint)
        })
    }

    fn fixture_recycle_target(&self, cx: &App) -> Option<(String, String, u64)> {
        let scope = self.scope.as_ref()?;
        let (selected, generation) = scope.directory.as_ref()?;
        let snapshot = (scope.source.directory)(cx)
            .filter(|source| &source.listing.path == selected && source.generation == *generation)?;
        let entry = snapshot
            .listing
            .entries
            .iter()
            .find(|entry| entry.path == "/demo/hello.txt" && entry.kind == EntryKind::File)
            .or_else(|| {
                snapshot.listing.entries.iter().find(|entry| {
                    entry.kind == EntryKind::File && shareable_path(&entry.path)
                })
            })?;
        Some((scope.id.clone(), entry.path.clone(), snapshot.generation))
    }

    fn send_fixture_request(
        &mut self,
        spec: FixtureRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.fixture_scope_is_current(cx) {
            return;
        }
        let (Some(state), Some(instance)) = (&mut self.acceptance, self.instance.as_ref()) else {
            return;
        };
        if state.worker.is_some() || self.request.is_some() || self.health != Some(true) {
            return;
        }
        let label = spec.label();
        let request = instance.fixture_request(spec);
        let work = AbortOnDropHandle::new(self.runtime.spawn(request));
        state.last_label = Some(label);
        state.result = None;
        state.worker = Some(cx.spawn_in(window, async move |panel, cx| {
            let result = work.await.unwrap_or(FixtureReply::Failed);
            let _ = panel.update(cx, |panel, cx| {
                if let Some(state) = &mut panel.acceptance {
                    state.worker = None;
                    state.result = Some(result);
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    pub(super) fn acceptance_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.acceptance.as_ref()?;
        let label = state.last_label.unwrap_or("合成指纹");
        let title = match state.result {
            Some(FixtureReply::Approved) => format!("验收客户端已核对{label}"),
            Some(FixtureReply::Denied) => "验收客户端收到拒绝".into(),
            Some(FixtureReply::Expired) => "验收客户端收到审批超时".into(),
            Some(FixtureReply::Revoked) => "验收客户端收到范围撤销".into(),
            Some(FixtureReply::Failed) => "验收客户端未能核对结果".into(),
            None if state.worker.is_some() => "验收客户端正在等待本机审批".into(),
            None => "验收客户端待命".into(),
        };
        let base_disabled = state.worker.is_some()
            || self.request.is_some()
            || self.health != Some(true)
            || !self.fixture_scope_is_current(cx);
        let asset_id = self.scope.as_ref().map(|scope| scope.id.clone());
        let recycle_target = self.fixture_recycle_target(cx);
        let asset_disabled = base_disabled || asset_id.is_none();
        Some(
            div()
                .id("mcp-native-fixture-client")
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .id("mcp-native-fixture-client-status")
                        .role(Role::Status)
                        .aria_label(title.clone())
                        .child(title),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            pointer_button("mcp-native-fixture-client-request")
                                .small()
                                .outline()
                                .label("发送合成指纹请求")
                                .disabled_with_cursor(base_disabled)
                                .on_click(cx.listener(|view, _, window, cx| {
                                    let Some(fingerprint) = view
                                        .acceptance
                                        .as_ref()
                                        .map(|state| state.fingerprint.clone())
                                    else {
                                        return;
                                    };
                                    view.send_fixture_request(
                                        FixtureRequest::KnownHosts { fingerprint },
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            pointer_button("mcp-native-fixture-process-list")
                                .small()
                                .outline()
                                .label("进程列表")
                                .disabled_with_cursor(asset_disabled)
                                .on_click(cx.listener(|view, _, window, cx| {
                                    if let Some(id) =
                                        view.scope.as_ref().map(|scope| scope.id.clone())
                                    {
                                        view.send_fixture_request(
                                            FixtureRequest::ProcessList { asset_id: id },
                                            window,
                                            cx,
                                        );
                                    }
                                })),
                        )
                        .child(
                            pointer_button("mcp-native-fixture-service-status")
                                .small()
                                .outline()
                                .label("服务状态")
                                .disabled_with_cursor(asset_disabled)
                                .on_click(cx.listener(|view, _, window, cx| {
                                    if let Some(id) =
                                        view.scope.as_ref().map(|scope| scope.id.clone())
                                    {
                                        view.send_fixture_request(
                                            FixtureRequest::ServiceStatus { asset_id: id },
                                            window,
                                            cx,
                                        );
                                    }
                                })),
                        )
                        .child(
                            pointer_button("mcp-native-fixture-service-control")
                                .small()
                                .outline()
                                .label("服务控制")
                                .disabled_with_cursor(asset_disabled)
                                .on_click(cx.listener(|view, _, window, cx| {
                                    if let Some(id) =
                                        view.scope.as_ref().map(|scope| scope.id.clone())
                                    {
                                        view.send_fixture_request(
                                            FixtureRequest::ServiceControl { asset_id: id },
                                            window,
                                            cx,
                                        );
                                    }
                                })),
                        )
                        .child(
                            pointer_button("mcp-native-fixture-journal-query")
                                .small()
                                .outline()
                                .label("日志查询")
                                .disabled_with_cursor(asset_disabled)
                                .on_click(cx.listener(|view, _, window, cx| {
                                    if let Some(id) =
                                        view.scope.as_ref().map(|scope| scope.id.clone())
                                    {
                                        view.send_fixture_request(
                                            FixtureRequest::JournalQuery { asset_id: id },
                                            window,
                                            cx,
                                        );
                                    }
                                })),
                        )
                        .child(
                            pointer_button("mcp-native-fixture-port-listen")
                                .small()
                                .outline()
                                .label("监听端口")
                                .disabled_with_cursor(asset_disabled)
                                .on_click(cx.listener(|view, _, window, cx| {
                                    if let Some(id) =
                                        view.scope.as_ref().map(|scope| scope.id.clone())
                                    {
                                        view.send_fixture_request(
                                            FixtureRequest::PortListen { asset_id: id },
                                            window,
                                            cx,
                                        );
                                    }
                                })),
                        )
                        .child(
                            pointer_button("mcp-native-fixture-sftp-recycle")
                                .small()
                                .outline()
                                .label("回收文件")
                                .disabled_with_cursor(base_disabled || recycle_target.is_none())
                                .on_click(cx.listener(|view, _, window, cx| {
                                    if let Some((asset_id, path, snapshot_generation)) =
                                        view.fixture_recycle_target(cx)
                                    {
                                        view.send_fixture_request(
                                            FixtureRequest::SftpRecycle {
                                                asset_id,
                                                path,
                                                snapshot_generation,
                                            },
                                            window,
                                            cx,
                                        );
                                    }
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}
