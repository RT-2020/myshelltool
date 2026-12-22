use crate::files::FILE_EDITOR_LIMIT;

use super::validation::ConfigLanguage;

#[derive(Clone, Copy)]
pub(super) enum JsonLayout {
    Indented,
    Compact,
}

pub(super) fn reformat_json(text: &str, layout: JsonLayout, eol: &str) -> Result<String, String> {
    ConfigLanguage::Json.validate(text)?;
    let mut output = String::with_capacity(text.len());
    let mut depth = 0;
    let mut quoted = false;
    let mut escaped = false;
    let mut previous = None;
    let mut source = text.chars().peekable();
    let add_line = |output: &mut String, depth| {
        output.push_str(eol);
        for _ in 0..depth {
            output.push_str("  ");
        }
    };
    while let Some(character) = source.next() {
        if quoted {
            output.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                quoted = false;
            }
            continue;
        }
        if matches!(character, ' ' | '\r' | '\n' | '\t') {
            continue;
        }
        if matches!(layout, JsonLayout::Indented) {
            match character {
                '[' | '{' => {
                    output.push(character);
                    depth += 1;
                    while source
                        .peek()
                        .is_some_and(|next| matches!(next, ' ' | '\r' | '\n' | '\t'))
                    {
                        source.next();
                    }
                    if !matches!(source.peek(), Some(']' | '}')) {
                        add_line(&mut output, depth);
                    }
                }
                ']' | '}' => {
                    depth -= 1;
                    if !matches!(previous, Some('[' | '{')) {
                        add_line(&mut output, depth);
                    }
                    output.push(character);
                }
                ',' => {
                    output.push(character);
                    add_line(&mut output, depth);
                }
                ':' => output.push_str(": "),
                _ => output.push(character),
            }
        } else {
            output.push(character);
        }
        if output.len() > FILE_EDITOR_LIMIT {
            return Err("格式化结果超过 2 MiB，编辑内容未修改。".into());
        }
        previous = Some(character);
        quoted = character == '"';
    }
    if output.len() > FILE_EDITOR_LIMIT {
        return Err("格式化结果超过 2 MiB，编辑内容未修改。".into());
    }
    Ok(output)
}

pub(super) fn jump_line(text: &str, line_count: usize) -> Option<u32> {
    let line = text.trim().parse::<usize>().ok()?;
    (1..=line_count)
        .contains(&line)
        .then(|| u32::try_from(line - 1).ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting_preserves_number_lexemes_key_order_and_duplicate_keys() {
        let source =
            r#" { "z" : 9007199254740999, "z" : -0, "e" : 1e+09, "a" : { }, "s":" 中 \" [] " } "#;
        let compact = reformat_json(source, JsonLayout::Compact, "\n").unwrap();
        assert_eq!(
            compact,
            r#"{"z":9007199254740999,"z":-0,"e":1e+09,"a":{},"s":" 中 \" [] "}"#
        );
        let pretty = reformat_json(source, JsonLayout::Indented, "\r\n").unwrap();
        assert!(pretty.starts_with("{\r\n  \"z\": 9007199254740999"));
        assert_eq!(
            reformat_json(&pretty, JsonLayout::Compact, "\n").unwrap(),
            compact
        );
        assert_eq!(
            reformat_json("[{},[ ]]", JsonLayout::Indented, "\n").unwrap(),
            "[\n  {},\n  []\n]"
        );
        assert!(reformat_json("{\"invalid\":}", JsonLayout::Indented, "\n").is_err());
    }

    #[test]
    fn jump_uses_one_based_visible_line_numbers_and_rejects_invalid_input() {
        assert_eq!(jump_line(" 2 ", 2), Some(1));
        assert_eq!(jump_line("1", 1), Some(0));
        for invalid in ["0", "3", "-1", "1.5", "text"] {
            assert_eq!(jump_line(invalid, 2), None);
        }
    }
}
