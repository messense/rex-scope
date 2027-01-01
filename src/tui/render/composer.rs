use super::*;
use crate::model::AnchorKind;

pub(super) struct InlineComposer {
    lines: Vec<Line<'static>>,
    height: u16,
    pub(super) whole_file: bool,
}

impl InlineComposer {
    pub(super) fn new(app: &App, comp: &ComposerState, area: Rect) -> Self {
        let theme = &app.theme;
        let width = usize::from(area.width.saturating_sub(3));
        let max_height = (area.height / 2).max(3).min(area.height.saturating_sub(1));
        let mut fields = Vec::new();
        let mut cursor = 0;
        let mut append = |field, label: &'static str, text: &str, placeholder: &'static str| {
            let active = comp.active_field == field;
            let label_style = Style::default().fg(if active {
                theme.accent
            } else {
                theme.text_muted
            });
            let first = width.saturating_sub(label.width());
            let mut value = text.to_owned();
            if active {
                value.push('▏');
            }
            for (i, part) in wrap_display_text(&value, first, width)
                .into_iter()
                .enumerate()
            {
                let mut line = Line::default();
                if i == 0 {
                    line.push_span(Span::styled(label, label_style));
                }
                line.push_span(part);
                if text.is_empty() {
                    line.push_span(Span::styled(
                        placeholder,
                        Style::default().fg(theme.text_muted),
                    ));
                }
                fields.push(line);
            }
            if active {
                cursor = fields.len().saturating_sub(1);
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
        let visible = usize::from(max_height.saturating_sub(2).max(1)).min(fields.len());
        let max_scroll = fields.len() - visible;
        app.hit_map.borrow_mut().composer_max_scroll = max_scroll;
        let scroll = comp
            .scroll
            .unwrap_or_else(|| (cursor + 1).saturating_sub(visible))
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
        lines.extend(fields.into_iter().skip(scroll).take(visible));
        let height = max_height.min(lines.len() as u16 + 1);
        let whole_file = matches!(&comp.mode,
            ComposerMode::NewThread { anchor, .. } if anchor.kind == AnchorKind::File);
        Self {
            lines,
            height,
            whole_file,
        }
    }

    pub(super) fn height(&self) -> u16 {
        self.height
    }

    pub(super) fn draw(mut self, frame: &mut Frame<'_>, app: &App, area: Rect) {
        let t = &app.theme;
        let block = Block::default()
            .borders(Borders::LEFT)
            .border_style(Style::default().fg(t.thread_fg))
            .padding(Padding::horizontal(1))
            .style(modal_block_style(t));
        let inner = block.inner(area);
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
                let send = if cfg!(target_os = "macos") && footer.right().saturating_sub(x) >= 21 {
                    " Cmd/Ctrl+Enter Send "
                } else if footer.right().saturating_sub(x) >= 17 {
                    " Ctrl+Enter Send "
                } else {
                    " Send "
                };
                push_header_span(
                    &mut buttons,
                    &mut x,
                    footer,
                    send.into(),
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
