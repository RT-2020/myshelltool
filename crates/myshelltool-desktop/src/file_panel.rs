mod actions;
mod keyboard;
mod listing;
mod local;
mod menu;
mod mutations;
mod navigation;
mod search;
mod transfers;
mod view;

use std::{collections::BTreeSet, path::PathBuf};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    AppContext, Context, Entity, FocusHandle, Focusable, Subscription, Task,
    UniformListScrollHandle, Window,
};
use tokio::runtime::Handle;

use crate::editor::EditorWorkspace;
use crate::files::{DirectoryListing, EntryKind, FileClient, TransferSlots};

use self::local::LocalBrowser;
use self::mutations::RecycleItem;
pub use self::search::{LoadedFileMatch, LoadedFileSide};
pub use self::transfers::{DownloadNotice, TransferOverview};
pub use self::transfers::{DropTarget, InitialDropState, InitialDropTarget};
use self::transfers::{Transfer, TransferState};

pub struct FilePanel {
    runtime: Handle,
    isolated: bool,
    client: Option<FileClient>,
    connection_generation: u64,
    directory_generation: u64,
    upload_review_scope: tokio_util::sync::CancellationToken,
    listing: Option<DirectoryListing>,
    #[cfg(feature = "mcp")]
    mcp_preview: Option<std::rc::Rc<crate::mcp::TextPreview>>,
    #[cfg(feature = "mcp")]
    mcp_default_directory: Option<String>,
    directory_task: Option<Task<()>>,
    initial_listing: Option<u64>,
    initial_drop: Option<Vec<PathBuf>>,
    directory_input: Entity<InputState>,
    remote_path_editing: bool,
    _path_events: Subscription,
    directory_scroll: UniformListScrollHandle,
    remote_list_focus: FocusHandle,
    directory_error: Option<String>,
    terminal_follow: navigation::TerminalFollow,
    following_request: Option<String>,
    selected: BTreeSet<String>,
    remote_view: listing::ListingView,
    local: LocalBrowser,
    editor_profile: Option<PathBuf>,
    remote_identity: Option<String>,
    editor_workspace: Option<Entity<EditorWorkspace>>,
    recovered: Vec<RecycleItem>,
    mutation_busy: bool,
    transfers: Vec<Transfer>,
    next_transfer_id: usize,
    transfer_slots: TransferSlots,
    queue_visible: bool,
    download_notices: self::transfers::DownloadNotices,
    queue_filter: self::transfers::QueueFilter,
    queue_error: Option<String>,
    queue_notice_is_info: bool,
    picker: Option<Task<()>>,
    link_probe: Option<Task<()>>,
    drop_preparation: Option<Task<()>>,
    last_download_directory: PathBuf,
}

