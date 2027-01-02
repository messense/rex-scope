//! Shown in place of the code once everything is reviewed.

use super::*;

/// What is left open, in the words of the summary people copy.
fn open_items(app: &App) -> Vec<(String, &'static str)> {
    let count = |matches: fn(ThreadStatus) -> bool| {
        app.state.threads.iter().filter(|tr| matches(tr.status)).count()
    };
    let drafts = count(ThreadStatus::is_pending_send);
    let open = count(|s| s != ThreadStatus::Resolved) - drafts;
    let mut items = Vec::new();
    if drafts > 0 {
        items.push((format!("{} not sent", plural(drafts, "draft")), "p reviews and sends them"));
    }
    if open > 0 {
        items.push((format!("{} still open", plural(open, "thread")), "d lists them"));
    }
    items
}

fn reviewed(app: &App) -> String {
    let (_, total, _) = app.review_progress();
    let files = app
        .diffs
        .iter()
        .filter(|f| !f.muted && !app.transient_paths.contains(&f.path))
        .count();
    format!("{} in {}", plural(total, "change"), plural(files, "file"))
}

fn checks(app: &App) -> Option<String> {
    let checks = &app.state.brief.as_ref()?.checks_run;
    (!checks.is_empty()).then(|| checks.join(", "))
}

pub(crate) fn summary(app: &App) -> String {
    let mut out = format!("Reviewed {}.\n", reviewed(app));
    for tr in &app.state.threads {
        let body = tr.body.lines().next().unwrap_or_default();
        let status = tr.status.label().replace('_', " ");
        out.push_str(&format!("- {} ({status}) {}: {body}\n", tr.id, tr.anchor.location()));
    }
    if let Some(checks) = checks(app) {
        out.push_str(&format!("{} reported these checks: {checks}\n", app.agent_name()));
    }
    out
}

