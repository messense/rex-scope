use ratatui::Frame;
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

use super::{
    App, ClickTarget, MouseButton, MouseEvent, MouseEventKind, NARROW_WIDTH_THRESHOLD, Rect,
    RexClient, rect_contains,
};

#[derive(Default)]
pub(super) struct DisplayState {
    rail_width: Option<u16>,
    pub(super) drag: Option<Drag>,
    pub(super) wrap_override: Option<bool>,
    pub(super) wrap_offset: usize,
}

impl DisplayState {
    pub(super) fn rail_width(&self, width: u16) -> u16 {
        let scaled = |percent| (u32::from(width) * percent / 100u32) as u16;
        let default = if width >= NARROW_WIDTH_THRESHOLD {
            scaled(26).clamp(25, 34)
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
    pub(super) fn content_width(&self, width: u16) -> u16 {
        let main = if self.is_rail_visible(width) {
            width.saturating_sub(self.display.rail_width(width))
        } else {
            width
        };
        main.saturating_sub(if main >= 80 { 2 } else { 0 })
    }

    pub(super) fn wraps_code(&self) -> bool {
        self.display.wrap_override.unwrap_or_else(|| {
            let main = self.content_width(self.last_width);
            let code = if self.view_mode != super::ViewMode::SymbolTree
                && self.effective_diff_layout(self.last_width) == super::DiffLayout::Split
            {
                (main.saturating_sub(1) / 2).saturating_sub(8)
            } else {
                main.saturating_sub(if main < 72 { 8 } else { 15 })
            };
            code < 76
        })
    }

    pub(super) fn change_rail(&mut self, visible: Option<bool>, size: Option<u16>) {
        let old = self.effective_diff_layout(self.last_width);
        let previous = (self.rail_override, self.display.rail_width);
        self.rail_override = visible;
        self.display.rail_width = size;
        self.display.wrap_offset = 0;
        self.code_offset = 0;
        if self.view_mode != super::ViewMode::SymbolTree
            && self.effective_diff_layout(self.last_width) != old
        {
            (self.rail_override, self.display.rail_width) = previous;
            let line = self.current_diff_cursor_line();
            let header = self.header_at_cursor();
            self.rail_override = visible;
            self.display.rail_width = size;
            if let Some(line) = line {
                self.position_diff_cursor_at_line(line);
            } else if let Some(idx) = header {
                self.focus_hunk(idx);
            } else {
                self.clamp_diff_cursor();
            }
        }
    }

    pub(super) fn change_rail_visibility(&mut self, visible: bool) {
        self.change_rail(Some(visible), self.display.rail_width);
    }

    pub(super) fn scroll_wrapped_line(&mut self, delta: isize) -> bool {
        if !self.wraps_code() {
            return false;
        }
        let old = self.display.wrap_offset;
        self.display.wrap_offset = old
            .saturating_add_signed(delta)
            .min(old + self.hit_map.borrow().wrap_extra);
        old != self.display.wrap_offset
    }

    pub(super) fn resize_rail(&mut self, delta: i16) {
        let width = self
            .display
            .rail_width(self.last_width)
            .saturating_add_signed(delta);
        self.change_rail(
            self.rail_override,
            Some(width.clamp(16, max_width(self.last_width))),
        );
    }

    pub(super) fn handle_display_mouse(&mut self, mouse: MouseEvent, rail: Option<Rect>) -> bool {
        let position = (mouse.row, mouse.column);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.display.drag = None;
                if rail.is_some_and(|r| {
                    mouse.column.saturating_add(1) == r.right()
                        && (r.y..r.bottom()).contains(&mouse.row)
                }) {
                    self.display.wrap_offset = 0;
                    self.display.drag = Some(Drag::Rail);
                    return true;
                }
                let map = self.hit_map.borrow();
                if let Some(code) = map
                    .code_rows
                    .iter()
                    .find(|r| rect_contains(r.area, mouse.column, mouse.row))
                {
                    if mouse.modifiers.contains(super::KeyModifiers::CONTROL)
                        && let Some(url) = code.url_at(mouse.column)
                    {
                        if let Err(err) = crate::editor::open_url(url) {
                            drop(map);
                            self.show_status(format!("Opening link failed: {err}"));
                        }
                        return true;
                    }
                    self.display.drag = Some(Drag::Text {
                        start: position,
                        end: position,
                        left: code.left,
                        click: map.hit_test(mouse.column, mouse.row).cloned(),
                    });
                    return true;
                }
                self.display.wrap_offset = 0;
                false
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                match &mut self.display.drag {
                    Some(Drag::Rail) => {
                        let size = mouse
                            .column
                            .saturating_add(1)
                            .clamp(16, max_width(self.last_width));
                        self.change_rail(self.rail_override, Some(size));
                    }
                    Some(Drag::Text { end, .. }) => *end = position,
                    None => return false,
                }
                true
            }
            MouseEventKind::Up(MouseButton::Left) => {
                match self.display.drag.take() {
                    Some(Drag::Rail) => {}
                    Some(Drag::Text {
                        start,
                        end,
                        left,
                        click,
                    }) => {
                        if start == position || start == end {
                            if let Some(target) = click {
                                self.display.wrap_offset = 0;
                                self.dispatch_click_target(target);
                            }
                        } else {
                            let text = select(
                                &self.hit_map.borrow().code_rows,
                                start,
                                position,
                                left,
                                None,
                            );
                            if !text.is_empty() {
                                self.show_status(match RexClient::copy_to_clipboard(&text) {
                                    Ok(()) => "Copied selected code.".into(),
                                    Err(err) => format!("Clipboard copy failed: {err}"),
                                });
                            }
                        }
                    }
                    None => return false,
                }
                true
            }
            _ => {
                self.display.drag = None;
                false
            }
        }
    }

