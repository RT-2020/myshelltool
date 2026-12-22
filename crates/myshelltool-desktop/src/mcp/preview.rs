use myshelltool_core::{
    is_lossy_remote_path,
    mcp_file_policy::{is_sensitive_remote_path, normalize_remote_path},
};
#[cfg(any(feature = "desktop", test))]
use zeroize::Zeroizing;

pub const MAX_TEXT_BYTES: usize = 128 * 1024;

pub fn shareable_path(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= 1024
        && !path.contains('\\')
        && !path.chars().any(unsafe_display_char)
        && !is_lossy_remote_path(path)
        && !path
            .chars()
            .any(|value| ('\u{e000}'..='\u{e0ff}').contains(&value))
        && path == normalize_remote_path(path)
        && !path
            .split('/')
            .any(|part| part.starts_with('.') || myshelltool_core::redact_output(part) != part)
        && !is_sensitive_remote_path(path)
}

#[cfg(any(feature = "desktop", test))]
fn shareable_preview_path(path: &str) -> bool {
    shareable_path(path)
        && !path.split('/').any(|part| {
            matches!(
                part.to_ascii_lowercase().as_str(),
                "log"
                    | "logs"
                    | "journal"
                    | "journals"
                    | "run"
                    | "root"
                    | "proc"
                    | "sys"
                    | "dev"
                    | "boot"
                    | "secrets"
                    | "credentials"
            )
        })
        && path.rsplit('/').next().is_some_and(|name| {
            !name.split(['.', '_', '-']).any(|part| {
                matches!(
                    part.to_ascii_lowercase().as_str(),
                    "log" | "logs" | "journal" | "credential" | "password" | "token" | "secret"
                )
            })
        })
}

pub(crate) fn unsafe_display_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061c}' | '\u{200e}' ..='\u{200f}' | '\u{202a}' ..='\u{202e}' | '\u{2066}' ..='\u{2069}')
}

#[derive(Clone)]
#[cfg(any(feature = "desktop", test))]
pub struct TextPreview {
    revision: u128,
    path: String,
    text: Zeroizing<String>,
}

#[cfg(any(feature = "desktop", test))]
impl TextPreview {
    pub fn new(original: String, canonical: &str, text: String) -> Option<Self> {
        let text = Zeroizing::new(text);
        if original != canonical || !shareable_preview_path(&original) || !shareable_text(&text) {
            return None;
        }
        Some(Self {
            revision: rand::random(),
            path: original,
            text,
        })
    }

    #[cfg(feature = "desktop")]
    pub fn path(&self) -> &str {
        &self.path
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn revision(&self) -> u128 {
        self.revision
    }

    #[cfg(test)]
    pub(crate) fn page(&self, offset: usize, limit: usize) -> Result<String, &'static str> {
        self.build_page(offset, limit).map(|page| page.text)
    }

    #[cfg(any(feature = "desktop", test))]
    pub(crate) fn approved_page(
        &self,
        offset: usize,
        limit: usize,
    ) -> Result<serde_json::Value, &'static str> {
        serde_json::to_value(self.build_page(offset, limit)?)
            .map_err(|_| "无法封装已经核对的文本页面。")
    }

    fn build_page(
        &self,
        offset: usize,
        limit: usize,
    ) -> Result<super::pages::ApprovedPage, &'static str> {
        let total = self.text.len();
        if offset > total || !self.text.is_char_boundary(offset) {
            return Err("偏移未对齐本机已批准预览的 UTF-8 字符。");
        }
        let mut end = offset.saturating_add(limit).min(total);
        while end > offset && !self.text.is_char_boundary(end) {
            end -= 1;
        }
        if end == offset && offset < total {
            return Err("页大小不足以容纳下一个完整 UTF-8 字符。");
        }
        let chunk = &self.text[offset..end];
        let text = if offset == 0 && end == total {
            chunk.to_owned()
        } else if end == total {
            format!("[read_file：文件共 {total} 字节，本段 {offset}..{end}（EOF）]\n{chunk}")
        } else {
            format!(
                "[read_file：文件共 {total} 字节，本段 {offset}..{end}，未完——续读传 offset={end}]\n{chunk}"
            )
        };
        Ok(super::pages::ApprovedPage {
            revision: format!("{:032x}", self.revision),
            offset,
            end,
            total,
            text,
        })
    }
}

pub(crate) fn shareable_text(text: &str) -> bool {
    if text.len() > MAX_TEXT_BYTES
        || text
            .chars()
            .any(|c| unsafe_display_char(c) && !matches!(c, '\r' | '\n' | '\t'))
        || text
            .lines()
            .any(|line| myshelltool_core::redact_output(line) != line)
    {
        return false;
    }
    // Additional conservative markers. The explicit user selection certifies
    // review of the exact preview: arbitrary secret strings have no signature.
    let lower = text.to_ascii_lowercase();
    ![
        "private key-----",
        "authorization:",
        "bearer ",
        "password",
        "passphrase",
        "token",
        "secret",
        "api_key",
        "apikey",
        "api-key",
        "credential",
        "ghp_",
        "github_pat_",
        "密码",
        "口令",
        "密钥",
        "凭据",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_utf8_preview_and_safe_page_boundaries() {
        let preview =
            TextPreview::new("/notes/a.txt".into(), "/notes/a.txt", "中文\n".into()).unwrap();
        assert_eq!(preview.page(0, 300).unwrap(), "中文\n");
        assert!(preview.page(1, 300).is_err());
        assert!(preview.page(0, 4).unwrap().ends_with("\n中"));
        #[cfg(feature = "desktop")]
        {
            let replacement =
                TextPreview::new("/notes/a.txt".into(), "/notes/a.txt", "new".into()).unwrap();
            assert_ne!(preview.revision(), replacement.revision());
        }
    }

    #[test]
    fn sensitive_unknown_or_mismatched_paths_and_text_are_refused() {
        for path in [
            "/etc/shadow",
            "/opt/key.pem",
            "/root/.ssh/id_rsa",
            "/tmp/../etc/hosts",
            "rel",
            "/x/�",
        ] {
            assert!(TextPreview::new(path.into(), path, "hello".into()).is_none());
        }
        assert!(TextPreview::new("/notes/a.txt".into(), "/other/a.txt", "hello".into()).is_none());
        for text in [
            "DB_PASSWORD=fixture",
            "-----BEGIN OPENSSH PRIVATE KEY-----",
            "authorization: fixture",
            "\0",
        ] {
            assert!(TextPreview::new("/notes/a.txt".into(), "/notes/a.txt", text.into()).is_none());
        }
    }
}