impl FilePanel {
    pub fn new(runtime: Handle, isolated: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let directory_input = cx.new(|cx| InputState::new(window, cx).placeholder("远程路径"));
        let _path_events = cx.subscribe_in(
            &directory_input,
            window,
            |panel, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    panel.remote_path_editing = false;
                    panel.go_to_input(window, cx);
                }
                InputEvent::Blur => {
                    if panel.remote_path_editing {
                        panel.remote_path_editing = false;
                        if let Some(current) = panel.current_path().map(str::to_owned) {
                            panel
                                .directory_input
                                .update(cx, |input, cx| input.set_value(current, window, cx));
                        }
                        cx.notify();
                    }
                }
                _ => {}
            },
        );
        Self {
            runtime,
            isolated,
            client: None,
            connection_generation: 0,
            directory_generation: 0,
            upload_review_scope: tokio_util::sync::CancellationToken::new(),
            listing: None,
            #[cfg(feature = "mcp")]
            mcp_preview: None,
            #[cfg(feature = "mcp")]
            mcp_default_directory: None,
            directory_task: None,
            initial_listing: None,
            initial_drop: None,
            directory_input,
            remote_path_editing: false,
            _path_events,
            directory_scroll: UniformListScrollHandle::new(),
            remote_list_focus: cx.focus_handle().tab_stop(true),
            directory_error: None,
            terminal_follow: navigation::TerminalFollow::new(),
            following_request: None,
            selected: BTreeSet::new(),
            remote_view: listing::ListingView::new(false, window, cx),
            local: LocalBrowser::new(window, cx),
            editor_profile: None,
            remote_identity: None,
            editor_workspace: None,
            recovered: Vec::new(),
            mutation_busy: false,
            transfers: Vec::new(),
            next_transfer_id: 0,
            transfer_slots: TransferSlots::default(),
            queue_visible: false,
            download_notices: Default::default(),
            queue_filter: self::transfers::QueueFilter::All,
            queue_error: None,
            queue_notice_is_info: false,
            picker: None,
            link_probe: None,
            drop_preparation: None,
            last_download_directory: PathBuf::new(),
        }
    }

    pub fn attach(&mut self, client: FileClient, window: &mut Window, cx: &mut Context<Self>) {
        self.detach(cx);
        self.client = Some(client);
        self.directory_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.load_directory(None, window, cx);
        self.initial_listing = Some(self.directory_generation);
        self.load_default_local_directory(window, cx);
    }

    pub fn set_editor_context(
        &mut self,
        profile: Option<PathBuf>,
        remote_identity: Option<String>,
    ) {
        self.editor_profile = profile;
        self.remote_identity = remote_identity;
    }

    pub fn set_transfer_remote_identity(&self, host: &str, port: u16, fingerprint: &str) {
        if let Some(client) = &self.client {
            client.bind_remote_transfer_identity(host, port, fingerprint);
        }
    }

    pub fn set_editor_workspace(&mut self, workspace: Entity<EditorWorkspace>) {
        self.editor_workspace = Some(workspace);
    }

    pub fn inherit_transfer_records(&mut self, old: &mut Self) {
        // Session handoff already requires that no transfer is in flight. Keep
        // existing records, without inheriting the old window's UI or authority.
        self.transfers = std::mem::take(&mut old.transfers);
        for transfer in &mut self.transfers {
            transfer.discard_connection_authority();
        }
        self.next_transfer_id = old.next_transfer_id;
        self.download_notices = std::mem::take(&mut old.download_notices);
    }

    pub fn can_detach_for_handoff(&self) -> bool {
        !self.mutation_busy
            && self.link_probe.is_none()
            && self.picker.is_none()
            && self.drop_preparation.is_none()
            && self.initial_drop.is_none()
            && self.directory_task.is_none()
            && self.local.request.is_none()
            && !self.local.picker_open()
            && self
                .transfers
                .iter()
                .all(|transfer| !transfer.state.active())
    }

    pub fn detach(&mut self, cx: &mut Context<Self>) {
        self.reset_upload_review_scope();
        self.client = None;
        self.recovered.retain(RecycleItem::is_local);
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.directory_generation = self.directory_generation.wrapping_add(1);
        self.directory_task = None;
        self.initial_listing = None;
        self.initial_drop = None;
        self.listing = None;
        #[cfg(feature = "mcp")]
        {
            self.mcp_preview = None;
            self.mcp_default_directory = None;
        }
        self.selected.clear();
        self.remote_path_editing = false;
        self.remote_view.anchor = None;
        self.directory_error = None;
        self.terminal_follow.reset();
        self.following_request = None;
        self.queue_error = None;
        self.queue_notice_is_info = false;
        self.picker = None;
        self.link_probe = None;
        self.drop_preparation = None;
        for transfer in &mut self.transfers {
            #[cfg(feature = "mcp")]
            transfer.stop_mcp();
            match &transfer.state {
                TransferState::Pending => transfer.state = TransferState::Cancelled,
                TransferState::Running(cancel) | TransferState::WaitingForSlot(cancel) => {
                    cancel.cancel()
                }
                _ => {}
            }
        }
        self.settle_download_notices();
        cx.notify();
    }

    fn reset_upload_review_scope(&mut self) {
        self.upload_review_scope.cancel();
        self.upload_review_scope = tokio_util::sync::CancellationToken::new();
    }

    fn current_path(&self) -> Option<&str> {
        self.listing.as_ref().map(|listing| listing.path.as_str())
    }

    pub fn loaded_remote_directory(&self) -> Option<&str> {
        if self.directory_task.is_some() || self.directory_error.is_some() {
            return None;
        }
        self.current_path()
    }

    pub fn remote_selection_count(&self) -> usize {
        self.selected.len()
    }

    #[cfg(feature = "mcp")]
    pub fn mcp_listing(&self) -> Option<crate::mcp_panel::McpDirectoryPreview> {
        if self.client.is_none() || self.directory_task.is_some() || self.directory_error.is_some()
        {
            return None;
        }
        let listing = self.listing.as_ref()?;
        if !crate::mcp::shareable_path(&listing.path) {
            return None;
        }
        let is_default = Some(listing.path.as_str()) == self.mcp_default_directory.as_deref();
        Some(crate::mcp_panel::McpDirectoryPreview {
            is_default,
            generation: self.directory_generation,
            listing: DirectoryListing {
                path: listing.path.clone(),
                entries: listing
                    .entries
                    .iter()
                    .take(crate::mcp::FILE_SEARCH_CACHE_LIMIT + 1)
                    .cloned()
                    .collect(),
            },
        })
    }

    #[cfg(feature = "mcp")]
    pub fn mcp_disk_source(&self) -> Option<(FileClient, String, u64)> {
        let path = self.loaded_remote_directory()?;
        if !crate::mcp::shareable_path(path) {
            return None;
        }
        Some((
            self.client.clone()?,
            path.to_owned(),
            self.directory_generation,
        ))
    }

    #[cfg(feature = "mcp")]
    pub fn mcp_preview(&self) -> Option<std::rc::Rc<crate::mcp::TextPreview>> {
        if self.client.is_none() || self.directory_task.is_some() || self.directory_error.is_some()
        {
            return None;
        }
        self.mcp_preview.clone()
    }

    pub fn loading_initial_directory(&self) -> bool {
        self.client.is_some()
            && self.directory_task.is_some()
            && self.initial_listing == Some(self.directory_generation)
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load_directory(self.current_path().map(str::to_owned), window, cx);
    }

    /// Records output for this SSH session only. Navigation is separately
    /// gated by Workbench's active session and file panel visibility.
    pub fn report_terminal_directory(&mut self, directory: String) {
        self.terminal_follow.note(directory);
    }

    pub fn follow_terminal_directory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let blocked = self.client.is_none()
            || self.directory_task.is_some()
            || self.picker.is_some()
            || self.link_probe.is_some()
            || self.local.picker_open()
            || self.drop_preparation.is_some()
            || self.initial_drop.is_some()
            || self.mutation_busy
            || self
                .directory_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || !self.selected.is_empty()
            || !self.local.selected.is_empty()
            || self.transfers.iter().any(|transfer| {
                transfer.state.active() || matches!(&transfer.state, TransferState::Conflict)
            });
        let current = self.listing.as_ref().map(|listing| listing.path.as_str());
        if let Some(path) =
            self.terminal_follow
                .take_ready(blocked, std::time::Instant::now(), current)
        {
            self.load_remote(Some(path), true, window, cx);
        }
    }

    pub fn terminal_follow_in_flight(&self) -> bool {
        self.following_request.is_some()
    }

    pub fn pause_terminal_follow(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.following_request.take() else {
            return;
        };
        self.directory_task = None;
        self.directory_generation = self.directory_generation.wrapping_add(1);
        self.terminal_follow.defer_interrupted(path);
        cx.notify();
    }

    fn go_to_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.directory_input.read(cx).value();
        let path = navigation_target(self.current_path(), &input);
        self.load_directory(path, window, cx);
    }

    fn go_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(parent) = self.current_path().and_then(remote_parent) {
            self.load_directory(Some(parent.to_owned()), window, cx);
        }
    }

    fn load_directory(
        &mut self,
        path: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.terminal_follow.manual_navigation();
        self.load_remote(path, false, window, cx);
    }

    fn load_remote(
        &mut self,
        path: Option<String>,
        from_terminal: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if path.as_deref() != self.current_path() {
            self.reset_upload_review_scope();
        }
        #[cfg(feature = "mcp")]
        {
            self.mcp_preview = None;
        }
        self.initial_listing = None;
        self.following_request = if from_terminal { path.clone() } else { None };
        self.link_probe = None;
        if self.initial_drop.take().is_some() {
            self.queue_notice("远程目录已变化，取消等待上传的拖入文件。", cx);
        }
        self.directory_generation = self.directory_generation.wrapping_add(1);
        let generation = self.directory_generation;
        self.directory_error = None;
        #[cfg(feature = "mcp")]
        let is_default = path.as_deref().is_none_or(|path| matches!(path, "" | "."));
        let request = tokio_util::task::AbortOnDropHandle::new(self.runtime.spawn(async move {
            match path.as_deref() {
                Some(path) if from_terminal => client.list_terminal_directory(path).await,
                _ => client.list(path.as_deref()).await,
            }
        }));
        self.directory_task = Some(cx.spawn_in(window, async move |panel, cx| {
            let result = request.await;
            let _ = panel.update_in(cx, |panel, window, cx| {
                if panel.directory_generation != generation {
                    return;
                }
                panel.directory_task = None;
                panel.following_request = None;
                let initial_drop = if panel.initial_listing.take() == Some(generation) {
                    panel.initial_drop.take()
                } else {
                    None
                };
                match result {
                    Ok(Ok(mut listing)) => {
                        if panel.current_path() != Some(listing.path.as_str()) {
                            panel.reset_upload_review_scope();
                        }
                        #[cfg(feature = "mcp")]
                        if is_default {
                            panel.mcp_default_directory = Some(listing.path.clone());
                        }
                        listing.entries.sort_by(|a, b| {
                            (a.kind != EntryKind::Directory, &a.name)
                                .cmp(&(b.kind != EntryKind::Directory, &b.name))
                        });
                        if panel.current_path() == Some(&listing.path) {
                            panel.selected.retain(|path| {
                                listing.entries.iter().any(|entry| &entry.path == path)
                            });
                        } else {
                            panel.selected.clear();
                            panel.remote_view.anchor = None;
                            panel.directory_scroll = UniformListScrollHandle::new();
                        }
                        panel.directory_input.update(cx, |input, cx| {
                            input.set_value(listing.path.clone(), window, cx)
                        });
                        panel.listing = Some(listing);
                        if let Some(paths) = &initial_drop
                            && let Some(target) = panel.drop_target()
                        {
                            panel.upload_dropped_paths(target, paths, window, cx);
                        }
                    }
                    Ok(Err(error)) if !from_terminal => {
                        panel.reset_upload_review_scope();
                        panel.directory_error = Some(error.to_string())
                    }
                    Err(_) if !from_terminal => {
                        panel.reset_upload_review_scope();
                        panel.directory_error = Some("读取远程目录的任务已中断。".into())
                    }
                    _ => {}
                }
                if initial_drop.is_some() && panel.directory_error.is_some() {
                    panel.queue_notice("无法确认初始远程目录，未上传拖入的文件。", cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

impl Drop for FilePanel {
    fn drop(&mut self) {
        self.upload_review_scope.cancel();
        for transfer in &self.transfers {
            #[cfg(feature = "mcp")]
            transfer.stop_mcp();
            if let Some(cancel) = transfer.state.worker_cancel() {
                cancel.cancel();
            }
        }
    }
}

fn navigation_target(current: Option<&str>, input: &str) -> Option<String> {
    if input.is_empty() {
        return None;
    }
    if input.starts_with('/') {
        return Some(input.to_owned());
    }
    match current {
        Some(current) => Some(format!("{}/{input}", current.trim_end_matches('/'))),
        None => Some(input.to_owned()),
    }
}

fn remote_parent(path: &str) -> Option<&str> {
    let path = path.trim_end_matches('/');
    let (parent, _) = path.rsplit_once('/')?;
    Some(if parent.is_empty() { "/" } else { parent })
}

#[cfg(test)]
mod tests {
    use super::{navigation_target, remote_parent};

    #[test]
    fn relative_paths_are_sent_to_sftp_under_the_current_canonical_directory() {
        assert_eq!(
            navigation_target(Some("/home/demo"), "../project").as_deref(),
            Some("/home/demo/../project")
        );
        assert_eq!(
            navigation_target(Some("/"), "has space ").as_deref(),
            Some("/has space ")
        );
        assert_eq!(
            navigation_target(Some("/home/demo"), "/var/log").as_deref(),
            Some("/var/log")
        );
        assert_eq!(navigation_target(Some("/home/demo"), ""), None);
    }

    #[test]
    fn remote_parent_respects_posix_components() {
        assert_eq!(remote_parent("/"), None);
        assert_eq!(remote_parent("/one"), Some("/"));
        assert_eq!(remote_parent("/one/two/"), Some("/one"));
        assert_eq!(remote_parent("/one/a\\b"), Some("/one"));
    }
}
