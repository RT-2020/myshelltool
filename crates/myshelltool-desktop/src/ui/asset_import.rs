use std::{collections::HashMap, fs::File, io::Read, path::Path};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    AppContext, Context, Entity, FocusHandle, Focusable, PathPromptOptions, Subscription, Task,
    Window,
};
use myshelltool_core::{
    AuthMethod, ConnectionAssetStore,
    asset_import::{self, ImportIndex, ImportRow},
    jump_chain::parse_jump_host,
    ssh_config::parse_ssh_config,
};

use super::{Target, Workbench, jump};
use crate::assets::asset_metadata;

mod legacy;
mod plan;
mod surface;
use plan::{Candidate, Preview, validate_metadata};

const MAX_IMPORT_BYTES: u64 = 2 * 1024 * 1024;
const PAGE_ROWS: usize = 8;

struct Receipt {
    previous: ConnectionAssetStore,
    applied: ConnectionAssetStore,
}

pub(super) struct AssetImport {
    task: Option<Task<()>>,
    preview: Option<Result<Preview, String>>,
    focus: FocusHandle,
    cancel: FocusHandle,
    error: Option<String>,
    receipt: Option<Receipt>,
    filter: Entity<InputState>,
    default_group: Entity<InputState>,
    row_name: Entity<InputState>,
    row_group: Entity<InputState>,
    editing: Option<usize>,
    page: usize,
    expired: bool,
    show_warnings: bool,
    show_groups: bool,
    _inputs: [Subscription; 2],
}

impl AssetImport {
    pub(super) fn is_open(&self) -> bool {
        self.preview.is_some() || self.task.is_some()
    }

    pub(super) fn new(window: &mut Window, cx: &mut Context<Workbench>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("按连接名称或主机筛选"));
        let default_group = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("导入")
                .placeholder("留空时不分组")
        });
        let filter_events = cx.subscribe(&filter, |view, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                view.asset_import.page = 0;
                cx.notify();
            }
        });
        let group_events = cx.subscribe(&default_group, |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        Self {
            task: None,
            preview: None,
            focus: cx.focus_handle(),
            cancel: cx.focus_handle(),
            error: None,
            receipt: None,
            filter,
            default_group,
            row_name: cx.new(|cx| InputState::new(window, cx)),
            row_group: cx.new(|cx| InputState::new(window, cx).placeholder("留空使用默认分组")),
            editing: None,
            page: 0,
            expired: false,
            show_warnings: false,
            show_groups: false,
            _inputs: [filter_events, group_events],
        }
    }

    fn filter(&self, cx: &gpui_kit::App) -> String {
        self.filter.read(cx).value().trim().to_lowercase()
    }
}

