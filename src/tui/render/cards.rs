//! Comment threads between code rows: one card per thread, one bar color per speaker.

use super::*;

/// What one row of a thread shows.
pub(super) enum Part<'a> {
    Opening,
    Body(&'a str),
    Suggestion(&'a str),
    Reply(ReplyAuthor, u64, &'a str),
}

pub(super) trait ThreadRow {
    fn part(&self) -> Option<(&str, Part<'_>)>;
}

impl ThreadRow for DiffRow {
    fn part(&self) -> Option<(&str, Part<'_>)> {
        Some(match self {
            Self::ThreadHeader { thread_id } => (thread_id, Part::Opening),
            Self::ThreadBody { thread_id, text } => (thread_id, Part::Body(text)),
            Self::ThreadSuggestion { thread_id, text } => (thread_id, Part::Suggestion(text)),
            Self::ThreadReply { thread_id, author, created_at, text } => {
                (thread_id, Part::Reply(*author, *created_at, text))
            }
            _ => return None,
        })
    }
}

impl ThreadRow for SymbolTreeRow {
    fn part(&self) -> Option<(&str, Part<'_>)> {
        Some(match self {
            Self::ThreadHeader { thread_id, .. } => (thread_id, Part::Opening),
            Self::ThreadBody { thread_id, text, .. } => (thread_id, Part::Body(text)),
            Self::ThreadSuggestion { thread_id, text, .. } => (thread_id, Part::Suggestion(text)),
            Self::ThreadReply { thread_id, author, created_at, text, .. } => {
                (thread_id, Part::Reply(*author, *created_at, text))
            }
            _ => return None,
        })
    }
}

impl ThreadRow for SplitRow {
    fn part(&self) -> Option<(&str, Part<'_>)> {
        match self {
            Self::Full(row) => row.part(),
            Self::Pair { .. } => None,
        }
    }
}

pub(super) const YOU: &str = "🧑";
pub(super) const AGENT: &str = "🤖";

/// Text starts after the bar, a space, the speaker icon and a space.
const TEXT_COLUMN: usize = 5;
const RIGHT_PAD: usize = 2;

/// One surface with a colored bar on its left edge, drawn at the column where code starts.
pub(super) struct Card {
    pub indent: usize,
    pub width: usize,
    pub style: Style,
}

impl Card {
    pub fn new(t: &Theme, indent: usize, total: usize) -> Self {
        Self {
            indent,
            width: total.saturating_sub(indent),
            style: modal_block_style(t),
        }
    }

    pub fn text_width(&self) -> usize {
        self.width.saturating_sub(TEXT_COLUMN + RIGHT_PAD).max(8)
    }

    pub fn row(
        &self,
        bar: Color,
        left: Vec<Span<'static>>,
        right: Vec<(String, Style)>,
    ) -> Line<'static> {
        let content = spread(left, right, self.width.saturating_sub(2 + RIGHT_PAD));
        let mut spans = vec![
            Span::raw(" ".repeat(self.indent)),
            Span::styled("▎ ", self.style.fg(bar)),
        ];
        let paint = |s: Span<'static>| Span::styled(s.content, self.style.patch(s.style));
        spans.extend(content.spans.into_iter().map(paint));
        spans.push(Span::styled(" ".repeat(RIGHT_PAD), self.style));
        Line::from(spans)
    }

    pub fn speaker(
        &self,
        icon: &str,
        name: &str,
        color: Color,
        right: Vec<(String, Style)>,
    ) -> Line<'static> {
        let style = Style::default().fg(color);
        let left = vec![
            Span::styled(format!("{icon} "), style),
            Span::styled(name.to_owned(), style.add_modifier(Modifier::BOLD)),
        ];
        self.row(color, left, right)
    }

    pub fn text(&self, bar: Color, body: &str, style: Style) -> Vec<Line<'static>> {
        let width = self.text_width();
        wrap_display_text(body, width, width)
            .into_iter()
            .map(|s| self.row(bar, vec![Span::raw("   "), Span::styled(s, style)], Vec::new()))
            .collect()
    }
}

pub(super) fn ago(created_at: u64) -> String {
    match crate::tui::unix_now().saturating_sub(created_at) {
        0..60 => "just now".into(),
        s @ 60..3_600 => format!("{}m ago", s / 60),
        s @ 3_600..86_400 => format!("{}h ago", s / 3_600),
        s => format!("{}d ago", s / 86_400),
    }
}

/// The agent says the request is done, but its lines are the same as when it was sent.
fn unchanged_fix(tr: &ReviewThread) -> bool {
    tr.status == ThreadStatus::Addressed
        && !tr.intent.is_read_only()
        && tr.drift == Some(crate::model::LineDrift::NoChange)
        && tr.replies.last().is_some_and(|r| r.author == ReplyAuthor::Agent)
}

