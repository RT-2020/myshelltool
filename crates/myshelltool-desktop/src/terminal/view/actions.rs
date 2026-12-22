use alacritty_terminal::{
    grid::Dimensions,
    index::Line,
    term::{TermMode, cell::Flags},
};
use gpui_kit::{Context, Window};

use super::{TerminalModel, TerminalView};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TerminalAction {
    Find,
    Copy,
    Paste,
    Clear,
}

impl TerminalView {
    pub fn has_terminal_focus(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    pub fn accepts_workbench_shortcut(&self) -> bool {
        self.composition.text.is_empty() && !self.paste_pending
    }

    #[cfg(feature = "test-support")]
    pub fn contains_output_for_test(&self, query: &str) -> bool {
        self.terminal
            .find_all(query, Default::default())
            .is_ok_and(|matches| !matches.ranges.is_empty())
    }

    pub fn run_terminal_action(
        &mut self,
        action: TerminalAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_workbench_shortcut() {
            return;
        }
        match action {
            TerminalAction::Find => self.open_search(window, cx),
            TerminalAction::Copy => {
                self.copy(cx);
            }
            TerminalAction::Paste => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.request_paste(text, window, cx);
                }
            }
            TerminalAction::Clear => {
                if clear_viewport(&mut self.terminal) {
                    self.middle_scroll_anchor = None;
                    self.output_changed(Vec::new(), cx);
                }
            }
        }
    }
}

fn clear_viewport(terminal: &mut TerminalModel) -> bool {
    let term = &mut terminal.grid;
    // Full-screen programs manage the alternate screen independently.
    if term.mode().contains(TermMode::ALT_SCREEN) {
        return false;
    }
    let grid = term.grid_mut();
    let cursor = grid.cursor.point.line;
    let first_available = grid.topmost_line();
    let last_available = grid.bottommost_line();
    let last_column = grid.last_column();
    let mut last = cursor;
    while last < last_available && grid[last][last_column].flags.contains(Flags::WRAPLINE) {
        last += 1i32;
    }
    let mut first = cursor;
    while first > first_available
        && grid[first - 1i32][last_column]
            .flags
            .contains(Flags::WRAPLINE)
    {
        if (last - first).0 as usize + 1 >= grid.screen_lines() {
            // A logical line longer than the viewport cannot be moved
            // without discarding part of the user's input.
            return false;
        }
        first -= 1i32;
    }
    let kept: Vec<_> = (first.0..=last.0)
        .map(|row| grid[Line(row)].clone())
        .collect();
    grid.reset_region(..);
    grid.clear_history();
    for (row, contents) in kept.into_iter().enumerate() {
        grid[Line(row as i32)] = contents;
    }
    grid.cursor.point.line -= first.0;
    term.vi_mode_cursor.point = term.grid().cursor.point;
    term.selection = None;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::index::Column;

    #[test]
    fn clear_keeps_visible_prompt_cursor_attributes_and_clears_scrollback() {
        let mut terminal = TerminalModel::new();
        for _ in 0..30 {
            terminal.write(b"older \r\n");
        }
        terminal.write("\x1b[31m$ 输入".as_bytes());
        assert!(terminal.grid.history_size() > 0);
        let row = terminal.grid.grid()[terminal.grid.grid().cursor.point.line].clone();
        let column = terminal.grid.grid().cursor.point.column;
        let foreground = row[Column(0)].fg;
        assert!(clear_viewport(&mut terminal));
        let grid = terminal.grid.grid();
        assert_eq!(grid.history_size(), 0);
        assert_eq!(grid.display_offset(), 0);
        assert_eq!(grid.cursor.point.line, Line(0));
        assert_eq!(grid.cursor.point.column, column);
        assert_eq!(grid[Line(0)], row);
        assert_eq!(grid[Line(0)][Column(0)].fg, foreground);
        assert_eq!(grid[Line(1)][Column(0)].c, ' ');
        assert_eq!(terminal.write(b"x"), b"");
        assert_eq!(terminal.grid.grid()[Line(0)][column].c, 'x');
    }

    #[test]
    fn clear_retains_wrapped_prompt_and_does_not_change_the_alternate_screen() {
        let mut terminal = TerminalModel::new();
        terminal.resize(super::super::super::model::TerminalSize {
            columns: 6,
            rows: 4,
            ..Default::default()
        });
        terminal.write(b"old\r\n$ abcdefghi");
        assert!(clear_viewport(&mut terminal));
        let grid = terminal.grid.grid();
        assert_eq!(grid.cursor.point.line, Line(1));
        assert_eq!(grid.cursor.point.column, Column(5));
        assert_eq!(grid[Line(0)][Column(0)].c, '$');
        assert!(grid[Line(0)][Column(5)].flags.contains(Flags::WRAPLINE));
        assert_eq!(grid[Line(1)][Column(0)].c, 'e');
        terminal.write(b"\x1b[?1049hTUI");
        let pristine = terminal.grid.grid().clone();
        let cursor = pristine.cursor.point;
        assert!(!clear_viewport(&mut terminal));
        assert_eq!(terminal.grid.grid(), &pristine);
        assert_eq!(terminal.grid.grid().cursor.point, cursor);
        terminal.write(b"\x1b[?1049l");
        assert_eq!(terminal.grid.grid()[Line(0)][Column(0)].c, '$');
    }

    #[test]
    fn clear_preserves_continuation_after_cursor_moves_to_an_earlier_wrapped_row() {
        let mut terminal = TerminalModel::new();
        terminal.resize(super::super::super::model::TerminalSize {
            columns: 6,
            rows: 4,
            ..Default::default()
        });
        terminal.write(b"old\r\n$ abcdefghijkl\x1b[2A\x1b[3G");
        assert!(clear_viewport(&mut terminal));
        let grid = terminal.grid.grid();
        assert_eq!(grid.cursor.point.line, Line(0));
        assert_eq!(grid.cursor.point.column, Column(2));
        assert_eq!(grid[Line(0)][Column(0)].c, '$');
        assert_eq!(grid[Line(1)][Column(0)].c, 'e');
        assert_eq!(grid[Line(2)][Column(0)].c, 'k');
    }

    #[test]
    fn clear_keeps_an_input_line_that_exceeds_the_viewport_unchanged() {
        let mut terminal = TerminalModel::new();
        terminal.resize(super::super::super::model::TerminalSize {
            columns: 6,
            rows: 3,
            ..Default::default()
        });
        terminal.write(b"$ abcdefghijklmnopqrstuvwxyz");
        let grid = terminal.grid.grid();
        let cursor = grid.cursor.point;
        let history = grid.history_size();
        let range = grid.topmost_line().0..=grid.bottommost_line().0;
        let before: Vec<_> = range.clone().map(|line| grid[Line(line)].clone()).collect();
        assert!(!clear_viewport(&mut terminal));
        let grid = terminal.grid.grid();
        assert_eq!(grid.history_size(), history);
        assert_eq!(grid.cursor.point, cursor);
        let after: Vec<_> = range.map(|line| grid[Line(line)].clone()).collect();
        assert_eq!(after, before);
    }
}
