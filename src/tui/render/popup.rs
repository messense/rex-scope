use super::*;
use unicode_width::UnicodeWidthChar;

// Measure at the final text width, then fit the frame to the rows actually used.
pub(crate) struct Popup {
    area: Rect,
    bounds: Rect,
    block: Block<'static>,
}

impl Popup {
    pub(crate) fn new(area: Rect, max_width: u16) -> Self {
        let width = area
            .width
            .saturating_sub(if area.width >= 64 { 6 } else { 2 })
            .min(max_width);
        let height = area.height.saturating_sub(2).min(32);
        let x = if width >= 64 { 2 } else { 1 };
        let y = u16::from(area.height >= 18);
        Self {
            area,
            bounds: Rect::new(area.x + (area.width - width) / 2, area.y, width, height),
            block: Block::bordered().padding(Padding::new(x, x, y, y)),
        }
    }

    // Keep input and toggles stationary while the number of matches changes.
    pub(crate) fn picker(area: Rect, max_width: u16) -> Self {
        let mut popup = Self::new(area, max_width);
        let top = area.height / 6;
        popup.bounds.y += top;
        popup.bounds.height = popup.bounds.height.min(area.height - top - 1);
        popup
    }

    pub(crate) fn capacity(&self) -> Rect {
        self.block.inner(self.bounds)
    }

    pub(crate) fn draw(
        self,
        frame: &mut Frame<'_>,
        app: &App,
        title: &str,
        hint: &str,
        rows: usize,
    ) -> Rect {
        let t = &app.theme;
        let mut modal = self.bounds;
        let capacity = self.capacity();
        modal.height -= capacity
            .height
            .saturating_sub(rows.max(1).min(capacity.height as usize) as u16);
        if modal.y == self.area.y {
            modal.y += (self.area.height - modal.height) / 2;
        }
        let inner = self.block.inner(modal);
        let budget = usize::from(modal.width.saturating_sub(4));
        let title = truncate_ellipsis(title, budget);
        let hint = truncate_ellipsis(hint, budget);
        let block = self
            .block
            .title(Line::styled(
                format!(" {title} "),
                Style::default().fg(t.text).add_modifier(Modifier::BOLD),
            ))
            .title_bottom(Line::styled(
                format!(" {hint} "),
                Style::default().fg(t.text_dim),
            ))
            .border_style(Style::default().fg(t.border_active))
            .style(modal_block_style(t));
        backdrop(frame, self.area, modal);
        frame.render_widget(block, modal);
        let mut map = app.hit_map.borrow_mut();
        map.overlay_modal_area = Some(modal);
        map.popup_height = inner.height as usize;
        inner
    }
}

pub(crate) fn backdrop(frame: &mut Frame<'_>, area: Rect, modal: Rect) {
    frame
        .buffer_mut()
        .set_style(area, Style::default().add_modifier(Modifier::DIM));
    frame.render_widget(Clear, modal);
}

pub(crate) fn tail(text: &str, width: usize) -> &str {
    let mut used = 0;
    for (i, ch) in text.char_indices().rev() {
        used += ch.width().unwrap_or(0);
        if used > width {
            return &text[i + ch.len_utf8()..];
        }
    }
    text
}

pub(crate) fn query(t: &Theme, input: &str, placeholder: &str, width: u16) -> Line<'static> {
    let accent = Style::default().fg(t.accent).add_modifier(Modifier::BOLD);
    let available = usize::from(width.saturating_sub(3));
    let mut line = Line::from(Span::styled("› ", accent));
    if input.is_empty() {
        line.push_span(Span::styled("▏", accent));
        line.push_span(Span::styled(
            truncate_ellipsis(placeholder, available),
            Style::default().fg(t.text_muted),
        ));
    } else {
        line.push_span(Span::raw(tail(input, available).to_owned()));
        line.push_span(Span::styled("▏", accent));
    }
    line
}

pub(super) fn item(line: Line<'static>, t: &Theme, selected: bool) -> ListItem<'static> {
    let mut line = line;
    if selected {
        for span in &mut line.spans {
            span.style = span.style.fg(t.selected_fg);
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
