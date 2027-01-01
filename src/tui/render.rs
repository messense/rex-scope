use crate::model::{
    DiffLineKind, FileDiff, ReplyAuthor, ReviewBrief, ReviewThread, SymbolChange, ThreadIntent,
    ThreadStatus, review_key,
};
use crate::tui::{
    App, ComposerField, ComposerMode, ComposerState, DiffRow, Focus, Overlay, RailEntry, ViewMode,
};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap};

pub fn draw(frame: &mut Frame<'_>, app: &App) {
    let area = frame.area();
    if area.width < 10 || area.height < 5 {
        return;
    }

    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // top header / mobile breadcrumb
            Constraint::Min(3),    // body
            Constraint::Length(1), // footer / status bar
        ])
        .split(area);

    draw_header(frame, root[0], app);
    draw_body(frame, root[1], app);
    draw_footer(frame, root[2], app);

    if let Some(comp) = &app.composer {
        draw_composer_modal(frame, area, comp);
    }

    match app.overlay {
        Overlay::None => {}
        Overlay::Threads { selected } => draw_threads_overlay(frame, area, app, selected),
        Overlay::Help => draw_help_overlay(frame, area),
    }
}

fn draw_header(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let (reviewed, total, pct) = app.review_progress();
    let open_threads = app
        .state
        .threads
        .iter()
        .filter(|t| t.status != ThreadStatus::Resolved)
        .count();
    let rail_visible = app.is_rail_visible(area.width);

    let mut spans = vec![
        Span::styled(
            " rex-scope ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
    ];

    if !rail_visible {
        let file_label = app
            .active_file()
            .map(|f| f.path.as_str())
            .unwrap_or("(no files)");
        let file_pos = if app.diffs.is_empty() {
            String::new()
        } else {
            format!(" [{}/{}]", app.active_file_idx + 1, app.diffs.len())
        };
        spans.push(Span::styled(
            file_label,
            Style::default().add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(file_pos, Style::default().fg(Color::DarkGray)));
        spans.push(Span::raw(" · "));
    }

    spans.push(Span::styled(
        format!("[{}]", app.state.scope.label()),
        Style::default().fg(Color::Yellow),
    ));
    spans.push(Span::raw(" "));
    spans.push(Span::styled(
        app.view_mode.label(),
        Style::default().fg(Color::Cyan),
    ));
    spans.push(Span::raw(format!(
        " · R{} · {reviewed}/{total} ({pct}%)",
        app.state.round
    )));

    if open_threads > 0 {
        spans.push(Span::styled(
            format!(" · {open_threads}T"),
            Style::default()
                .fg(Color::Magenta)
                .add_modifier(Modifier::BOLD),
        ));
    }

    if let Some(ref block_id) = app.state.rex.agent_block_id {
        let short = block_id
            .rsplit('-')
            .next()
            .filter(|s| s.len() >= 8)
            .map(|s| &s[s.len() - 8..])
            .unwrap_or(block_id.as_str());
        spans.push(Span::styled(
            format!(" · agent:{short}"),
            Style::default().fg(Color::Green),
        ));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_body(frame: &mut Frame<'_>, area: Rect, app: &App) {
    if app.is_rail_visible(area.width) {
        let rail_width = ((u32::from(area.width) * 28) / 100).clamp(22, 34) as u16;
        let panes = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(rail_width), Constraint::Min(20)])
            .split(area);

        draw_file_rail(frame, panes[0], app);
        draw_main_pane(frame, panes[1], app);
    } else {
        draw_main_pane(frame, area, app);
    }
}

fn draw_file_rail(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let focused = app.focus == Focus::FileRail;
    let border_style = if focused {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let block = Block::default()
        .title(format!(" Files ({}) ", app.diffs.len()))
        .borders(Borders::ALL)
        .border_style(border_style);

    let inner = block.inner(area);
    frame.render_widget(block, area);

    let entries = app.rail_entries();
    if entries.is_empty() {
        frame.render_widget(
            Paragraph::new("No changed files").style(Style::default().fg(Color::DarkGray)),
            inner,
        );
        return;
    }

    let visible_height = inner.height as usize;
    let scroll = compute_scroll(app.rail_index, entries.len(), visible_height);

    let items: Vec<ListItem<'_>> = entries
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_height)
        .map(|(entry_idx, entry)| {
            let selected = entry_idx == app.rail_index;
            let row_style = if selected && focused {
                Style::default()
                    .bg(Color::Blue)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD)
            } else if selected {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            };

            match *entry {
                RailEntry::MutedHeader(count) => {
                    let caret = if app.show_muted { "▾" } else { "▸" };
                    ListItem::new(Line::from(vec![Span::styled(
                        format!("{caret} Muted ({count}) [M]"),
                        Style::default()
                            .fg(Color::DarkGray)
                            .add_modifier(Modifier::ITALIC),
                    )]))
                    .style(row_style)
                }
                RailEntry::File(file_idx) => {
                    let file = &app.diffs[file_idx];
                    let (rev_icon, rev_style) = if app.is_file_reviewed(file) {
                        ("✓", Style::default().fg(Color::Green))
                    } else {
                        ("○", Style::default().fg(Color::DarkGray))
                    };
                    let open_t = app
                        .threads_for_file(&file.path)
                        .into_iter()
                        .filter(|t| t.status != ThreadStatus::Resolved)
                        .count();

                    let mut stat_parts: Vec<(String, Style)> = Vec::new();
                    if file.added > 0 {
                        stat_parts.push((format!("+{}", file.added), Style::default().fg(Color::Green)));
                    }
                    if file.deleted > 0 {
                        stat_parts.push((format!("-{}", file.deleted), Style::default().fg(Color::Red)));
                    }
                    if open_t > 0 {
                        stat_parts.push((format!("[{open_t}T]"), Style::default().fg(Color::Magenta)));
                    }

                    let right_text_len: usize = stat_parts.iter().map(|(s, _)| s.chars().count()).sum::<usize>()
                        + stat_parts.len().saturating_sub(1);
                    let total_w = inner.width as usize;
                    // Layout: " ○ M  <path><pad><stats> "
                    let prefix_w = 6usize;
                    let avail_path = total_w.saturating_sub(prefix_w + right_text_len + 2).max(6);
                    let display_path = shorten_path(&file.path, avail_path);
                    let pad = total_w.saturating_sub(prefix_w + display_path.chars().count() + right_text_len + 1);

                    let mut spans = vec![
                        Span::raw(" "),
                        Span::styled(rev_icon, rev_style),
                        Span::raw(" "),
                        Span::styled(file.status.code(), status_file_style(file)),
                        Span::raw("  "),
                        Span::raw(display_path),
                        Span::raw(" ".repeat(pad)),
                    ];

                    for (i, (text, style)) in stat_parts.into_iter().enumerate() {
                        if i > 0 {
                            spans.push(Span::raw(" "));
                        }
                        spans.push(Span::styled(text, style));
                    }

                    ListItem::new(Line::from(spans)).style(row_style)
                }
            }
        })
        .collect();

    frame.render_widget(List::new(items), inner);
}

fn draw_main_pane(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let brief_height = app.state.brief.as_ref().map_or(0, |brief| {
        if app.brief_expanded {
            brief_expanded_height(brief).min(area.height.saturating_sub(5))
        } else {
            3
        }
    });

    if brief_height > 0 {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(brief_height), Constraint::Min(3)])
            .split(area);
        if let Some(brief) = &app.state.brief {
            draw_brief_banner(frame, chunks[0], brief, app.brief_expanded);
        }
        draw_viewport(frame, chunks[1], app);
    } else {
        draw_viewport(frame, area, app);
    }
}

