use std::path::Path;

use serde::de::IgnoredAny;

use crate::files::FILE_EDITOR_LIMIT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConfigLanguage {
    Json,
    Yaml,
    Toml,
    Xml,
}

impl ConfigLanguage {
    pub fn for_path(path: &str) -> Option<Self> {
        Some(
            match Path::new(path)
                .extension()?
                .to_str()?
                .to_ascii_lowercase()
                .as_str()
            {
                "json" => Self::Json,
                "yaml" | "yml" => Self::Yaml,
                "toml" => Self::Toml,
                "xml" => Self::Xml,
                _ => return None,
            },
        )
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Json => "JSON",
            Self::Yaml => "YAML",
            Self::Toml => "TOML",
            Self::Xml => "XML",
        }
    }

    pub fn validate(self, text: &str) -> Result<(), String> {
        if text.len() > FILE_EDITOR_LIMIT {
            return Err("编辑内容超过 2 MiB，无法校验。".into());
        }
        // Parser details can include snippets of the file. Only return the format and location.
        let result = match self {
            Self::Json => serde_json::from_str::<IgnoredAny>(text)
                .map(|_| ())
                .map_err(|error| {
                    let line = error.line().max(1);
                    let byte_column = error.column().saturating_sub(1);
                    let column = text.split('\n').nth(line - 1).map_or(1, |line| {
                        line.char_indices()
                            .take_while(|(byte, _)| *byte < byte_column)
                            .count()
                            + 1
                    });
                    Some((line as u64, column as u64))
                }),
            Self::Yaml => {
                let mut options = serde_saphyr::Options::default();
                options.with_snippet = false;
                options.reject_non_finite_typeless_float = false;
                serde_saphyr::from_str_with_options::<IgnoredAny>(text, options)
                    .map(|_| ())
                    .map_err(|error| {
                        error
                            .location()
                            .map(|location| (location.line(), location.column()))
                    })
            }
            Self::Toml => text
                .parse::<toml::Table>()
                .map(|_| ())
                .map_err(|error| error.span().map(|span| byte_position(text, span.start))),
            Self::Xml => {
                // Keep DTDs disabled. No entity resolver is configured to read local files or URLs.
                let options = roxmltree::ParsingOptions {
                    nodes_limit: 550_000,
                    ..Default::default()
                };
                roxmltree::Document::parse_with_options(text, options)
                    .map(|_| ())
                    .map_err(|error| {
                        let position = error.pos();
                        Some((u64::from(position.row), u64::from(position.col)))
                    })
            }
        };
        result.map_err(|position| match position {
            Some((line, column)) => format!(
                "{} 语法校验失败（第 {line} 行第 {column} 列）。",
                self.name()
            ),
            None => format!("{} 语法校验失败。", self.name()),
        })
    }
}

fn byte_position(text: &str, offset: usize) -> (u64, u64) {
    let mut line = 1;
    let mut column = 1;
    for (_, character) in text.char_indices().take_while(|(byte, _)| *byte < offset) {
        if character == '\n' {
            line += 1;
            column = 1;
        } else {
            column += 1;
        }
    }
    (line, column)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_extensions_use_real_grammar_and_reject_bad_input() {
        for (path, language, valid, invalid) in [
            (
                "settings.JSON",
                ConfigLanguage::Json,
                "  {\"设置\": true, \"exact\": 9007199254740995}\r\n",
                "true null",
            ),
            (
                "settings.yml",
                ConfigLanguage::Yaml,
                "section:\n  list: [one, two]\n  limit: .inf\n",
                "section: [one, two",
            ),
            (
                "settings.toml",
                ConfigLanguage::Toml,
                "[section]\ntitle = \"设置\"\n",
                "[section\ntitle = \"bad\"",
            ),
            (
                "settings.xml",
                ConfigLanguage::Xml,
                "<root xmlns=\"urn:fixture\"><name>设置</name></root>",
                "<root><name></root>",
            ),
        ] {
            assert_eq!(ConfigLanguage::for_path(path), Some(language));
            assert!(language.validate(valid).is_ok(), "{language:?}");
            assert!(language.validate(invalid).is_err(), "{language:?}");
        }
        assert_eq!(ConfigLanguage::for_path("settings.json.bak"), None);
        assert_eq!(ConfigLanguage::for_path("settings.ini"), None);
    }

    #[test]
    fn parser_errors_hide_content_and_xml_does_not_resolve_external_entities() {
        let error = ConfigLanguage::Json
            .validate("{\n  \"中文\": ,\n}")
            .unwrap_err();
        assert_eq!(error, "JSON 语法校验失败（第 2 行第 9 列）。");
        let error = ConfigLanguage::Yaml
            .validate("value: private-fixture\nvalue: other\n")
            .unwrap_err();
        assert!(!error.contains("private-fixture"));
        let xml = "<!DOCTYPE root [<!ENTITY fixture SYSTEM \"file:///synthetic-fixture\">]><root>&fixture;</root>";
        assert!(ConfigLanguage::Xml.validate(xml).is_err());
    }
}
