use std::ops::RangeInclusive;

use alacritty_terminal::{
    index::{Column, Line, Point as CellPoint, Side},
    term::{cell::Flags, color::Colors},
    vte::ansi::{Color, CursorShape, NamedColor, Rgb},
};
use gpui_kit::{
    App, Bounds, ContentMask, Font, FontStyle, FontWeight, Hsla, Pixels, Point, SharedString,
    TextAlign, TextRun, Window, fill, font, point, px, rgb, size,
};

use super::{
    model::{TerminalModel, TerminalSize},
    palette::{default_color, dim},
};
use crate::theme::{MONO_FONT, WorkspaceTheme};

// Match buildTerminalOptions and the xterm Fit addon's reserved scrollbar width.
const SCROLLBAR_GUTTER: f32 = 14.0;
const SCROLLBAR_WIDTH: f32 = 8.0;
const SELECTION: u32 = 0x264f78aa;
const SEARCH_HIGHLIGHT: u32 = 0xef4444;

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Geometry {
    viewport: Bounds<Pixels>,
    bounds: Bounds<Pixels>,
    pub cell_width: Pixels,
    pub cell_height: Pixels,
    font_size: Pixels,
}

impl Geometry {
    pub fn search_width(self) -> Pixels {
        (self.viewport.size.width * 0.56).clamp(px(390.), px(480.))
    }

    pub fn measure(
        bounds: Bounds<Pixels>,
        font: &Font,
        font_size: Pixels,
        line_height: f32,
        window: &mut Window,
    ) -> Self {
        let sample = window.text_system().shape_line(
            "M".into(),
            font_size,
            &[TextRun {
                len: 1,
                font: font.clone(),
                ..TextRun::default()
            }],
            None,
        );
        Self {
            viewport: bounds,
            bounds: Bounds::new(
                bounds.origin,
                size(
                    (bounds.size.width - px(SCROLLBAR_GUTTER)).max(px(0.0)),
                    bounds.size.height,
                ),
            ),
            cell_width: sample.width.max(px(1.0)),
            font_size,
            cell_height: ((sample.ascent + sample.descent).max(font_size) * line_height).ceil(),
        }
    }

    pub fn terminal_size(self, scale_factor: f32) -> TerminalSize {
        TerminalSize {
            // Keep a bound on hostile or unusual display dimensions before allocating a grid.
            columns: ((self.bounds.size.width / self.cell_width) as u16).clamp(2, 600),
            rows: ((self.bounds.size.height / self.cell_height) as u16).clamp(1, 300),
            cell_width: (f32::from(self.cell_width) * scale_factor).round() as u16,
            cell_height: (f32::from(self.cell_height) * scale_factor).round() as u16,
        }
    }

    pub fn cell(self, point: CellPoint, display_offset: usize, width: usize) -> Bounds<Pixels> {
        let row = point.line.0 + display_offset as i32;
        Bounds::new(
            self.bounds.origin
                + gpui_kit::point(
                    self.cell_width * point.column.0 as f32,
                    self.cell_height * row as f32,
                ),
            size(self.cell_width * width as f32, self.cell_height),
        )
    }

    pub fn locate(self, position: Point<Pixels>, model: &TerminalModel) -> (CellPoint, Side) {
        let position = position - self.bounds.origin;
        let row = (position.y / self.cell_height).floor() as i32;
        let row = row.clamp(0, i32::from(model.size.rows) - 1)
            - model.grid.grid().display_offset() as i32;
        let column =
            (position.x / self.cell_width).clamp(0.0, f32::from(model.size.columns) - 0.01);
        let side = if column.fract() < 0.5 {
            Side::Left
        } else {
            Side::Right
        };
        (CellPoint::new(Line(row), Column(column as usize)), side)
    }

    pub fn link_cell(self, position: Point<Pixels>, model: &TerminalModel) -> Option<CellPoint> {
        let (cell, _) = self.locate(position, model);
        (self.bounds.contains(&position)
            && self
                .cell(cell, model.grid.grid().display_offset(), 1)
                .contains(&position))
        .then_some(cell)
    }
}

pub(super) fn terminal_font(preferred: Option<&str>, cx: &App) -> Font {
    let installed = cx.text_system().all_font_names();
    let family = preferred
        .into_iter()
        .chain(["JetBrains Mono", "Cascadia Code", MONO_FONT, "Courier New"])
        .find_map(|name| {
            installed
                .iter()
                .find(|installed| installed.eq_ignore_ascii_case(name))
                .map(|name| name.as_ref())
        })
        .unwrap_or(MONO_FONT);
    font(SharedString::new(family))
}