fn brief_expanded_height(brief: &ReviewBrief) -> u16 {
    let lines = 3
        + brief.steps.len()
        + usize::from(!brief.risks.is_empty())
        + brief.risks.len()
        + usize::from(!brief.checks_run.is_empty())
        + brief.checks_run.len();
    (lines as u16).clamp(4, 14)
}

fn draw_brief_banner(frame: &mut Frame<'_>, area: Rect, brief: &ReviewBrief, expanded: bool) {
    let title = if expanded {
        " Agent Review Brief [b: collapse] "
    } else {
        " Agent Review Brief [b: expand] "
    };
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Yellow));

    let mut lines = Vec::new();
    if !expanded {
        let meta = format!(
            " ({} steps, {} risks, {} checks)",
            brief.steps.len(),
            brief.risks.len(),
            brief.checks_run.len()
        );
        lines.push(Line::from(vec![
            Span::styled(&brief.summary, Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(meta, Style::default().fg(Color::DarkGray)),
        ]));
    } else {
        lines.push(Line::from(Span::styled(
            &brief.summary,
            Style::default().add_modifier(Modifier::BOLD),
        )));
        for (i, step) in brief.steps.iter().enumerate() {
            let loc = match &step.symbol {
                Some(sym) => format!("{}:{sym}", step.file),
                None => step.file.clone(),
            };
            lines.push(Line::from(vec![
                Span::styled(format!(" {}. ", i + 1), Style::default().fg(Color::Cyan)),
                Span::styled(loc, Style::default().fg(Color::Yellow)),
                Span::raw(format!(" — {}", step.note)),
            ]));
        }
        if !brief.risks.is_empty() {
            lines.push(Line::from(Span::styled(
                " Risks:",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            )));
            for risk in &brief.risks {
                lines.push(Line::from(format!("  ! {risk}")));
            }
        }
        if !brief.checks_run.is_empty() {
            lines.push(Line::from(Span::styled(
                " Checks:",
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            )));
            for chk in &brief.checks_run {
                lines.push(Line::from(format!("  ✓ {chk}")));
            }
        }
    }

    frame.render_widget(
        Paragraph::new(lines).block(block).wrap(Wrap { trim: false }),
        area,
    );
}

fn draw_viewport(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let focused = app.focus == Focus::Main;
    let border_style = if focused {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };

    let title = match (app.view_mode, app.active_file(), app.active_symbol()) {
        (ViewMode::SymbolTree, Some(file), _) => {
            let changed = file.changed_symbol_count();
            format!(
                " Symbols · {} ({changed} changed, +{} -{}) ",
                file.path, file.added, file.deleted
            )
        }
        (ViewMode::SymbolDiff, Some(file), Some(sym)) => format!(
            " {} · {} (L{}–{}) [Esc: tree] ",
            file.path, sym.id, sym.start_line, sym.end_line
        ),
        (ViewMode::FullFileDiff, Some(file), _) => format!(
            " Full Diff · {} (+{} -{}) ",
            file.path, file.added, file.deleted
        ),
        _ => " Rex Scope ".to_string(),
    };

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(border_style);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    match app.view_mode {
        ViewMode::SymbolTree => draw_symbol_tree(frame, inner, app, focused),
        ViewMode::SymbolDiff | ViewMode::FullFileDiff => draw_diff_rows(frame, inner, app, focused),
    }
}