impl Workbench {
    pub(super) fn choose_import_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.asset_import.task.is_some() {
            return;
        }
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择 OpenSSH 配置、CSV 或既有连接资产 JSON".into()),
        });
        let store = self.asset_book.entries().clone();
        let runtime = self.runtime.handle().clone();
        self.asset_import.task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = match selection.await {
                Ok(Ok(Some(paths))) => match paths.into_iter().next() {
                    Some(path) => Some(
                        runtime
                            .spawn_blocking(move || prepare_import(&path, &store))
                            .await
                            .unwrap_or_else(|_| Err("导入预览任务已停止。".into())),
                    ),
                    None => None,
                },
                Ok(Ok(None)) => None,
                _ => Some(Err("无法打开导入文件。".into())),
            };
            let _ = view.update_in(cx, |view, window, cx| {
                let import = &mut view.asset_import;
                import.task = None;
                if let Some(result) = result {
                    import.preview = Some(result);
                    import.error = None;
                    import.receipt = None;
                    import.editing = None;
                    import.page = 0;
                    import.expired = false;
                    import.show_warnings = false;
                    import.show_groups = false;
                    import
                        .filter
                        .update(cx, |state, cx| state.set_value("", window, cx));
                    import
                        .default_group
                        .update(cx, |state, cx| state.set_value("导入", window, cx));
                }
                if import.preview.is_some() {
                    import.cancel.focus(window, cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn close_asset_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.asset_import.task = None;
        self.asset_import.preview = None;
        self.asset_import.error = None;
        self.asset_import.receipt = None;
        self.asset_import.editing = None;
        self.focus_settings_tab(window, cx);
        cx.notify();
    }

    fn commit_asset_import(&mut self, cx: &mut Context<Self>) {
        let import = &mut self.asset_import;
        if import.editing.is_some()
            || import.receipt.is_some()
            || import.expired
            || import.task.is_some()
        {
            return;
        }
        let Some(Ok(preview)) = &import.preview else {
            return;
        };
        let previous = preview.baseline.clone();
        let default_group = import.default_group.read(cx).value();
        match self
            .asset_book
            .change(|store| preview.apply(store, &default_group))
        {
            Ok(()) => {
                import.receipt = Some(Receipt {
                    previous,
                    applied: self.asset_book.entries().clone(),
                });
                import.error = None;
                self.publish_assets_changed(cx);
            }
            Err(error) => {
                import.expired = self.asset_book.entries() != &previous;
                import.error = Some(if import.expired {
                    "资产已在预览后变化，确认已失效。请选择文件重新预览。".into()
                } else {
                    error
                });
            }
        }
        cx.notify();
    }

    fn undo_asset_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(receipt) = &self.asset_import.receipt else {
            return;
        };
        let previous = receipt.previous.clone();
        let applied = receipt.applied.clone();
        match self.asset_book.change(move |current| {
            if *current != applied {
                return Err("资产在导入后已发生其他修改，已保留当前数据。".into());
            }
            *current = previous;
            Ok(())
        }) {
            Ok(()) => {
                self.publish_assets_changed(cx);
                self.close_asset_import(window, cx);
            }
            Err(error) => {
                self.asset_import.error = Some(error);
                cx.notify();
            }
        }
    }

    fn toggle_import_row(&mut self, index: usize, cx: &mut Context<Self>) {
        let import = &mut self.asset_import;
        let Some(Ok(preview)) = &mut import.preview else {
            return;
        };
        let Some(row) = preview.rows.get(index) else {
            return;
        };
        if row.selected
            || (Preview::row_issue(
                row,
                &ImportIndex::from_store(&preview.baseline),
                &preview.selected_names(),
            )
            .is_none()
                && !Preview::route_missing(row, &preview.selected_ids()))
        {
            preview.rows[index].selected = !row.selected;
            import.error = None;
            cx.notify();
        }
    }

    fn edit_import_row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let import = &mut self.asset_import;
        let Some(Ok(preview)) = &import.preview else {
            return;
        };
        let Some(row) = preview.rows.get(index).filter(|row| row.blocked.is_none()) else {
            return;
        };
        import.row_name.update(cx, |state, cx| {
            state.set_value(row.asset.name.clone(), window, cx)
        });
        import.row_group.update(cx, |state, cx| {
            state.set_value(row.asset.group.clone(), window, cx)
        });
        import.editing = Some(index);
        import.error = None;
        import.row_name.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn apply_import_row(&mut self, cx: &mut Context<Self>) {
        let import = &mut self.asset_import;
        let Some(index) = import.editing else {
            return;
        };
        let Some(Ok(preview)) = &mut import.preview else {
            return;
        };
        let raw_name = import.row_name.read(cx).value();
        let raw_group = import.row_group.read(cx).value();
        if let Err(error) = validate_metadata(&raw_name, &raw_group) {
            import.error = Some(error.into());
        } else if let Some(row) = preview.rows.get_mut(index) {
            row.asset.name = raw_name.trim().into();
            row.asset.group = raw_group.trim().into();
            import.editing = None;
            import.error = None;
        }
        cx.notify();
    }
}

fn prepare_import(path: &Path, store: &ConnectionAssetStore) -> Result<Preview, String> {
    if !path.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return Err("请选择可读取的普通文件。".into());
    }
    let file = File::open(path).map_err(|_| "无法读取所选文件。")?;
    let mut bytes = zeroize::Zeroizing::new(Vec::new());
    file.take(MAX_IMPORT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "读取导入文件失败。")?;
    if bytes.len() as u64 > MAX_IMPORT_BYTES {
        return Err("导入文件不能超过 2 MiB。".into());
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| "导入文件应使用 UTF-8。")?
        .trim_start_matches('\u{feff}');
    if path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
    {
        return legacy::preview(text, store);
    }
    if path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("csv"))
    {
        let parsed = asset_import::parse_csv(text)?;
        return preview_rows(parsed.rows, parsed.warnings, store);
    }
    validate_ssh_source(text)?;
    let hosts = parse_ssh_config(text).map_err(|err| err.0)?;
    preview_rows(
        hosts
            .into_iter()
            .map(|host| ImportRow { host, group: None })
            .collect(),
        Vec::new(),
        store,
    )
}

