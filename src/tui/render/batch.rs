use super::super::input;
use super::*;
use crossterm::event::KeyCode;

pub(super) fn draw(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    scroll: usize,
    edit: Option<&str>,
) {
    let t = &app.theme;
    let popup = Popup::picker(area, 96);
    let width = popup.capacity().width as usize;
    let selected = app.selected_drafts().count();
    let count = app.pending_send_count();
    let title = if edit.is_some() {
        format!("Overall note · {selected} selected")
    } else {
        format!("Review preview · {selected}/{count} selected")
    };
    let mut lines = Vec::new();
    let mut targets = Vec::new();
    let mut focus = 0;
    let muted = Style::default().fg(t.text_dim);
    let text = Style::default().fg(t.text);
    let accent = Style::default().fg(t.accent).add_modifier(Modifier::BOLD);
    let detail = |body: &str, style| {
        wrap_display_text(body, width - 4, width - 4)
            .into_iter()
            .map(move |s| Line::styled(format!("    {s}"), style))
    };
    let mut edit_cursor: Option<(usize, usize)> = None;
    if let Some(input_text) = edit {
        for part in input_text.split('\n') {
            let (rows, _) = wrap_spans(
                vec![Span::styled(part.to_owned(), text)],
                width.max(1),
                usize::MAX,
                0,
            );
            lines.extend(rows.into_iter().map(Line::from));
        }
        let mut cursor_col = lines.last().map_or(0, Line::width);
        if cursor_col >= width && width > 0 {
            lines.push(Line::default());
            cursor_col = 0;
        }
        let cursor_row = lines.len().saturating_sub(1);
        if input_text.is_empty()
            && let Some(last) = lines.last_mut()
        {
            last.push_span(Span::styled(
                "Write an overall note…",
                Style::default().fg(t.text_muted),
            ));
        }
        edit_cursor = Some((cursor_col, cursor_row));
    } else {
        let mut notes = std::collections::HashSet::new();
        for note in app
            .selected_drafts()
            .filter_map(|tr| tr.review_note.as_deref())
        {
            if notes.insert(note) {
                lines.push(Line::styled("Overall note", accent));
                lines.extend(detail(note, text));
            }
        }
        for tr in app
            .state
            .threads
            .iter()
            .filter(|tr| tr.status.is_pending_send())
        {
            let included = app.batch.includes(&tr.id);
            let active = app.batch.focus.as_ref() == Some(&tr.id);
            let expanded = app.batch.expanded.contains(&tr.id);
            if !lines.is_empty() && area.height >= 16 {
                lines.push(Line::default());
            }
            let start = lines.len();
            if active {
                focus = start;
            }
            let marker = if included { "✓" } else { "·" };
            let arrow = if active { "›" } else { " " };
            let location = tr.anchor.location();
            let heading = format!(
                "{arrow} {marker} {}  {}  ·  {location}",
                tr.id,
                tr.intent.label()
            );
            let style = if active {
                list_selection_style(t, true, true)
            } else if included {
                accent
            } else {
                muted
            };
            lines.push(Line::styled(truncate_ellipsis(&heading, width), style));
            let body_style = if included { text } else { muted };
            if expanded {
                if heading.width() > width {
                    lines.extend(detail(&location, muted));
                }
                if let Some(symbol) = &tr.anchor.symbol_path {
                    lines.extend(detail(symbol, muted));
                }
                lines.extend(detail(&tr.body, body_style));
                if let Some(change) = &tr.suggestion {
                    lines.extend(detail(change, Style::default().fg(t.added_fg)));
                }
                for reply in &tr.replies {
                    let author = if reply.author == ReplyAuthor::Human {
                        "You"
                    } else {
                        "Agent"
                    };
                    lines.extend(detail(&format!("{author} · {}", reply.body), body_style));
                }
                if !tr.anchor.snippet.is_empty() {
                    lines.extend(detail(&tr.anchor.snippet, muted));
                }
            } else {
                let body = if tr.status == ThreadStatus::Reopened {
                    tr.replies
                        .last()
                        .map_or(tr.body.as_str(), |r| r.body.as_str())
                } else {
                    &tr.body
                };
                let summary = body.lines().next().unwrap_or_default();
                lines.push(Line::styled(
                    format!("    {}", truncate_ellipsis(summary, width - 4)),
                    body_style,
                ));
            }
            targets.push((start..lines.len(), &tr.id));
        }
    }
    let linked = app.preview_agent();
    let controls_width =
        45 + usize::from(app.rex.is_some()) * 10 + usize::from(linked.is_some()) * 20;
    let footer_height = if edit.is_none() && width < controls_width {
        2
    } else {
        1
    };
    let gap = u16::from(area.height >= 16);
    let header = if edit.is_some() { 0 } else { 1 + gap };
    if edit.is_some() {
        let min_rows = 4.min(usize::from(
            popup
                .capacity()
                .height
                .saturating_sub(header + footer_height + gap),
        ));
        lines.resize_with(lines.len().max(min_rows), Line::default);
    }
    let hint = if edit.is_some() {
        "Shift+Enter newline"
    } else if width < 58 {
        "j/k move · Enter details · A all"
    } else {
        "j/k move · Enter details · A all · D delete · PgUp/Dn scroll"
    };
    let inner = popup.draw(
        frame,
        app,
        &title,
        hint,
        lines.len() + (header + footer_height + gap) as usize,
    );
    let [to, body, _, footer] = Layout::vertical([
        Constraint::Length(header),
        Constraint::Min(1),
        Constraint::Length(gap),
        Constraint::Length(footer_height),
    ])
    .areas(inner);
    if edit.is_none() {
        let recipient = match &linked {
            Some(label) => format!("To  {label}"),
            None if app.rex.is_some() => "No agent selected · @ choose".into(),
            None => "Local drafts · y copies only".into(),
        };
        let line = if let Some(offer) = &app.batch.offer {
            format!(
                "Busy · Q queue {} → #{}",
                if offer.submit { "submit" } else { "paste" },
                crate::rex::short_block_id(&offer.block)
            )
        } else {
            recipient
        };
        frame.render_widget(
            Line::styled(
                truncate_ellipsis(&line, width),
                if app.batch.offer.is_some() {
                    Style::default().fg(t.changed_fg)
                } else {
                    muted
                },
            ),
            to,
        );
    }
    let max = lines.len().saturating_sub(body.height as usize);
    let start = if let Some((_, cursor_row)) = edit_cursor {
        (cursor_row + 1)
            .saturating_sub(body.height as usize)
            .min(max)
    } else if scroll == usize::MAX {
        focus
            .saturating_sub((body.height as usize).saturating_sub(2) / 2)
            .min(max)
    } else {
        scroll.min(max)
    };
    let mut map = app.hit_map.borrow_mut();
    map.preview_max_scroll = max;
    map.preview_start = start;
    for (range, id) in targets {
        let lo = range.start.max(start);
        let hi = range.end.min(start + body.height as usize);
        if hi > lo {
            map.push(
                Rect::new(
                    body.x,
                    body.y + (lo - start) as u16,
                    body.width,
                    (hi - lo) as u16,
                ),
                ClickTarget::PreviewItem(id.clone()),
            );
        }
    }
    drop(map);
    for (row, line) in lines
        .into_iter()
        .skip(start)
        .take(body.height as usize)
        .enumerate()
    {
        frame.render_widget(line, Rect::new(body.x, body.y + row as u16, body.width, 1));
    }
    if let Some((cursor_col, cursor_row)) = edit_cursor
        && (start..start + body.height as usize).contains(&cursor_row)
    {
        input::set_hardware_cursor(
            frame,
            body,
            body.x.saturating_add(cursor_col as u16),
            body.y.saturating_add((cursor_row - start) as u16),
        );
    }
    let mut spans = Vec::new();
    let mut row = Rect::new(footer.x, footer.y, footer.width, 1);
    let mut x = row.x;
    let mut button = |code, label: &str, style| {
        if x + label.width() as u16 > footer.right() {
            if row.bottom() == footer.bottom() {
                return;
            }
            frame.render_widget(Paragraph::new(Line::from(std::mem::take(&mut spans))), row);
            row.y += 1;
            x = row.x;
        }
        push_header_span(
            &mut spans,
            &mut x,
            row,
            label.to_owned(),
            style,
            app,
            Some(ClickTarget::PreviewAction(code)),
        );
        push_header_span(&mut spans, &mut x, row, " ".into(), muted, app, None);
    };
    if edit.is_some() {
        button(KeyCode::Enter, " Enter Save ", chip_primary_style(t));
        button(KeyCode::Esc, " Esc Cancel ", chip_accent_style(t));
    } else {
        let action = chip_accent_style(t);
        let compact = width < 44;
        button(
            KeyCode::Char(' '),
            if compact {
                " Space ± "
            } else {
                " Space toggle "
            },
            action,
        );
        if selected > 0 {
            button(KeyCode::Char('e'), " e Note ", action);
            button(KeyCode::Char('y'), " y Copy ", action);
        } else {
            button(KeyCode::Char('A'), " A All ", action);
        }
        if selected > 0 && linked.is_some() {
            button(KeyCode::Char('s'), " s Paste ", action);
            button(KeyCode::Char('S'), " S Submit ", chip_primary_style(t));
        }
        if app.rex.is_some() {
            button(KeyCode::Char('@'), " @ Agent ", action);
        }
        button(KeyCode::Esc, " Esc Close ", muted);
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), row);
}
