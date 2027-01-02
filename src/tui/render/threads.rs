use super::*;

fn summary(thread: &ReviewThread, theme: &Theme, width: usize, selected: bool) -> Line<'static> {
    let style = list_selection_style(theme, selected, true);
    let color = |s| if selected { style } else { s };
    let (status, status_style) = cards::status_label(theme, thread)
        .unwrap_or_else(|| ("replied".into(), Style::default().fg(theme.accent)));
    let (status, status_style) = match thread.host_badge() {
        Some(badge) => {
            let color = match thread.visibility {
                crate::model::ThreadVisibility::HostDraft => theme.accent,
                crate::model::ThreadVisibility::HostPosted => {
                    if thread.host_ref.as_ref().is_some_and(|r| r.deleted_on_host) {
                        theme.deleted_fg
                    } else {
                        theme.added_fg
                    }
                }
                crate::model::ThreadVisibility::Private => theme.text_dim,
            };
            (format!("{badge} · {status}"), Style::default().fg(color))
        }
        None => (status, status_style),
    };
    let location = thread.anchor.location();
    let id = format!(
        "{} {:<4}",
        if selected { "›" } else { " " },
        thread.id.as_str()
    );
    let kind = format!("{:<11}", thread.intent.label());
    let mut spans = vec![Span::styled(
        id.clone(),
        color(Style::default().fg(theme.text_dim)),
    )];
    let status_width = if width >= 54 { 11 } else { status.width() };
    let mut remaining = width.saturating_sub(id.width() + status_width + 2);
    if remaining >= 23 {
        spans.push(Span::styled(
            kind.clone(),
            color(Style::default().fg(theme.text_dim)),
        ));
        remaining -= kind.width();
    }
    let text = if remaining >= 36 {
        let column = (remaining / 2).min(26);
        let path = truncate_ellipsis(&location, column - 2);
        spans.push(Span::styled(
            format!("{path}{}", " ".repeat(column - path.width())),
            color(Style::default().fg(theme.text_dim)),
        ));
        remaining -= column;
        thread.body.lines().next().unwrap_or_default()
    } else {
        &location
    };
    let label = truncate_ellipsis(text, remaining);
    spans.push(Span::raw(format!(
        "{label}{}",
        " ".repeat(remaining + 1 - label.width())
    )));
    spans.push(Span::styled(
        format!("{status:>status_width$}"),
        color(status_style),
    ));
    Line::from(spans).style(style)
}

fn conversation(
    thread: &ReviewThread,
    agent: &str,
    t: &Theme,
    width: usize,
    spacious: bool,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut message = |icon: &str, author: &str, body: &str, color: Color| {
        if spacious && !lines.is_empty() {
            lines.push(Line::default());
        }
        let author = format!("{icon} {author}");
        let indent = if width >= 54 { agent.width().max(6) + 5 } else { author.width() + 2 };
        let available = width.saturating_sub(indent);
        for (i, text) in wrap_display_text(body, available, available)
            .into_iter()
            .enumerate()
        {
            let label = if i == 0 { author.as_str() } else { "" };
            let label = format!("{label}{}", " ".repeat(indent - label.width()));
            lines.push(Line::from(vec![
                Span::styled(
                    label,
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ),
                Span::styled(text, Style::default().fg(t.text)),
            ]));
        }
    };
    message(cards::YOU, "You", &thread.body, t.you_fg);
    if let Some(change) = &thread.suggestion {
        message("  ", "Change", change, t.added_fg);
    }
    for reply in &thread.replies {
        let (icon, who, color) = match reply.author {
            ReplyAuthor::Human => (cards::YOU, "You", t.you_fg),
            ReplyAuthor::Agent => (cards::AGENT, agent, t.accent),
        };
        message(icon, who, &reply.body, color);
    }
    lines
}

fn banner(app: &App) -> Option<String> {
    let count = app.pending_send_count();
    if count > 0 {
        let plural = if count == 1 { "" } else { "s" };
        Some(format!(" p  Send {count} draft{plural} "))
    } else {
        let n = app.pending_paste_submit.as_ref()?.thread_ids.len();
        let plural = if n == 1 { "" } else { "s" };
        Some(format!(" S  Submit {n} pasted comment{plural} "))
    }
}

