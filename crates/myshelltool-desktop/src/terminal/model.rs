use std::{cell::RefCell, ops::RangeInclusive, rc::Rc, sync::OnceLock, time::Instant};

use alacritty_terminal::{
    Term,
    event::{Event, EventListener, WindowSize},
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point},
    term::{
        Config, Osc52,
        cell::{Flags, LineLength},
        color::COUNT,
    },
    vte::ansi::{CursorShape, CursorStyle, Processor},
};
use regex::{Regex, RegexBuilder};

use super::palette::default_color;

#[derive(Clone, Default)]
pub(super) struct TerminalEvents(Rc<RefCell<Vec<Event>>>);

impl EventListener for TerminalEvents {
    fn send_event(&self, event: Event) {
        // Only replies to terminal protocol queries may reach the transport here.
        // In particular, remote OSC 52 cannot read or overwrite the local clipboard.
        if matches!(
            event,
            Event::PtyWrite(_) | Event::ColorRequest(..) | Event::TextAreaSizeRequest(_)
        ) {
            self.0.borrow_mut().push(event);
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(super) struct TerminalSize {
    pub columns: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self {
            columns: 80,
            rows: 24,
            cell_width: 0,
            cell_height: 0,
        }
    }
}

impl Dimensions for TerminalSize {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }
    fn screen_lines(&self) -> usize {
        usize::from(self.rows)
    }
    fn columns(&self) -> usize {
        usize::from(self.columns)
    }
}

pub(super) struct TerminalModel {
    pub grid: Term<TerminalEvents>,
    pub size: TerminalSize,
    parser: Processor,
    events: TerminalEvents,
}

const MAX_SEARCH_BYTES: usize = 512;
const MAX_SEARCH_MATCHES: usize = 100_000;

#[derive(Clone, Copy, Default)]
pub(super) struct SearchOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum SearchError {
    TooLong,
    InvalidRegex,
}

#[derive(Debug, Default)]
pub(super) struct SearchMatches {
    pub ranges: Vec<RangeInclusive<Point>>,
    pub truncated: bool,
}

impl TerminalModel {
    pub fn new() -> Self {
        let size = TerminalSize::default();
        let config = terminal_config(Config::default().scrolling_history);
        let events = TerminalEvents::default();
        Self {
            grid: Term::new(config, &size, events.clone()),
            size,
            parser: Processor::new(),
            events,
        }
    }

    pub fn set_history_limit(&mut self, lines: usize) {
        self.grid.set_options(terminal_config(lines));
    }

    pub fn resize(&mut self, size: TerminalSize) -> bool {
        let grid_changed = (self.size.columns, self.size.rows) != (size.columns, size.rows);
        if grid_changed {
            self.grid.resize(size);
        }
        self.size = size;
        grid_changed
    }

    pub fn write(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.parser.advance(&mut self.grid, bytes);
        self.replies()
    }

    pub fn sync_deadline(&self) -> Option<Instant> {
        self.parser.sync_timeout().sync_timeout()
    }

    pub fn stop_sync(&mut self) -> Vec<u8> {
        self.parser.stop_sync(&mut self.grid);
        self.replies()
    }

    fn replies(&self) -> Vec<u8> {
        let mut output = Vec::new();
        for event in self.events.0.take() {
            let response = match event {
                Event::PtyWrite(text) => text,
                Event::ColorRequest(index, reply) if index < COUNT => {
                    reply(self.grid.colors()[index].unwrap_or_else(|| default_color(index)))
                }
                Event::TextAreaSizeRequest(reply)
                    if self.size.cell_width > 0 && self.size.cell_height > 0 =>
                {
                    reply(WindowSize {
                        num_lines: self.size.rows,
                        num_cols: self.size.columns,
                        // The response formatter multiplies these values as u16.
                        cell_width: self
                            .size
                            .cell_width
                            .min(u16::MAX / self.size.columns.max(1)),
                        cell_height: self.size.cell_height.min(u16::MAX / self.size.rows.max(1)),
                    })
                }
                _ => continue,
            };
            output.extend_from_slice(response.as_bytes());
        }
        output
    }

    pub fn find_all(
        &self,
        query: &str,
        options: SearchOptions,
    ) -> Result<SearchMatches, SearchError> {
        let mut matches = SearchMatches::default();
        if query.is_empty() {
            return Ok(matches);
        }
        if query.len() > MAX_SEARCH_BYTES {
            return Err(SearchError::TooLong);
        }
        let pattern = if options.regex {
            query.to_owned()
        } else {
            regex::escape(query)
        };
        let regex = RegexBuilder::new(&pattern)
            .case_insensitive(!options.case_sensitive)
            .size_limit(512 * 1024)
            .build()
            .map_err(|_| SearchError::InvalidRegex)?;

        // Search logical terminal lines. Only the soft wraps join rows, and UTF-8 byte offsets
        // are mapped back to the original cells, including wide and combining characters.
        let mut text = String::new();
        let mut cells = Vec::new();
        let grid = self.grid.grid();
        let bottom = self.grid.bottommost_line();
        for line in self.grid.topmost_line().0..=bottom.0 {
            let line = Line(line);
            let row = &grid[line];
            for index in 0..row.line_length().0 {
                let column = Column(index);
                let cell = &row[column];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                cells.push((text.len(), Point::new(line, column)));
                text.push(cell.c);
                text.extend(cell.zerowidth().into_iter().flatten().copied());
            }
            if line != bottom && row[self.grid.last_column()].flags.contains(Flags::WRAPLINE) {
                continue;
            }
            for found in regex.find_iter(&text) {
                if found.is_empty()
                    || (options.whole_word
                        && !surrounded_by_word_boundaries(&text, found.start(), found.end()))
                {
                    continue;
                }
                let first = cells.partition_point(|(start, _)| *start <= found.start()) - 1;
                let last = cells.partition_point(|(start, _)| *start < found.end()) - 1;
                let range = cells[first].1..=cells[last].1;
                if matches.ranges.last() == Some(&range) {
                    // Distinct Unicode scalars can be painted in a single cell.
                    continue;
                }
                if matches.ranges.len() == MAX_SEARCH_MATCHES {
                    matches.truncated = true;
                    return Ok(matches);
                }
                matches.ranges.push(range);
            }
            text.clear();
            cells.clear();
        }
        Ok(matches)
    }

    pub fn scroll(&mut self, scroll: Scroll) {
        self.grid.scroll_display(scroll);
    }
}

fn surrounded_by_word_boundaries(text: &str, start: usize, end: usize) -> bool {
    static WORD: OnceLock<Regex> = OnceLock::new();
    let is_word = |character: char| {
        let regex = WORD.get_or_init(|| Regex::new(r"\w").expect("valid Unicode word class"));
        regex.is_match(character.encode_utf8(&mut [0; 4]))
    };
    !text[..start].chars().next_back().is_some_and(is_word)
        && !text[end..].chars().next().is_some_and(is_word)
}

fn terminal_config(scrolling_history: usize) -> Config {
    Config {
        scrolling_history,
        default_cursor_style: CursorStyle {
            shape: CursorShape::Beam,
            blinking: true,
        },
        osc52: Osc52::Disabled,
        ..Config::default()
    }
}
