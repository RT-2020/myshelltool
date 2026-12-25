use std::path::PathBuf;

use gpui_kit::component::{
    WindowExt,
    button::ButtonVariants,
    input::{Input, InputState, Textarea, TextareaState},
};
use gpui_kit::{
    App, AppContext, ClipboardItem, Context, Entity, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, Styled, Window, div, px,
};

#[cfg(feature = "mcp")]
use crate::theme::ButtonCursorExt;
use crate::{
    dialog_style::{dialog_body, dialog_footer, dialog_path, workbench_dialog},
    editor::{EditorTarget, open_editor},
    files::{EntryKind, FileClient, FileEntry, join_remote_path},
    theme::{MONO_FONT, WorkspaceTheme, pointer_button},
};

use super::FilePanel;

const MAX_PREVIEW_BYTES: usize = 2 * 1024 * 1024;

impl FilePanel {
    pub(super) fn copy_remote_path(&self, cx: &mut Context<Self>) {
        if self.directory_task.is_some() {
            return;
        }
        let path = if self.selected.len() == 1 {
            self.selected.first().map(String::as_str)
        } else if self.selected.is_empty() {
            self.current_path()
        } else {
            None
        };
        if let Some(path) = path.filter(|path| !path.chars().any(char::is_control)) {
            cx.write_to_clipboard(ClipboardItem::new_string(path.to_owned()));
        }
    }