fn actions(thread: &ReviewThread, width: usize) -> String {
    let mut keys = vec!["Enter jump"];
    if thread.status == ThreadStatus::Draft {
        keys.extend(["e edit", "D delete"]);
    }
    if thread.status != ThreadStatus::Resolved {
        keys.extend(["a resolve", "R reply"]);
    } else {
        keys.push("R reopen");
    }
    if thread.status.is_pending_send() {
        keys.extend(["G GH draft", "p send", "y copy"]);
    }
    let close = "Esc close";
    let mut room = width.saturating_sub(close.len());
    keys.retain(|key| {
        let fits = key.len() + 3 <= room;
        room -= if fits { key.len() + 3 } else { 0 };
        fits
    });
    keys.push(close);
    keys.join("   ")
}

pub(super) fn draw(frame: &mut Frame<'_>, area: Rect, app: &App, selected: usize, scroll: usize) {
    let t = &app.theme;
    let threads = &app.state.threads;
    let selected = selected.min(threads.len().saturating_sub(1));
    let popup = popup::Popup::new(area, 96);
    let capacity = popup.capacity();
    let roomy = area.height >= 18;
    let width = usize::from(capacity.width);
    let thread = threads.get(selected);
    let banner = banner(app);
    let details = thread.map_or_else(Vec::new, |tr| conversation(tr, &app.agent_name(), t, width, roomy));
    let banner_h = usize::from(banner.is_some());
    let available = usize::from(capacity.height) - banner_h;
    let list_h = threads.len().min((available / 2).clamp(1, 9));
    let gap = usize::from(roomy);
    let overhead = list_h + 1 + 3 * gap;
    let detail_h = details.len().min(available.saturating_sub(overhead));
    let title = format!("Threads ({})", threads.len());
    let Some(thread) = thread else {
        let inner = popup.draw(frame, app, &title, "Esc close", 2);
        frame.render_widget(
            Paragraph::new("No threads yet.\nc comment   Q question   x explain")
                .style(Style::default().fg(t.text_dim)),
            inner,
        );
        return;
    };
    let hint = actions(thread, width);
    let rows = banner_h + overhead + detail_h;
    let place = format!("{} of {}", selected + 1, threads.len());
    let inner = popup.note(place).draw(frame, app, &title, &hint, rows);

    let mut y = inner.y;
    if let Some(label) = banner {
        let row = Rect::new(inner.x, y, inner.width, 1);
        app.hit_map
            .borrow_mut()
            .push(row, ClickTarget::SendAllPending);
        frame.render_widget(Span::styled(label, button_style(t, t.you_fg)), row);
        y += 1;
    }
    let start = compute_scroll(selected, threads.len(), list_h);
    for (idx, tr) in threads.iter().enumerate().skip(start).take(list_h) {
        let row = Rect::new(inner.x, y, inner.width, 1);
        app.hit_map
            .borrow_mut()
            .push(row, ClickTarget::OverlayItem(idx));
        frame.render_widget(summary(tr, t, width, idx == selected), row);
        y += 1;
    }
    y += gap as u16;
    let max = details.len().saturating_sub(detail_h);
    let offset = scroll.min(max);
    let mut map = app.hit_map.borrow_mut();
    map.thread_page = detail_h;
    map.thread_max_scroll = max;
    let page = if max > 0 {
        format!(" PgUp/Dn {}/{} ", offset + 1, max + 1)
    } else {
        String::new()
    };
    let drift = thread
        .drift
        .map_or_else(String::new, |d| format!("  {}", d.label()));
    let vis = thread
        .host_badge()
        .map_or_else(String::new, |b| format!("  [{b}]"));
    let title = format!(
        " {}  {}  {}{}{}",
        thread.id,
        thread.intent.label(),
        thread.anchor.location(),
        vis,
        drift
    );
    let heading = truncate_ellipsis(title.trim_end(), width.saturating_sub(page.width() + 2));
    let divider = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(t.border_inactive))
        .title(Line::styled(
            format!("{heading} "),
            Style::default().fg(t.text_dim),
        ))
        .title(Line::styled(page, Style::default().fg(t.accent)).right_aligned());
    frame.render_widget(divider, Rect::new(inner.x, y, inner.width, 1));
    y += 1 + gap as u16;
    let visible = details
        .into_iter()
        .skip(offset)
        .take(detail_h)
        .collect::<Vec<_>>();
    frame.render_widget(
        Paragraph::new(visible),
        Rect::new(inner.x, y, inner.width, detail_h as u16),
    );
}
