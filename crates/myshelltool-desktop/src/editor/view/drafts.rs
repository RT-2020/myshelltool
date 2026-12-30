use std::path::Path;

use gpui_kit::{App, Context, PromptButton, PromptLevel, Window};

use super::{DocumentKey, EditorTarget, EditorView};
use crate::editor::{
    encode,
    storage::{Draft, DraftRevision, EditorStorage, fingerprint},
};

#[derive(Clone)]
pub(super) struct DraftBinding {
    pub key: DocumentKey,
    pub record: Option<DraftRevision>,
    pub owned: bool,
}

impl EditorTarget {
    async fn checked_draft_keys(
        &self,
    ) -> Result<Option<(DocumentKey, Option<DocumentKey>)>, String> {
        match self {
            Self::Local(path) => {
                if !path.is_absolute() {
                    return Err("无法确认本机草稿的绝对文件身份。".into());
                }
                let resolved = tokio::fs::canonicalize(path)
                    .await
                    .map_err(|_| "无法核对本机草稿文件的规范路径。")?;
                let canonical = local_draft_spelling(&resolved).ok_or("本机路径无法用于草稿。")?;
                if !matches_local_draft_path(path, &canonical)? {
                    return Err("草稿仅按规范文件路径关联。请在文件列表打开原路径。".into());
                }
                let legacy = resolved
                    .to_str()
                    .filter(|original| *original != canonical)
                    .map(|original| DocumentKey::Local(original.to_owned()));
                Ok(Some((DocumentKey::Local(canonical), legacy)))
            }
            Self::Remote {
                path,
                client,
                identity,
            } => {
                let Some(server) = identity.as_ref().filter(|value| !value.is_empty()) else {
                    return Ok(None);
                };
                if !path.starts_with('/')
                    || client.canonicalize(path).await.ok().as_deref() != Some(path)
                {
                    return Err("远程文件路径或会话已变化，未处理草稿。".into());
                }
                Ok(Some((
                    DocumentKey::Remote {
                        server: server.clone(),
                        path: path.clone(),
                    },
                    None,
                )))
            }
        }
    }

    pub(super) async fn matches_draft_key(&self, expected: &DocumentKey) -> Result<bool, String> {
        Ok(self
            .checked_draft_keys()
            .await?
            .is_some_and(|(canonical, legacy)| {
                &canonical == expected || legacy.as_ref() == Some(expected)
            }))
    }
}

fn matches_local_draft_path(path: &Path, canonical: &str) -> Result<bool, String> {
    crate::asset_lock::verify_path(path, false)?;
    for parent in path.ancestors().skip(1) {
        crate::asset_lock::verify_path(parent, true)?;
    }
    let Some(spelling) = local_draft_spelling(path) else {
        return Ok(false);
    };
    if spelling == canonical {
        return Ok(true);
    }
    #[cfg(windows)]
    {
        use crate::files::transfer_targets::local_targets_overlap;
        let canonical = Path::new(canonical);
        let same_components = |spelling: &str| {
            let spelling = Path::new(spelling);
            spelling.components().count() == canonical.components().count()
                && local_targets_overlap(spelling, canonical)
        };
        Ok(same_components(&spelling)
            || long_windows_path(path)
                .and_then(|long| local_draft_spelling(&long))
                .is_some_and(|long| same_components(&long)))
    }
    #[cfg(not(windows))]
    Ok(false)
}

#[cfg(windows)]
fn long_windows_path(path: &Path) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;

    let mut source: Vec<_> = path.as_os_str().encode_wide().collect();
    if source.contains(&0) {
        return None;
    }
    source.push(0);
    let required = unsafe { GetLongPathNameW(source.as_ptr(), std::ptr::null_mut(), 0) };
    if required == 0 || required > 32_768 {
        return None;
    }
    let mut buffer = vec![0; required as usize];
    let length = unsafe { GetLongPathNameW(source.as_ptr(), buffer.as_mut_ptr(), required) };
    if length == 0 || length >= required {
        return None;
    }
    Some(std::ffi::OsString::from_wide(&buffer[..length as usize]).into())
}