fn clean_symbol_signature(kind: &str, name: &str, signature: &str) -> String {
    let raw = if signature.trim().is_empty() {
        name.trim()
    } else {
        signature.trim()
    };
    let mut s = raw;
    for prefix in [
        "pub(crate) ",
        "pub(super) ",
        "pub ",
        "export default ",
        "export ",
        "default ",
        "async ",
        "unsafe ",
        "const ",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim_start();
        }
    }
    let kind_lower = kind.to_lowercase();
    let s_lower = s.to_lowercase();
    let with_space = format!("{kind_lower} ");
    if s_lower.starts_with(&with_space) {
        s = s[with_space.len()..].trim_start();
    } else if kind_lower == "fn" {
        for kw in ["function ", "def ", "func "] {
            if s_lower.starts_with(kw) {
                s = s[kw.len()..].trim_start();
                break;
            }
        }
    }
    if s.is_empty() {
        name.to_string()
    } else {
        s.to_string()
    }
}

fn truncate_ellipsis(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

fn draw_symbol_tree(frame: &mut Frame<'_>, area: Rect, app: &App, focused: bool) {
    let Some(file) = app.active_file() else {
        frame.render_widget(
            Paragraph::new(" No changed files in current scope.")
                .style(Style::default().fg(Color::DarkGray)),
            area,
        );
        return;
    };

    if file.symbols.is_empty() {
        frame.render_widget(
            Paragraph::new(" No symbols extracted. Press `3` for Full Diff.")
                .style(Style::default().fg(Color::DarkGray)),
            area,
        );
        return;
    }

    let visible_indices = app.visible_symbol_indices();
    let hidden_count = app.hidden_unchanged_symbol_count();

    // On wide/tall panes, show the compact Changed Symbols tree above a live diff preview
    // of the selected symbol so the reviewer sees code immediately without extra keypresses.
    let show_preview = area.width >= 82 && area.height >= 16 && app.active_symbol().is_some();
    let (tree_area, preview_area) = if show_preview {
        let extra_rows = if hidden_count > 0 || app.show_unchanged_symbols {
            2
        } else {
            1
        };
        let desired = (visible_indices.len() + extra_rows) as u16;
        let max_tree = (area.height * 42 / 100).max(6);
        let tree_h = desired.clamp(5, max_tree);
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(tree_h), Constraint::Min(6)])
            .split(area);
        (chunks[0], Some(chunks[1]))
    } else {
        (area, None)
    };

    let selected_vis_pos = visible_indices
        .iter()
        .position(|&i| i == app.symbol_index)
        .unwrap_or(0);
    let footer_hint_rows = usize::from(hidden_count > 0 || app.show_unchanged_symbols);
    let list_capacity = (tree_area.height as usize).saturating_sub(footer_hint_rows);
    let scroll = compute_scroll(selected_vis_pos, visible_indices.len(), list_capacity.max(1));

    let total_w = tree_area.width as usize;
    let mut items: Vec<ListItem<'_>> = visible_indices
        .iter()
        .skip(scroll)
        .take(list_capacity.max(1))
        .map(|&sym_idx| {
            let sym = &file.symbols[sym_idx];
            let selected = sym_idx == app.symbol_index;
            let key = review_key(&file.path, Some(&sym.id));
            let reviewed = app.state.is_reviewed(&key, &sym.span_hash);
            let sym_threads: Vec<&ReviewThread> = app
                .threads_for_symbol(&file.path, sym)
                .into_iter()
                .filter(|t| t.status != ThreadStatus::Resolved)
                .collect();

            let pointer = if selected { "›" } else { " " };
            let (rev_icon, rev_style) = if reviewed {
                ("✓", Style::default().fg(Color::Green))
            } else {
                ("○", Style::default().fg(Color::DarkGray))
            };
            let tree_prefix = if sym.depth == 0 {
                String::new()
            } else {
                format!("{}└─ ", "  ".repeat(sym.depth.saturating_sub(1)))
            };
            let compact = total_w < 76;
            let kind_col = if compact {
                sym.kind.clone()
            } else {
                format!("{:<6}", sym.kind)
            };
            let sig_clean = clean_symbol_signature(&sym.kind, &sym.name, &sym.signature);

            let (badge, badge_style) = match sym.change {
                SymbolChange::Added => (
                    if compact { "+" } else { "+ added  " },
                    Style::default().fg(Color::Green),
                ),
                SymbolChange::Changed => (
                    if compact { "~" } else { "~ changed" },
                    Style::default().fg(Color::Yellow),
                ),
                SymbolChange::Removed => (
                    if compact { "-" } else { "- removed" },
                    Style::default().fg(Color::Red),
                ),
                SymbolChange::Unchanged => (
                    if compact { "·" } else { "unchanged" },
                    Style::default().fg(Color::DarkGray),
                ),
            };

            let mut right_spans: Vec<(String, Style)> = Vec::new();
            for t in sym_threads {
                right_spans.push((format!("[{}]", t.id), thread_status_style(t.status)));
            }
            if !compact {
                right_spans.push((badge.to_string(), badge_style));
            }
            if sym.added > 0 || sym.deleted > 0 {
                let mut stat = String::new();
                if sym.added > 0 {
                    stat.push_str(&format!("+{}", sym.added));
                }
                if sym.deleted > 0 {
                    if !stat.is_empty() {
                        stat.push(' ');
                    }
                    stat.push_str(&format!("-{}", sym.deleted));
                }
                let formatted = if compact { stat } else { format!("{stat:>8}") };
                right_spans.push((formatted, Style::default().fg(Color::Green)));
            } else if !compact {
                right_spans.push(("        ".to_string(), Style::default()));
            }
            if !compact {
                let line_span = if sym.end_line > sym.start_line {
                    format!("L{}–{}", sym.start_line, sym.end_line)
                } else {
                    format!("L{}", sym.start_line)
                };
                right_spans.push((format!("{line_span:>9}"), Style::default().fg(Color::DarkGray)));
            }

            let sep_w = if compact { 1 } else { 2 };
            let right_w: usize = right_spans.iter().map(|(s, _)| s.chars().count()).sum::<usize>()
                + right_spans.len().saturating_sub(1) * sep_w
                + 1;
            let left_prefix_w =
                1 + 1 + 1 + 1 + (if compact { 1 } else { 2 }) + tree_prefix.chars().count() + kind_col.chars().count() + 1;
            let avail_sig = total_w.saturating_sub(left_prefix_w + right_w + 1).max(8);
            let display_sig = truncate_ellipsis(&sig_clean, avail_sig);
            let pad = total_w
                .saturating_sub(left_prefix_w + display_sig.chars().count() + right_w)
                .max(1);

            let sig_style = if sym.change == SymbolChange::Unchanged {
                Style::default().fg(Color::DarkGray)
            } else {
                Style::default().add_modifier(Modifier::BOLD)
            };

            let mut spans = vec![
                Span::raw(" "),
                Span::styled(pointer, Style::default().fg(Color::Cyan)),
                Span::raw(" "),
                Span::styled(rev_icon, rev_style),
                Span::raw(if compact { " " } else { "  " }),
                Span::styled(tree_prefix, Style::default().fg(Color::DarkGray)),
                Span::styled(kind_col, Style::default().fg(Color::Cyan)),
                Span::raw(" "),
                Span::styled(display_sig, sig_style),
                Span::raw(" ".repeat(pad)),
            ];

            for (i, (text, style)) in right_spans.into_iter().enumerate() {
                if i > 0 {
                    spans.push(Span::raw(if compact { " " } else { "  " }));
                }
                spans.push(Span::styled(text, style));
            }
            spans.push(Span::raw(" "));

            let row_style = if selected && focused {
                Style::default()
                    .bg(Color::Blue)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD)
            } else if selected {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            };

            ListItem::new(Line::from(spans)).style(row_style)
        })
        .collect();

    if hidden_count > 0 {
        items.push(ListItem::new(Line::from(vec![
            Span::raw("      "),
            Span::styled(
                format!("▸ {hidden_count} unchanged symbols hidden  (press u to show)"),
                Style::default()
                    .fg(Color::DarkGray)
                    .add_modifier(Modifier::ITALIC),
            ),
        ])));
    } else if app.show_unchanged_symbols {
        items.push(ListItem::new(Line::from(vec![
            Span::raw("      "),
            Span::styled(
                "▾ showing all symbols  (press u to hide unchanged)",
                Style::default()
                    .fg(Color::DarkGray)
                    .add_modifier(Modifier::ITALIC),
            ),
        ])));
    }

    frame.render_widget(List::new(items), tree_area);

    if let (Some(p_area), Some(sym)) = (preview_area, app.active_symbol()) {
        let preview_title = format!(
            " Preview · {} (L{}–{}) [Enter: focus diff] ",
            sym.id, sym.start_line, sym.end_line
        );
        let preview_block = Block::default()
            .title(preview_title)
            .borders(Borders::TOP)
            .border_style(Style::default().fg(Color::DarkGray));
        let preview_inner = preview_block.inner(p_area);
        frame.render_widget(preview_block, p_area);

        let rows = app.preview_diff_rows_for_active_symbol();
        draw_diff_row_slice(frame, preview_inner, app, &rows, None, false);
    }
}

