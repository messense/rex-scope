use super::super::{SUGGESTION_LABEL, input};
use super::*;
use crate::model::AnchorKind;

pub(super) struct InlineComposer {
    lines: Vec<Line<'static>>,
    /// Blank rows around the text, left out on short screens.
    roomy: bool,
    height: u16,
    cursor: Option<(u16, u16)>,
    pub(super) whole_file: bool,
}

/// Where text goes: below the speaker's name, like a saved comment.
fn text_area(area: Rect) -> Rect {
    let card = card_area(area);
    let (left, right) = if card.width >= 40 { (5, 2) } else { (2, 0) };
    Rect { x: card.x + left, width: card.width.saturating_sub(left + right), ..card }
}

fn card_area(area: Rect) -> Rect {
    let indent = if area.width >= 50 { gutter_width(line_num_width(0)) as u16 } else { 0 };
    Rect { x: area.x + indent, width: area.width - indent, ..area }
}

impl InlineComposer {
    pub(super) fn new(app: &App, comp: &ComposerState, area: Rect) -> Self {
        let theme = &app.theme;
        let width = usize::from(text_area(area).width);
        let max_height = (area.height / 2).max(3).min(area.height.saturating_sub(1));
        let mut fields = Vec::new();
        let mut cursor_row = 0;
        let mut cursor_col = 0;
        app.hit_map.borrow_mut().composer_width = width;
        let mut append = |field, label: &'static str, text: &TextInput, placeholder: &'static str| {
            let active = comp.active_field == field;
            let label_style = Style::default().fg(if active {
                theme.accent
            } else {
                theme.text_muted
            });
            let rows = text.rows(width, label.width());
            if active {
                let (row, column) = text.cursor_in(&rows, width, label.width());
                cursor_row = fields.len() + row;
                cursor_col = column;
            }
            for (i, row) in rows.into_iter().enumerate() {
                let mut line = Line::default();
                if i == 0 && !label.is_empty() {
                    line.push_span(Span::styled(label, label_style));
                }
                line.push_span(Span::raw(text[row].to_owned()));
                fields.push(line);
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
                SUGGESTION_LABEL,
                &comp.suggestion,
                "Replacement text…",
            );
        }
        let roomy = max_height >= 9;
        let max_height = if roomy { max_height - 2 } else { max_height };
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
            let mut heading = heading(comp, theme, usize::from(card_area(area).width));
            if max_scroll > 0 {
                heading.push_span(Span::styled(
                    format!("  {}/{}", scroll + 1, max_scroll + 1),
                    Style::default().fg(theme.text_dim),
                ));
            }
            lines.push(heading);
            if let ComposerMode::NewThread { anchor, .. } = &comp.mode {
                let editing_host_draft = comp
                    .editing
                    .as_ref()
                    .and_then(|id| app.state.threads.iter().find(|t| &t.id == id))
                    .is_some_and(ReviewThread::is_host_draft);
                let multi_line = anchor.kind == AnchorKind::Lines && anchor.end_line > anchor.start_line;
                if (editing_host_draft || multi_line)
                    && let crate::forge::PublishCheck::FileFallback { reason } =
                        crate::forge::validate_pr_anchor(anchor, &app.diffs)
                {
                    let note = truncate_ellipsis(
                        &format!("⚠ PR fallback: {reason}"),
                        width,
                    );
                    lines.push(Line::styled(note, Style::default().fg(theme.changed_fg)));
                }
            }
            if roomy {
                lines.push(Line::default());
            }
        }
        let cursor = (scroll..scroll + visible).contains(&cursor_row).then(|| {
            (
                cursor_col as u16,
                (lines.len() + cursor_row - scroll) as u16,
            )
        });
        lines.extend(fields.into_iter().skip(scroll).take(visible));
        // The button row, and a blank row below it.
        let height = lines.len() as u16 + if roomy { 2 } else { 1 };
        let whole_file = matches!(&comp.mode,
            ComposerMode::NewThread { anchor, .. } if anchor.kind == AnchorKind::File);
        Self {
            lines,
            roomy,
            height,
            cursor,
            whole_file,
        }
    }

    pub(super) fn height(&self) -> u16 {
        self.height
    }

    pub(super) fn draw(self, frame: &mut Frame<'_>, app: &App, area: Rect) {
        let t = &app.theme;
        let card = card_area(area);
        let text = text_area(area);
        frame.render_widget(Block::default().style(modal_block_style(t)), card);
        for y in card.rows() {
            frame.render_widget(Span::styled("▎", Style::default().fg(t.you_fg)), y);
        }
        for (i, (line, row)) in self.lines.into_iter().zip(card.rows()).enumerate() {
            // The first row names the speaker, in front of the text column.
            let x = if i == 0 && self.height > 2 { card.x + 2 } else { text.x };
            let width = text.right().saturating_sub(x);
            frame.render_widget(line, Rect { x, width, ..row });
        }
        if let Some((x, y)) = self.cursor {
            input::set_hardware_cursor(frame, text, text.x.saturating_add(x), text.y.saturating_add(y));
        }
        if card.height < 2 {
            return;
        }
        let below = if self.roomy { 2 } else { 1 };
        let row = Rect { y: card.bottom() - below, height: 1, ..text };
        let save = if text.width < 24 { " Save " } else { " Enter  Save draft " };
        let save_rect = Rect { width: save.len() as u16, ..row }.intersection(row);
        frame.render_widget(Span::styled(save, button_style(t, t.you_fg)), save_rect);
        app.hit_map.borrow_mut().push(save_rect, ClickTarget::ComposerAddDraft);
        if app.store.is_none() {
            return;
        }
        let rest = Rect {
            x: save_rect.right() + 3,
            width: row.width.saturating_sub(save_rect.width + 3),
            ..row
        };
        let labels = match app.preview_agent() {
            Some(_) => {
                [format!("Ctrl+Enter send to {} {}", cards::AGENT, app.agent_name()), "Ctrl+Enter send".into()]
            }
            None => ["Ctrl+Enter review and send".into(), "Ctrl+Enter send".into()],
        };
        if let Some(label) = labels.iter().find(|l| l.width() <= usize::from(rest.width)) {
            let rect = Rect { width: label.width() as u16, ..rest };
            frame.render_widget(key_label(t, label, Style::default().fg(t.text_dim)), rect);
            app.hit_map.borrow_mut().push(rect, ClickTarget::ComposerSendNow);
        }
    }
}

