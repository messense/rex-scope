use super::super::input::{self, TextInput};
use super::*;

// Measure at the final text width, then fit the frame to the rows actually used.
pub(crate) struct Popup {
    area: Rect,
    bounds: Rect,
    block: Block<'static>,
    centered: bool,
    /// The title has its own row and a rule below it. A short screen puts it on the border.
    roomy: bool,
    note: String,
}

impl Popup {
    pub(crate) fn new(area: Rect, max_width: u16) -> Self {
        let width = area
            .width
            .saturating_sub(if area.width >= 64 { 6 } else { 2 })
            .min(max_width);
        let height = area.height.saturating_sub(2).min(32);
        let x = if width >= 64 { 2 } else { 1 };
        let roomy = area.height >= 18;
        Self {
            area,
            bounds: Rect::new(area.x + (area.width - width) / 2, area.y, width, height),
            block: Block::bordered()
                .border_type(BorderType::Rounded)
                .padding(Padding::new(x, x, if roomy { 2 } else { 0 }, 0)),
            centered: true,
            roomy,
            note: String::new(),
        }
    }

    /// Text at the right end of the title row.
    pub(crate) fn note(mut self, note: String) -> Self {
        self.note = note;
        self
    }

    /// Uses the whole screen height when the content needs it.
    pub(crate) fn tall(area: Rect, max_width: u16) -> Self {
        let mut popup = Self::new(area, max_width);
        popup.bounds.height = area.height.saturating_sub(2);
        popup
    }

    /// Keeps the top edge where a centered popup with `rows` rows would have it.
    pub(crate) fn pin_top(mut self, rows: usize) -> Self {
        let chrome = self.bounds.height - self.capacity().height;
        let height = (rows.min(usize::from(u16::MAX - chrome)) as u16 + chrome).min(self.bounds.height);
        self.bounds.y = self.area.y + (self.area.height - height) / 2;
        self.bounds.height = height;
        self.centered = false;
        self
    }

    // Keep input and toggles stationary while the number of matches changes.
    pub(crate) fn picker(area: Rect, max_width: u16) -> Self {
        let mut popup = Self::new(area, max_width);
        let top = area.height / 6;
        popup.centered = false;
        popup.bounds.y = area.y.saturating_add(top);
        popup.bounds.height = popup
            .bounds
            .height
            .min(area.height.saturating_sub(top).saturating_sub(1));
        popup
    }

    pub(crate) fn capacity(&self) -> Rect {
        self.block.inner(self.bounds)
    }

    pub(crate) fn draw_themed(
        self,
        frame: &mut Frame<'_>,
        t: &Theme,
        title: &str,
        hint: &str,
        rows: usize,
    ) -> (Rect, Rect) {
        let mut modal = self.bounds;
        let capacity = self.capacity();
        modal.height = modal.height.saturating_sub(
            capacity
                .height
                .saturating_sub(rows.max(1).min(capacity.height as usize) as u16),
        );
        if self.centered {
            modal.y = self
                .area
                .y
                .saturating_add(self.area.height.saturating_sub(modal.height) / 2);
        }
        let inner = self.block.inner(modal);
        let budget = usize::from(modal.width.saturating_sub(4));
        let title_budget = if self.roomy { usize::from(inner.width) } else { budget };
        let title = truncate_ellipsis(title, title_budget);
        let hint = truncate_ellipsis(hint, budget);
        let dim = Style::default().fg(t.text_dim);
        let rule = Style::default().fg(t.border_inactive);
        let bold = Style::default().fg(t.text).add_modifier(Modifier::BOLD);
        let mut block = self.block.border_style(rule).style(modal_block_style(t));
        if !hint.is_empty() {
            block = block.title_bottom(Line::styled(format!(" {hint} "), dim));
        }
        if !self.roomy {
            block = block.title(Line::styled(format!(" {title} "), bold));
            if !self.note.is_empty() {
                block = block.title(Line::styled(format!(" {} ", self.note), dim).right_aligned());
            }
        }
        backdrop(frame, self.area, modal, t);
        frame.render_widget(block, modal);
        if self.roomy {
            let row = Rect { y: modal.y + 1, height: 1, ..inner };
            let width = usize::from(row.width);
            let note = vec![(self.note, dim)];
            frame.render_widget(spread(vec![Span::styled(title, bold)], note, width), row);
            frame.render_widget(Line::styled("─".repeat(width), rule), Rect { y: row.y + 1, ..row });
        }
        (modal, inner)
    }