    pub(super) fn inspect_selected_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.link_probe.is_some() || self.directory_task.is_some() || self.selected.len() != 1 {
            return;
        }
        let entry = self.listing.as_ref().and_then(|listing| {
            listing.entries.iter().find(|entry| {
                entry.kind == EntryKind::Symlink && self.selected.contains(&entry.path)
            })
        });
        let Some((entry, client)) = entry.zip(self.client.clone()) else {
            return;
        };
        let path = entry.path.clone();
        let generation = self.connection_generation;
        let listing = self.directory_generation;
        let request = tokio_util::task::AbortOnDropHandle::new(
            self.runtime
                .spawn(async move { client.read_link(&path).await }),
        );
        self.link_probe = Some(cx.spawn_in(window, async move |view, cx| {
            let result = request.await;
            let _ = view.update_in(cx, |panel, window, cx| {
                if generation != panel.connection_generation
                    || listing != panel.directory_generation
                {
                    return;
                }
                panel.link_probe = None;
                let text = match result {
                    Ok(Ok(target)) => target,
                    Ok(Err(error)) => error.to_string(),
                    Err(_) => "读取链接目标的任务已中断。".into(),
                };
                window.open_dialog(cx, move |dialog, _, cx| {
                    let theme = WorkspaceTheme::read(cx);
                    workbench_dialog(dialog, px(580.), theme)
                        .title("远端符号链接目标")
                        .child(dialog_body(theme).child(dialog_path(text.clone(), theme)))
                });
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn edit_remote_selected(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.len() != 1 {
            return;
        }
        if let Some(entry) = self.listing.as_ref().and_then(|listing| {
            listing
                .entries
                .iter()
                .find(|entry| self.selected.contains(&entry.path))
        }) {
            self.edit_remote(entry, window, cx);
        }
    }

    pub(super) fn edit_remote(
        &self,
        entry: &FileEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if entry.kind != EntryKind::File || self.directory_task.is_some() {
            return;
        }
        if let Some(client) = self.client.clone() {
            self.open_document(
                EditorTarget::Remote {
                    path: entry.path.clone(),
                    client,
                    identity: self.remote_identity.clone(),
                },
                window,
                cx,
            );
        }
    }

    pub(super) fn edit_local(
        &self,
        entry: &FileEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if entry.kind != EntryKind::File || self.local.request.is_some() {
            return;
        }
        self.open_document(EditorTarget::Local(PathBuf::from(&entry.path)), window, cx);
    }

    fn open_document(&self, target: EditorTarget, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(workspace) = &self.editor_workspace {
            workspace.update(cx, |workspace, cx| workspace.open(target, window, cx));
        } else {
            open_editor(
                target,
                self.runtime.clone(),
                self.editor_profile.clone(),
                window,
                cx,
            );
        }
    }

    pub(super) fn edit_local_selected(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.local.selected.len() != 1 {
            return;
        }
        if let Some(entry) = self.local.listing.as_ref().and_then(|listing| {
            listing
                .entries
                .iter()
                .find(|entry| self.local.selected.contains(&entry.path))
        }) {
            self.edit_local(entry, window, cx);
        }
    }
    pub(super) fn preview_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.len() != 1 {
            return;
        }
        let Some(entry) = self
            .listing
            .as_ref()
            .and_then(|listing| {
                listing
                    .entries
                    .iter()
                    .find(|entry| self.selected.contains(&entry.path))
            })
            .cloned()
        else {
            return;
        };
        self.preview(entry, window, cx);
    }

    pub(super) fn preview(&self, entry: FileEntry, window: &mut Window, cx: &mut Context<Self>) {
        if entry.kind != EntryKind::File || self.directory_task.is_some() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let preview = cx.new(|cx| FilePreview::new(entry.clone(), window, cx));
        #[cfg(feature = "mcp")]
        let requested_path = entry.path.clone();
        #[cfg(feature = "mcp")]
        let request = self.runtime.spawn(async move {
            client
                .read_verified_preview(&entry.path, MAX_PREVIEW_BYTES)
                .await
        });
        #[cfg(not(feature = "mcp"))]
        let request = self
            .runtime
            .spawn(async move { client.read_file(&entry.path, MAX_PREVIEW_BYTES).await });
        let weak = preview.downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let result = match request.await {
                #[cfg(not(feature = "mcp"))]
                Ok(Ok(bytes)) => decode_preview(bytes),
                #[cfg(feature = "mcp")]
                Ok(Ok((bytes, canonical))) => decode_preview(bytes).map(|text| (text, canonical)),
                Ok(Err(error)) => Err(error.to_string()),
                Err(_) => Err("文件预览任务已中断。".into()),
            };
            let _ = weak.update_in(cx, |preview, window, cx| {
                preview.status = match result {
                    #[cfg(feature = "mcp")]
                    Ok((text, canonical)) => {
                        preview.shareable = canonical.and_then(|path| {
                            crate::mcp::TextPreview::new(requested_path, &path, text.clone())
                        });
                        preview
                            .content
                            .update(cx, |input, cx| input.set_value(text, window, cx));
                        PreviewStatus::Ready
                    }
                    #[cfg(not(feature = "mcp"))]
                    Ok(text) => {
                        preview
                            .content
                            .update(cx, |input, cx| input.set_value(text, window, cx));
                        PreviewStatus::Ready
                    }
                    Err(error) => PreviewStatus::Failed(error),
                };
                cx.notify();
            });
        })
        .detach();
        #[cfg(feature = "mcp")]
        let source = cx.weak_entity();
        #[cfg(feature = "mcp")]
        let generation = (self.connection_generation, self.directory_generation);
        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = WorkspaceTheme::read(cx);
            let footer = dialog_footer(theme);
            #[cfg(feature = "mcp")]
            let footer = {
                let preview = preview.clone();
                let source = source.clone();
                let can_share = preview.read(cx).shareable.is_some();
                footer.child(
                    pointer_button("mcp-stage-text-preview")
                        .label("确认此文本无敏感内容并选作 MCP 来源")
                        .disabled_with_cursor(!can_share)
                        .on_click(move |_, window, cx| {
                            let Some(text) = preview.read(cx).shareable.clone() else {
                                return;
                            };
                            let did_stage = source.update(cx, |panel, cx| {
                                if generation
                                    != (panel.connection_generation, panel.directory_generation)
                                    || panel.client.is_none()
                                {
                                    return false;
                                }
                                panel.mcp_preview = Some(std::rc::Rc::new(text));
                                cx.notify();
                                true
                            });
                            if matches!(did_stage, Ok(true)) {
                                window.close_dialog(cx);
                            }
                        }),
                )
            };
            workbench_dialog(dialog, px(720.), theme)
                .title("远程文件预览 · 只读")
                .child(dialog_body(theme).child(preview.clone()))
                .footer(
                    footer.child(
                        pointer_button("close-file-preview")
                            .label("关闭")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
                )
        });
    }

    pub(super) fn new_directory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.directory_task.is_some() {
            return;
        }
        let Some((directory, client)) = self
            .current_path()
            .map(str::to_owned)
            .zip(self.client.clone())
        else {
            return;
        };
        let generation = self.connection_generation;
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("目录名"));
        let panel = cx.weak_entity();
        let directory_label = directory.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let input_for_submit = input.clone();
            let directory = directory.clone();
            let panel = panel.clone();
            let client = client.clone();
            let submit = move |window: &mut Window, cx: &mut App| {
                let name = input_for_submit.read(cx).value();
                if let Ok(target) = join_remote_path(&directory, &name) {
                    let _ = panel.update(cx, |panel, cx| {
                        panel.create_directory(
                            client.clone(),
                            generation,
                            directory.clone(),
                            target,
                            window,
                            cx,
                        )
                    });
                    true
                } else {
                    false
                }
            };
            let click = submit.clone();
            let theme = WorkspaceTheme::read(cx);
            workbench_dialog(dialog, px(580.), theme)
                .title("新建远程目录")
                .child(
                    dialog_body(theme)
                        .child(crate::dialog_style::labeled_field(
                            "目录名",
                            Input::new(&input).aria_label("目录名"),
                        ))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted)
                                .child("将在当前远程目录下创建"),
                        )
                        .child(dialog_path(directory_label.clone(), theme)),
                )
                .footer(
                    dialog_footer(theme)
                        .child(
                            pointer_button("cancel-create-remote-directory")
                                .label("取消")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            pointer_button("confirm-create-remote-directory")
                                .label("创建")
                                .primary()
                                .on_click(move |_, window, cx| {
                                    if click(window, cx) {
                                        window.close_dialog(cx);
                                    }
                                }),
                        ),
                )
                .on_ok(move |_, window, cx| submit(window, cx))
        });
    }

    fn create_directory(
        &mut self,
        client: FileClient,
        generation: u64,
        directory: String,
        target: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.connection_generation != generation || self.client.is_none() {
            return;
        }
        let request = self
            .runtime
            .spawn(async move { client.create_dir(&target).await });
        cx.spawn_in(window, async move |panel, cx| {
            let result = request.await;
            let _ = panel.update_in(cx, |panel, window, cx| {
                if panel.connection_generation != generation {
                    return;
                }
                match result {
                    Ok(Ok(()))
                        if panel.directory_task.is_none()
                            && panel.current_path() == Some(&directory) =>
                    {
                        panel.refresh(window, cx)
                    }
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => panel.directory_error = Some(error.to_string()),
                    Err(_) => panel.directory_error = Some("新建目录的任务已中断。".into()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

enum PreviewStatus {
    Loading,
    Ready,
    Failed(String),
}

struct FilePreview {
    file: SharedString,
    content: Entity<TextareaState>,
    status: PreviewStatus,
    #[cfg(feature = "mcp")]
    shareable: Option<crate::mcp::TextPreview>,
}

impl FilePreview {
    fn new(file: FileEntry, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            file: file.path.into(),
            content: cx.new(|cx| TextareaState::new(window, cx)),
            status: PreviewStatus::Loading,
            #[cfg(feature = "mcp")]
            shareable: None,
        }
    }
}

impl Render for FilePreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let body = match &self.status {
            PreviewStatus::Loading => div()
                .text_color(theme.muted)
                .child("正在读取文件…")
                .into_any_element(),
            PreviewStatus::Failed(error) => div()
                .text_color(theme.danger)
                .child(error.clone())
                .into_any_element(),
            PreviewStatus::Ready => Textarea::new(&self.content)
                .readonly(true)
                .w_full()
                .h((window.viewport_size().height * 0.55).min(px(360.)))
                .font_family(MONO_FONT)
                .into_any_element(),
        };
        div()
            .id("remote-file-preview")
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .font_family(MONO_FONT)
                    .text_size(px(12.))
                    .text_color(theme.muted)
                    .truncate()
                    .child(self.file.clone()),
            )
            .child(body)
    }
}

fn decode_preview(mut bytes: Vec<u8>) -> Result<String, String> {
    if bytes.starts_with(b"\xef\xbb\xbf") {
        bytes.drain(..3);
    }
    let text =
        String::from_utf8(bytes).map_err(|_| "此文件不是 UTF-8 文本，请先下载。".to_owned())?;
    if text
        .chars()
        .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err("此文件包含二进制内容，请先下载。".into());
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::decode_preview;

    #[test]
    fn preview_accepts_utf8_and_declines_binary_or_undecodable_files() {
        assert_eq!(
            decode_preview([b"\xef\xbb\xbf", "远程文本\r\n\t".as_bytes()].concat()).unwrap(),
            "远程文本\r\n\t"
        );
        assert!(decode_preview(vec![0xff, 0xfe]).is_err());
        assert!(decode_preview(b"name\0hidden".to_vec()).is_err());
    }
}
