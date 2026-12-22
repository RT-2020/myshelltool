//! Editor-only data stored underneath the native workbench profile.

use std::{
    collections::HashSet,
    fs,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

use super::TextSettings;
use crate::files::FILE_EDITOR_LIMIT;

const BACKUP_LIMIT: usize = 3;
// JSON escapes control bytes, and binary arrays can expand to four ASCII bytes per byte.
const RECORD_LIMIT: u64 = (FILE_EDITOR_LIMIT * 7 * BACKUP_LIMIT + 65_536) as u64;
static STORAGE: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub(super) enum DocumentKey {
    Local(String),
    Remote { server: String, path: String },
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Draft {
    pub text: String,
    pub settings: TextSettings,
    pub baseline: Option<String>,
}

#[derive(Clone)]
pub(super) struct DraftRevision {
    pub draft: Draft,
    pub version: String,
}

#[derive(Deserialize, Serialize)]
struct Envelope<T> {
    key: DocumentKey,
    content: T,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Backup {
    pub timestamp: u64,
    pub bytes: Vec<u8>,
}

#[derive(Clone)]
pub(super) struct EditorStorage(PathBuf);

impl EditorStorage {
    pub fn new(root: PathBuf) -> Result<Self, String> {
        if !root.is_absolute() {
            return Err("编辑器存储需要独立配置的绝对路径。".into());
        }
        Ok(Self(root.join("editor")))
    }

    pub fn draft(&self, key: &DocumentKey) -> Result<Option<DraftRevision>, String> {
        let path = self.record("drafts", key)?;
        let Some(bytes) = read_bounded(&path)? else {
            return Ok(None);
        };
        let record: Envelope<Draft> =
            serde_json::from_slice(&bytes).map_err(|_| "编辑器草稿记录损坏，原记录已保留。")?;
        if &record.key != key {
            return Err("编辑器草稿归属不一致，原记录已保留。".into());
        }
        if record.content.text.len() > FILE_EDITOR_LIMIT
            || record.content.text.contains('\0')
            || myshelltool_core::text_codec::encoding_for_label(&record.content.settings.encoding)
                .is_err()
        {
            return Err("编辑器草稿内容或编码无效，原记录已保留。".into());
        }
        Ok(Some(DraftRevision {
            draft: record.content,
            version: fingerprint(&bytes),
        }))
    }

    pub fn save_draft(
        &self,
        key: &DocumentKey,
        draft: &Draft,
        expected: Option<&str>,
    ) -> Result<String, String> {
        self.save_draft_set(std::iter::once((key, draft, expected)))?
            .pop()
            .ok_or_else(|| "草稿保存未返回版本。".into())
    }

    pub fn save_draft_set<'a>(
        &self,
        drafts: impl IntoIterator<Item = (&'a DocumentKey, &'a Draft, Option<&'a str>)>,
    ) -> Result<Vec<String>, String> {
        let _profile_lock = self.lock_drafts()?;
        let _lock = STORAGE.lock().map_err(|_| "编辑器存储暂不可用。")?;
        let mut seen = HashSet::new();
        let mut prepared = Vec::new();
        for (key, draft, expected) in drafts {
            if draft.text.len() > FILE_EDITOR_LIMIT || draft.text.contains('\0') {
                return Err("草稿包含 NUL 字节或超过 2 MiB。".into());
            }
            if !seen.insert(key) {
                return Err("多个标签正在编辑同一个文件，请先分别保存或关闭重复标签。".into());
            }
            let current = self.draft(key)?;
            if let Some(current) = current.as_ref().filter(|record| &record.draft == draft) {
                prepared.push((None, current.version.clone()));
                continue;
            }
            if current.as_ref().map(|record| record.version.as_str()) != expected {
                return Err("保存的草稿已变化，原草稿和当前编辑均保留。请重新核对。".into());
            }
            let data = Self::serialize_with_revision(
                key,
                draft,
                Some(format!("{:032x}", rand::random::<u128>())),
            )?;
            let version = fingerprint(&data);
            prepared.push((Some((self.record("drafts", key)?, data)), version));
        }
        let mut versions = Vec::with_capacity(prepared.len());
        for (write, version) in prepared {
            if let Some((path, data)) = write {
                myshelltool_core::write_atomic(path, data)?;
            }
            versions.push(version);
        }
        Ok(versions)
    }

    pub fn delete_draft(&self, key: &DocumentKey, expected: &str) -> Result<bool, String> {
        let _profile_lock = self.lock_drafts()?;
        let Some(record) = self.draft(key)? else {
            return Ok(false);
        };
        if record.version != expected {
            return Ok(false);
        }
        fs::remove_file(self.record("drafts", key)?).map_err(|_| "无法删除经确认的草稿。")?;
        Ok(true)
    }

    pub fn lock_drafts(&self) -> Result<fs::File, String> {
        crate::asset_lock::lock_profile_file(&self.0, "drafts.lock", "编辑器草稿")
    }

    pub fn backups(&self, key: &DocumentKey) -> Result<Vec<Backup>, String> {
        Ok(self.read("backups", key)?.unwrap_or_default())
    }

    pub fn backup(&self, key: &DocumentKey, bytes: Vec<u8>) -> Result<(), String> {
        if bytes.len() > FILE_EDITOR_LIMIT {
            return Err("文件超过备份上限。".into());
        }
        let _lock = STORAGE.lock().map_err(|_| "编辑器存储暂不可用。")?;
        let mut backups = self.backups(key)?;
        if backups.first().is_some_and(|backup| backup.bytes == bytes) {
            return Ok(());
        }
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "系统时钟不适合记录备份。")?
            .as_secs();
        backups.insert(0, Backup { timestamp, bytes });
        backups.truncate(BACKUP_LIMIT);
        self.write("backups", key, backups)
    }

    fn record(&self, directory: &str, key: &DocumentKey) -> Result<PathBuf, String> {
        let id =
            serde_json::to_vec(key).map_err(|error| format!("无法处理编辑器文件标识。{error}"))?;
        let root = self.0.join(directory);
        let path = root.join(format!("{}.json", fingerprint(&id)));
        for ancestor in root.ancestors() {
            crate::asset_lock::verify_path(ancestor, true)?;
        }
        crate::asset_lock::verify_path(&path, false)?;
        Ok(path)
    }

    fn read<T: DeserializeOwned>(
        &self,
        directory: &str,
        key: &DocumentKey,
    ) -> Result<Option<T>, String> {
        let path = self.record(directory, key)?;
        let Some(bytes) = read_bounded(&path)? else {
            return Ok(None);
        };
        let record: Envelope<T> =
            serde_json::from_slice(&bytes).map_err(|_| "编辑器存储记录损坏，原记录已保留。")?;
        if &record.key != key {
            return Err("编辑器存储归属不一致，原记录已保留。".into());
        }
        Ok(Some(record.content))
    }

    fn write<T: Serialize>(
        &self,
        directory: &str,
        key: &DocumentKey,
        content: T,
    ) -> Result<(), String> {
        let path = self.record(directory, key)?;
        myshelltool_core::write_atomic(path, Self::serialize(key, content)?)
    }

    fn serialize<T: Serialize>(key: &DocumentKey, content: T) -> Result<Vec<u8>, String> {
        Self::serialize_with_revision(key, content, None)
    }

    fn serialize_with_revision<T: Serialize>(
        key: &DocumentKey,
        content: T,
        revision: Option<String>,
    ) -> Result<Vec<u8>, String> {
        let data = serde_json::to_vec(&Envelope {
            key: key.clone(),
            content,
            revision,
        })
        .map_err(|_| "无法编码编辑器存储记录。")?;
        if data.len() as u64 > RECORD_LIMIT {
            return Err("编辑器存储记录超出上限。".into());
        }
        Ok(data)
    }
}

pub(super) fn fingerprint(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn read_bounded(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("无法读取编辑器记录（{}）。", error.kind())),
    };
    if !file
        .metadata()
        .map_err(|_| "无法核对编辑器记录。")?
        .is_file()
    {
        return Err("编辑器记录不是普通文件。".into());
    }
    let mut contents = Vec::new();
    file.take(RECORD_LIMIT + 1)
        .read_to_end(&mut contents)
        .map_err(|_| "无法读取编辑器记录。")?;
    if contents.len() as u64 > RECORD_LIMIT {
        return Err("编辑器记录超出支持大小，原记录已保留。".into());
    }
    Ok(Some(contents))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let directory = std::env::temp_dir().join(format!(
                "myshelltool-editor-test-{:032x}",
                rand::random::<u128>()
            ));
            fs::create_dir(&directory).unwrap();
            Self(directory)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn drafts_are_scoped_to_a_server_identity_and_corruption_is_not_overwritten() {
        let fixture = Fixture::new();
        let store = EditorStorage::new(fixture.0.clone()).unwrap();
        let key = |server: &str| DocumentKey::Remote {
            server: server.into(),
            path: "/settings.conf".into(),
        };
        let draft = || Draft {
            text: "启用=1\n".into(),
            settings: TextSettings::default(),
            baseline: Some("baseline".into()),
        };
        store.save_draft(&key("first"), &draft(), None).unwrap();
        assert_eq!(
            store.draft(&key("first")).unwrap().unwrap().draft.text,
            "启用=1\n"
        );
        assert!(store.draft(&key("second")).unwrap().is_none());
        let record = store.record("drafts", &key("first")).unwrap();
        fs::write(&record, b"incomplete").unwrap();
        assert!(store.save_draft(&key("first"), &draft(), None).is_err());
        assert_eq!(fs::read(record).unwrap(), b"incomplete");
    }

    #[test]
    fn draft_set_checks_all_records_and_duplicate_targets_before_writing() {
        let fixture = Fixture::new();
        let store = EditorStorage::new(fixture.0.clone()).unwrap();
        let first = DocumentKey::Local("first.json".into());
        let second = DocumentKey::Local("second.json".into());
        let draft = Draft {
            text: "保留未保存的编辑".into(),
            settings: TextSettings {
                encoding: "gbk".into(),
                ..TextSettings::default()
            },
            baseline: Some("fixture-baseline".into()),
        };
        assert!(
            store
                .save_draft_set([(&first, &draft, None), (&first, &draft, None)])
                .is_err()
        );
        assert!(store.draft(&first).unwrap().is_none());
        store.save_draft(&second, &draft, None).unwrap();
        let second_record = store.record("drafts", &second).unwrap();
        fs::write(&second_record, b"incomplete").unwrap();
        assert!(
            store
                .save_draft_set([(&first, &draft, None), (&second, &draft, None)])
                .is_err()
        );
        assert!(store.draft(&first).unwrap().is_none());
        assert_eq!(fs::read(second_record).unwrap(), b"incomplete");
        store.save_draft_set([(&first, &draft, None)]).unwrap();
        let recovered = store.draft(&first).unwrap().unwrap();
        assert!(recovered.draft == draft);
    }

    #[test]
    fn draft_compare_and_swap_rejects_stale_replace_and_cleanup_across_writers() {
        let fixture = Fixture::new();
        let first = EditorStorage::new(fixture.0.clone()).unwrap();
        let second = EditorStorage::new(fixture.0.clone()).unwrap();
        let key = DocumentKey::Local("fixture.txt".into());
        let mut draft = Draft {
            text: "first revision".into(),
            settings: TextSettings::default(),
            baseline: None,
        };
        let old = first.save_draft(&key, &draft, None).unwrap();
        assert_eq!(second.save_draft(&key, &draft, None).unwrap(), old);
        draft.text = "newer revision".into();
        let next = second.save_draft(&key, &draft, Some(&old)).unwrap();
        assert!(!first.delete_draft(&key, &old).unwrap());
        draft.text = "stale change".into();
        assert!(first.save_draft(&key, &draft, Some(&old)).is_err());
        assert_eq!(first.draft(&key).unwrap().unwrap().version, next);
        assert!(second.delete_draft(&key, &next).unwrap());
        assert!(first.draft(&key).unwrap().is_none());
    }

    #[test]
    fn older_draft_envelopes_have_a_revision_and_remain_readable() {
        let fixture = Fixture::new();
        let store = EditorStorage::new(fixture.0.clone()).unwrap();
        let key = DocumentKey::Local("older-fixture.txt".into());
        let draft = Draft {
            text: "existing draft".into(),
            settings: TextSettings::default(),
            baseline: None,
        };
        let path = store.record("drafts", &key).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let legacy = EditorStorage::serialize(&key, &draft).unwrap();
        fs::write(&path, &legacy).unwrap();
        let read = store.draft(&key).unwrap().unwrap();
        assert!(read.draft == draft);
        assert_eq!(read.version, fingerprint(&legacy));
        assert_eq!(store.save_draft(&key, &draft, None).unwrap(), read.version);
        assert_eq!(fs::read(path).unwrap(), legacy);
    }

    #[test]
    fn backups_keep_three_original_byte_snapshots_in_write_order() {
        let fixture = Fixture::new();
        let store = EditorStorage::new(fixture.0.clone()).unwrap();
        let key = DocumentKey::Local("fixture.txt".into());
        for version in 1..=4 {
            store.backup(&key, vec![version]).unwrap();
        }
        assert_eq!(
            store
                .backups(&key)
                .unwrap()
                .into_iter()
                .map(|backup| backup.bytes)
                .collect::<Vec<_>>(),
            [vec![4], vec![3], vec![2]]
        );
    }
}