    pub(crate) fn draw(
        self,
        frame: &mut Frame<'_>,
        app: &App,
        title: &str,
        hint: &str,
        rows: usize,
    ) -> Rect {
        let (modal, inner) = self.draw_themed(frame, &app.theme, title, hint, rows);
        let mut map = app.hit_map.borrow_mut();
        map.overlay_modal_area = Some(modal);
        map.popup_height = inner.height as usize;
        inner
    }
}

/// Takes color and icons out of what is behind a popup, so only the popup stands out.
pub(crate) fn backdrop(frame: &mut Frame<'_>, area: Rect, modal: Rect, t: &Theme) {
    for cell in &mut frame.buffer_mut().content {
        // Kitty finds an image's rows by these cells' colors.
        if cell.symbol().starts_with('\u{10EEEE}') {
            continue;
        }
        if matches!(cell.symbol(), cards::YOU | cards::AGENT) {
            cell.set_symbol(" ");
        }
        let line = cell.symbol().starts_with(['─', '━', '│', '┬', '┯', '▎']);
        cell.set_style(Style::reset().fg(if line { t.border_inactive } else { t.text_dim }));
        if t.uses_no_color() {
            cell.set_style(Style::default().add_modifier(Modifier::DIM));
        }
    }
    frame.render_widget(Clear, modal.intersection(area));
}

pub(crate) fn tail(text: &str, width: usize) -> &str {
    input::tail_graphemes(text, width).0
}

pub(crate) fn render_query(
    frame: &mut Frame<'_>,
    area: Rect,
    t: &Theme,
    query: &TextInput,
    placeholder: &str,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let accent = Style::default().fg(t.accent).add_modifier(Modifier::BOLD);
    let prefix = "› ";
    let prefix_w = prefix.width();
    let available = usize::from(area.width).saturating_sub(prefix_w + 1);
    let mut line = Line::from(Span::styled(prefix, accent));
    let cursor_offset = if query.is_empty() {
        line.push_span(Span::styled(
            truncate_ellipsis(placeholder, available),
            Style::default().fg(t.text_muted),
        ));
        0
    } else {
        let (shown, shown_w) = query.window(available);
        line.push_span(Span::styled(shown.to_owned(), Style::default().fg(t.text)));
        shown_w
    };
    frame.render_widget(line, Rect { height: 1, ..area });
    input::set_hardware_cursor(
        frame,
        area,
        area.x.saturating_add(prefix_w as u16 + cursor_offset),
        area.y,
    );
}

pub(crate) fn render_query_with_chip(
    frame: &mut Frame<'_>,
    area: Rect,
    t: &Theme,
    chip: &str,
    query: &TextInput,
    placeholder: &str,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let chip_text = format!("[ {chip} ]");
    let chip_w = chip_text.width();
    let prefix_w = chip_w + 1;
    let available = usize::from(area.width).saturating_sub(prefix_w + 1);

    let row_style = if t.uses_no_color() {
        Style::default()
    } else {
        with_opt_bg(Style::default().fg(t.text), opt_bg(t.surface_bg))
    };
    let chip_style = if t.uses_no_color() {
        Style::default().add_modifier(Modifier::BOLD)
    } else {
        with_opt_bg(
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            opt_bg(t.accent_soft_bg).or_else(|| opt_bg(t.surface_bg)),
        )
    };
    let placeholder_style = if t.uses_no_color() {
        Style::default().add_modifier(Modifier::DIM)
    } else {
        Style::default().fg(t.text_muted)
    };

    let mut line = Line::from(vec![Span::styled(chip_text, chip_style), Span::raw(" ")]);
    let cursor_offset = if query.is_empty() {
        if available > 0 {
            line.push_span(Span::styled(
                truncate_ellipsis(placeholder, available),
                placeholder_style,
            ));
        }
        0
    } else {
        let (shown, shown_w) = query.window(available);
        line.push_span(Span::styled(
            shown.to_owned(),
            if t.uses_no_color() {
                Style::default()
            } else {
                Style::default().fg(t.text)
            },
        ));
        shown_w
    };

    let row = Rect { height: 1, ..area };
    frame.render_widget(Paragraph::new(line).style(row_style), row);
    input::set_hardware_cursor(
        frame,
        row,
        row.x.saturating_add(prefix_w as u16 + cursor_offset),
        row.y,
    );
}