pub(super) fn draw(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let t = &app.theme;
    let dim = Style::default().fg(t.text_dim);
    let bold = Style::default().fg(t.text).add_modifier(Modifier::BOLD);
    let warn = Style::default().fg(t.changed_fg).add_modifier(Modifier::BOLD);
    let agent = app.agent_name();
    let mut lines = vec![
        Line::styled("That’s everything.", bold),
        Line::styled(reviewed(app), dim),
        Line::default(),
    ];

    let replies = app.state.threads.iter().flat_map(|tr| &tr.replies);
    let replied = replies.filter(|r| r.author == ReplyAuthor::Agent).count();
    let width = usize::from(area.width);
    let name_w = (agent.width().max(3) + 2).min(width.saturating_sub(11));
    let mut person = |icon: &str, name: &str, color, what: String| {
        let style = Style::default().fg(color);
        let name = truncate_ellipsis(name, name_w.saturating_sub(2));
        let padded = format!("{name}{}", " ".repeat(name_w.saturating_sub(name.width())));
        let mut rows = wrap_display_text(&what, width.saturating_sub(icon.width() + 1 + name_w), width).into_iter();
        lines.push(Line::from(vec![
            Span::styled(format!("{icon} "), style),
            Span::styled(padded, style.add_modifier(Modifier::BOLD)),
            Span::styled(rows.next().unwrap_or_default(), Style::default().fg(t.text)),
        ]));
        lines.extend(rows.map(|row| Line::styled(row, Style::default().fg(t.text))));
    };
    let asked = app.state.threads.len();
    let resolved = app.state.threads.iter().filter(|tr| tr.status == ThreadStatus::Resolved).count();
    person(cards::YOU, "You", t.you_fg, match (asked, resolved) {
        (0, _) => "had no comments".into(),
        (1, 1) => "left 1 comment, resolved".into(),
        (2, 2) => "left 2 comments, both resolved".into(),
        (n, r) if n == r => format!("left {n} comments, all resolved"),
        (n, r) => format!("left {}, {r} resolved", plural(n, "comment")),
    });
    if replied > 0 {
        let times = plural(replied, "time");
        person(cards::AGENT, &agent, t.accent, format!("replied {times} in {}", plural(app.state.round as usize, "round")));
    }
    lines.push(Line::default());

    let mut notes: Vec<(String, String)> =
        open_items(app).into_iter().map(|(what, how)| (what, how.into())).collect();
    if let Some(checks) = checks(app) {
        notes.push((
            format!("Not checked here: {checks}"),
            format!("{agent} reported it. Run it yourself to be sure."),
        ));
    }
    if let Some(brief) = app.state.brief.as_ref() {
        let cov = crate::brief_coverage::compute_brief_coverage(&app.diffs, brief);
        if !cov.uncovered.is_empty() {
            let names: Vec<&str> = cov
                .uncovered
                .iter()
                .take(3)
                .map(|f| f.path.as_str())
                .collect();
            let more = cov.uncovered.len().saturating_sub(3);
            let detail = if more > 0 {
                format!("{} (+{more} more)", names.join(", "))
            } else {
                names.join(", ")
            };
            notes.push((
                format!(
                    "Not in brief: {}",
                    plural(cov.uncovered.len(), "file")
                ),
                detail,
            ));
        }
    }
    let signals = crate::guardrails::scan_guardrails(&app.diffs);
    if !signals.is_empty() {
        let top: Vec<String> = signals
            .iter()
            .take(3)
            .map(|s| format!("{} ({})", s.kind.label(), s.file))
            .collect();
        let more = signals.len().saturating_sub(3);
        let detail = if more > 0 {
            format!("{} (+{more} more)", top.join(", "))
        } else {
            top.join(", ")
        };
        notes.push((
            format!("Review signals: {}", plural(signals.len(), "item")),
            detail,
        ));
    }
    let note_w = usize::from(area.width).saturating_sub(3).max(8);
    for (what, how) in notes {
        for (i, part) in wrap_display_text(&what, note_w, note_w).into_iter().enumerate() {
            let prefix = if i == 0 { "!  " } else { "   " };
            lines.push(Line::from(vec![Span::styled(prefix, warn), Span::styled(part, warn)]));
        }
        for part in wrap_display_text(&how, note_w, note_w) {
            lines.push(Line::styled(format!("   {part}"), dim));
        }
        lines.push(Line::default());
    }

    if let Some(proposal) = app.state.commit_proposal.as_ref()
        && !proposal.groups.is_empty()
    {
        let selected = app
            .finish_proposal_selected
            .min(proposal.groups.len().saturating_sub(1));
        lines.push(Line::from(vec![
            Span::styled("Proposed commits", bold),
            Span::styled("  j/k select · Space stage · C copy message", dim),
        ]));
        for (idx, group) in proposal.groups.iter().enumerate() {
            let active = idx == selected;
            let first = group.message.lines().next().unwrap_or_default();
            let hunks = plural(group.hunks.len(), "hunk");
            let prefix_w = group.id.width() + hunks.width() + 8;
            let msg = truncate_ellipsis(first, width.saturating_sub(prefix_w));
            let mark = if group.staged { "✓ " } else { "· " };
            let mark_style = if group.staged {
                Style::default().fg(t.added_fg)
            } else {
                dim
            };
            let line = Line::from(vec![
                Span::styled(mark, mark_style),
                Span::styled(
                    format!("{} ", group.id),
                    Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
                ),
                Span::styled(msg, Style::default().fg(t.text)),
                Span::styled(format!("  ({hunks})"), dim),
            ])
            .style(list_selection_style(t, active, true));
            lines.push(line);
        }
        lines.push(Line::default());
    }

    let body_h = area.height.saturating_sub(1);
    let body = Rect { height: body_h, ..area };
    let y = area.y + lines.len().min(usize::from(body_h)) as u16;
    frame.render_widget(Paragraph::new(lines), body);
    let row = Rect { y, height: 1, ..area }.intersection(area);
    let buttons = [
        (" Enter  Close review ", KeyCode::Enter, button_style(t, t.accent)),
        ("y copy summary", KeyCode::Char('y'), dim),
        ("Esc keep looking", KeyCode::Esc, dim),
    ];
    let mut x = row.x;
    for (label, key, style) in buttons {
        let rect = Rect::new(x, row.y, label.len() as u16, 1);
        if rect.right() > row.right() {
            break;
        }
        app.hit_map.borrow_mut().push(rect, ClickTarget::FinishAction(key));
        frame.render_widget(key_label(t, label, style), rect);
        x += label.len() as u16 + 3;
    }
}
