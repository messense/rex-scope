use super::super::input;
use super::*;

pub(super) fn draw(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    scroll: usize,
    edit: Option<&TextInput>,
) {
    let t = &app.theme;
    let popup = Popup::picker(area, if edit.is_some() { 80 } else { 96 });
    let width = popup.capacity().width as usize;
    let selected = app.selected_drafts().count();
    let host_selected = app.selected_host_drafts().count();
    let count = app.pending_send_count();
    let linked = app.preview_agent().is_some();
    let title = if edit.is_some() {
        "Note for the whole batch".to_owned()
    } else if linked {
        format!("Send to {}", app.agent_name())
    } else {
        "Send your drafts".to_owned()
    };
    let mut lines = Vec::new();
    let mut targets = Vec::new();
    let mut focus = 0;
    let dim = Style::default().fg(t.text_dim);
    let text = Style::default().fg(t.text);
    let you = Style::default().fg(t.you_fg).add_modifier(Modifier::BOLD);
    let detail = |body: &str, style| {
        let wrap_w = width.saturating_sub(6).max(1);
        wrap_display_text(body, wrap_w, wrap_w)
            .into_iter()
            .map(move |s| Line::styled(format!("   {s}"), style))
    };
    let mut edit_cursor: Option<(usize, usize)> = None;
    if let Some(input_text) = edit {
        app.hit_map.borrow_mut().composer_width = width;
        let rows = input_text.rows(width, 0);
        let (cursor_row, cursor_col) = input_text.cursor_in(&rows, width, 0);
        lines.extend(rows.into_iter().map(|r| Line::styled(input_text[r].to_owned(), text)));
        if input_text.is_empty()
            && let Some(last) = lines.last_mut()
        {
            last.push_span(Span::styled("What should the agent know about all of them?", dim));
        }
        edit_cursor = Some((cursor_col, cursor_row));
    } else {
        for tr in app.state.threads.iter().filter(|tr| tr.status.is_pending_send()) {
            let included = app.batch.includes(&tr.id);
            let active = app.batch.focus.as_ref() == Some(&tr.id);
            let start = lines.len();
            if active {
                focus = start;
            }
            let body = if tr.status == ThreadStatus::Reopened {
                tr.replies.last().map_or(tr.body.as_str(), |r| r.body.as_str())
            } else {
                &tr.body
            };
            let mut left = vec![
                Span::styled(if included { "✓  " } else { "·  " }, if included {
                    Style::default().fg(t.added_fg)
                } else {
                    dim
                }),
                Span::styled(format!("{:<12}", tr.intent.label()), if included { you } else { dim }),
            ];
            let name = tr.anchor.file.rsplit('/').next().unwrap_or_default();
            let place = match tr.anchor.kind {
                crate::model::AnchorKind::File => name.to_owned(),
                _ => format!("{name}:{}", tr.anchor.start_line),
            };
            let badge = tr.host_badge();
            let badge_w = badge.map_or(0, |b| b.width() + 2);
            let place_w = if width >= 64 && place.width() + badge_w + 2 + 15 + 12 <= width {
                place.width() + 2
            } else {
                0
            };
            let first = body.lines().next().unwrap_or_default();
            left.push(Span::styled(
                truncate_ellipsis(first, width.saturating_sub(15 + place_w + badge_w)),
                if included { text } else { dim },
            ));
            let mut right = Vec::new();
            if let Some(badge) = badge {
                let badge_color = match tr.visibility {
                    crate::model::ThreadVisibility::HostDraft => t.accent,
                    crate::model::ThreadVisibility::HostPosted => {
                        if tr.host_ref.as_ref().is_some_and(|r| r.deleted_on_host) {
                            t.deleted_fg
                        } else {
                            t.added_fg
                        }
                    }
                    crate::model::ThreadVisibility::Private => t.text_dim,
                };
                right.push((badge.to_owned(), Style::default().fg(badge_color)));
            }
            if place_w > 0 {
                right.push((place, dim));
            }
            lines.push(spread(left, right, width).style(list_selection_style(t, active, true)));
            if tr.is_host_draft()
                && let crate::forge::PublishCheck::FileFallback { reason } =
                    crate::forge::validate_pr_anchor(&tr.anchor, &app.diffs)
            {
                lines.extend(detail(
                    &format!("⚠ GH fallback: {reason}"),
                    Style::default().fg(t.changed_fg),
                ));
            }
            if app.batch.expanded.contains(&tr.id) {
                lines.extend(detail(&format!("{}  {}", tr.id, tr.anchor.location()), dim));
                lines.extend(detail(&tr.body, text));
                if let Some(change) = &tr.suggestion {
                    lines.extend(detail(&format!("+ {change}"), Style::default().fg(t.added_fg)));
                }
                for reply in &tr.replies {
                    let author = match reply.author {
                        ReplyAuthor::Human => "You".to_owned(),
                        ReplyAuthor::Agent => app.agent_name(),
                    };
                    lines.extend(detail(&format!("{author}: {}", reply.body), text));
                }
                if !tr.anchor.snippet.is_empty() {
                    lines.extend(detail(&tr.anchor.snippet, dim));
                }
                lines.push(Line::default());
            }
            targets.push((start..lines.len(), &tr.id));
        }
        lines.push(Line::default());
        let mut notes: Vec<&str> =
            app.selected_drafts().filter_map(|tr| tr.review_note.as_deref()).collect();
        notes.dedup();
        for note in &notes {
            lines.extend(detail(note, text));
        }
        if notes.is_empty() {
            lines.push(Line::styled("   e adds a note for the batch", dim));
        }
        if let Some(verdict) = app.batch.verdict {
            let color = match verdict {
                crate::model::ReviewVerdict::Approve => t.added_fg,
                crate::model::ReviewVerdict::ApproveWithNotes => t.accent,
                crate::model::ReviewVerdict::RequestChanges => t.changed_fg,
            };
            lines.push(Line::from(vec![
                Span::styled("   Verdict: ", dim),
                Span::styled(verdict.label(), Style::default().fg(color).add_modifier(Modifier::BOLD)),
                Span::styled("  (v cycles)", dim),
            ]));
        }
    }

    let gap = u16::from(area.height >= 16);
    let header = if edit.is_some() { 0 } else { 1 + gap };
    let buttons: Vec<(KeyCode, String)> = if edit.is_some() {
        vec![(KeyCode::Enter, " Enter  Save note ".into()), (KeyCode::Esc, "Esc cancel".into())]
    } else if app.batch.publish_confirm {
        vec![
            (KeyCode::Enter, format!(" Enter  Post {host_selected} to PR ")),
            (KeyCode::Esc, "Esc cancel".into()),
        ]
    } else {
        let mut buttons = Vec::new();
        if app.batch.offer.is_some() {
            buttons.push((KeyCode::Char('Q'), " Q  Send when idle ".into()));
        } else if selected == 0 {
            buttons.push((KeyCode::Char('A'), " A  Include all ".into()));
        } else if linked {
            buttons.push((KeyCode::Enter, format!(" Enter  Send {selected} ")));
        } else if app.rex.is_some() {
            buttons.push((KeyCode::Enter, " Enter  Choose agent ".into()));
        } else {
            buttons.push((KeyCode::Enter, format!(" Enter  Copy {selected} ")));
        }
        buttons.push((KeyCode::Char(' '), "Space include".into()));
        if selected > 0 {
            buttons.push((KeyCode::Char('e'), "e note".into()));
            buttons.push((KeyCode::Char('y'), "y copy".into()));
        }
        if app.rex.is_some() {
            buttons.push((KeyCode::Char('@'), "@ agent".into()));
        }
        if linked && selected > 0 {
            buttons.push((KeyCode::Char('s'), "s paste only".into()));
        }
        buttons
    };
    // Buttons that do not fit wrap to a second row.
    let mut rows = 1;
    let mut x = 0;
    for (_, label) in &buttons {
        if x > 0 && x + label.width() > width {
            (rows, x) = (rows + 1, 0);
        }
        x += label.width() + 3;
    }
    let footer_height = if rows > 1 { 2 } else { 1 };
    if edit.is_some() {
        let room = popup.capacity().height.saturating_sub(header + footer_height + gap);
        lines.resize_with(lines.len().max(4.min(room.into())), Line::default);
    }
    let hint = if edit.is_some() {
        "Shift+Enter new line"
    } else if width < 58 {
        "l details   Esc close"
    } else {
        "j/k move   l details   A all   D delete   Esc close"
    };
    let popup = if edit.is_some() {
        popup
    } else {
        popup.note(format!("{selected} of {count} selected"))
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
        let agent = Style::default().fg(t.accent);
        let warn = Style::default().fg(t.changed_fg);
        let line = if app.batch.publish_confirm {
            Line::styled(
                format!(
                    "!  Post {} to GitHub PR?  Enter confirm · Esc cancel",
                    plural(host_selected, "GH draft")
                ),
                warn,
            )
        } else if let Some(offer) = &app.batch.offer {
            let how = if offer.submit { "sends" } else { "pastes" };
            let name = app.agent_name();
            Line::styled(format!("!  {name} is busy. Q {how} this when it is idle."), warn)
        } else if linked {
            let label = app.linked_agent_display().unwrap_or_default();
            let about = match label.split_once(" · ") {
                Some((_, about)) => about,
                None if label.starts_with('#') => &label,
                None => "",
            };
            let about = truncate_ellipsis(about, width.saturating_sub(9 + app.agent_name().width()));
            Line::from(vec![
                Span::styled("To  ", dim),
                Span::styled(format!("{} ", cards::AGENT), agent),
                Span::styled(app.agent_name(), agent.add_modifier(Modifier::BOLD)),
                Span::styled(format!("  {about}"), dim),
            ])
        } else if app.rex.is_some() {
            Line::styled("No agent linked yet", dim)
        } else {
            Line::styled("Not connected to Rex, so you can only copy them", dim)
        };
        frame.render_widget(line, to);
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
    for (line, row) in lines.into_iter().skip(start).zip(body.rows()) {
        frame.render_widget(line, row);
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
    let (mut x, mut y) = (footer.x, footer.y);
    for (code, label) in buttons {
        let size = label.width() as u16;
        if x > footer.x && x + size > footer.right() {
            (x, y) = (footer.x, y + 1);
        }
        if y >= footer.bottom() {
            break;
        }
        let rect = Rect::new(x, y, size, 1).intersection(footer);
        let style = if label.starts_with(' ') { button_style(t, t.accent) } else { dim };
        app.hit_map.borrow_mut().push(rect, ClickTarget::PreviewAction(code));
        frame.render_widget(key_label(t, &label, style), rect);
        x += size + 3;
    }
}
