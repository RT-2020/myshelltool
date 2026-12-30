//! Filter a GUI-approved directory snapshot. This module cannot issue SFTP requests.

use regex::Regex;
use serde_json::{Map, Value, json};

use super::preview::unsafe_display_char;
#[cfg(any(feature = "desktop", test))]
use super::shareable_path;
#[cfg(any(feature = "desktop", test))]
use crate::files::{DirectoryListing, EntryKind, join_remote_path};

pub(crate) const CACHE_LIMIT: usize = 2048;
const MAX_RESULTS: usize = 1000;
#[cfg(any(feature = "desktop", test))]
const MEBIBYTE: u64 = 1024 * 1024;
#[cfg(any(feature = "desktop", test))]
const MAX_BODY_BYTES: usize = 256 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileSearch {
    pub name: Option<String>,
    pub min_size_mb: Option<u64>,
    pub mtime_days: Option<i64>,
    pub limit: usize,
}

pub(super) fn schema(asset: Value) -> Value {
    json!({
        "type": "object",
        "properties": {
            "asset_id": asset,
            "path": {"type": "string", "description": "GUI 已选定且仍有效的远程目录规范路径。只搜索已加载的这一层。"},
            "name": {"type": "string", "description": "对单个文件名使用 POSIX 通配 *、? 和 [...]。"},
            "minSizeMb": {"type": "integer", "minimum": 0, "description": "体积向上取整到 MiB 后严格大于该值。"},
            "mtimeDays": {"type": "integer", "description": "负值选择不足 N 个整日，非负值选择超过 N 个整日。"},
            "limit": {"type": "integer", "minimum": 0, "description": "最多返回的匹配项。默认 100，最大 1000。"}
        },
        "required": ["asset_id","path"],
        "additionalProperties": false
    })
}

impl FileSearch {
    pub(super) fn parse(args: &mut Map<String, Value>) -> Result<Self, &'static str> {
        let name = args
            .remove("name")
            .map(|value| {
                let text = value.as_str().ok_or("文件名通配不是字符串。")?;
                if text.len() > 256
                    || text.contains(['/', '\\'])
                    || text.chars().any(unsafe_display_char)
                {
                    return Err("请输入有效的单层文件名通配。");
                }
                if text.is_empty() {
                    return Ok(None);
                }
                compile_glob(text)?;
                Ok(Some(text.to_owned()))
            })
            .transpose()?
            .flatten();
        let min_size_mb = unsigned(args, "minSizeMb")?;
        let limit = unsigned(args, "limit")?
            .unwrap_or(100)
            .min(MAX_RESULTS as u64) as usize;
        let mtime_days = args
            .remove("mtimeDays")
            .map(|value| value.as_i64().ok_or("mtimeDays 需要有符号整数。"))
            .transpose()?;
        Ok(Self {
            name,
            min_size_mb,
            mtime_days,
            limit,
        })
    }

    #[cfg(any(feature = "desktop", test))]
    pub(crate) fn filter(
        &self,
        listing: &DirectoryListing,
        observed_seconds: Option<u64>,
    ) -> Result<Value, &'static str> {
        if !shareable_path(&listing.path) {
            return Err("当前目录不在可共享范围。");
        }
        if self.mtime_days.is_some() && observed_seconds.is_none() {
            return Err("本机时钟不可用，无法比较文件修改时间。");
        }
        let matcher = self.name.as_deref().map(compile_glob).transpose()?;
        let mut entries = Vec::new();
        let mut matching = 0;
        let mut unknown_mtime = 0;
        let mut bytes = 0;
        let mut capped = false;
        for entry in listing.entries.iter().take(CACHE_LIMIT) {
            if !matches!(entry.kind, EntryKind::File | EntryKind::Directory)
                || entry.name.chars().count() > 256
                || !shareable_path(&entry.path)
                || join_remote_path(&listing.path, &entry.name).ok().as_deref() != Some(&entry.path)
                || matcher
                    .as_ref()
                    .is_some_and(|pattern| !pattern.is_match(&entry.name))
            {
                continue;
            }
            if self
                .min_size_mb
                .is_some_and(|minimum| entry.size.div_ceil(MEBIBYTE) <= minimum)
            {
                continue;
            }
            if let Some(bound) = self.mtime_days {
                let Some(modified) = entry.modified else {
                    unknown_mtime += 1;
                    continue;
                };
                let seconds = i128::from(observed_seconds.ok_or("无法核对本机时间。")?)
                    - i128::from(modified);
                let days = seconds.div_euclid(86_400);
                if (bound < 0 && days >= -i128::from(bound))
                    || (bound >= 0 && days <= i128::from(bound))
                {
                    continue;
                }
            }
            matching += 1;
            if capped || entries.len() == self.limit {
                continue;
            }
            let row = json!({
                // The listing model uses zero for both missing size and known empty files.
                // A positive value is the only size the snapshot can independently report.
                "name": entry.name, "path": entry.path, "size": (entry.size > 0).then_some(entry.size),
                "kind": if entry.kind == EntryKind::File { "file" } else { "directory" },
                "modified": entry.modified, "modifiedUnixSeconds": entry.modified, "permissions": entry.permissions,
            });
            let frame_size = serde_json::to_string(&row)
                .map_err(|_| "无法编码目录查询结果。")?
                .len()
                + 1;
            if bytes + frame_size > MAX_BODY_BYTES {
                capped = true;
                continue;
            }
            bytes += frame_size;
            entries.push(row);
        }
        Ok(json!({
            "path": listing.path,
            "source": "gui-loaded-sftp-directory",
            "recursive": false,
            "snapshotTruncated": listing.entries.len() > CACHE_LIMIT,
            "scannedEntries": listing.entries.len().min(CACHE_LIMIT),
            "limit": self.limit,
            "matchedEntries": matching,
            "truncated": entries.len() < matching,
            "missingModificationTime": unknown_mtime,
            "sizeNote": "size 为 null 时，已加载列表无法区分零字节与未返回大小。",
            "entries": entries,
            "scopeNote": "仅查询已加载的一层目录。敏感、隐藏、链接和不明路径已略去。结果不代表子目录、远端实时状态或其他资产。"
        }))
    }
}

