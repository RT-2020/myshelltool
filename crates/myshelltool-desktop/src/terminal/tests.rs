use alacritty_terminal::{
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point, Side},
    selection::{Selection, SelectionType},
    term::{TermMode, cell::Flags},
    vte::ansi::{Color, CursorShape, NamedColor, Rgb},
};

use super::{
    input::{
        KeyModifiers, PasteDisposition, classify_paste, encode_key, encode_mouse, encode_paste,
        is_workbench_shortcut, paste_preview,
    },
    model::{SearchError, SearchOptions, TerminalModel, TerminalSize},
};

#[test]
fn fragmented_utf8_and_sgr_produce_styled_wide_cells() {
    let mut terminal = TerminalModel::new();
    let chinese = "中".as_bytes();
    terminal.write(b"\x1b[1;38;2;11;");
    terminal.write(b"22;33m");
    terminal.write(&chinese[..1]);
    terminal.write(&chinese[1..]);
    terminal.write("e\u{301}".as_bytes());

    let row = &terminal.grid.grid()[Line(0)];
    assert_eq!(row[Column(0)].c, '中');
    assert_eq!(
        row[Column(0)].fg,
        Color::Spec(Rgb {
            r: 11,
            g: 22,
            b: 33
        })
    );
    assert!(
        row[Column(0)]
            .flags
            .contains(Flags::WIDE_CHAR | Flags::BOLD)
    );
    assert!(row[Column(1)].flags.contains(Flags::WIDE_CHAR_SPACER));
    assert_eq!(row[Column(2)].c, 'e');
    assert_eq!(row[Column(2)].zerowidth(), Some(&['\u{301}'][..]));
}

#[test]
fn default_cursor_is_a_blinking_bar_and_terminal_can_override_it() {
    let mut terminal = TerminalModel::new();
    let cursor = terminal.grid.cursor_style();
    assert_eq!(cursor.shape, CursorShape::Beam);
    assert!(cursor.blinking);
    terminal.write(b"\x1b[2 q");
    let cursor = terminal.grid.cursor_style();
    assert_eq!(cursor.shape, CursorShape::Block);
    assert!(!cursor.blinking);
    terminal.write(b"\x1b[?25l");
    assert_eq!(
        terminal.grid.renderable_content().cursor.shape,
        CursorShape::Hidden
    );
}

#[test]
fn paste_preview_shows_tabs_and_all_lines_without_changing_the_payload() {
    let clipboard = "甲\t乙\r\n丙\r丁\n戊\n己\n庚";
    assert_eq!(paste_preview(clipboard), "甲⇥乙\n丙\n丁\n戊\n己\n庚");
    assert_eq!(
        encode_paste(clipboard, TermMode::NONE),
        "甲\t乙\r丙\r丁\r戊\r己\r庚".as_bytes()
    );
}

#[test]
fn alternate_screen_and_escape_parser_are_per_session() {
    let mut first = TerminalModel::new();
    let mut second = TerminalModel::new();
    first.write(b"main\x1b[?1049");
    second.write(b"other");
    first.write(b"h\x1b[Halt"); // Open the alternate screen, then write at its top left.
    assert!(first.grid.mode().contains(TermMode::ALT_SCREEN));
    assert!(!second.grid.mode().contains(TermMode::ALT_SCREEN));
    assert_eq!(first.grid.grid()[Line(0)][Column(0)].c, 'a');
    assert_eq!(second.grid.grid()[Line(0)][Column(0)].c, 'o');
    first.write(b"\x1b[?1049l");
    assert_eq!(first.grid.grid()[Line(0)][Column(0)].c, 'm');
}