fn terminal_color(colors: &Colors, index: usize) -> Rgb {
    colors[index].unwrap_or_else(|| default_color(index))
}

fn resolve_color(color: Color, colors: &Colors) -> Rgb {
    match color {
        Color::Spec(color) => color,
        Color::Named(name) => terminal_color(colors, name as usize),
        Color::Indexed(index) => terminal_color(colors, usize::from(index)),
    }
}

fn gpui_color(color: Rgb) -> Hsla {
    rgb(u32::from_be_bytes([0, color.r, color.g, color.b])).into()
}

pub(super) struct PaintState<'a> {
    pub font: &'a Font,
    pub found: Option<&'a RangeInclusive<CellPoint>>,
    pub link: Option<&'a RangeInclusive<CellPoint>>,
    pub focused: bool,
    pub cursor_visible: bool,
    pub composition: &'a str,
}

pub(super) fn paint_grid(
    model: &TerminalModel,
    geometry: Geometry,
    state: PaintState<'_>,
    window: &mut Window,
    cx: &mut App,
) {
    use alacritty_terminal::grid::Dimensions as _;

    let PaintState {
        font,
        found,
        link,
        focused,
        cursor_visible,
        composition,
    } = state;
    let state = model.grid.renderable_content();
    let background = gpui_color(terminal_color(
        state.colors,
        NamedColor::Background as usize,
    ));
    let cursor_color = gpui_color(terminal_color(state.colors, NamedColor::Cursor as usize));
    let cursor = state.cursor;
    window.paint_quad(fill(geometry.viewport, background));
    window.with_content_mask(
        Some(ContentMask {
            bounds: geometry.bounds,
        }),
        |window| {
            for indexed in state.display_iter {
                let cell = indexed.cell;
                let flags = cell.flags;
                if flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                let cell_width = if flags.contains(Flags::WIDE_CHAR) {
                    2
                } else {
                    1
                };
                let cell_bounds = geometry.cell(indexed.point, state.display_offset, cell_width);
                let mut foreground = resolve_color(cell.fg, state.colors);
                let mut cell_background = resolve_color(cell.bg, state.colors);
                if flags.contains(Flags::DIM) {
                    foreground = dim(foreground);
                }
                if flags.contains(Flags::INVERSE) {
                    std::mem::swap(&mut foreground, &mut cell_background);
                }
                let mut foreground = gpui_color(foreground);
                let mut cell_background = gpui_color(cell_background);
                if state.selection.as_ref().is_some_and(|selection| {
                    selection.contains_cell(&indexed, cursor.point, cursor.shape)
                }) {
                    cell_background = cell_background.blend(gpui_kit::rgba(SELECTION).into());
                }
                if found.is_some_and(|found| found.contains(&indexed.point)) {
                    cell_background = cell_background
                        .blend(gpui_kit::rgba((SEARCH_HIGHLIGHT << 8) | 0x38).into());
                }
                let at_cursor = indexed.point == cursor.point
                    && state.display_offset == 0
                    && cursor.shape != CursorShape::Hidden
                    && (!focused || cursor_visible)
                    && composition.is_empty();
                if at_cursor && focused && cursor.shape == CursorShape::Block {
                    foreground = cell_background;
                    cell_background = cursor_color;
                }
                if cell_background != background {
                    window.paint_quad(fill(cell_bounds, cell_background));
                }
                if !flags.intersects(Flags::HIDDEN | Flags::LEADING_WIDE_CHAR_SPACER) {
                    let underline = flags.intersects(Flags::ALL_UNDERLINES)
                        || link.is_some_and(|link| link.contains(&indexed.point));
                    if cell.c != ' ' || underline || flags.contains(Flags::STRIKEOUT) {
                        let mut text = String::new();
                        text.push(cell.c);
                        if let Some(marks) = cell.zerowidth() {
                            text.extend(marks.iter().copied());
                        }
                        let mut font = font.clone();
                        if flags.contains(Flags::BOLD) {
                            font.weight = FontWeight::BOLD;
                        }
                        if flags.contains(Flags::ITALIC) {
                            font.style = FontStyle::Italic;
                        }
                        let text_bounds = cell_bounds;
                        window.with_content_mask(
                            Some(ContentMask {
                                bounds: cell_bounds,
                            }),
                            |window| {
                                paint_text(
                                    text.into(),
                                    font,
                                    foreground,
                                    (text_bounds, geometry.font_size),
                                    cell_width > 1,
                                    window,
                                    cx,
                                );
                            },
                        );
                        if underline {
                            let color = cell
                                .underline_color()
                                .map(|c| resolve_color(c, state.colors))
                                .map(gpui_color)
                                .unwrap_or(foreground);
                            paint_horizontal_line(
                                cell_bounds,
                                cell_bounds.size.height - px(2.0),
                                color,
                                window,
                            );
                            if flags.contains(Flags::DOUBLE_UNDERLINE) {
                                paint_horizontal_line(
                                    cell_bounds,
                                    cell_bounds.size.height - px(4.0),
                                    color,
                                    window,
                                );
                            }
                        }
                        if flags.contains(Flags::STRIKEOUT) {
                            paint_horizontal_line(
                                cell_bounds,
                                cell_bounds.size.height * 0.55,
                                foreground,
                                window,
                            );
                        }
                    }
                }
                if at_cursor && (!focused || cursor.shape != CursorShape::Block) {
                    paint_cursor(cursor.shape, cell_bounds, cursor_color, focused, window);
                }
            }
            if focused && !composition.is_empty() {
                let position = geometry.cell(cursor.point, 0, 1);
                let text = SharedString::new(composition);
                let run = TextRun {
                    len: text.len(),
                    color: cursor_color,
                    font: font.clone(),
                    ..TextRun::default()
                };
                let line = window
                    .text_system()
                    .shape_line(text, geometry.font_size, &[run], None);
                let bounds = Bounds::new(position.origin, size(line.width, geometry.cell_height));
                window.paint_quad(fill(bounds, background));
                let _ = line.paint(
                    bounds.origin,
                    geometry.cell_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
                paint_horizontal_line(bounds, geometry.cell_height - px(1.0), cursor_color, window);
            }
        },
    );
    let history = model.grid.history_size();
    if history > 0 && geometry.viewport.size.height > px(0.) {
        let visible_fraction = f32::from(model.size.rows) / model.grid.total_lines() as f32;
        let track_height = geometry.viewport.size.height;
        let thumb_height = (track_height * visible_fraction)
            .max(px(16.))
            .min(track_height);
        let scroll_fraction = 1.0 - state.display_offset as f32 / history as f32;
        let thumb_origin = geometry.viewport.origin
            + point(
                geometry.viewport.size.width - px(SCROLLBAR_WIDTH),
                (track_height - thumb_height) * scroll_fraction,
            );
        let theme = WorkspaceTheme::read(cx);
        window.paint_quad(fill(
            Bounds::new(thumb_origin, size(px(SCROLLBAR_WIDTH), thumb_height)),
            theme.terminal_muted,
        ));
    }
}

fn paint_text(
    text: SharedString,
    font: Font,
    color: Hsla,
    (bounds, font_size): (Bounds<Pixels>, Pixels),
    center: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let run = TextRun {
        len: text.len(),
        color,
        font,
        ..TextRun::default()
    };
    let line = window
        .text_system()
        .shape_line(text, font_size, &[run], None);
    let x_offset = if center {
        ((bounds.size.width - line.width) / 2.0).max(px(0.0))
    } else {
        px(0.0)
    };
    let _ = line.paint(
        bounds.origin + point(x_offset, px(0.0)),
        bounds.size.height,
        TextAlign::Left,
        None,
        window,
        cx,
    );
}

fn paint_horizontal_line(bounds: Bounds<Pixels>, y: Pixels, color: Hsla, window: &mut Window) {
    window.paint_quad(fill(
        Bounds::new(
            bounds.origin + point(px(0.0), y),
            size(bounds.size.width, px(1.0)),
        ),
        color,
    ));
}

fn paint_cursor(
    shape: CursorShape,
    bounds: Bounds<Pixels>,
    color: Hsla,
    focused: bool,
    window: &mut Window,
) {
    match (shape, focused) {
        (CursorShape::Underline, true) => {
            paint_horizontal_line(bounds, bounds.size.height - px(1.0), color, window)
        }
        (CursorShape::Beam, true) => window.paint_quad(fill(
            Bounds::new(bounds.origin, size(px(1.0), bounds.size.height)),
            color,
        )),
        _ => {
            paint_horizontal_line(bounds, px(0.0), color, window);
            paint_horizontal_line(bounds, bounds.size.height - px(1.0), color, window);
            for x in [px(0.0), bounds.size.width - px(1.0)] {
                window.paint_quad(fill(
                    Bounds::new(
                        bounds.origin + point(x, px(0.0)),
                        size(px(1.0), bounds.size.height),
                    ),
                    color,
                ));
            }
        }
    }
}