pub(crate) fn section_header(title: &str, t: &Theme) -> ListItem<'static> {
    let style = if t.uses_no_color() {
        Style::default().add_modifier(Modifier::DIM)
    } else {
        Style::default().fg(t.text_dim)
    };
    ListItem::new(Line::styled(format!(" {title}"), style))
}

pub(crate) fn picker_row(
    icon: &str,
    label: &str,
    detail: &str,
    checked: bool,
    width: u16,
    t: &Theme,
    selected: bool,
) -> ListItem<'static> {
    let max_w = usize::from(width);
    let mut left = Vec::with_capacity(3);
    let mut prefix_w = 1usize;
    left.push(Span::raw(" "));
    if !icon.is_empty() {
        let icon_text = format!("{icon} ");
        prefix_w += icon_text.width();
        let icon_style = if t.uses_no_color() {
            Style::default()
        } else {
            Style::default().fg(t.accent)
        };
        left.push(Span::styled(icon_text, icon_style));
    }

    let check_w = if checked { 3 } else { 0 };
    let reserve_detail = if detail.is_empty() {
        0
    } else {
        detail.width().min(max_w / 3) + 2
    };
    let label_budget = max_w
        .saturating_sub(prefix_w + check_w + reserve_detail)
        .max(max_w.saturating_sub(prefix_w + check_w).min(1));
    let shown_label = truncate_ellipsis(label, label_budget);
    let used_left = prefix_w + shown_label.width();
    left.push(Span::styled(
        shown_label,
        Style::default().add_modifier(Modifier::BOLD),
    ));

    let mut right = Vec::with_capacity(2);
    let detail_budget = max_w.saturating_sub(used_left + check_w + 2);
    if !detail.is_empty() && detail_budget > 0 {
        let detail_style = if t.uses_no_color() {
            Style::default().add_modifier(Modifier::DIM)
        } else {
            Style::default().fg(t.text_dim)
        };
        right.push((truncate_ellipsis(detail, detail_budget), detail_style));
    }
    if checked {
        let check_style = if t.uses_no_color() {
            Style::default().add_modifier(Modifier::BOLD)
        } else {
            Style::default()
                .fg(t.added_fg)
                .add_modifier(Modifier::BOLD)
        };
        right.push(("✓".to_owned(), check_style));
    }

    item(spread(left, right, max_w), t, selected)
}

pub(crate) fn item(line: Line<'static>, t: &Theme, selected: bool) -> ListItem<'static> {
    let mut line = line;
    if selected {
        for span in &mut line.spans {
            span.style = if t.uses_no_color() {
                span.style.add_modifier(Modifier::REVERSED)
            } else {
                span.style.fg(t.selected_fg)
            };
        }
    }
    ListItem::new(line).style(list_selection_style(t, selected, true))
}

// Keep the match in view even when it occurs far into a long line.
pub(crate) fn snippet(
    before: &str,
    term: &str,
    after: &str,
    width: usize,
    style: Style,
) -> Vec<Span<'static>> {
    let context = width.saturating_sub(term.width());
    let left = tail(
        before,
        context / 2 + (context / 2).saturating_sub(after.width()),
    );
    let right = truncate_ellipsis(after, context.saturating_sub(left.width()));
    vec![
        Span::raw(left.to_owned()),
        Span::styled(truncate_ellipsis(term, width), style),
        Span::raw(right),
    ]
}