#[test]
fn pty_resize_and_queries_return_terminal_state_without_clipboard_access() {
    let mut terminal = TerminalModel::new();
    assert!(terminal.write(b"\x1b[14t").is_empty());
    let size = TerminalSize {
        columns: 12,
        rows: 4,
        cell_width: 8,
        cell_height: 16,
    };
    assert!(terminal.resize(size));
    assert!(!terminal.resize(size));
    assert_eq!(terminal.grid.columns(), 12);
    assert_eq!(terminal.grid.screen_lines(), 4);
    assert_eq!(terminal.write(b"abc\x1b[6n"), b"\x1b[1;4R");
    assert_eq!(terminal.write(b"\x1b[14t"), b"\x1b[4;64;96t");
    assert_eq!(
        terminal.write(b"\x1b]52;c;?\x07\x1b]52;c;dGVzdA==\x07"),
        b""
    );
    assert_eq!(terminal.grid.colors()[NamedColor::Foreground], None);
    assert!(!terminal.write(b"\x1b]10;?\x07").is_empty());
}

#[test]
fn unterminated_synchronized_update_can_flush_output_and_pty_replies() {
    let mut terminal = TerminalModel::new();
    assert!(terminal.write(b"\x1b[?2026habc\x1b[6n").is_empty());
    assert!(terminal.sync_deadline().is_some());
    assert_eq!(terminal.grid.grid()[Line(0)][Column(0)].c, ' ');
    assert_eq!(terminal.stop_sync(), b"\x1b[1;4R");
    assert_eq!(terminal.grid.grid()[Line(0)][Column(0)].c, 'a');
    assert!(terminal.sync_deadline().is_none());
}

#[test]
fn selection_and_literal_search_work_in_scrollback_and_wrapped_lines() {
    let mut terminal = TerminalModel::new();
    terminal.resize(TerminalSize {
        columns: 10,
        rows: 2,
        ..TerminalSize::default()
    });
    terminal.write("[a]测试\r\nabcdefghijXYZ\r\nlast".as_bytes());
    assert!(terminal.grid.grid().history_size() > 0);
    terminal.scroll(Scroll::Top);
    let options = SearchOptions::default();
    let found = terminal
        .find_all("[a]测试", options)
        .unwrap()
        .ranges
        .remove(0);
    let mut selection = Selection::new(SelectionType::Simple, *found.start(), Side::Left);
    selection.update(*found.end(), Side::Right);
    terminal.grid.selection = Some(selection);
    assert_eq!(
        terminal.grid.selection_to_string().as_deref(),
        Some("[a]测试")
    );
    let wrapped = terminal.find_all("jXY", options).unwrap().ranges.remove(0);
    assert_ne!(wrapped.start().line, wrapped.end().line);
    assert!(terminal.find_all("[x]", options).unwrap().ranges.is_empty());
}

#[test]
fn key_encoding_uses_cursor_modes_and_leaves_printable_input_to_ime() {
    let none = KeyModifiers::default();
    let control = KeyModifiers {
        control: true,
        ..none
    };
    let alt_graph = KeyModifiers {
        alt: true,
        ..control
    };
    assert_eq!(
        encode_key("c", None, control, TermMode::NONE).unwrap(),
        b"\x03"
    );
    assert_eq!(
        encode_key("space", None, control, TermMode::NONE).unwrap(),
        b"\x00"
    );
    assert_eq!(
        encode_key("up", None, none, TermMode::APP_CURSOR).unwrap(),
        b"\x1bOA"
    );
    assert_eq!(
        encode_key("up", None, control, TermMode::APP_CURSOR).unwrap(),
        b"\x1b[1;5A"
    );
    assert_eq!(
        encode_key("enter", None, none, TermMode::NONE).unwrap(),
        b"\r"
    );
    assert_eq!(encode_key("q", Some("@"), alt_graph, TermMode::NONE), None);
    assert_eq!(encode_key("a", Some("a"), none, TermMode::NONE), None);
    assert_eq!(
        encode_key("backspace", None, none, TermMode::ALT_SCREEN).unwrap(),
        b"\x7f"
    );
    assert_eq!(
        encode_key("backspace", None, control, TermMode::NONE).unwrap(),
        b"\x08"
    );
}

