use super::*;
use crate::model::AnchorKind;

pub(super) struct InlineComposer {
    lines: Vec<Line<'static>>,
    height: u16,
    cursor: Option<(u16, u16)>,
    pub(super) whole_file: bool,
}

fn composer_block(width: u16) -> Block<'static> {
    Block::default()
        .borders(Borders::LEFT)
        .padding(Padding::horizontal(if width >= 64 { 2 } else { 1 }))
}

impl InlineComposer {
    pub(super) fn new(app: &App, comp: &ComposerState, area: Rect) -> Self {
        let theme = &app.theme;
        let width = usize::from(composer_block(area.width).inner(area).width);
        let max_height = (area.height / 2).max(3).min(area.height.saturating_sub(1));
        let mut fields = Vec::new();
        let mut cursor_row = 0;
        let mut cursor_col = 0;
        let mut append = |field, label: &'static str, text: &str, placeholder: &'static str| {
            let active = comp.active_field == field;
            let label_style = Style::default().fg(if active {
                theme.accent
            } else {
                theme.text_muted
            });
            // Wrap by terminal cells so indentation and trailing spaces stay editable.
            for (i, part) in text.split('\n').enumerate() {
                let mut spans = Vec::new();
                if i == 0 && !label.is_empty() {
                    spans.push(Span::styled(label, label_style));
                }
                spans.push(Span::raw(part.to_owned()));
                let (rows, _) = wrap_spans(spans, width.max(1), usize::MAX, 0);
                fields.extend(rows.into_iter().map(Line::from));
            }
            if active {
                cursor_col = fields.last().unwrap().width();
                if cursor_col >= width && width > 0 {
                    fields.push(Line::default());
                    cursor_col = 0;
                }
                cursor_row = fields.len() - 1;
            }
            if text.is_empty() {
                fields.last_mut().unwrap().push_span(Span::styled(
                    placeholder,
                    Style::default().fg(theme.text_muted),
                ));
            }
        };
        let prompt = match comp.intent() {
            Some(ThreadIntent::Question) => "Ask a question…",
            None => "Write a follow-up…",
            _ => "Write a comment…",
        };
        append(ComposerField::Body, "", &comp.body, prompt);
        if comp.is_suggestion() {
            append(
                ComposerField::Suggestion,
                "Replace  ",
                &comp.suggestion,
                "Replacement text…",
            );
        }
        let min_rows = 4.min(usize::from(max_height.saturating_sub(2)));
        fields.resize_with(fields.len().max(min_rows), Line::default);
        let visible = usize::from(max_height.saturating_sub(2).max(1)).min(fields.len());
        let max_scroll = fields.len() - visible;
        app.hit_map.borrow_mut().composer_max_scroll = max_scroll;
        let scroll = comp
            .scroll
            .unwrap_or_else(|| (cursor_row + 1).saturating_sub(visible))
            .min(max_scroll);
        let mut lines = Vec::new();
        if max_height >= 3 {
            let mut heading = heading(comp, theme);
            if max_scroll > 0 {
                heading.push_span(Span::styled(
                    format!("   {}/{}", scroll + 1, max_scroll + 1),
                    Style::default().fg(theme.text_muted),
                ));
            }
            lines.push(heading);
        }
        let cursor = (scroll..scroll + visible).contains(&cursor_row).then(|| {
            (
                cursor_col as u16,
                (lines.len() + cursor_row - scroll) as u16,
            )
        });
        lines.extend(fields.into_iter().skip(scroll).take(visible));
        let height = max_height.min(lines.len() as u16 + 1);
        let whole_file = matches!(&comp.mode,
            ComposerMode::NewThread { anchor, .. } if anchor.kind == AnchorKind::File);
        Self {
            lines,
            height,
            cursor,
            whole_file,
        }
    }

    pub(super) fn height(&self) -> u16 {
        self.height
    }

    pub(super) fn draw(mut self, frame: &mut Frame<'_>, app: &App, area: Rect) {
        let t = &app.theme;
        let block = composer_block(area.width)
            .border_style(Style::default().fg(t.thread_fg))
            .style(modal_block_style(t));
        let inner = block.inner(area);
        if let Some((x, y)) = self.cursor
            && x < inner.width
            && y < inner.height
        {
            frame.set_cursor_position((inner.x + x, inner.y + y));
        }
        if inner.height > 1 {
            let footer = Rect::new(inner.x, inner.bottom() - 1, inner.width, 1);
            let mut x = footer.x;
            let mut buttons = Vec::new();
            let save = if inner.width < 19 {
                " Save "
            } else {
                " Enter Save "
            };
            push_header_span(
                &mut buttons,
                &mut x,
                footer,
                save.into(),
                chip_positive_style(t),
                app,
                Some(ClickTarget::ComposerAddDraft),
            );
            if app.store.is_some() {
                buttons.push(Span::raw(" "));
                x += 1;
                let available = footer.right().saturating_sub(x) as usize;
                let send = if cfg!(target_os = "macos") && available >= 33 {
                    " Cmd/Ctrl+Enter Send "
                } else if available >= 29 {
                    " Ctrl+Enter Send "
                } else {
                    " Send "
                };
                push_header_span(
                    &mut buttons,
                    &mut x,
                    footer,
                    match app.preview_agent() {
                        Some(label) => truncate_ellipsis(&format!("{send}→ {label}"), available),
                        None if available >= 19 => " Ctrl+Enter Review ".into(),
                        None => " Review ".into(),
                    },
                    chip_accent_style(t),
                    app,
                    Some(ClickTarget::ComposerSendNow),
                );
            }
            self.lines.push(Line::from(buttons));
        }
        frame.render_widget(Paragraph::new(self.lines).block(block), area);
    }
}

fn heading(comp: &ComposerState, theme: &Theme) -> Line<'static> {
    let bold = Style::default()
        .fg(theme.thread_fg)
        .add_modifier(Modifier::BOLD);
    let (anchor, intent) = match &comp.mode {
        ComposerMode::NewThread { anchor, intent, .. } => (anchor, *intent),
        ComposerMode::ReopenThread { thread_id } => {
            return Line::styled(format!("Reopen {thread_id}"), bold);
        }
    };
    let location = match anchor.kind {
        AnchorKind::File => format!("Whole file · {}", anchor.file),
        kind => {
            let mut range = format!("L{}", anchor.start_line);
            if anchor.end_line > anchor.start_line {
                range.push_str(&format!("–{}", anchor.end_line));
            }
            if kind == AnchorKind::Hunk {
                format!("Hunk · {range}")
            } else {
                range
            }
        }
    };
    let mut line = Line::default();
    if let Some(id) = &comp.editing {
        line.push_span(Span::styled(format!("Edit {id} · "), bold));
    }
    line.push_span(Span::styled(
        intent.label(),
        intent_style(theme, intent).add_modifier(Modifier::BOLD),
    ));
    line.push_span(Span::styled(
        format!(" · {location}"),
        Style::default().fg(theme.text_dim),
    ));
    line
}