fn draw_diff_rows(frame: &mut Frame<'_>, area: Rect, app: &App, focused: bool) {
    let rows = app.diff_rows();
    let cursor = app.diff_cursor.min(rows.len().saturating_sub(1));
    draw_diff_row_slice(frame, area, app, &rows, Some(cursor), focused);
}

fn draw_diff_row_slice(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    rows: &[DiffRow],
    cursor: Option<usize>,
    focused: bool,
) {
    let visible_height = area.height as usize;
    let scroll = cursor.map_or(0, |c| compute_scroll(c, rows.len(), visible_height));

    let items: Vec<ListItem<'_>> = rows
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_height)
        .map(|(idx, row)| {
            let selected = cursor == Some(idx);
            let line = match row {
                DiffRow::HunkHeader { text, .. } => Line::from(vec![
                    Span::raw(" "),
                    Span::styled(
                        text.clone(),
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::DIM),
                    ),
                ]),
                DiffRow::Line {
                    kind,
                    old_line,
                    new_line,
                    text,
                    ..
                } => {
                    let old_s = old_line.map_or_else(|| "    ".into(), |n| format!("{n:>4}"));
                    let new_s = new_line.map_or_else(|| "    ".into(), |n| format!("{n:>4}"));
                    let (sigil, style) = match kind {
                        DiffLineKind::Add => ("+", Style::default().fg(Color::Green)),
                        DiffLineKind::Delete => ("-", Style::default().fg(Color::Red)),
                        DiffLineKind::Context => (" ", Style::default()),
                    };
                    Line::from(vec![
                        Span::styled(
                            format!(" {old_s} {new_s} │ "),
                            Style::default().fg(Color::DarkGray),
                        ),
                        Span::styled(format!("{sigil} {text}"), style),
                    ])
                }
                DiffRow::ThreadHeader { thread_id } => {
                    if let Some(t) = app.state.threads.iter().find(|t| t.id.as_str() == thread_id) {
                        let mut spans = vec![
                            Span::styled("  ┌─ ", Style::default().fg(Color::Magenta)),
                            Span::styled(
                                format!("[{}] ", t.id),
                                Style::default()
                                    .fg(Color::Magenta)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                format!("{} ", t.intent.label()),
                                intent_style(t.intent),
                            ),
                            Span::styled(
                                format!("({})", t.status.label()),
                                thread_status_style(t.status),
                            ),
                        ];
                        if let Some(drift) = t.drift {
                            spans.push(Span::styled(
                                format!(" · {}", drift.label()),
                                Style::default().fg(Color::Yellow),
                            ));
                        }
                        Line::from(spans)
                    } else {
                        Line::from(format!("  ┌─ [{thread_id}]"))
                    }
                }
                DiffRow::ThreadBody { text, .. } => Line::from(vec![
                    Span::styled("  │ ", Style::default().fg(Color::Magenta)),
                    Span::raw(text.clone()),
                ]),
                DiffRow::ThreadSuggestion { text, .. } => Line::from(vec![
                    Span::styled("  │ +suggest: ", Style::default().fg(Color::Green)),
                    Span::styled(text.clone(), Style::default().fg(Color::Green)),
                ]),
                DiffRow::ThreadReply {
                    author,
                    round,
                    text,
                    ..
                } => {
                    let (who, who_style) = match author {
                        ReplyAuthor::Agent => ("agent", Style::default().fg(Color::Cyan)),
                        ReplyAuthor::Human => ("human", Style::default().fg(Color::Yellow)),
                    };
                    Line::from(vec![
                        Span::styled("  └─ ", Style::default().fg(Color::Magenta)),
                        Span::styled(format!("[{who} R{round}] "), who_style),
                        Span::raw(text.clone()),
                    ])
                }
                DiffRow::EmptyNotice(msg) => {
                    Line::from(Span::styled(msg.clone(), Style::default().fg(Color::DarkGray)))
                }
            };

            let style = if selected && focused {
                Style::default().bg(Color::DarkGray).fg(Color::White)
            } else if selected {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            };

            ListItem::new(line).style(style)
        })
        .collect();

    frame.render_widget(List::new(items), area);
}