#[cfg(windows)]
pub(super) fn local_draft_spelling(path: &Path) -> Option<String> {
    use std::path::{Component, Prefix};

    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return None;
    };
    let mut spelling = match prefix.kind() {
        Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => format!("{}:", char::from(drive)),
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            format!(r"\\{}\{}", server.to_str()?, share.to_str()?)
        }
        _ => return None,
    };
    if !matches!(parts.next(), Some(Component::RootDir)) {
        return None;
    }
    for part in parts {
        let Component::Normal(name) = part else {
            return None;
        };
        spelling.push('\\');
        spelling.push_str(name.to_str()?);
    }
    Some(spelling)
}

#[cfg(not(windows))]
pub(super) fn local_draft_spelling(path: &Path) -> Option<String> {
    path.to_str().map(str::to_owned)
}

pub(super) async fn read_binding(
    target: EditorTarget,
    storage: EditorStorage,
) -> Result<Option<DraftBinding>, String> {
    let Some((key, legacy)) = target.checked_draft_keys().await? else {
        return Ok(None);
    };
    tokio::task::spawn_blocking(move || {
        let record = storage.draft(&key)?;
        if let Some(legacy) = legacy
            && let Some(legacy_record) = storage.draft(&legacy)?
        {
            if record.is_some() {
                return Err("同一规范路径存在两份历史草稿，已保留原记录。".into());
            }
            return Ok(Some(DraftBinding {
                key: legacy,
                record: Some(legacy_record),
                owned: false,
            }));
        }
        Ok(Some(DraftBinding {
            key,
            record,
            owned: false,
        }))
    })
    .await
    .map_err(|_| "草稿读取任务已中断。")?
}

impl EditorView {
    fn draft_editor_visible(&self, cx: &App) -> bool {
        self.workspace.as_ref().is_none_or(|(workspace, id)| {
            workspace
                .upgrade()
                .is_some_and(|workspace| workspace.read(cx).shows(*id))
        })
    }
    pub(super) fn install_binding(
        &mut self,
        binding: Result<Option<DraftBinding>, String>,
        file_status: &str,
        cx: &mut Context<Self>,
    ) {
        self.draft_offer = false;
        self.draft_binding = None;
        match binding {
            Ok(binding) => {
                if let Some((loaded, record)) = self
                    .loaded
                    .as_ref()
                    .zip(binding.as_ref().and_then(|binding| binding.record.as_ref()))
                {
                    self.draft_offer = !equal_bytes(&record.draft, &loaded.snapshot.bytes);
                }
                self.draft_binding = binding;
            }
            Err(error) => self.message(format!("{file_status}{error}"), true, cx),
        }
    }

    pub(super) fn draft(&self, cx: &App) -> Draft {
        Draft {
            text: self.engine.read(cx).value().to_string(),
            settings: self.settings.clone(),
            baseline: self
                .loaded
                .as_ref()
                .map(|loaded| fingerprint(&loaded.snapshot.bytes)),
        }
    }

    pub(super) fn defer_draft_offer(&mut self, cx: &mut Context<Self>) {
        self.draft_offer = false;
        self.message("已保留磁盘版本和本机草稿，可稍后选择加载草稿。", false, cx);
    }

