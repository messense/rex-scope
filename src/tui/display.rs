use ratatui::Frame;
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use std::cell::Cell;
use std::sync::Arc;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::{
    App, ClickTarget, MouseButton, MouseEvent, MouseEventKind, NARROW_WIDTH_THRESHOLD, Rect,
    RexClient, ThreadIntent, rect_contains,
};

#[derive(Default)]
pub(super) struct DisplayState {
    rail_width: Option<u16>,
    natural_rail_width: Cell<u16>,
    pub(super) drag: Option<Drag>,
    pub(super) wrap_override: Option<bool>,
    pub(super) wrap_offset: usize,
    pub(super) viewport: Viewport,
    pub(super) scroll_margin: usize,
    pub(super) rail_top: Cell<usize>,
}

/// Which part of the main pane was drawn last. Rendering only moves it when the cursor would
/// leave the screen.
#[derive(Default)]
pub(super) struct Viewport {
    /// The file, view and layout that `top` belongs to. Rows differ between them.
    shown: Cell<Option<(usize, super::ViewMode, super::DiffLayout)>>,
    pub(super) top: Cell<usize>,
    pub(super) height: Cell<usize>,
}

impl DisplayState {
    pub(super) fn set_natural_width(&self, width: u16) {
        self.natural_rail_width.set(width);
    }

    pub(super) fn set_manual_rail_width(&mut self, width: Option<u16>) {
        self.rail_width = width;
    }

    pub(super) fn rail_width(&self, width: u16) -> u16 {
        let scaled = |percent| (u32::from(width) * percent / 100u32) as u16;
        let natural = self.natural_rail_width.get();
        let default = if width >= NARROW_WIDTH_THRESHOLD {
            let max_auto = scaled(36).clamp(25, 42);
            natural.max(scaled(24)).clamp(25, max_auto)
        } else if width >= 76 {
            let max_auto = width.saturating_sub(48).clamp(24, 32);
            natural.max(scaled(28)).clamp(24, max_auto)
        } else {
            scaled(28).clamp(16, max_width(width))
        };
        self.rail_width
            .unwrap_or(default)
            .clamp(16, max_width(width))
    }
}

fn max_width(width: u16) -> u16 {
    width.saturating_sub(48).max(16)
}

/// Columns left and right of the main pane's text. The rail's divider already separates one side.
pub(super) fn pane_padding(rail: bool, width: u16) -> (u16, u16) {
    match (rail, width) {
        (true, _) => (1, 2),
        (false, 50..) => (2, 2),
        (false, _) => (1, 1),
    }
}

impl App {
    pub(super) fn content_width(&self, width: u16) -> u16 {
        let main = if self.is_rail_visible(width) {
            width.saturating_sub(self.display.rail_width(width))
        } else {
            width
        };
        let (left, right) = pane_padding(self.is_rail_visible(width), main);
        main.saturating_sub(left + right)
    }

    pub(super) fn wraps_code(&self) -> bool {
        self.display.wrap_override.unwrap_or_else(|| {
            let main = self.content_width(self.last_width);
            let code = if self.view_mode != super::ViewMode::SymbolTree
                && self.effective_diff_layout(self.last_width) == super::DiffLayout::Split
            {
                main.saturating_sub(3) / 2
            } else {
                main
            };
            let code = code.saturating_sub(gutter_width(line_num_width(0)) as u16);
            code < 100
        })
    }

    /// The first row drawn last time, unless the pane shows other rows now.
    pub(super) fn viewport_top(&self) -> Option<usize> {
        let viewport = &self.display.viewport;
        (viewport.shown.get() == Some(self.viewport_rows())).then(|| viewport.top.get())
    }

    pub(super) fn set_viewport(&self, top: usize) {
        let viewport = &self.display.viewport;
        viewport.shown.set(Some(self.viewport_rows()));
        viewport.top.set(top);
    }