fn draw_footer(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let text = if let Some(ref msg) = app.status_message {
        Line::from(vec![
            Span::styled(" ● ", Style::default().fg(Color::Yellow)),
            Span::raw(msg.as_str()),
            Span::styled("   [?: help  q: quit]", Style::default().fg(Color::DarkGray)),
        ])
    } else if area.width < crate::tui::NARROW_WIDTH_THRESHOLD {
        Line::from(Span::styled(
            " j/k:move Enter:diff Esc:tree Space:✓ c:comment s:send d:threads ?:help q:quit",
            Style::default().fg(Color::DarkGray),
        ))
    } else {
        Line::from(Span::styled(
            " j/k:move Tab:focus Enter:open Space:reviewed u:unchanged c:comment x:explain s/S:send d:threads b:brief v:scope ?:help q:quit",
            Style::default().fg(Color::DarkGray),
        ))
    };
    frame.render_widget(Paragraph::new(text), area);
}

fn draw_composer_modal(frame: &mut Frame<'_>, area: Rect, comp: &ComposerState) {
    let modal = centered_rect(area, 82, if comp.is_suggestion() { 11 } else { 8 });
    frame.render_widget(Clear, modal);

    let (title, hint) = match &comp.mode {
        ComposerMode::NewThread { anchor, intent } => {
            let loc = match &anchor.symbol_path {
                Some(sym) => format!("{}:{} ({sym})", anchor.file, anchor.start_line),
                None => format!("{}:{}", anchor.file, anchor.start_line),
            };
            let title = format!(" New Thread [{}] · {loc} ", intent.label());
            let hint = if *intent == ThreadIntent::Suggestion {
                "Tab: cycle intent · ↑/↓: comment/replacement · Enter: save · Esc: cancel"
            } else {
                "Tab: cycle intent (fix/question/explain/suggestion/nit) · Enter: save · Esc: cancel"
            };
            (title, hint)
        }
        ComposerMode::ReopenThread { thread_id } => (
            format!(" Reopen {thread_id} with follow-up "),
            "Enter: reopen thread · Esc: cancel",
        ),
    };

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Yellow));

    let mut lines = vec![
        Line::from(vec![
            Span::styled(
                if comp.active_field == ComposerField::Body {
                    "Comment > "
                } else {
                    "Comment:  "
                },
                Style::default().fg(Color::Cyan),
            ),
            Span::raw(comp.body.as_str()),
            Span::styled(
                if comp.active_field == ComposerField::Body {
                    "▏"
                } else {
                    ""
                },
                Style::default().fg(Color::Yellow),
            ),
        ]),
    ];

    if comp.is_suggestion() {
        lines.push(Line::raw(""));
        lines.push(Line::from(vec![
            Span::styled(
                if comp.active_field == ComposerField::Suggestion {
                    "Replace > "
                } else {
                    "Replace:  "
                },
                Style::default().fg(Color::Green),
            ),
            Span::raw(comp.suggestion.as_str()),
            Span::styled(
                if comp.active_field == ComposerField::Suggestion {
                    "▏"
                } else {
                    ""
                },
                Style::default().fg(Color::Yellow),
            ),
        ]));
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        hint,
        Style::default().fg(Color::DarkGray),
    )));

    frame.render_widget(
        Paragraph::new(lines).block(block).wrap(Wrap { trim: false }),
        modal,
    );
}