    pub(super) fn load_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(storage) = self.storage.clone() else {
            return;
        };
        let target = self.target.clone();
        let intent = self.editor_intent(cx);
        self.perform(
            window,
            cx,
            read_binding(target, storage),
            move |view, binding, window, cx| {
                if !view.draft_editor_visible(cx) || !view.still_intends(&intent, cx) {
                    return;
                }
                let Some(binding) = binding.filter(|binding| binding.record.is_some()) else {
                    view.message("没有已保存的草稿。", false, cx);
                    return;
                };
                view.offer_action(binding, false, window, cx);
            },
        );
    }

    pub(super) fn restore_offered_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(binding) = self.draft_binding.clone() {
            self.offer_action(binding, false, window, cx);
        }
    }

    pub(super) fn discard_offered_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(binding) = self.draft_binding.clone() {
            self.offer_action(binding, true, window, cx);
        }
    }

    fn offer_action(
        &mut self,
        binding: DraftBinding,
        discard: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(record) = binding.record.as_ref() else {
            return;
        };
        let detail = if discard {
            "只删除此刻核对的草稿版本。文件和当前编辑不会变化。"
        } else if self.dirty {
            "恢复会替换当前未保存的编辑。磁盘文件不会变化。"
        } else if self
            .loaded
            .as_ref()
            .map(|loaded| fingerprint(&loaded.snapshot.bytes))
            != record.draft.baseline
        {
            "磁盘版本与草稿基线不同。只加载编辑器，写回时仍将核对实际文件。"
        } else {
            "草稿会作为未保存的编辑加载。磁盘文件不会变化。"
        };
        let intent = self.editor_intent(cx);
        let answer = window.prompt(
            PromptLevel::Warning,
            if discard {
                "确认丢弃草稿？"
            } else {
                "确认恢复草稿？"
            },
            Some(detail),
            &[
                PromptButton::Cancel("取消".into()),
                PromptButton::Other(
                    if discard {
                        "丢弃这份草稿"
                    } else {
                        "恢复这份草稿"
                    }
                    .into(),
                ),
            ],
            cx,
        );
        cx.spawn_in(window, async move |view, cx| {
            if answer.await.ok() == Some(1) {
                let _ = view.update_in(cx, |view, window, cx| {
                    if view.draft_editor_visible(cx) && view.still_intends(&intent, cx) {
                        view.apply_draft(binding, discard, window, cx);
                    } else {
                        view.message("确认期间编辑内容发生变化，草稿未处理。", true, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn apply_draft(
        &mut self,
        binding: DraftBinding,
        discard: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(storage) = self.storage.clone() else {
            return;
        };
        let Some(expected) = binding.record.as_ref().map(|record| record.version.clone()) else {
            return;
        };
        let target = self.target.clone();
        let intent = self.editor_intent(cx);
        self.perform(
            window,
            cx,
            async move {
                if !target.matches_draft_key(&binding.key).await? {
                    return Err("草稿或来源已变化，请重新加载检查。现有草稿已保留。".into());
                }
                let key = binding.key.clone();
                if discard {
                    if !tokio::task::spawn_blocking(move || storage.delete_draft(&key, &expected))
                        .await
                        .map_err(|_| "草稿删除任务已中断。")??
                    {
                        return Err("草稿已变化，未删除。".into());
                    }
                    return Ok((binding, None));
                }
                tokio::task::spawn_blocking(move || {
                    let lock = storage.lock_drafts()?;
                    let record = storage.draft(&key)?;
                    if record.as_ref().map(|record| &record.version) != Some(&expected) {
                        return Err("草稿已变化，请重新加载检查。原记录已保留。".into());
                    }
                    Ok((
                        DraftBinding {
                            key,
                            record,
                            owned: false,
                        },
                        Some(lock),
                    ))
                })
                .await
                .map_err(|_| "草稿恢复任务已中断。")?
            },
            move |view, (mut binding, _lock), window, cx| {
                if !view.draft_editor_visible(cx) || !view.still_intends(&intent, cx) {
                    return;
                }
                if discard {
                    binding.record = None;
                    view.message("已丢弃确认的草稿版本。", false, cx);
                } else if let Some(record) = &binding.record {
                    view.settings = record.draft.settings.clone();
                    view.engine.update(cx, |editor, cx| {
                        editor.set_value(record.draft.text.clone(), window, cx)
                    });
                    view.recheck_dirty(cx);
                    view.queue_preview(cx);
                    view.message("草稿已恢复，尚未写回文件。", false, cx);
                }
                binding.owned = !discard;
                view.draft_binding = Some(binding);
                view.draft_offer = false;
            },
        );
    }

    pub(super) fn save_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(storage) = self.storage.clone() else {
            return;
        };
        let target = self.target.clone();
        let intent = self.editor_intent(cx);
        self.perform(
            window,
            cx,
            read_binding(target, storage),
            move |view, binding, window, cx| {
                if !view.draft_editor_visible(cx) || !view.still_intends(&intent, cx) {
                    return;
                }
                let Some(binding) = binding else { return };
                let draft = view.draft(cx);
                let can_write = binding.record.as_ref().is_none_or(|record| {
                    record.draft == draft
                        || view.draft_binding.as_ref().is_some_and(|own| {
                            own.owned
                                && own.key == binding.key
                                && own
                                    .record
                                    .as_ref()
                                    .is_some_and(|owned| owned.version == record.version)
                        })
                });
                if can_write {
                    view.write_draft(binding, window, cx);
                    return;
                }
                let answer = window.prompt(
                    PromptLevel::Warning,
                    "更换已保存的草稿？",
                    Some(
                        "已有另一份草稿。确认只替换当前核对的版本；若它再次变化，两个版本均保留。",
                    ),
                    &[
                        PromptButton::Cancel("取消".into()),
                        PromptButton::Other("更换草稿".into()),
                    ],
                    cx,
                );
                cx.spawn_in(window, async move |view, cx| {
                    if answer.await.ok() == Some(1) {
                        let _ = view.update_in(cx, |view, window, cx| {
                            if view.draft_editor_visible(cx) && view.still_intends(&intent, cx) {
                                view.write_draft(binding, window, cx);
                            } else {
                                view.message("当前编辑已变化，未更换草稿。", true, cx);
                            }
                        });
                    }
                })
                .detach();
            },
        );
    }

    fn write_draft(&mut self, binding: DraftBinding, window: &mut Window, cx: &mut Context<Self>) {
        let Some(storage) = self.storage.clone() else {
            return;
        };
        let target = self.target.clone();
        let draft = self.draft(cx);
        self.perform(
            window,
            cx,
            async move {
                if !target.matches_draft_key(&binding.key).await? {
                    return Err("草稿文件归属已变化，未保存。".into());
                }
                tokio::task::spawn_blocking(move || {
                    let version = storage.save_draft(
                        &binding.key,
                        &draft,
                        binding
                            .record
                            .as_ref()
                            .map(|record| record.version.as_str()),
                    )?;
                    Ok(DraftBinding {
                        key: binding.key,
                        record: Some(DraftRevision { version, draft }),
                        owned: true,
                    })
                })
                .await
                .map_err(|_| "草稿写入任务已中断。")?
            },
            |view, binding, _, cx| {
                view.draft_binding = Some(binding);
                view.draft_offer = false;
                view.message("草稿已保存到本机。", false, cx);
            },
        );
    }
}

pub(super) fn equal_bytes(draft: &Draft, bytes: &[u8]) -> bool {
    encode(&draft.text, &draft.settings).is_ok_and(|expected| expected == bytes)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn windows_draft_keys_keep_legacy_spellings_for_disks_and_shares() {
        for (path, canonical) in [
            (r"\\?\C:\editor\fixture.txt", r"C:\editor\fixture.txt"),
            (
                r"\\?\UNC\files.example\workspace\fixture.txt",
                r"\\files.example\workspace\fixture.txt",
            ),
        ] {
            assert_eq!(
                local_draft_spelling(Path::new(path)).as_deref(),
                Some(canonical)
            );
            assert_eq!(
                local_draft_spelling(Path::new(canonical)).as_deref(),
                Some(canonical)
            );
        }
        assert_eq!(local_draft_spelling(Path::new(r"\\.\C:\fixture.txt")), None);
        assert_eq!(local_draft_spelling(Path::new(r"C:fixture.txt")), None);
    }

    #[tokio::test]
    async fn windows_draft_uses_one_key_for_alternate_case_of_a_regular_file() {
        let root = std::env::temp_dir().join(format!(
            "myshelltool-editor-path-{:032x}",
            rand::random::<u128>()
        ));
        struct Fixture(std::path::PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(self.0.join("Draft.txt"));
                let _ = std::fs::remove_dir(&self.0);
            }
        }
        std::fs::create_dir(&root).unwrap();
        let fixture = Fixture(root);
        let original = fixture.0.join("Draft.txt");
        std::fs::write(&original, b"fixture").unwrap();
        let (key, _) = EditorTarget::Local(original.clone())
            .checked_draft_keys()
            .await
            .unwrap()
            .unwrap();
        assert!(
            EditorTarget::Local(fixture.0.join("draft.TXT"))
                .matches_draft_key(&key)
                .await
                .unwrap()
        );
        let canonical = local_draft_spelling(&original.canonicalize().unwrap()).unwrap();
        assert!(!matches_local_draft_path(&original, &format!("{canonical}.other")).unwrap());
    }
}