pub(super) fn status_label(t: &Theme, tr: &ReviewThread) -> Option<(String, Style)> {
    let (label, color) = match tr.status {
        ThreadStatus::Draft | ThreadStatus::Reopened => ("draft", t.you_fg),
        ThreadStatus::Queued => ("queued", t.text_dim),
        ThreadStatus::Sent => ("sent", t.text_dim),
        ThreadStatus::InProgress => ("working", t.accent),
        ThreadStatus::NeedsHuman => ("needs you", t.changed_fg),
        ThreadStatus::Resolved => ("resolved", t.added_fg),
        // The reply below says it.
        ThreadStatus::Addressed | ThreadStatus::Explained => return None,
    };
    Some((label.into(), Style::default().fg(color)))
}

fn opening(app: &App, card: &Card, tr: &ReviewThread) -> Line<'static> {
    let t = &app.theme;
    let dim = Style::default().fg(t.text_dim);
    let mut right = Vec::new();
    if let Some(drift) = tr.drift
        && drift != crate::model::LineDrift::NoChange
    {
        right.push((drift.label().to_owned(), dim));
    }
    match tr.anchor.kind {
        crate::model::AnchorKind::File => right.push(("whole file".into(), dim)),
        crate::model::AnchorKind::Hunk => right.push(("hunk".into(), dim)),
        crate::model::AnchorKind::Lines if tr.anchor.end_line > tr.anchor.start_line => {
            right.push((format!("lines {}–{}", tr.anchor.start_line, tr.anchor.end_line), dim));
        }
        crate::model::AnchorKind::Lines => {}
    }
    right.extend(status_label(t, tr));
    right.push((tr.intent.label().to_owned(), dim));
    right.push((tr.id.to_string(), dim));
    if app.inline_threads.folded(tr) {
        let body = tr.body.lines().next().unwrap_or_default();
        let room = card.text_width().saturating_sub(24);
        let left = vec![
            Span::styled("✓  ", Style::default().fg(t.added_fg)),
            Span::styled(truncate_ellipsis(body, room), dim),
        ];
        return card.row(t.border_inactive, left, right);
    }
    card.speaker(YOU, "You", t.you_fg, right)
}

/// The label that dismisses an explanation, at the right end of the card's last row.
pub(super) const DISMISS: &str = "a dismiss";

pub(super) fn can_dismiss(tr: &ReviewThread) -> bool {
    tr.intent == ThreadIntent::Explain && tr.status == ThreadStatus::Explained
}

/// The screen rows of `rows[idx]`, or `None` when it is not part of a thread. Row heights and
/// drawing both use this, so they cannot disagree.
pub(super) fn lines(
    app: &App,
    rows: &[impl ThreadRow],
    idx: usize,
    indent: usize,
    total_w: usize,
    selection: Option<Style>,
) -> Option<Vec<Line<'static>>> {
    let (id, part) = rows[idx].part()?;
    let t = &app.theme;
    let mut card = Card::new(t, if total_w < 40 { 2 } else { indent }, total_w);
    if let Some(style) = selection {
        card.style = style;
    }
    let thread = app.state.threads.iter().find(|tr| tr.id.as_str() == id);
    let text = Style::default().fg(t.text);
    let mut out = match part {
        Part::Opening => match thread {
            Some(tr) => vec![opening(app, &card, tr)],
            None => vec![card.speaker(YOU, "You", t.you_fg, vec![(id.to_owned(), text)])],
        },
        Part::Body(body) if body.starts_with("Thinking…") => {
            let style = Style::default().fg(t.accent).add_modifier(Modifier::ITALIC);
            card.text(t.accent, &format!("◌ {body}"), style)
        }
        Part::Body(body) => card.text(t.you_fg, body, text),
        Part::Suggestion(body) => {
            card.text(t.you_fg, &format!("+ {body}"), Style::default().fg(t.added_fg))
        }
        Part::Reply(author, created_at, body) => {
            let (icon, name, color) = match author {
                ReplyAuthor::Agent => (AGENT, app.agent_name(), t.accent),
                ReplyAuthor::Human => (YOU, "You".to_owned(), t.you_fg),
            };
            let when = (ago(created_at), Style::default().fg(t.text_dim));
            let mut lines = vec![card.speaker(icon, &name, color, vec![when])];
            lines.extend(card.text(color, body, text));
            lines
        }
    };
    let last = rows.get(idx + 1).and_then(ThreadRow::part).is_none_or(|(next, _)| next != id);
    if last {
        if let Some(tr) = thread.filter(|tr| !app.inline_threads.folded(tr)) {
            let warn = Style::default().fg(t.changed_fg).add_modifier(Modifier::BOLD);
            if unchanged_fix(tr) {
                let left = vec![Span::styled("!  Says fixed, but nothing changed here", warn)];
                out.push(card.row(t.changed_fg, left, Vec::new()));
            } else if can_dismiss(tr) {
                let dim = Style::default().fg(t.text_dim);
                out.push(card.row(t.accent, Vec::new(), vec![(DISMISS.into(), dim)]));
            }
        }
        out.push(Line::default());
    }
    Some(out)
}