fn unsigned(args: &mut Map<String, Value>, key: &str) -> Result<Option<u64>, &'static str> {
    args.remove(key)
        .map(|value| value.as_u64().ok_or("文件搜索的大小与数量需要非负整数。"))
        .transpose()
}

pub(super) fn compile_glob(text: &str) -> Result<Regex, &'static str> {
    let chars: Vec<_> = text.chars().collect();
    let mut pattern = String::from(r"\A");
    let mut at = 0;
    while at < chars.len() {
        match chars[at] {
            '*' => pattern.push_str(".*"),
            '?' => pattern.push('.'),
            '[' => {
                if let Some((class, end)) = parse_class(&chars, at + 1) {
                    pattern.push_str(&class);
                    at = end;
                } else {
                    pattern.push_str(r"\[");
                }
            }
            ch => pattern.push_str(&regex::escape(&ch.to_string())),
        }
        at += 1;
    }
    pattern.push_str(r"\z");
    Regex::new(&pattern).map_err(|_| "文件名通配的字符范围无效。")
}

fn parse_class(chars: &[char], mut at: usize) -> Option<(String, usize)> {
    let mut class = String::from("[");
    if matches!(chars.get(at), Some('!' | '^')) {
        class.push('^');
        at += 1;
    }
    let start = at;
    if chars.get(at) == Some(&']') {
        class.push_str(r"\]");
        at += 1;
    }
    while let Some(ch) = chars.get(at) {
        match ch {
            ']' if at > start => {
                class.push(']');
                return Some((class, at));
            }
            '[' if chars.get(at + 1) == Some(&':') => {
                let name_end = chars
                    .get(at + 2..)?
                    .windows(2)
                    .position(|pair| pair == [':', ']'])?
                    + at
                    + 2;
                let name: String = chars[at + 2..name_end].iter().collect();
                if ![
                    "alnum", "alpha", "blank", "cntrl", "digit", "graph", "lower", "print",
                    "punct", "space", "upper", "xdigit",
                ]
                .contains(&name.as_str())
                {
                    return None;
                }
                class.push_str("[:");
                class.push_str(&name);
                class.push_str(":]");
                at = name_end + 1;
            }
            '-' if at > start && chars.get(at + 1).is_some_and(|value| *value != ']') => {
                class.push('-')
            }
            ch => class.push_str(&regex::escape(&ch.to_string())),
        }
        at += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::FileEntry;

    fn row(path: &str, kind: EntryKind, size: u64, modified: Option<u64>) -> FileEntry {
        FileEntry {
            name: path.rsplit('/').next().unwrap().to_owned(),
            path: path.into(),
            kind,
            size,
            size_reported: true,
            modified,
            permissions: Some(0o640),
        }
    }

    #[test]
    fn glob_case_and_posix_character_classes_match_one_component() {
        let matcher = compile_glob("audit[[:digit:]][!x]?.log").unwrap();
        assert!(matcher.is_match("audit2世界.log"));
        assert!(!matcher.is_match("audit2x界.log"));
        assert!(!matcher.is_match("Audit2世界.log"));
        assert!(compile_glob("f[[]*").unwrap().is_match("f[hello"));
        assert!(compile_glob("a[-z]").unwrap().is_match("a-"));
    }

    #[test]
    fn filters_mib_rounded_and_full_days_and_preserves_partial_snapshot_metadata() {
        let now = 5 * 86_400;
        let mut listing = DirectoryListing {
            path: "/notes".into(),
            entries: vec![
                row(
                    "/notes/a.log",
                    EntryKind::File,
                    MEBIBYTE + 1,
                    Some(now - 86_400 - 1),
                ),
                row(
                    "/notes/b.log",
                    EntryKind::File,
                    MEBIBYTE + 1,
                    Some(now - 86_400),
                ),
                row("/notes/c.log", EntryKind::File, MEBIBYTE, Some(now - 10)),
                row("/notes/d.log", EntryKind::File, MEBIBYTE + 1, None),
                row(
                    "/notes/e.log",
                    EntryKind::Symlink,
                    MEBIBYTE + 1,
                    Some(now - 10),
                ),
                row(
                    "/notes/.hidden.log",
                    EntryKind::File,
                    MEBIBYTE + 1,
                    Some(now - 10),
                ),
                row(
                    "/notes/sub/item.log",
                    EntryKind::File,
                    MEBIBYTE + 1,
                    Some(now - 10),
                ),
                row(
                    "/elsewhere/g.log",
                    EntryKind::File,
                    MEBIBYTE + 1,
                    Some(now - 10),
                ),
            ],
        };
        let mut search = FileSearch {
            name: Some("*.log".into()),
            min_size_mb: Some(1),
            mtime_days: Some(-2),
            limit: 1,
        };
        let result = search.filter(&listing, Some(now)).unwrap();
        assert_eq!(result["matchedEntries"], 2);
        assert_eq!(result["truncated"], true);
        assert_eq!(result["missingModificationTime"], 1);
        assert_eq!(
            result["entries"][0]["modifiedUnixSeconds"],
            now - 86_400 - 1
        );
        assert_eq!(result["entries"][0]["permissions"], 0o640);
        search.mtime_days = Some(1);
        assert_eq!(
            search.filter(&listing, Some(now)).unwrap()["matchedEntries"],
            0
        );
        search.mtime_days = Some(0);
        assert_eq!(
            search.filter(&listing, Some(now)).unwrap()["matchedEntries"],
            2
        );
        assert!(search.filter(&listing, None).is_err());
        listing.entries.resize(
            CACHE_LIMIT + 1,
            row("/notes/ignored.txt", EntryKind::File, 0, None),
        );
        assert_eq!(
            search.filter(&listing, Some(now)).unwrap()["snapshotTruncated"],
            true
        );
    }

    #[test]
    fn zero_or_unknown_length_is_explicit_and_does_not_pass_the_size_filter() {
        let listing = DirectoryListing {
            path: "/notes".into(),
            entries: vec![row("/notes/empty.txt", EntryKind::File, 0, None)],
        };
        let mut search = FileSearch {
            name: None,
            min_size_mb: None,
            mtime_days: None,
            limit: 100,
        };
        assert!(search.filter(&listing, None).unwrap()["entries"][0]["size"].is_null());
        search.min_size_mb = Some(0);
        assert_eq!(search.filter(&listing, None).unwrap()["matchedEntries"], 0);
    }
}