fn draw_threads_overlay(frame: &mut Frame<'_>, area: Rect, app: &App, selected: usize) {
    let modal = centered_rect(area, 88, area.height.saturating_sub(4).min(22));
    frame.render_widget(Clear, modal);

    let block = Block::default()
        .title(format!(
            " Threads ({}) [Enter: jump  a: resolve  R: reopen  Esc: close] ",
            app.state.threads.len()
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Magenta));
    let inner = block.inner(modal);
    frame.render_widget(block, modal);

    if app.state.threads.is_empty() {
        frame.render_widget(
            Paragraph::new("No threads yet. Press `c` or `x` on any symbol or diff line.")
                .style(Style::default().fg(Color::DarkGray)),
            inner,
        );
        return;
    }

    let visible_height = inner.height as usize;
    let clamped = selected.min(app.state.threads.len().saturating_sub(1));
    let scroll = compute_scroll(clamped, app.state.threads.len(), visible_height);

    let items: Vec<ListItem<'_>> = app
        .state
        .threads
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_height)
        .map(|(idx, t)| {
            let mut spans = vec![
                Span::styled(
                    format!("{} ", t.id),
                    Style::default()
                        .fg(Color::Magenta)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("[{}] ", t.intent.label()), intent_style(t.intent)),
                Span::styled(
                    format!("({}) ", t.status.label()),
                    thread_status_style(t.status),
                ),
            ];
            if let Some(drift) = t.drift {
                spans.push(Span::styled(
                    format!("<{}> ", drift.label()),
                    Style::default().fg(Color::Yellow),
                ));
            }
            spans.push(Span::styled(
                format!("{}:{} ", t.anchor.file, t.anchor.start_line),
                Style::default().fg(Color::Cyan),
            ));
            spans.push(Span::raw(truncate_str(&t.body, 40)));

            let style = if idx == clamped {
                Style::default()
                    .bg(Color::Blue)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            ListItem::new(Line::from(spans)).style(style)
        })
        .collect();

    frame.render_widget(List::new(items), inner);
}

