use super::*;

fn summary(thread: &ReviewThread, theme: &Theme, width: usize, selected: bool) -> Line<'static> {
    let style = list_selection_style(theme, selected, true);
    let color = |s| if selected { style } else { s };
    let status = thread.status.label().replace('_', " ");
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
            color(intent_style(theme, thread.intent)),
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
        color(thread_status_style(theme, thread.status)),
    ));
    Line::from(spans).style(style)
}

fn conversation(
    thread: &ReviewThread,
    t: &Theme,
    width: usize,
    spacious: bool,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut message = |author: &str, body: &str, color: Color| {
        if spacious && !lines.is_empty() {
            lines.push(Line::default());
        }
        let indent = if width >= 54 { 12 } else { author.width() + 2 };
        let available = width.saturating_sub(indent);
        for (i, text) in wrap_display_text(body, available, available)
            .into_iter()
            .enumerate()
        {
            let label = if i == 0 { author } else { "" };
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{label:<indent$}"),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ),
                Span::styled(text, Style::default().fg(t.text)),
            ]));
        }
    };
    message("You", &thread.body, t.text_dim);
    if let Some(change) = &thread.suggestion {
        message("Suggestion", change, t.added_fg);
    }
    for reply in &thread.replies {
        let (who, color) = match reply.author {
            ReplyAuthor::Human => ("You", t.text_dim),
            ReplyAuthor::Agent => ("Agent", t.accent),
        };
        message(&format!("{who} R{}", reply.round), &reply.body, color);
    }
    lines
}

fn banner(app: &App) -> Option<String> {
    let count = app.pending_send_count();
    if count > 0 {
        let plural = if count == 1 { "" } else { "s" };
        Some(format!(" [Preview {count} draft{plural} (p)] "))
    } else {
        let n = app.pending_paste_submit.as_ref()?.thread_ids.len();
        let plural = if n == 1 { "" } else { "s" };
        Some(format!(" [Submit {n} Pasted Comment{plural} Now (S)] "))
    }
}

fn actions(t: &Theme, thread: &ReviewThread, width: usize) -> Line<'static> {
    let mut spans = Vec::new();
    let mut room = width.saturating_sub(2 + " Esc close ".len());
    let mut action = |key: &'static str, label: &'static str| {
        let size = key.len() + label.len() + 3;
        if size <= room {
            spans.push(Span::styled(
                format!(" {key} "),
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                format!("{label} "),
                Style::default().fg(t.text_dim),
            ));
            room -= size;
        }
    };
    action("Enter", "jump");
    if thread.status == ThreadStatus::Draft {
        action("e", "edit");
        action("D", "delete");
    }
    if thread.status != ThreadStatus::Resolved {
        action("a", "resolve");
    }
    action("R", "reopen");
    if thread.status.is_pending_send() {
        action("p", "preview");
        action("y", "copy");
    }
    spans.push(Span::styled(
        " Esc ",
        Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled("close ", Style::default().fg(t.text_dim)));
    Line::from(spans)
}

pub(super) fn draw(frame: &mut Frame<'_>, area: Rect, app: &App, selected: usize, scroll: usize) {
    let t = &app.theme;
    let threads = &app.state.threads;
    let selected = selected.min(threads.len().saturating_sub(1));
    let mut modal = centered_rect(area, 90, area.height.saturating_sub(2).min(30));
    if modal.width > 96 {
        modal.x += (modal.width - 96) / 2;
        modal.width = 96;
    }
    let roomy = area.height >= 20;
    let pad = u16::from(roomy);
    let side = if modal.width >= 64 { 2 } else { 1 };
    let block = Block::bordered()
        .title(Line::styled(
            format!(" Threads ({}) ", threads.len()),
            Style::default().fg(t.text).add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(t.border_active))
        .padding(Padding::new(side, side, pad, pad))
        .style(modal_block_style(t));
    let capacity = block.inner(modal);
    let width = usize::from(capacity.width);
    let thread = threads.get(selected);
    let banner = banner(app);
    let details = thread.map_or_else(Vec::new, |tr| conversation(tr, t, width, roomy));
    let banner_h = usize::from(banner.is_some());
    let available = usize::from(capacity.height) - banner_h;
    let list_h = threads.len().min((available / 2).clamp(1, 9));
    let gap = usize::from(roomy);
    let overhead = list_h + 1 + 2 * gap;
    let detail_h = details.len().min(available.saturating_sub(overhead));
    let content_h = if thread.is_some() {
        banner_h + overhead + detail_h
    } else {
        2
    };
    modal.height = content_h as u16 + 2 + pad * 2;
    modal.y = area.y + (area.height - modal.height) / 2;
    let inner = block.inner(modal);
    app.hit_map.borrow_mut().overlay_modal_area = Some(modal);
    popup::backdrop(frame, area, modal);
    let Some(thread) = thread else {
        frame.render_widget(block.title_bottom(" Esc close "), modal);
        frame.render_widget(
            Paragraph::new("No threads yet.\nc comment   Q question   x explain")
                .style(Style::default().fg(t.text_dim)),
            inner,
        );
        return;
    };

    let hint = if threads.len() > list_h {
        format!(" j/k  {} of {} ", selected + 1, threads.len())
    } else {
        " j/k select ".to_owned()
    };
    frame.render_widget(
        block
            .title(Line::styled(hint, Style::default().fg(t.text_dim)).right_aligned())
            .title_bottom(actions(t, thread, modal.width as usize)),
        modal,
    );

    let mut y = inner.y;
    if let Some(label) = banner {
        let row = Rect::new(inner.x, y, inner.width, 1);
        app.hit_map
            .borrow_mut()
            .push(row, ClickTarget::SendAllPending);
        frame.render_widget(Span::styled(label, chip_thread_style(t)), row);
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
        .map_or_else(String::new, |d| format!(" · {}", d.label()));
    let title = format!(
        " {} Details · {} · {}{}",
        thread.id,
        thread.intent.label(),
        thread.anchor.location(),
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