    pub(super) fn highlight_drag(&self, frame: &mut Frame<'_>) {
        if let Some(Drag::Text {
            start, end, left, ..
        }) = self.display.drag
            && start != end
        {
            select(
                &self.hit_map.borrow().code_rows,
                start,
                end,
                left,
                Some(frame),
            );
        }
    }
}

type Point = (u16, u16);

pub(super) enum Drag {
    Rail,
    Text {
        start: Point,
        end: Point,
        left: bool,
        click: Option<ClickTarget>,
    },
}

#[derive(Debug, Clone)]
pub(super) struct CodeRow {
    pub area: Rect,
    pub left: bool,
    pub continuation: bool,
    pub text: String,
    pub source: Option<Arc<str>>,
    pub source_column: usize,
}

impl CodeRow {
    pub(super) fn url_at(&self, column: u16) -> Option<&str> {
        let source = self.source.as_deref()?;
        let local = column.checked_sub(self.area.x)? as usize;
        if local >= self.text.width() {
            return None;
        }
        let target = self.source_column + local;
        for (offset, _) in source.match_indices("http") {
            let rest = &source[offset..];
            if !rest.starts_with("http://") && !rest.starts_with("https://") {
                continue;
            }
            let url = rest
                .split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>'))
                .next()?
                .trim_end_matches(['.', ',', ';', ')', ']', '}']);
            let start = source[..offset].width();
            if (start..start + url.width()).contains(&target) {
                return Some(url);
            }
        }
        None
    }
}

pub(super) fn select(
    rows: &[CodeRow],
    start: Point,
    end: Point,
    left: bool,
    mut frame: Option<&mut Frame<'_>>,
) -> String {
    let (lo, hi) = (start.min(end), start.max(end));
    let mut text = String::new();
    let mut first = true;
    for row in rows {
        let y = row.area.y;
        if row.left != left || !(lo.0..=hi.0).contains(&y) {
            continue;
        }
        if !first && !row.continuation {
            text.push('\n');
        }
        first = false;
        let mut x = row.area.x;
        for g in Span::raw(&row.text).styled_graphemes(Style::default()) {
            let width = g.symbol.width() as u16;
            let next = x.saturating_add(width);
            if (y, next) > lo && (y, x) <= hi {
                if let Some(frame) = &mut frame {
                    frame.buffer_mut().set_style(
                        Rect::new(x, y, width, 1),
                        Style::default().add_modifier(Modifier::REVERSED),
                    );
                } else {
                    text.push_str(g.symbol);
                }
            }
            x = next;
        }
    }
    text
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

pub(super) fn continuation_indent(width: usize) -> usize {
    if width >= 24 { 2 } else { 0 }
}

impl App {
    pub(super) fn code_height(&self, text: &str, width: usize, limit: usize) -> usize {
        if !self.wraps_code() || width < 2 || (text.len() <= width && !text.contains('\t')) {
            return 1;
        }
        let mut height = 1;
        let mut col = 0;
        let indent = continuation_indent(width);
        for g in Span::raw(text).styled_graphemes(Style::default()) {
            let (repeat, cells) = if g.symbol == "\t" {
                (4, 1)
            } else {
                (1, g.symbol.width())
            };
            for _ in 0..repeat {
                if col + cells > width {
                    height += 1;
                    if height >= limit {
                        return limit.max(1);
                    }
                    col = indent;
                }
                col += cells;
            }
        }
        height
    }
}

pub(super) fn wrap_spans(
    spans: Vec<Span<'static>>,
    width: usize,
    limit: usize,
    mut skip: usize,
) -> (Vec<Vec<Span<'static>>>, usize) {
    let mut available = width;
    let mut first_column = 0;
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut col = 0;
    for span in spans {
        let mut fragment = String::new();
        for g in span.styled_graphemes(Style::default()) {
            let cells = g.symbol.width();
            if col + cells > available {
                available = width - continuation_indent(width);
                if !fragment.is_empty() {
                    row.push(Span::styled(std::mem::take(&mut fragment), span.style));
                }
                if skip > 0 {
                    first_column += col;
                    skip -= 1;
                } else {
                    rows.push(std::mem::take(&mut row));
                    if rows.len() == limit {
                        return (rows, first_column);
                    }
                }
                col = 0;
            }
            if skip == 0 {
                fragment.push_str(g.symbol);
            }
            col += cells;
        }
        if !fragment.is_empty() {
            row.push(Span::styled(fragment, span.style));
        }
    }
    if skip == 0 {
        rows.push(row);
    }
    (rows, first_column)
}
