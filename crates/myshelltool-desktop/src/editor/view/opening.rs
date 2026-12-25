use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use gpui_kit::component::{
    Sizable, WindowExt,
    button::ButtonVariants,
    input::{Input, InputState},
};
use gpui_kit::{AppContext, Context, ParentElement, Styled, Window, div, px};

use crate::{
    dialog_style::{dialog_body, dialog_footer, workbench_dialog},
    files::{DirectoryListing, EntryKind, FileClient, stat_local},
    theme::{WorkspaceTheme, pointer_button},
};

use super::{EditorTarget, EditorWorkspace};

const MAX_DROP: usize = 8;

#[derive(Clone)]
pub struct EditorRemoteContext {
    pub(super) client: FileClient,
    pub(super) identity: Option<String>,
    pub(super) host_label: String,
}

impl EditorRemoteContext {
    pub fn new(client: FileClient, identity: Option<String>, host_label: String) -> Self {
        Self {
            client,
            identity,
            host_label,
        }
    }
}

#[derive(Clone)]
pub struct EditorLocalFileDrag(Vec<PathBuf>);

impl EditorLocalFileDrag {
    pub fn from_listing(
        listing: &DirectoryListing,
        selected: &BTreeSet<String>,
        clicked_path: &str,
    ) -> Option<Self> {
        let clicked = listing
            .entries
            .iter()
            .find(|entry| entry.path == clicked_path)?;
        if clicked.kind != EntryKind::File {
            return None;
        }
        let paths = if selected.contains(clicked_path) {
            listing
                .entries
                .iter()
                .filter(|entry| entry.kind == EntryKind::File && selected.contains(&entry.path))
                .take(MAX_DROP)
                .map(|entry| PathBuf::from(&entry.path))
                .collect()
        } else {
            vec![PathBuf::from(&clicked.path)]
        };
        Some(Self(paths))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl EditorWorkspace {
    pub fn set_remote_context(
        &mut self,
        current: Option<EditorRemoteContext>,
        cx: &mut Context<Self>,
    ) {
        let same = match (&self.remote, &current) {
            (Some(previous), Some(current)) => {
                previous.client.same_session(&current.client)
                    && previous.identity == current.identity
                    && previous.host_label == current.host_label
            }
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.revoke_remote_copies();
        }
        self.remote = current;
        cx.notify();
    }

    pub fn is_open(&self) -> bool {
        self.dialog.is_some()
    }

    pub fn open_local_drop(
        &mut self,
        entries: &EditorLocalFileDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show(window, cx);
        self.open_dropped_entries(entries, window, cx);
    }

    pub(super) fn open_dropped_entries(
        &mut self,
        entries: &EditorLocalFileDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_dropped_paths(&entries.0, window, cx);
    }

    pub(super) fn open_dropped_paths(
        &mut self,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_open() || paths.is_empty() || self.opening_drop.is_some() {
            return;
        }
        let captured = self.dialog;
        let pending = paths.iter().take(MAX_DROP).cloned().collect::<Vec<_>>();
        let clipped = paths.len() > pending.len();
        let work = tokio_util::task::AbortOnDropHandle::new(
            self.runtime
                .spawn(async move { filter_dropped_paths(pending).await }),
        );
        self.opening_drop = Some(cx.spawn_in(window, async move |owner, cx| {
            let valid = work.await.unwrap_or_default();
            let _ = owner.update_in(cx, |workspace, window, cx| {
                workspace.opening_drop = None;
                if workspace.dialog != captured {
                    return;
                }
                workspace.notice = if valid.is_empty() {
                    Some("拖入项中没有可打开的普通本机文件。")
                } else if clipped {
                    Some("一次最多拖入 8 个文件，其余条目未打开。")
                } else {
                    None
                };
                for path in valid {
                    workspace.open(EditorTarget::Local(path), window, cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn prompt_path(&self, remote: bool, window: &mut Window, cx: &mut Context<Self>) {
        let context = if remote {
            let Some(current) = self.remote.clone() else {
                return;
            };
            Some(current)
        } else {
            None
        };
        let owner = cx.weak_entity();
        let origin = self.dialog;
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(if remote {
                "/路径/文件名"
            } else {
                "本机绝对路径或 ~/文件名"
            })
        });
        let note = cx.new(|_| PathNote(None));
        let focus = std::cell::Cell::new(false);
        let label = context.as_ref().map_or_else(
            || "输入完整的本机文件路径。".to_owned(),
            |current| format!("远程路径需为绝对路径。当前 SSH 会话 {}", current.host_label),
        );
        window.open_dialog(cx, move |dialog, window, cx| {
            if !focus.replace(true) {
                input.update(cx, |input, cx| input.focus(window, cx));
            }
            let owner = owner.clone();
            let input_confirm = input.clone();
            let note_confirm = note.clone();
            let current = context.clone();
            let confirm = move |window: &mut Window, cx: &mut gpui_kit::App| {
                let text = input_confirm.read(cx).value();
                let result = owner
                    .update(cx, |workspace, cx| {
                        if workspace.dialog != origin {
                            return Err("编辑器窗口已变化，请重新打开路径输入。");
                        }
                        let target =
                            if let Some(current) = current.as_ref() {
                                if workspace.remote.as_ref().is_none_or(|remote| {
                                    !remote.client.same_session(&current.client)
                                }) {
                                    return Err("SSH 会话已变化，未打开远程文件。");
                                }
                                EditorTarget::Remote {
                                    path: remote_path(&text)?,
                                    client: current.client.clone(),
                                    identity: current.identity.clone(),
                                }
                            } else {
                                EditorTarget::Local(local_path(&text)?)
                            };
                        let workspace = cx.weak_entity();
                        let current = current.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = workspace.update(cx, |workspace, cx| {
                                if workspace.dialog != origin
                                    || current.as_ref().is_some_and(|expected| {
                                        workspace.remote.as_ref().is_none_or(|remote| {
                                            !remote.client.same_session(&expected.client)
                                        })
                                    })
                                {
                                    workspace.notice =
                                        Some("编辑器或 SSH 会话已变化，未打开文件。");
                                    cx.notify();
                                    return;
                                }
                                workspace.open(target, window, cx);
                            });
                        });
                        Ok(())
                    })
                    .unwrap_or(Err("编辑器已关闭。"));
                if let Err(error) = result {
                    note_confirm.update(cx, |note, cx| {
                        note.0 = Some(error);
                        cx.notify();
                    });
                    false
                } else {
                    true
                }
            };
            let click = confirm.clone();
            let theme = WorkspaceTheme::read(cx);
            workbench_dialog(dialog, px(580.), theme)
                .overlay_closable(true)
                .title(if remote {
                    "按路径打开远程文件"
                } else {
                    "按路径打开本机文件"
                })
                .child(
                    dialog_body(theme)
                        .child(label.clone())
                        .child(crate::dialog_style::labeled_field(
                            "文件路径",
                            Input::new(&input).aria_label("文件路径"),
                        ))
                        .child(note.clone()),
                )
                .footer(
                    dialog_footer(theme)
                        .child(
                            pointer_button("editor-path-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            pointer_button("editor-path-open")
                                .small()
                                .primary()
                                .label("打开")
                                .on_click(move |_, window, cx| {
                                    if click(window, cx) {
                                        window.close_dialog(cx);
                                    }
                                }),
                        ),
                )
                .on_ok(move |_, window, cx| confirm(window, cx))
        });
    }
}

struct PathNote(Option<&'static str>);

impl gpui_kit::Render for PathNote {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui_kit::IntoElement {
        div()
            .text_color(crate::theme::WorkspaceTheme::read(cx).danger)
            .children(self.0)
    }
}

fn local_path(path: &str) -> Result<PathBuf, &'static str> {
    let candidate = if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\"))
    {
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or("无法核对本机用户目录。")?;
        let rest = Path::new(rest);
        if !rest
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
        {
            return Err("家目录相对路径包含无法安全使用的路径组件。");
        }
        home.join(rest)
    } else {
        PathBuf::from(path)
    };
    if !candidate.is_absolute()
        || candidate.file_name().is_none()
        || path.chars().any(char::is_control)
    {
        return Err("请输入带文件名的本机绝对路径。");
    }
    Ok(candidate)
}

pub(super) fn remote_path(path: &str) -> Result<String, &'static str> {
    // SFTP is the only consumer. Preserve leading/trailing spaces in file names.
    if !path.starts_with('/')
        || path.ends_with('/')
        || path.len() > 4096
        || path.chars().any(char::is_control)
    {
        return Err("请输入带文件名的远程绝对路径。");
    }
    let mut result = String::new();
    for component in path.split('/').filter(|component| !component.is_empty()) {
        if matches!(component, "." | "..") {
            return Err("远程路径不能包含 . 或 .. 组件。");
        }
        result.push('/');
        result.push_str(component);
    }
    Ok(result)
}

async fn filter_dropped_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut valid = Vec::new();
    for path in paths {
        if !valid.contains(&path)
            && matches!(stat_local(&path).await, Ok(Some(entry)) if entry.kind == EntryKind::File)
        {
            valid.push(path);
        }
    }
    valid
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_paths_are_absolute_and_cannot_be_retargeted_by_path_syntax() {
        assert_eq!(
            remote_path("//home//demo/settings ").as_deref(),
            Ok("/home/demo/settings ")
        );
        for invalid in [
            "/",
            "/directory/",
            "/home/../private",
            "host:22/file",
            "a/file",
            "/a/\0file",
        ] {
            assert!(remote_path(invalid).is_err());
        }
        assert!(local_path("relative/file.txt").is_err());
        assert!(local_path("~/../file.txt").is_err());
    }

    #[tokio::test]
    async fn dropping_a_file_filters_directories_missing_entries_and_duplicates() {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "myshelltool-editor-drop-{:032x}",
            rand::random::<u128>()
        ));
        std::fs::create_dir(&root).unwrap();
        let file = root.join("notes.txt");
        let directory = root.join("directory");
        std::fs::write(&file, b"synthetic document").unwrap();
        std::fs::create_dir(&directory).unwrap();
        let results = filter_dropped_paths(vec![
            file.clone(),
            directory.clone(),
            file.clone(),
            root.join("missing"),
        ])
        .await;
        std::fs::remove_file(&file).unwrap();
        std::fs::remove_dir(directory).unwrap();
        std::fs::remove_dir(root).unwrap();
        assert_eq!(results, [file]);
    }
}
