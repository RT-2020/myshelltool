//! Native text editor with bounded, strict decoding and explicit save targets.

#![cfg(any(feature = "desktop", test))]

#[cfg(any(feature = "desktop", test))]
mod formatting;
#[cfg(any(feature = "desktop", test))]
mod search;
mod storage;
mod validation;

#[cfg(feature = "desktop")]
mod view;
#[cfg(all(feature = "desktop", feature = "mcp"))]
pub use view::McpEditorScope;

#[cfg(feature = "desktop")]
pub use view::{
    CloseDocument, EditorLocalFileDrag, EditorRemoteContext, EditorTarget, EditorWorkspace,
    open_editor,
};

use myshelltool_core::{
    remote_text::{RemoteTextOutcome, decode_remote_text},
    text_codec,
};
use serde::{Deserialize, Serialize};

use crate::files::FILE_EDITOR_LIMIT;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
enum LineEndings {
    #[default]
    Preserve,
    Lf,
    Crlf,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct TextSettings {
    encoding: String,
    eol: LineEndings,
    bom: bool,
}

impl Default for TextSettings {
    fn default() -> Self {
        Self {
            encoding: "utf-8".to_owned(),
            eol: LineEndings::Preserve,
            bom: false,
        }
    }
}

fn decode(bytes: &[u8], encoding: &str) -> Result<(String, bool), String> {
    if bytes.len() > FILE_EDITOR_LIMIT {
        return Err("文件超过 2 MiB 编辑器上限。".into());
    }
    if bytes.contains(&0) {
        return Err("文件包含 NUL 字节，不能作为文本打开。".into());
    }
    if let RemoteTextOutcome::Binary(reason) = decode_remote_text(bytes) {
        return Err(format!("文件是二进制内容，请通过文件面板下载。{reason}"));
    }
    let label = text_codec::encoding_for_label(encoding)?.name();
    if !label.eq_ignore_ascii_case("utf-8") && bytes.starts_with(b"\xef\xbb\xbf") {
        return Err("文件带 UTF-8 BOM，请按 UTF-8 读取以避免损坏。".into());
    }
    let text = text_codec::decode_bytes(bytes, encoding)?;
    if label.eq_ignore_ascii_case("utf-8") {
        let (text, bom) = text_codec::strip_utf8_bom(&text);
        Ok((text.to_owned(), bom))
    } else {
        Ok((text, false))
    }
}

fn encode(text: &str, settings: &TextSettings) -> Result<Vec<u8>, String> {
    if text.contains('\0') || text.len() > FILE_EDITOR_LIMIT {
        return Err("编辑内容包含 NUL 字节或超过 2 MiB。".into());
    }
    let text = match settings.eol {
        LineEndings::Preserve => std::borrow::Cow::Borrowed(text),
        LineEndings::Lf => text_codec::apply_eol(text, text_codec::EolKind::Lf).into(),
        LineEndings::Crlf => text_codec::apply_eol(text, text_codec::EolKind::Crlf).into(),
    };
    let mut bytes = text_codec::encode_text(&text, &settings.encoding)?;
    if settings.bom && settings.encoding == "utf-8" {
        bytes.splice(..0, [0xef, 0xbb, 0xbf]);
    }
    if bytes.len() > FILE_EDITOR_LIMIT {
        return Err("转码后的文件超过 2 MiB，未写入。".into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_mixed_newlines_and_utf8_bom_in_the_default_mode() {
        let bytes = "\u{feff}a\r\n中文\nb\rc".as_bytes();
        let (body, bom) = decode(bytes, "utf-8").unwrap();
        let settings = TextSettings {
            bom,
            ..TextSettings::default()
        };
        assert_eq!(encode(&body, &settings).unwrap(), bytes);
        assert!(decode(bytes, "gbk").is_err());
    }

    #[test]
    fn rejects_binary_and_invalid_encodings_and_enforces_the_encoded_limit() {
        let gbk = text_codec::encode_text("中文配置\r\n", "gbk").unwrap();
        assert!(decode(&gbk, "utf-8").is_err());
        assert_eq!(decode(&gbk, "gbk").unwrap().0, "中文配置\r\n");
        let settings = TextSettings {
            encoding: "gbk".into(),
            ..TextSettings::default()
        };
        assert!(encode("😀", &settings).is_err());
        assert!(decode(b"PK\x03\x04bad", "gbk").is_err());
        assert!(decode(&vec![b'x'; FILE_EDITOR_LIMIT + 1], "utf-8").is_err());
        assert!(
            encode(
                &"\n".repeat(FILE_EDITOR_LIMIT),
                &TextSettings {
                    eol: LineEndings::Crlf,
                    ..TextSettings::default()
                }
            )
            .is_err()
        );
    }
}