fn validate_ssh_source(text: &str) -> Result<(), String> {
    for (index, line) in text.lines().enumerate() {
        let line = line.trim_start();
        let end = line
            .find(|ch: char| ch == '=' || ch.is_whitespace())
            .unwrap_or(line.len());
        let key = &line[..end];
        if [
            "Include",
            "Match",
            "ProxyCommand",
            "ProxyUseFdpass",
            "HostKeyAlias",
            "CanonicalizeHostname",
        ]
        .iter()
        .any(|unsupported| key.eq_ignore_ascii_case(unsupported))
        {
            return Err(format!(
                "第 {} 行包含原生导入无法安全核对的 OpenSSH 指令。请选择只含明确目标的配置副本。",
                index + 1
            ));
        }
        if key.eq_ignore_ascii_case("Port") {
            let raw = line[end..].trim_start();
            let raw = raw.strip_prefix('=').unwrap_or(raw).trim_start();
            let value = raw.split('#').next().unwrap_or_default().trim();
            let value = ['"', '\'']
                .into_iter()
                .find_map(|quote| value.strip_prefix(quote)?.strip_suffix(quote))
                .unwrap_or(value);
            if !value.parse::<u16>().is_ok_and(|port| port != 0) {
                return Err(format!(
                    "第 {} 行端口无效。请修正端口后重新预览。",
                    index + 1
                ));
            }
        }
    }
    Ok(())
}

fn preview_rows(
    rows: Vec<ImportRow>,
    warnings: Vec<String>,
    store: &ConnectionAssetStore,
) -> Result<Preview, String> {
    if rows.len() > plan::MAX_ROWS {
        return Err(format!(
            "本次导入最多 {} 条记录，请拆分文件。",
            plan::MAX_ROWS
        ));
    }
    let sources: Vec<_> = rows
        .into_iter()
        .map(|row| (row, format!("import-{:032x}", rand::random::<u128>())))
        .collect();
    let mut candidates = Vec::with_capacity(sources.len());
    let mut aliases = HashMap::new();
    for (row, id) in &sources {
        aliases
            .entry(row.host.alias.to_ascii_lowercase())
            .and_modify(|prior| *prior = None)
            .or_insert_with(|| {
                Some(SourceHop {
                    host: row.host.host.clone(),
                    port: row.host.port,
                    id: id.clone(),
                })
            });
    }
    for (row, id) in sources {
        let host = row.host;
        let username = host.username.unwrap_or_default();
        let group = row.group.unwrap_or_default();
        let name = host.alias.trim();
        let invalid = Target::validate(&host.host, &host.port.to_string(), &username).err();
        let mut blocked = if username.is_empty() || username.chars().any(char::is_whitespace) {
            Some("缺少明确有效的 SSH 用户名，请修改源文件后重新预览。")
        } else if host.host.contains(['%', '*', '?']) {
            Some("不能导入含动态替换或通配符的主机。")
        } else {
            invalid.or_else(|| validate_metadata(name, &group).err())
        };
        let mut asset = asset_metadata(id, name.into(), host.host, host.port, username, group);
        if host.identity_file.is_some() {
            asset.auth_method = AuthMethod::PrivateKey;
        }
        let mut expected_hop = None;
        if let Some(reference) = host
            .proxy_jump
            .filter(|jump| !jump.eq_ignore_ascii_case("none"))
        {
            match open_ssh_jump(&reference, &aliases) {
                Ok(hop) => {
                    asset.jump_host = Some(format!("{}:{}", hop.host, hop.port));
                    expected_hop = Some(hop.id.clone());
                }
                Err(error) => {
                    blocked.get_or_insert(error);
                }
            }
        }
        let mut candidate = Candidate::new(asset, blocked);
        candidate.expected_hop = expected_hop;
        candidates.push(candidate);
    }
    Preview::new(candidates, Vec::new(), 0, warnings, store)
}

struct SourceHop {
    host: String,
    port: u16,
    id: String,
}