fn heading(comp: &ComposerState, t: &Theme, width: usize) -> Line<'static> {
    let you = Style::default().fg(t.you_fg);
    let dim = Style::default().fg(t.text_dim);
    let left = vec![
        Span::styled(format!("{} ", cards::YOU), you),
        Span::styled("You", you.add_modifier(Modifier::BOLD)),
        Span::raw("   "),
    ];
    let (anchor, intent) = match &comp.mode {
        ComposerMode::NewThread { anchor, intent, .. } => (anchor, *intent),
        ComposerMode::ReopenThread { thread_id } => {
            return spread(left, vec![(format!("reply to {thread_id}"), dim)], width.saturating_sub(4));
        }
    };
    let mut place = match anchor.kind {
        AnchorKind::File => "whole file".to_owned(),
        AnchorKind::Hunk => "hunk".to_owned(),
        AnchorKind::Lines if anchor.end_line > anchor.start_line => {
            format!("lines {}–{}", anchor.start_line, anchor.end_line)
        }
        AnchorKind::Lines => format!("line {}", anchor.start_line),
    };
    if let Some(id) = &comp.editing {
        place = format!("{id}  {place}");
    }
    let name = |intent: ThreadIntent| {
        let label = intent.label();
        format!("{}{}", label[..1].to_uppercase(), &label[1..])
    };
    let chosen = Span::styled(format!("● {}", name(intent)), you.add_modifier(Modifier::BOLD));
    let mut all = left.clone();
    for (i, other) in std::iter::successors(Some(ThreadIntent::Fix), |i| Some(i.cycle())).take(5).enumerate() {
        if i > 0 {
            all.push(Span::raw("   "));
        }
        all.push(if other == intent { chosen.clone() } else { Span::styled(name(other), dim) });
    }
    let room = width.saturating_sub(4);
    let used: usize = all.iter().map(Span::width).sum();
    if used + 2 + place.width() > room {
        all = left;
        all.push(chosen);
    }
    spread(all, vec![(place, dim)], room)
}
