use super::super::input::{self, TextInput};
use super::*;

// Measure at the final text width, then fit the frame to the rows actually used.
pub(crate) struct Popup {
    area: Rect,
    bounds: Rect,
    block: Block<'static>,
    centered: bool,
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
            centered: true,
        }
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

pub(crate) fn backdrop(frame: &mut Frame<'_>, area: Rect, modal: Rect) {
    frame
        .buffer_mut()
        .set_style(area, Style::default().add_modifier(Modifier::DIM));
    frame.render_widget(Clear, modal);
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
