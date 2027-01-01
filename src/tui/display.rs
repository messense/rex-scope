use ratatui::style::Style;
use ratatui::text::Span;
use unicode_width::UnicodeWidthStr;

use super::{App, MouseButton, MouseEvent, MouseEventKind, NARROW_WIDTH_THRESHOLD, Rect};

#[derive(Default)]
pub(super) struct DisplayState {
    rail_width: Option<u16>,
    resizing: bool,
    pub(super) wrap: bool,
}

impl DisplayState {
    pub(super) fn rail_width(&self, width: u16) -> u16 {
        let scaled = |percent| (u32::from(width) * percent / 100u32) as u16;
        let default = if width >= 120 {
            scaled(24).clamp(24, 34)
        } else if width >= NARROW_WIDTH_THRESHOLD {
            scaled(22).clamp(20, 25)
        } else {
            scaled(25).clamp(16, 22)
        };
        self.rail_width
            .unwrap_or(default)
            .clamp(16, max_width(width))
    }
}

fn max_width(width: u16) -> u16 {
    width.saturating_sub(48).max(16)
}

impl App {
    pub(super) fn resize_rail(&mut self, delta: i16) {
        let width = self
            .display
            .rail_width(self.last_width)
            .saturating_add_signed(delta);
        self.display.rail_width = Some(width.clamp(16, max_width(self.last_width)));
    }

    pub(super) fn handle_display_mouse(&mut self, mouse: MouseEvent, rail: Option<Rect>) -> bool {
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.display.resizing = rail.is_some_and(|r| {
                    mouse.column.saturating_add(1) == r.right()
                        && (r.y..r.bottom()).contains(&mouse.row)
                });
                self.display.resizing
            }
            MouseEventKind::Drag(MouseButton::Left) if self.display.resizing => {
                self.display.rail_width = Some(
                    mouse
                        .column
                        .saturating_add(1)
                        .clamp(16, max_width(self.last_width)),
                );
                true
            }
            MouseEventKind::Up(MouseButton::Left) => std::mem::take(&mut self.display.resizing),
            _ => false,
        }
    }
}

fn digits(line: Option<u32>) -> usize {
    line.unwrap_or_default()
        .checked_ilog10()
        .map_or(4, |n| (n as usize + 1).max(4))
}

pub(super) fn unified_gutter(width: usize, old: Option<u32>, new: Option<u32>) -> usize {
    if width < 72 {
        digits(new.or(old)) + 4
    } else {
        digits(old) + digits(new) + 7
    }
}

pub(super) fn split_gutter(line: Option<u32>) -> usize {
    digits(line) + 4
}

impl DisplayState {
    pub(super) fn height(&self, text: &str, width: usize, limit: usize) -> usize {
        if !self.wrap || width < 2 || (text.len() <= width && !text.contains('\t')) {
            return 1;
        }
        let mut height = 1;
        let mut col = 0;
        for g in Span::raw(text).styled_graphemes(Style::default()) {
            if g.symbol == "\t" {
                col += 4;
                height += (col - 1) / width;
                col = (col - 1) % width + 1;
            } else {
                let cells = g.symbol.width();
                if col + cells > width {
                    height += 1;
                    col = 0;
                }
                col += cells;
            }
            if height >= limit {
                return limit.max(1);
            }
        }
        height
    }
}

pub(super) fn wrap_spans(
    spans: Vec<Span<'static>>,
    width: usize,
    limit: usize,
    fill: Style,
) -> Vec<Vec<Span<'static>>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut col = 0;
    for span in spans {
        let mut fragment = String::new();
        for g in span.styled_graphemes(Style::default()) {
            let cells = g.symbol.width();
            if col + cells > width {
                if !fragment.is_empty() {
                    row.push(Span::styled(std::mem::take(&mut fragment), span.style));
                }
                if col < width {
                    row.push(Span::styled(" ".repeat(width - col), fill));
                }
                rows.push(std::mem::take(&mut row));
                if rows.len() == limit {
                    return rows;
                }
                col = 0;
            }
            fragment.push_str(g.symbol);
            col += cells;
        }
        if !fragment.is_empty() {
            row.push(Span::styled(fragment, span.style));
        }
    }
    if col < width {
        row.push(Span::styled(" ".repeat(width - col), fill));
    }
    rows.push(row);
    rows
}