#[test]
fn full_screen_mouse_input_uses_remote_mode_and_sgr_coordinates() {
    let mut terminal = TerminalModel::new();
    terminal.write(b"\x1b[?1049h\x1b[?1002h\x1b[?1006h");
    let mode = *terminal.grid.mode();
    assert!(mode.contains(TermMode::ALT_SCREEN | TermMode::MOUSE_DRAG | TermMode::SGR_MOUSE));
    let none = KeyModifiers::default();
    let control = KeyModifiers {
        control: true,
        ..none
    };
    assert_eq!(
        encode_mouse(mode, 10, 3, 0, false, none).as_deref(),
        Some(b"\x1b[<0;11;4M".as_slice())
    );
    assert_eq!(
        encode_mouse(mode, 10, 3, 32, false, none).as_deref(),
        Some(b"\x1b[<32;11;4M".as_slice())
    );
    assert_eq!(
        encode_mouse(mode, 10, 3, 0, true, none).as_deref(),
        Some(b"\x1b[<0;11;4m".as_slice())
    );
    assert_eq!(
        encode_mouse(mode, 10, 3, 64, false, control).as_deref(),
        Some(b"\x1b[<80;11;4M".as_slice())
    );
    assert_eq!(
        encode_mouse(TermMode::MOUSE_REPORT_CLICK, 0, 0, 0, true, none).as_deref(),
        Some(b"\x1b[M#!!".as_slice())
    );
    assert!(encode_mouse(TermMode::MOUSE_REPORT_CLICK, 223, 0, 0, false, none).is_none());
    terminal.write(b"\x1b[?1002l");
    assert!(encode_mouse(*terminal.grid.mode(), 10, 3, 0, false, none).is_none());
}

#[test]
fn long_pty_lines_wrap_and_remain_searchable_after_resize() {
    let mut terminal = TerminalModel::new();
    terminal.resize(TerminalSize {
        columns: 8,
        rows: 4,
        ..TerminalSize::default()
    });
    terminal.write("abcdefghi测试0123456789".as_bytes());
    assert!(
        terminal.grid.grid()[Line(0)][Column(7)]
            .flags
            .contains(Flags::WRAPLINE)
    );
    let options = SearchOptions::default();
    let original = terminal
        .find_all("hi测试0", options)
        .unwrap()
        .ranges
        .remove(0);
    assert_ne!(original.start().line, original.end().line);
    terminal.resize(TerminalSize {
        columns: 24,
        rows: 4,
        ..TerminalSize::default()
    });
    let resized = terminal
        .find_all("hi测试0", options)
        .unwrap()
        .ranges
        .remove(0);
    assert_eq!(resized.start().line, resized.end().line);
}

#[test]
fn paste_guard_applies_core_rules_and_blocks_terminal_escape_injection() {
    assert_eq!(classify_paste("你好"), PasteDisposition::Send);
    assert_eq!(classify_paste("rm -fr /"), PasteDisposition::Confirm);
    assert_eq!(classify_paste("first\r\nsecond"), PasteDisposition::Confirm);
    assert_eq!(classify_paste("complete\t"), PasteDisposition::Confirm);
    assert_eq!(
        classify_paste("\x1b[201~"),
        PasteDisposition::RejectControlCharacters
    );
    assert_eq!(
        classify_paste("\u{9b}201~"),
        PasteDisposition::RejectControlCharacters
    );
    assert_eq!(
        encode_paste("甲\r\n乙\r丙", TermMode::BRACKETED_PASTE),
        "\x1b[200~甲\n乙\n丙\x1b[201~".as_bytes()
    );
    assert_eq!(
        encode_paste("甲\r\n乙\n丙", TermMode::NONE),
        "甲\r乙\r丙".as_bytes()
    );
}