    fn viewport_rows(&self) -> (usize, super::ViewMode, super::DiffLayout) {
        let layout = self.effective_diff_layout(self.last_width);
        (self.active_file_idx, self.view_mode, layout)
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
            self.clear_selection();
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

    pub(super) fn persist_rail_width(&mut self, width: Option<u16>) {
        if let Some(store) = &self.store
            && let Err(err) = store.set_rail_width(&self.state.repo_root, width)
        {
            self.show_error(format!("Could not remember rail width: {err}"));
        }
    }

    pub(super) fn resize_rail(&mut self, delta: i16) {
        let width = self
            .display
            .rail_width(self.last_width)
            .saturating_add_signed(delta)
            .clamp(16, max_width(self.last_width));
        self.change_rail(self.rail_override, Some(width));
        self.persist_rail_width(Some(width));
    }

    pub(super) fn handle_display_mouse(&mut self, mouse: MouseEvent, rail: Option<Rect>) -> bool {
        let position = (mouse.row, mouse.column);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.display.drag = None;
                if rail.is_some_and(|r| {
                    r.width >= 8
                        && mouse.column >= r.right().saturating_sub(2)
                        && mouse.column <= r.right()
                        && (r.y..r.bottom()).contains(&mouse.row)
                }) {
                    let click = self
                        .hit_map
                        .borrow()
                        .hit_test(mouse.column, mouse.row)
                        .cloned();
                    self.display.wrap_offset = 0;
                    self.display.drag = Some(Drag::Rail {
                        start_col: mouse.column,
                        moved: false,
                        click,
                    });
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
                            self.show_error(format!("Opening link failed: {err}"));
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
                let mut next_rail_size = None;
                match &mut self.display.drag {
                    Some(Drag::Rail {
                        start_col, moved, ..
                    }) => {
                        if *moved || mouse.column != *start_col {
                            *moved = true;
                            next_rail_size = Some(
                                mouse
                                    .column
                                    .saturating_add(1)
                                    .clamp(16, max_width(self.last_width)),
                            );
                        }
                    }
                    Some(Drag::Text { end, .. }) => *end = position,
                    None => return false,
                }
                if let Some(size) = next_rail_size {
                    self.change_rail(self.rail_override, Some(size));
                }
                true
            }
            MouseEventKind::Up(MouseButton::Left) => {
                match self.display.drag.take() {
                    Some(Drag::Rail { moved, click, .. }) => {
                        if moved {
                            self.persist_rail_width(self.display.rail_width);
                        } else if let Some(target) = click {
                            self.display.wrap_offset = 0;
                            self.dispatch_click_target(target);
                            if self.gutter_dragging {
                                self.gutter_dragging = false;
                                let prefer_left = self.gutter_drag_prefer_left;
                                self.gutter_drag_start = None;
                                if self.selection_anchor.is_none() {
                                    self.open_new_composer_with_side(
                                        ThreadIntent::Fix,
                                        prefer_left,
                                    );
                                }
                            }
                        } else if self.browse.tree.is_some()
                            && let Some(r) = rail
                            && mouse.column < r.right().saturating_sub(1)
                            && mouse.row > r.y
                        {
                            self.browse_select_at_row(mouse.row, r);
                        }
                    }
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
                                match RexClient::copy_to_clipboard(&text) {
                                    Ok(()) => self.show_status("Copied selected code.".into()),
                                    Err(err) => {
                                        self.show_error(format!("Clipboard copy failed: {err}"))
                                    }
                                }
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
    Rail {
        start_col: u16,
        moved: bool,
        click: Option<ClickTarget>,
    },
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

pub(super) fn line_num_width(max_line: u32) -> usize {
    max_line
        .checked_ilog10()
        .map_or(5, |n| (n as usize + 1).max(5))
}

/// Line number, range marker, sign and the spaces around them.
pub(super) fn gutter_width(line_num_w: usize) -> usize {
    line_num_w + 4
}

pub(super) fn continuation_indent(width: usize) -> usize {
    if width >= 24 { 2 } else { 0 }
}

/// Byte offsets where wrapped rows after the first start. A word moves down whole unless it is
/// wider than a row. Spaces at a row's end may hang past `width`.
fn row_starts(text: &str, width: usize, limit: usize) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut room = width;
    let mut col = 0;
    let rest = width - continuation_indent(width);
    for word in text.split_inclusive(char::is_whitespace) {
        let at = word.as_ptr() as usize - text.as_ptr() as usize;
        let cells = word.trim_end().width();
        if col > 0 && cells > 0 && col + cells > room && cells <= rest {
            starts.push(at);
            (col, room) = (0, rest);
        }
        for (i, symbol) in word.grapheme_indices(true) {
            let cells = symbol.width();
            if col + cells > room && !symbol.trim().is_empty() {
                starts.push(at + i);
                (col, room) = (0, rest);
            }
            col += cells;
        }
        if starts.len() >= limit {
            break;
        }
    }
    starts
}

impl App {
    pub(super) fn code_height(&self, text: &str, width: usize, limit: usize) -> usize {
        if !self.wraps_code() || width < 2 || (text.len() <= width && !text.contains('\t')) {
            return 1;
        }
        let rows = 1 + row_starts(&text.replace('\t', "    "), width, limit).len();
        rows.min(limit.max(1))
    }
}

/// Splits spans into rows of `width` cells. Returns the rows after `skip` and the column where
/// they start.
pub(super) fn wrap_spans(
    spans: Vec<Span<'static>>,
    width: usize,
    limit: usize,
    skip: usize,
) -> (Vec<Vec<Span<'static>>>, usize) {
    let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
    let starts = row_starts(&text, width, limit + skip);
    let first = skip.checked_sub(1).map_or(0, |i| starts.get(i).copied().unwrap_or(text.len()));
    let mut rows = vec![Vec::new()];
    let mut at = 0;
    let mut next = starts.iter().skip(skip).copied().peekable();
    for span in spans {
        let end = at + span.content.len();
        while at < end {
            if next.next_if(|start| *start <= at).is_some() {
                if rows.len() == limit {
                    return (rows, text[..first].width());
                }
                rows.push(Vec::new());
            }
            let stop = next.peek().map_or(end, |start| end.min(*start));
            if at >= first {
                let from = at + span.content.len() - end;
                let piece = span.content[from..from + stop - at].to_owned();
                rows.last_mut().unwrap().push(Span::styled(piece, span.style));
                at = stop;
            } else {
                at = stop.min(first);
            }
        }
    }
    (rows, text[..first].width())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapped_code_moves_whole_words_and_breaks_only_long_ones() {
        let rows = |text: &str, width| {
            let (rows, _) = wrap_spans(vec![Span::raw(text.to_owned())], width, 10, 0);
            let text = |row: Vec<Span<'_>>| row.iter().map(|s| s.content.as_ref()).collect::<String>();
            rows.into_iter().map(text).collect::<Vec<_>>()
        };
        // Later rows are two columns narrower, for their indent.
        assert_eq!(rows("let value = compute_it(first, second);", 26), ["let value = ", "compute_it(first, ", "second);"]);
        assert_eq!(rows("let value = compute(first);", 27), ["let value = compute(first);"]);
        assert_eq!(rows(&"x".repeat(60), 26), ["x".repeat(26), "x".repeat(24), "x".repeat(10)]);
        assert_eq!(rows("界界 界界界界界界界界界界界", 24), ["界界 ", "界界界界界界界界界界界"]);
        assert_eq!(rows("0123456789  ", 10), ["0123456789  "]);
        assert_eq!(rows("0123456789   abc", 10), ["0123456789   ", "abc"]);
    }
}
