use alacritty_terminal::term::TermMode;
use myshelltool_core::dangerous_commands::{detect_catastrophic_command, detect_dangerous_command};

const BRACKETED_PASTE_START: &str = "\x1b[200~";
const BRACKETED_PASTE_END: &str = "\x1b[201~";
#[cfg(feature = "desktop")]
pub(super) const PASTE_FRAME_BYTES: usize = BRACKETED_PASTE_START.len() + BRACKETED_PASTE_END.len();

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct KeyModifiers {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
}

#[cfg(any(feature = "desktop", test))]
pub(super) fn is_workbench_shortcut(key: &str, shift: bool, alt: bool) -> bool {
    matches!(
        (key, shift, alt),
        ("tab", _, false)
            | ("w" | "k", false, false)
            | ("t" | "n", true, false)
            | ("m" | "left" | "right", false, true)
    )
}

/// Handles terminal control and Meta keys. Printable text and IME commits travel through GPUI's
/// text input handler, which avoids transmitting both a keydown and the committed character.
pub(super) fn encode_key(
    key: &str,
    key_char: Option<&str>,
    modifiers: KeyModifiers,
    mode: TermMode,
) -> Option<Vec<u8>> {
    let modifier_number = 1
        + u8::from(modifiers.shift)
        + u8::from(modifiers.alt) * 2
        + u8::from(modifiers.control) * 4;
    let cursor_suffix = match key {
        "up" => Some('A'),
        "down" => Some('B'),
        "right" => Some('C'),
        "left" => Some('D'),
        "home" => Some('H'),
        "end" => Some('F'),
        _ => None,
    };
    if let Some(suffix) = cursor_suffix {
        let sequence = if modifier_number > 1 {
            format!("\x1b[1;{modifier_number}{suffix}")
        } else if mode.contains(TermMode::APP_CURSOR) {
            format!("\x1bO{suffix}")
        } else {
            format!("\x1b[{suffix}")
        };
        return Some(sequence.into_bytes());
    }
    let tilde_number = match key {
        "insert" => Some(2),
        "delete" => Some(3),
        "pageup" => Some(5),
        "pagedown" => Some(6),
        "f5" => Some(15),
        "f6" => Some(17),
        "f7" => Some(18),
        "f8" => Some(19),
        "f9" => Some(20),
        "f10" => Some(21),
        "f11" => Some(23),
        "f12" => Some(24),
        _ => None,
    };
    if let Some(number) = tilde_number {
        let sequence = if modifier_number > 1 {
            format!("\x1b[{number};{modifier_number}~")
        } else {
            format!("\x1b[{number}~")
        };
        return Some(sequence.into_bytes());
    }
    if let Some(suffix) = match key {
        "f1" => Some('P'),
        "f2" => Some('Q'),
        "f3" => Some('R'),
        "f4" => Some('S'),
        _ => None,
    } {
        let sequence = if modifier_number > 1 {
            format!("\x1b[1;{modifier_number}{suffix}")
        } else {
            format!("\x1bO{suffix}")
        };
        return Some(sequence.into_bytes());
    }

    // Windows AltGr is represented as Ctrl+Alt when it produces a printable character.
    if modifiers.control && modifiers.alt && key_char.is_some_and(|text| !text.is_empty()) {
        return None;
    }
    let mut data: Vec<u8> = match key {
        "enter" if mode.contains(TermMode::LINE_FEED_NEW_LINE) => b"\r\n".to_vec(),
        "enter" => vec![b'\r'],
        "escape" => vec![0x1b],
        "backspace" if modifiers.control => vec![0x08],
        "backspace" => vec![0x7f],
        "tab" if modifiers.shift => b"\x1b[Z".to_vec(),
        "tab" if !modifiers.control => vec![b'\t'],
        _ if modifiers.control => {
            let byte = match key.as_bytes() {
                [byte @ (b'A'..=b'Z' | b'a'..=b'z')] => byte & 0x1f,
                b"space" | b" " | b"@" | b"2" => 0x00,
                b"[" | b"3" => 0x1b,
                b"\\" | b"4" => 0x1c,
                b"]" | b"5" => 0x1d,
                b"^" | b"6" => 0x1e,
                b"_" | b"/" | b"7" => 0x1f,
                b"?" | b"8" => 0x7f,
                _ => return None,
            };
            vec![byte]
        }
        _ if modifiers.alt => key_char
            .or_else(|| (key.len() == 1).then_some(key))?
            .as_bytes()
            .to_vec(),
        _ => return None,
    };
    if modifiers.alt {
        data.insert(0, 0x1b);
    }
    Some(data)
}

pub(super) fn encode_mouse(
    mode: TermMode,
    column: usize,
    row: usize,
    code: u8,
    release: bool,
    modifiers: KeyModifiers,
) -> Option<Vec<u8>> {
    if !mode.intersects(TermMode::MOUSE_MODE) {
        return None;
    }
    let flags = (u8::from(modifiers.shift) * 4)
        | (u8::from(modifiers.alt) * 8)
        | (u8::from(modifiers.control) * 16);
    if mode.contains(TermMode::SGR_MOUSE) {
        let suffix = if release { 'm' } else { 'M' };
        return Some(
            format!("\x1b[<{};{};{}{suffix}", code | flags, column + 1, row + 1).into_bytes(),
        );
    }
    let limit = if mode.contains(TermMode::UTF8_MOUSE) {
        2015
    } else {
        223
    };
    if column >= limit || row >= limit {
        return None;
    }
    let mut output = b"\x1b[M".to_vec();
    output.push(32 + (if release { 3 } else { code } | flags));
    for coordinate in [column, row] {
        let position = coordinate + 33;
        if mode.contains(TermMode::UTF8_MOUSE) {
            let mut bytes = [0; 4];
            output.extend_from_slice(
                char::from_u32(position as u32)?
                    .encode_utf8(&mut bytes)
                    .as_bytes(),
            );
        } else {
            output.push(position as u8);
        }
    }
    Some(output)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PasteDisposition {
    Send,
    Confirm,
    RejectControlCharacters,
}

pub(super) fn classify_paste(text: &str) -> PasteDisposition {
    // Terminal escapes can close a bracketed paste or change the application's input mode.
    // Reject controls other than line breaks and Tab even if the user clicks confirmation.
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
    {
        return PasteDisposition::RejectControlCharacters;
    }
    if text.contains(['\r', '\n', '\t'])
        || detect_catastrophic_command(text).is_some()
        || detect_dangerous_command(text).is_some()
    {
        return PasteDisposition::Confirm;
    }
    PasteDisposition::Send
}

pub(super) fn encode_paste(text: &str, mode: TermMode) -> Vec<u8> {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        format!("{BRACKETED_PASTE_START}{text}{BRACKETED_PASTE_END}").into_bytes()
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

#[cfg(any(feature = "desktop", test))]
pub(super) fn paste_preview(text: &str) -> String {
    // Show the full clipboard snapshot with terminal line breaks and visible tabs.
    // Pasting still encodes the original string with the active bracketed-paste mode.
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "⇥")
}