#[test]
fn search_matches_are_ordered_and_case_and_word_options_are_independent() {
    let mut terminal = TerminalModel::new();
    terminal.write("hit other HIT hitter _hit 测试hit hit测试".as_bytes());
    let all = terminal.find_all("HIT", SearchOptions::default()).unwrap();
    assert_eq!(all.ranges.len(), 6);
    assert_eq!(*all.ranges[0].start(), Point::new(Line(0), Column(0)));
    assert_eq!(*all.ranges[1].start(), Point::new(Line(0), Column(10)));
    let entire_words = terminal
        .find_all(
            "hit",
            SearchOptions {
                whole_word: true,
                ..SearchOptions::default()
            },
        )
        .unwrap();
    assert_eq!(entire_words.ranges, all.ranges[..2]);
    let upper_case = terminal
        .find_all(
            "HIT",
            SearchOptions {
                case_sensitive: true,
                whole_word: true,
                ..SearchOptions::default()
            },
        )
        .unwrap();
    assert_eq!(upper_case.ranges, all.ranges[1..2]);
}

#[test]
fn regex_search_respects_hard_breaks_and_ignores_non_paintable_matches() {
    let mut terminal = TerminalModel::new();
    terminal.resize(TerminalSize {
        columns: 10,
        rows: 4,
        ..TerminalSize::default()
    });
    terminal.write("a测试abcde".as_bytes());
    terminal.write("末".as_bytes());
    terminal.write(b"\r\na line\r\nthird");
    let regex = SearchOptions {
        regex: true,
        ..SearchOptions::default()
    };
    let wrapped = terminal
        .find_all(r"^a.*末$", regex)
        .unwrap()
        .ranges
        .remove(0);
    assert_eq!(*wrapped.start(), Point::new(Line(0), Column(0)));
    assert_eq!(*wrapped.end(), Point::new(Line(1), Column(0)));
    let starts = terminal.find_all(r"^a", regex).unwrap().ranges;
    assert_eq!(starts.len(), 2);
    assert!(
        terminal
            .find_all(r"末.*third", regex)
            .unwrap()
            .ranges
            .is_empty()
    );
    assert!(terminal.find_all(r"^|$", regex).unwrap().ranges.is_empty());
    assert_eq!(
        terminal.find_all("[", regex).unwrap_err(),
        SearchError::InvalidRegex
    );
    assert_eq!(
        terminal.find_all(&"x".repeat(513), regex).unwrap_err(),
        SearchError::TooLong
    );
}

#[test]
fn search_maps_fragmented_combining_characters_and_deduplicates_the_cell() {
    let mut terminal = TerminalModel::new();
    terminal.write(b"e\xcc");
    terminal.write(b"\x81");
    let combined = terminal
        .find_all("e\u{301}", SearchOptions::default())
        .unwrap();
    let scalars = terminal
        .find_all(
            ".",
            SearchOptions {
                regex: true,
                ..SearchOptions::default()
            },
        )
        .unwrap();
    let point = Point::new(Line(0), Column(0));
    assert_eq!(combined.ranges, [point..=point]);
    assert_eq!(scalars.ranges, combined.ranges);
}

#[test]
fn only_the_workbench_control_combinations_are_reserved() {
    assert!(is_workbench_shortcut("tab", false, false));
    assert!(is_workbench_shortcut("tab", true, false));
    assert!(is_workbench_shortcut("w", false, false));
    assert!(is_workbench_shortcut("k", false, false));
    assert!(is_workbench_shortcut("t", true, false));
    assert!(is_workbench_shortcut("n", true, false));
    assert!(is_workbench_shortcut("left", false, true));
    assert!(is_workbench_shortcut("right", false, true));
    assert!(is_workbench_shortcut("m", false, true));
    assert!(!is_workbench_shortcut("m", true, true));
    assert!(!is_workbench_shortcut("t", false, false));
    assert!(!is_workbench_shortcut("c", false, false));
    assert!(!is_workbench_shortcut("f", false, false));
    assert!(!is_workbench_shortcut("v", false, false));
}