fn draw_help_overlay(frame: &mut Frame<'_>, area: Rect) {
    let modal = centered_rect(area, 76, 20);
    frame.render_widget(Clear, modal);

    let block = Block::default()
        .title(" Rex Scope Keybindings [Esc or ? to close] ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan));

    let lines = vec![
        Line::from(Span::styled(
            "Navigation & Views",
            Style::default().add_modifier(Modifier::BOLD),
        )),
        Line::from("  j / k / ↑ / ↓   Move cursor       g / G      Top / Bottom"),
        Line::from("  Tab             Switch focus (or toggle Symbols/Diff on narrow)"),
        Line::from("  Enter / Esc     Drill into symbol diff / step back to tree"),
        Line::from("  1 / 2 / 3       Symbol Tree / Symbol Diff / Full File Diff"),
        Line::from("  [ / ]           Prev / Next file  z          Toggle file rail"),
        Line::from("  M               Toggle Muted      b          Toggle Agent Brief"),
        Line::from("  Shift+Tab / v   Cycle diff scope  r          Reload & harvest"),
        Line::raw(""),
        Line::from(Span::styled(
            "Review & Agent Loop",
            Style::default().add_modifier(Modifier::BOLD),
        )),
        Line::from("  Space           Toggle reviewed checkmark (hunk-hashed)"),
        Line::from("  c / x           New thread (fix / explain); Tab cycles intent"),
        Line::from("  a / A / R       Resolve / Apply suggestion / Reopen thread"),
        Line::from("  s / S           Dispatch pending threads (paste / auto-submit)"),
        Line::from("  d / o           Threads drawer / Sync active file to Rex viewer"),
        Line::from("  q               Quit cleanly"),
    ];

    frame.render_widget(
        Paragraph::new(lines).block(block).wrap(Wrap { trim: false }),
        modal,
    );
}

fn centered_rect(area: Rect, percent_w: u16, height: u16) -> Rect {
    let w = ((u32::from(area.width) * u32::from(percent_w)) / 100)
        .max(24)
        .min(u32::from(area.width)) as u16;
    let h = height.min(area.height);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

fn compute_scroll(selected: usize, total: usize, visible: usize) -> usize {
    if visible == 0 || total <= visible {
        return 0;
    }
    if selected < visible / 2 {
        return 0;
    }
    (selected - visible / 2).min(total.saturating_sub(visible))
}

fn status_file_style(file: &FileDiff) -> Style {
    use crate::model::FileStatus;
    match file.status {
        FileStatus::Added | FileStatus::Untracked => Style::default().fg(Color::Green),
        FileStatus::Deleted => Style::default().fg(Color::Red),
        FileStatus::Modified | FileStatus::Renamed => Style::default().fg(Color::Yellow),
    }
}

fn intent_style(intent: ThreadIntent) -> Style {
    match intent {
        ThreadIntent::Fix => Style::default().fg(Color::Red),
        ThreadIntent::Question | ThreadIntent::Explain => Style::default().fg(Color::Cyan),
        ThreadIntent::Suggestion => Style::default().fg(Color::Green),
        ThreadIntent::Nit => Style::default().fg(Color::Yellow),
    }
}

fn thread_status_style(status: ThreadStatus) -> Style {
    match status {
        ThreadStatus::Draft | ThreadStatus::Reopened => Style::default().fg(Color::Yellow),
        ThreadStatus::Queued | ThreadStatus::Sent | ThreadStatus::InProgress => {
            Style::default().fg(Color::Cyan)
        }
        ThreadStatus::Addressed | ThreadStatus::Explained => Style::default().fg(Color::Green),
        ThreadStatus::NeedsHuman => Style::default()
            .fg(Color::Red)
            .add_modifier(Modifier::BOLD),
        ThreadStatus::Resolved => Style::default().fg(Color::DarkGray),
    }
}

fn shorten_path(path: &str, max_chars: usize) -> String {
    if max_chars <= 3 || path.chars().count() <= max_chars {
        return path.to_string();
    }
    let tail_len = max_chars.saturating_sub(1);
    let tail: String = path
        .chars()
        .rev()
        .take(tail_len)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("…{tail}")
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let first_line = s.lines().next().unwrap_or("");
    if first_line.chars().count() <= max_chars {
        first_line.to_string()
    } else {
        let head: String = first_line.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        BriefStep, DiffHunk, DiffLine, DiffScope, FileImportance, FileStatus, ReviewId,
        ReviewState, RexLink, SymbolNode, ThreadAnchor, ThreadId, ThreadReply, VcsKind,
    };
    use crate::store::Store;
    use crate::tui::{App, LaunchOptions};
    use crate::vcs::RepoContext;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::collections::BTreeMap;
    use tempfile::TempDir;

    fn sample_app(width: u16) -> (TempDir, App) {
        let tmp = TempDir::new().unwrap();
        let store = Store::with_root(tmp.path().join("state"));
        let repo = RepoContext {
            root: tmp.path().to_path_buf(),
            vcs: VcsKind::Git,
            default_branch: Some("main".into()),
        };

        let diffs = vec![
            FileDiff {
                path: "src/auth.rs".into(),
                old_path: None,
                status: FileStatus::Modified,
                importance: FileImportance::Core,
                muted: false,
                binary: false,
                added: 4,
                deleted: 1,
                file_sha: "sha-auth".into(),
                hunks: vec![DiffHunk {
                    header: "@@ -10,4 +10,7 @@ fn verify_token".into(),
                    old_start: 10,
                    old_count: 4,
                    new_start: 10,
                    new_count: 7,
                    hash: "hunk-verify".into(),
                    lines: vec![
                        DiffLine {
                            kind: DiffLineKind::Context,
                            old_line: Some(10),
                            new_line: Some(10),
                            text: "pub fn verify_token(tok: &str) -> bool {".into(),
                        },
                        DiffLine {
                            kind: DiffLineKind::Delete,
                            old_line: Some(11),
                            new_line: None,
                            text: "    tok == \"secret\"".into(),
                        },
                        DiffLine {
                            kind: DiffLineKind::Add,
                            old_line: None,
                            new_line: Some(11),
                            text: "    constant_time_eq(tok.as_bytes(), b\"secret\")".into(),
                        },
                        DiffLine {
                            kind: DiffLineKind::Context,
                            old_line: Some(12),
                            new_line: Some(12),
                            text: "}".into(),
                        },
                    ],
                }],
                symbols: vec![
                    SymbolNode {
                        id: "verify_token".into(),
                        kind: "fn".into(),
                        name: "verify_token".into(),
                        signature: "pub fn verify_token(tok: &str) -> bool".into(),
                        start_line: 10,
                        end_line: 12,
                        depth: 0,
                        change: SymbolChange::Changed,
                        added: 1,
                        deleted: 1,
                        span_hash: "span-verify".into(),
                    },
                    SymbolNode {
                        id: "helper".into(),
                        kind: "fn".into(),
                        name: "helper".into(),
                        signature: "fn helper()".into(),
                        start_line: 20,
                        end_line: 25,
                        depth: 0,
                        change: SymbolChange::Unchanged,
                        added: 0,
                        deleted: 0,
                        span_hash: "span-helper".into(),
                    },
                ],
            },
            FileDiff {
                path: "Cargo.lock".into(),
                old_path: None,
                status: FileStatus::Modified,
                importance: FileImportance::Muted,
                muted: true,
                binary: false,
                added: 10,
                deleted: 2,
                file_sha: "sha-lock".into(),
                hunks: vec![],
                symbols: vec![],
            },
        ];

        let state = ReviewState {
            id: ReviewId::new("rev_test01"),
            vcs: VcsKind::Git,
            repo_root: tmp.path().to_string_lossy().into_owned(),
            scope: DiffScope::Uncommitted,
            base_ref: None,
            commit_ref: None,
            round: 1,
            snapshots: vec![],
            rex: RexLink {
                agent_block_id: Some("blk-agent".into()),
                ..Default::default()
            },
            threads: vec![ReviewThread {
                id: ThreadId::from_index(1),
                anchor: ThreadAnchor {
                    file: "src/auth.rs".into(),
                    symbol_path: Some("verify_token".into()),
                    start_line: 11,
                    end_line: 11,
                    hunk_hash: "hunk-verify".into(),
                    snippet: "constant_time_eq(tok.as_bytes(), b\"secret\")".into(),
                    file_sha: Some("sha-auth".into()),
                },
                intent: ThreadIntent::Fix,
                status: ThreadStatus::Addressed,
                body: "Reject empty token explicitly.".into(),
                suggestion: None,
                drift: None,
                round: 1,
                created_at: 1_700_000_000,
                replies: vec![ThreadReply {
                    author: ReplyAuthor::Agent,
                    body: "Added empty check and unit test.".into(),
                    round: 1,
                    created_at: 1_700_000_010,
                    file_sha: Some("sha-auth".into()),
                }],
            }],
            reviewed_hashes: BTreeMap::new(),
            brief: Some(ReviewBrief {
                summary: "Switched token validation to constant-time compare.".into(),
                steps: vec![BriefStep {
                    file: "src/auth.rs".into(),
                    symbol: Some("verify_token".into()),
                    note: "Core timing-safe comparison".into(),
                }],
                risks: vec!["Empty tokens now return false earlier".into()],
                checks_run: vec!["cargo test".into()],
                updated_at: 1_700_000_000,
            }),
            created_at: 1_700_000_000,
            updated_at: 1_700_000_010,
        };
        store.save(&state).unwrap();

        let app = App::new(
            repo,
            store,
            state,
            diffs,
            None,
            width,
            &LaunchOptions::default(),
        );
        (tmp, app)
    }

    fn render_to_string(app: &App, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..height {
            for x in 0..width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn renders_wide_layout_with_file_rail_brief_and_symbol_tree() {
        let (_tmp, app) = sample_app(120);
        let screen = render_to_string(&app, 120, 35);

        assert!(screen.contains("Files (2)"), "expected file rail:\n{screen}");
        assert!(screen.contains("src/auth.rs"), "expected file in rail:\n{screen}");
        assert!(screen.contains("Muted (1)"), "expected collapsible muted group:\n{screen}");
        assert!(
            screen.contains("Agent Review Brief"),
            "expected brief banner:\n{screen}"
        );
        assert!(
            screen.contains("Switched token validation to constant-time compare."),
            "expected brief summary:\n{screen}"
        );
        assert!(
            screen.contains("pub fn verify_token(tok: &str) -> bool"),
            "expected symbol row:\n{screen}"
        );
        assert!(screen.contains("~ changed"), "expected change badge:\n{screen}");
        assert!(screen.contains("[T1]"), "expected inline thread badge:\n{screen}");
    }

    #[test]
    fn renders_narrow_mobile_layout_hiding_file_rail_and_defaulting_to_symbol_tree() {
        let (_tmp, app) = sample_app(60);
        assert_eq!(app.view_mode, ViewMode::SymbolTree);
        assert!(!app.is_rail_visible(60));

        let screen = render_to_string(&app, 60, 28);
        assert!(
            !screen.contains("Files (2)"),
            "file rail must be hidden on <72 cols:\n{screen}"
        );
        assert!(
            screen.contains("src/auth.rs [1/2]"),
            "expected mobile top file breadcrumb:\n{screen}"
        );
        assert!(
            screen.contains("verify_token"),
            "expected symbol tree on narrow screen:\n{screen}"
        );
    }

    #[test]
    fn symbol_drilldown_renders_focused_diff_inline_threads_and_composer() {
        let (_tmp, mut app) = sample_app(120);

        // Move focus to Main and press Enter to drill into verify_token's SymbolDiff.
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.focus, Focus::Main);
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.view_mode, ViewMode::SymbolDiff);

        let diff_screen = render_to_string(&app, 120, 35);
        assert!(
            diff_screen.contains("constant_time_eq"),
            "expected focused symbol diff line:\n{diff_screen}"
        );
        assert!(
            diff_screen.contains("Reject empty token explicitly."),
            "expected inline thread body:\n{diff_screen}"
        );
        assert!(
            diff_screen.contains("Added empty check and unit test."),
            "expected inline agent reply:\n{diff_screen}"
        );

        // Open inline comment composer with `c`, cycle intent with `Tab`, type body, render modal, submit.
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        assert!(app.composer.is_some());
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)); // Fix -> Question
        for ch in "Why this secret?".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }

        let composer_screen = render_to_string(&app, 120, 35);
        assert!(
            composer_screen.contains("New Thread [question]"),
            "expected composer modal with cycled intent:\n{composer_screen}"
        );
        assert!(
            composer_screen.contains("Why this secret?"),
            "expected typed text in composer:\n{composer_screen}"
        );

        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.composer.is_none());
        assert_eq!(app.state.threads.len(), 2);
        assert_eq!(app.state.threads[1].intent, ThreadIntent::Question);
        assert_eq!(app.state.threads[1].body, "Why this secret?");
    }

    #[test]
    fn reviewed_toggle_brief_expand_threads_drawer_reopen_and_quit_semantics() {
        let (_tmp, mut app) = sample_app(120);

        // Toggle Agent Review Brief expanded with `b` and render.
        app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert!(app.brief_expanded);
        let brief_screen = render_to_string(&app, 120, 35);
        assert!(brief_screen.contains("Core timing-safe comparison"));
        assert!(brief_screen.contains("cargo test"));

        // Toggle symbol reviewed mark with Space and verify persistence + progress 100%.
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert_eq!(app.review_progress(), (1, 1, 100));
        let reloaded = app.store.load_by_id(app.state.id.as_str()).unwrap();
        assert!(reloaded.is_reviewed("src/auth.rs::verify_token", "span-verify"));

        // Open Threads overlay (`d`), render it, and jump to T1 via Enter.
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        let drawer_screen = render_to_string(&app, 120, 35);
        assert!(drawer_screen.contains("Threads (1)"));
        assert!(drawer_screen.contains("Reject empty token explicitly."));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.overlay, Overlay::None);
        assert_eq!(app.view_mode, ViewMode::SymbolDiff);

        // Reopen addressed thread T1 with `R` and follow-up note.
        app.handle_key(KeyEvent::new(KeyCode::Char('R'), KeyModifiers::NONE));
        assert!(matches!(
            app.composer.as_ref().map(|c| &c.mode),
            Some(ComposerMode::ReopenThread { thread_id }) if thread_id == "T1"
        ));
        for ch in "Please also handle whitespace-only tokens.".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.state.threads[0].status, ThreadStatus::Reopened);
        assert_eq!(app.state.threads[0].replies.len(), 2);

        // Help overlay (`?`) renders and closes with Esc.
        app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
        let help_screen = render_to_string(&app, 120, 35);
        assert!(help_screen.contains("Rex Scope Keybindings"));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.overlay, Overlay::None);

        // Ctrl+C sets should_quit WITHOUT explicit_quit (so OSC 7577 resume is preserved).
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(app.should_quit);
        assert!(!app.explicit_quit);

        // Explicit `q` sets explicit_quit (so OSC 7577 clear IS emitted).
        app.should_quit = false;
        app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert!(app.should_quit);
        assert!(app.explicit_quit);
    }
}