fn open_ssh_jump<'a>(
    reference: &str,
    aliases: &'a HashMap<String, Option<SourceHop>>,
) -> Result<&'a SourceHop, &'static str> {
    if reference.contains([',', '@', '/', '\\', '[', ']', '%'])
        || reference
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err("ProxyJump 必须是本文件的单个 Host 别名。暂不支持带用户名或逗号的写法。");
    }
    let (alias, port) = parse_jump_host(reference).map_err(|_| "ProxyJump 别名或端口无效。")?;
    let hop = aliases
        .get(&alias.to_ascii_lowercase())
        .and_then(Option::as_ref)
        .ok_or("ProxyJump 没有对应的唯一 Host 别名。请在源文件中核对该跳板。")?;
    if reference.contains(':') && port != hop.port {
        return Err("ProxyJump 指定端口与跳板 Host 配置不一致，不能安全导入。");
    }
    if hop.host.contains(':') {
        return Err("原生跳板当前不支持 IPv6 字面地址。");
    }
    Ok(hop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ssh_preview(text: &str, store: &ConnectionAssetStore) -> Preview {
        validate_ssh_source(text).unwrap();
        let hosts = parse_ssh_config(text).unwrap();
        preview_rows(
            hosts
                .into_iter()
                .map(|host| ImportRow { host, group: None })
                .collect(),
            Vec::new(),
            store,
        )
        .unwrap()
    }

    #[test]
    fn explicit_ssh_alias_preserves_endpoints_and_must_be_checked_with_its_target() {
        let mut store = ConnectionAssetStore {
            assets: vec![],
            groups: vec![],
        };
        let mut preview = ssh_preview(
            "Host app\n HostName app.invalid\n User deploy\n ProxyJump relay\nHost relay\n HostName relay.invalid\n User operator\n Port 2202\n IdentityFile unused-synthetic-path\n",
            &store,
        );
        assert_eq!(
            preview.rows[0].asset.jump_host.as_deref(),
            Some("relay.invalid:2202")
        );
        assert_eq!(
            preview.rows[0].route_titles,
            ["operator@relay.invalid:2202"]
        );
        assert_eq!(preview.rows[1].asset.auth_method, AuthMethod::PrivateKey);
        assert!(preview.rows[1].asset.private_key_path.is_none());
        preview.rows[1].selected = false;
        assert!(preview.apply(&mut store, "导入").is_err());
        assert!(store.assets.is_empty());
        preview.select_usable("relay.invalid");
        preview.apply(&mut store, "导入").unwrap();
        assert_eq!(store.assets.len(), 2);
        assert_eq!(store.assets[0].host, "app.invalid");
        assert_eq!(
            store.assets[0].jump_host.as_deref(),
            Some("relay.invalid:2202")
        );
    }

    #[test]
    fn opaque_source_directives_and_invalid_jump_references_never_produce_direct_targets() {
        for directive in [
            "Include unused",
            "Match all",
            "ProxyCommand opaque",
            "Port broken",
            "HostKeyAlias different",
        ] {
            assert!(validate_ssh_source(&format!("Host test\n {directive}\n")).is_err());
        }
        let store = ConnectionAssetStore {
            assets: vec![],
            groups: vec![],
        };
        for reference in ["missing", "relay:2299", "u@relay", "relay,other", "app"] {
            let preview = ssh_preview(
                &format!(
                    "Host app\n HostName app.invalid\n User deploy\n ProxyJump {reference}\nHost relay\n HostName relay.invalid\n User operator\n Port 2202\n"
                ),
                &store,
            );
            assert!(!preview.rows[0].selected, "{reference}");
            assert!(preview.rows[0].blocked.is_some(), "{reference}");
        }
    }

    #[test]
    fn blocked_openssh_alias_cannot_borrow_another_users_endpoint() {
        let store = ConnectionAssetStore {
            assets: vec![],
            groups: vec![],
        };
        for original in ["", " User original\n ProxyJump invalid,chain\n"] {
            let preview = ssh_preview(
                &format!(
                    "Host app\n HostName app.invalid\n User deploy\n ProxyJump chosen\nHost chosen\n HostName gateway.invalid\n Port 2202\n{original}Host other\n HostName gateway.invalid\n User replacement\n Port 2202\n"
                ),
                &store,
            );
            assert!(preview.rows[0].blocked.is_some());
            assert!(!preview.rows[0].selected);
            assert!(preview.rows[1].blocked.is_some());
            assert!(preview.rows[2].selected);
        }
    }

    #[test]
    fn nested_openssh_aliases_show_every_resolved_hop_in_source_order() {
        let mut store = ConnectionAssetStore {
            assets: vec![],
            groups: vec![],
        };
        let preview = ssh_preview(
            "Host target\n HostName target.invalid\n User app\n ProxyJump near\nHost near\n HostName near.invalid\n User middle\n ProxyJump far:2204\nHost far\n HostName far.invalid\n User outer\n Port 2204\n",
            &store,
        );
        assert!(preview.rows.iter().all(|row| row.selected));
        assert_eq!(
            preview.rows[0].route_titles,
            ["middle@near.invalid:22", "outer@far.invalid:2204"]
        );
        preview.apply(&mut store, "导入").unwrap();
        assert_eq!(store.assets.len(), 3);
    }
}
