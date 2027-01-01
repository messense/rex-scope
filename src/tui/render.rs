use crate::highlight::{self, StyledSpan, TokenKind};
use crate::model::{
    DiffLineKind, FileDiff, ReplyAuthor, ReviewBrief, ReviewThread, SymbolChange, ThreadIntent,
    ThreadStatus, review_key,
};
use crate::tui::{
    App, ClickTarget, ComposerField, ComposerMode, ComposerState, DiffLayout, DiffRow, Focus,
    NARROW_WIDTH_THRESHOLD, Overlay, RailEntry, ScopeMenuItem, SplitRow, SplitSide, SymbolTreeRow,
    ViewMode,
};
use crate::vcs::{BranchInfo, CommitInfo};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap};
use std::ops::Range;

// Subtle true-color RGB backgrounds for readable syntax-highlighted diffs on dark Rex themes.
const ADD_BG: Color = Color::Rgb(20, 44, 32);
const ADD_EMPH_BG: Color = Color::Rgb(36, 86, 58);
const ADD_SEL_BG: Color = Color::Rgb(28, 64, 48);

const DEL_BG: Color = Color::Rgb(54, 24, 30);
const DEL_EMPH_BG: Color = Color::Rgb(102, 38, 48);
const DEL_SEL_BG: Color = Color::Rgb(76, 36, 46);

const CTX_SEL_BG: Color = Color::Rgb(38, 52, 76);

pub fn draw(frame: &mut Frame<'_>, app: &App) {
    app.hit_map.borrow_mut().clear();

    let area = frame.area();
    if area.width < 10 || area.height < 5 {
        return;
    }

    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .split(area);

    draw_header(frame, root[0], app);
    draw_body(frame, root[1], app, area.width);
    draw_footer(frame, root[2], app);

    if let Some(comp) = &app.composer {
        draw_composer_modal(frame, area, app, comp);
    }

    match &app.overlay {
        Overlay::None => {}
        Overlay::Threads { selected } => draw_threads_overlay(frame, area, app, *selected),
        Overlay::Help => draw_help_overlay(frame, area, app),
        Overlay::ScopeMenu { selected, commits } => {
            draw_scope_menu_overlay(frame, area, app, *selected, commits);
        }
        Overlay::BranchPicker {
            selected,
            filter,
            branches,
        } => draw_branch_picker_overlay(frame, area, app, *selected, filter, branches),
        Overlay::CommitPicker {
            selected,
            filter,
            commits,
        } => draw_commit_picker_overlay(frame, area, app, *selected, filter, commits),
    }
}

fn push_header_span(
    spans: &mut Vec<Span<'static>>,
    x: &mut u16,
    area: Rect,
    text: String,
    style: Style,
    app: &App,
    target: Option<ClickTarget>,
) {
    let w = text.chars().count() as u16;
    if let Some(t) = target
        && *x < area.x.saturating_add(area.width)
    {
        let clamped_w = w.min(area.x.saturating_add(area.width).saturating_sub(*x));
        app.hit_map
            .borrow_mut()
            .push(Rect::new(*x, area.y, clamped_w, 1), t);
    }
    *x = x.saturating_add(w);
    spans.push(Span::styled(text, style));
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
    let scope_pill = format!("[{}]", app.scope_pill_label());

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut x = area.x;

    push_header_span(
        &mut spans,
        &mut x,
        area,
        " rex-scope ".into(),
        Style::default()
            .fg(Color::Black)
            .bg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
        app,
        None,
    );
    push_header_span(&mut spans, &mut x, area, " ".into(), Style::default(), app, None);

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
        push_header_span(
            &mut spans,
            &mut x,
            area,
            file_label.to_string(),
            Style::default().add_modifier(Modifier::BOLD),
            app,
            None,
        );
        push_header_span(
            &mut spans,
            &mut x,
            area,
            file_pos,
            Style::default().fg(Color::DarkGray),
            app,
            None,
        );
        push_header_span(&mut spans, &mut x, area, " ".into(), Style::default(), app, None);

        if matches!(app.view_mode, ViewMode::SymbolDiff | ViewMode::FullFileDiff)
            && app.is_split_degraded(area.width)
        {
            push_header_span(
                &mut spans,
                &mut x,
                area,
                "[Split→Unified]".into(),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
                app,
                Some(ClickTarget::ToggleDiffLayout),
            );
            push_header_span(&mut spans, &mut x, area, " ".into(), Style::default(), app, None);
        }

        push_header_span(
            &mut spans,
            &mut x,
            area,
            scope_pill,
            Style::default().fg(Color::Yellow),
            app,
            Some(ClickTarget::OpenScopeMenu),
        );
        push_header_span(&mut spans, &mut x, area, " ".into(), Style::default(), app, None);

        let next_view = match app.view_mode {
            ViewMode::SymbolTree => ViewMode::FullFileDiff,
            ViewMode::SymbolDiff | ViewMode::FullFileDiff => ViewMode::SymbolTree,
        };
        push_header_span(
            &mut spans,
            &mut x,
            area,
            format!("[{}]", app.view_mode.label()),
            Style::default().fg(Color::Cyan),
            app,
            Some(ClickTarget::SetView(next_view)),
        );
        push_header_span(
            &mut spans,
            &mut x,
            area,
            format!(" {reviewed}/{total}"),
            Style::default().fg(Color::DarkGray),
            app,
            None,
        );
        if open_threads > 0 {
            push_header_span(
                &mut spans,
                &mut x,
                area,
                format!(" {open_threads}T"),
                Style::default()
                    .fg(Color::Magenta)
                    .add_modifier(Modifier::BOLD),
                app,
                Some(ClickTarget::OpenThreadsOverlay),
            );
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
        return;
    }

    // Wide / rail-visible header with interactive view tabs.
    if area.width >= 96 {
        let tabs = [
            (ViewMode::SymbolTree, "1:Symbols"),
            (ViewMode::SymbolDiff, "2:SymDiff"),
            (ViewMode::FullFileDiff, "3:FullDiff"),
        ];
        for (i, (mode, label)) in tabs.into_iter().enumerate() {
            if i > 0 {
                push_header_span(&mut spans, &mut x, area, " ".into(), Style::default(), app, None);
            }
            let active = app.view_mode == mode;
            let text = if active {
                format!("[{label}]")
            } else {
                label.to_string()
            };
            let style = if active {
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::DarkGray)
            };
            push_header_span(
                &mut spans,
                &mut x,
                area,
                text,
                style,
                app,
                Some(ClickTarget::SetView(mode)),
            );
        }
    } else {
        push_header_span(
            &mut spans,
            &mut x,
            area,
            format!("[{}]", app.view_mode.label()),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
            app,
            Some(ClickTarget::SetView(match app.view_mode {
                ViewMode::SymbolTree => ViewMode::FullFileDiff,
                ViewMode::SymbolDiff | ViewMode::FullFileDiff => ViewMode::SymbolTree,
            })),
        );
    }

    push_header_span(&mut spans, &mut x, area, " ".into(), Style::default(), app, None);

    // Contextual pill: [Changed|All u] in Symbols, or [Unified|Split |] / [Split→Unified] in Diff.
    match app.view_mode {
        ViewMode::SymbolTree => {
            let pill_start = x;
            let changed_style = if !app.show_unchanged_symbols {
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::DarkGray)
            };
            let all_style = if app.show_unchanged_symbols {
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::DarkGray)
            };
            push_header_span(&mut spans, &mut x, area, "[".into(), Style::default().fg(Color::DarkGray), app, None);
            push_header_span(&mut spans, &mut x, area, "Changed".into(), changed_style, app, None);
            push_header_span(&mut spans, &mut x, area, "|".into(), Style::default().fg(Color::DarkGray), app, None);
            push_header_span(&mut spans, &mut x, area, "All".into(), all_style, app, None);
            push_header_span(&mut spans, &mut x, area, " u]".into(), Style::default().fg(Color::DarkGray), app, None);
            let w = x.saturating_sub(pill_start);
            app.hit_map.borrow_mut().push(
                Rect::new(pill_start, area.y, w, 1),
                ClickTarget::ToggleUnchangedSymbols,
            );
        }
        ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
            if app.is_split_degraded(area.width) {
                push_header_span(
                    &mut spans,
                    &mut x,
                    area,
                    "[Split→Unified]".into(),
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                    app,
                    Some(ClickTarget::ToggleDiffLayout),
                );
            } else {
                let pill_start = x;
                let uni_style = if app.diff_layout == DiffLayout::Unified {
                    Style::default()
                        .fg(Color::Green)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::DarkGray)
                };
                let spl_style = if app.diff_layout == DiffLayout::Split {
                    Style::default()
                        .fg(Color::Green)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::DarkGray)
                };
                push_header_span(&mut spans, &mut x, area, "[".into(), Style::default().fg(Color::DarkGray), app, None);
                push_header_span(&mut spans, &mut x, area, "Unified".into(), uni_style, app, None);
                push_header_span(&mut spans, &mut x, area, "|".into(), Style::default().fg(Color::DarkGray), app, None);
                push_header_span(&mut spans, &mut x, area, "Split".into(), spl_style, app, None);
                push_header_span(&mut spans, &mut x, area, " |]".into(), Style::default().fg(Color::DarkGray), app, None);
                let w = x.saturating_sub(pill_start);
                app.hit_map.borrow_mut().push(
                    Rect::new(pill_start, area.y, w, 1),
                    ClickTarget::ToggleDiffLayout,
                );
            }
        }
    }

    push_header_span(&mut spans, &mut x, area, " ".into(), Style::default(), app, None);
    push_header_span(
        &mut spans,
        &mut x,
        area,
        scope_pill,
        Style::default().fg(Color::Yellow),
        app,
        Some(ClickTarget::OpenScopeMenu),
    );
    push_header_span(&mut spans, &mut x, area, " ".into(), Style::default(), app, None);

    let focus_label = match app.focus {
        Focus::FileRail => "● Files",
        Focus::Main => "● Main",
    };
    push_header_span(
        &mut spans,
        &mut x,
        area,
        focus_label.into(),
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
        app,
        Some(ClickTarget::ToggleFocus),
    );

    push_header_span(
        &mut spans,
        &mut x,
        area,
        format!(" · R{} {reviewed}/{total} ({pct}%)", app.state.round),
        Style::default(),
        app,
        None,
    );

    if open_threads > 0 {
        push_header_span(
            &mut spans,
            &mut x,
            area,
            format!(" · {open_threads}T"),
            Style::default()
                .fg(Color::Magenta)
                .add_modifier(Modifier::BOLD),
            app,
            Some(ClickTarget::OpenThreadsOverlay),
        );
    }

    if let Some(ref block_id) = app.state.rex.agent_block_id {
        let short = block_id
            .rsplit('-')
            .next()
            .filter(|s| s.len() >= 8)
            .map(|s| &s[s.len() - 8..])
            .unwrap_or(block_id.as_str());
        push_header_span(
            &mut spans,
            &mut x,
            area,
            format!(" · agent:{short}"),
            Style::default().fg(Color::Green),
            app,
            None,
        );
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_body(frame: &mut Frame<'_>, area: Rect, app: &App, frame_width: u16) {
    if app.is_rail_visible(area.width) {
        let rail_width = ((u32::from(area.width) * 28) / 100).clamp(24, 36) as u16;
        let panes = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(rail_width), Constraint::Min(20)])
            .split(area);

        draw_file_rail(frame, panes[0], app);
        draw_main_pane(frame, panes[1], app, frame_width);
    } else {
        draw_main_pane(frame, area, app, frame_width);
    }
}

fn draw_file_rail(frame: &mut Frame<'_>, area: Rect, app: &App) {
    app.hit_map.borrow_mut().rail_area = Some(area);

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
            Paragraph::new(" No changed files").style(Style::default().fg(Color::DarkGray)),
            inner,
        );
        return;
    }

    let visible_height = inner.height as usize;
    let scroll = compute_scroll(app.rail_index, entries.len(), visible_height);
    let total_w = inner.width as usize;

    let mut items: Vec<ListItem<'_>> = Vec::with_capacity(visible_height.min(entries.len()));

    for (vis_idx, (entry_idx, entry)) in entries
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_height)
        .enumerate()
    {
        let row_y = inner.y.saturating_add(vis_idx as u16);
        let row_rect = Rect::new(inner.x, row_y, inner.width, 1);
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

        match entry {
            RailEntry::MutedHeader(count) => {
                let caret = if app.show_muted { "▾" } else { "▸" };
                app.hit_map
                    .borrow_mut()
                    .push(row_rect, ClickTarget::RailMutedToggle { entry_idx });
                items.push(
                    ListItem::new(Line::from(vec![Span::styled(
                        format!(" {caret} Muted ({count}) [M]"),
                        Style::default()
                            .fg(Color::DarkGray)
                            .add_modifier(Modifier::ITALIC),
                    )]))
                    .style(row_style),
                );
            }
            RailEntry::Folder {
                key,
                label,
                depth,
                collapsed,
                added,
                deleted,
                reviewed_count,
                total_count,
            } => {
                app.hit_map.borrow_mut().push(
                    row_rect,
                    ClickTarget::RailFolder {
                        entry_idx,
                        key: key.clone(),
                    },
                );

                let indent = "  ".repeat(*depth);
                let caret = if *collapsed { "▸" } else { "▾" };
                let all_done = *total_count > 0 && reviewed_count == total_count;
                let (rev_icon, rev_style) = if all_done {
                    ("✓", Style::default().fg(Color::Green))
                } else {
                    ("○", Style::default().fg(Color::DarkGray))
                };

                let mut stat_parts: Vec<(String, Style)> = Vec::new();
                if *added > 0 {
                    stat_parts.push((format!("+{added}"), Style::default().fg(Color::Green)));
                }
                if *deleted > 0 {
                    stat_parts.push((format!("-{deleted}"), Style::default().fg(Color::Red)));
                }

                let right_len = stat_parts_width(&stat_parts);
                let min_gap = usize::from(right_len > 0);
                // Prefix: " {indent}{caret} {rev_icon} "
                let prefix_w = 1 + indent.chars().count() + 1 + 1 + 1 + 1;
                let avail_label = total_w
                    .saturating_sub(prefix_w + right_len + min_gap + 1)
                    .max(3);
                let display_label = truncate_ellipsis(label, avail_label);
                let used = prefix_w + display_label.chars().count() + right_len + 1;
                let pad = total_w.saturating_sub(used).max(min_gap);

                let mut spans = vec![
                    Span::raw(format!(" {indent}")),
                    Span::styled(caret, Style::default().fg(Color::Cyan)),
                    Span::raw(" "),
                    Span::styled(rev_icon, rev_style),
                    Span::raw(" "),
                    Span::styled(
                        display_label,
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(" ".repeat(pad)),
                ];
                push_stat_spans(&mut spans, stat_parts);
                spans.push(Span::raw(" "));
                items.push(ListItem::new(Line::from(spans)).style(row_style));
            }
            RailEntry::File {
                file_idx,
                depth,
                name,
            } => {
                let file = &app.diffs[*file_idx];
                let indent = "  ".repeat(*depth);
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
                    stat_parts.push((
                        format!("+{}", file.added),
                        Style::default().fg(Color::Green),
                    ));
                }
                if file.deleted > 0 {
                    stat_parts.push((format!("-{}", file.deleted), Style::default().fg(Color::Red)));
                }
                if open_t > 0 {
                    stat_parts.push((format!("[{open_t}T]"), Style::default().fg(Color::Magenta)));
                }

                let right_len = stat_parts_width(&stat_parts);
                let min_gap = usize::from(right_len > 0);
                // Layout: " {indent}{rev_icon} {status} {name}{pad}{stats} "
                let indent_w = indent.chars().count();
                let prefix_w = 1 + indent_w + 1 + 1 + 1 + 1;
                let avail_name = total_w
                    .saturating_sub(prefix_w + right_len + min_gap + 1)
                    .max(3);
                let display_name = truncate_ellipsis(name, avail_name);
                let used = prefix_w + display_name.chars().count() + right_len + 1;
                let pad = total_w.saturating_sub(used).max(min_gap);

                // Register full file row click first, then specific checkmark column on top.
                {
                    let mut map = app.hit_map.borrow_mut();
                    map.push(
                        row_rect,
                        ClickTarget::RailFileSelect {
                            entry_idx,
                            file_idx: *file_idx,
                        },
                    );
                    let rev_x = inner.x.saturating_add((1 + indent_w) as u16);
                    if rev_x < inner.x.saturating_add(inner.width) {
                        map.push(
                            Rect::new(rev_x, row_y, 2.min(inner.x + inner.width - rev_x), 1),
                            ClickTarget::RailFileToggleReviewed {
                                entry_idx,
                                file_idx: *file_idx,
                            },
                        );
                    }
                }

                let mut spans = vec![
                    Span::raw(format!(" {indent}")),
                    Span::styled(rev_icon, rev_style),
                    Span::raw(" "),
                    Span::styled(file.status.code(), status_file_style(file)),
                    Span::raw(" "),
                    Span::raw(display_name),
                    Span::raw(" ".repeat(pad)),
                ];
                push_stat_spans(&mut spans, stat_parts);
                spans.push(Span::raw(" "));
                items.push(ListItem::new(Line::from(spans)).style(row_style));
            }
        }
    }

    frame.render_widget(List::new(items), inner);
}

fn stat_parts_width(parts: &[(String, Style)]) -> usize {
    parts.iter().map(|(s, _)| s.chars().count()).sum::<usize>() + parts.len().saturating_sub(1)
}

fn push_stat_spans(spans: &mut Vec<Span<'static>>, parts: Vec<(String, Style)>) {
    for (i, (text, style)) in parts.into_iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(text, style));
    }
}

fn draw_main_pane(frame: &mut Frame<'_>, area: Rect, app: &App, frame_width: u16) {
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
            draw_brief_banner(frame, chunks[0], app, brief, app.brief_expanded);
        }
        draw_viewport(frame, chunks[1], app, frame_width);
    } else {
        draw_viewport(frame, area, app, frame_width);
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

fn draw_brief_banner(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    brief: &ReviewBrief,
    expanded: bool,
) {
    app.hit_map
        .borrow_mut()
        .push(Rect::new(area.x, area.y, area.width, 1), ClickTarget::ToggleBrief);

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

fn draw_viewport(frame: &mut Frame<'_>, area: Rect, app: &App, frame_width: u16) {
    app.hit_map.borrow_mut().main_area = Some(area);

    let focused = app.focus == Focus::Main;
    let border_style = if focused {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };

    let layout_tag = if matches!(app.view_mode, ViewMode::SymbolDiff | ViewMode::FullFileDiff) {
        if app.is_split_degraded(frame_width) {
            " · Split→Unified"
        } else if app.effective_diff_layout(frame_width) == DiffLayout::Split {
            " · Split"
        } else {
            ""
        }
    } else {
        ""
    };

    let title = match (app.view_mode, app.active_file(), app.active_symbol()) {
        (_, None, _) => format!(" Rex Scope · {} ", app.scope_pill_label()),
        (ViewMode::SymbolTree, Some(file), _) => {
            let changed = file.changed_symbol_count();
            format!(
                " Symbols · {} ({changed} changed, +{} -{}) ",
                file.path, file.added, file.deleted
            )
        }
        (ViewMode::SymbolDiff, Some(file), Some(sym)) => format!(
            " {} · {} (L{}–{}){layout_tag} [Esc: tree] ",
            file.path, sym.id, sym.start_line, sym.end_line
        ),
        (ViewMode::FullFileDiff, Some(file), _) => format!(
            " Full Diff · {} (+{} -{}){layout_tag} ",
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

    if app.diffs.is_empty() {
        draw_empty_state_card(frame, inner, app);
        return;
    }

    match app.view_mode {
        ViewMode::SymbolTree => draw_symbol_tree(frame, inner, app, focused),
        ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
            draw_diff_rows(frame, inner, app, focused, frame_width);
        }
    }
}

fn draw_empty_state_card(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let lines = vec![
        Line::raw(""),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                format!("No changed files in `{}` scope.", app.scope_pill_label()),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::raw(""),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("v", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw("         Open scope menu (branch, uncommitted, recent commits)"),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("B", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw("         Compare against another branch"),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("C", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw("         Pick a specific commit to review"),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("r", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw("         Reload diffs and review state"),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "Shift+Tab",
                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" Cycle diff scope"),
        ]),
    ];

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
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
        draw_empty_state_card(frame, area, app);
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

    let rows = app.symbol_tree_rows();
    let cursor = app.symbol_row_cursor.min(rows.len().saturating_sub(1));
    let active_thread_id = rows.get(cursor).and_then(|r| r.thread_id());

    // Bottom preview ONLY when the active symbol is NOT currently expanded in place.
    let show_preview = area.width >= 82
        && area.height >= 16
        && app.active_symbol().is_some()
        && !app.is_active_symbol_expanded();
    let (tree_area, preview_area) = if show_preview {
        let desired = (rows.len() + 1) as u16;
        let max_tree = (area.height * 45 / 100).max(6);
        let tree_h = desired.clamp(5, max_tree);
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(tree_h), Constraint::Min(6)])
            .split(area);
        (chunks[0], Some(chunks[1]))
    } else {
        (area, None)
    };

    let visible_height = tree_area.height as usize;
    let scroll = compute_scroll(cursor, rows.len(), visible_height.max(1));
    let total_w = tree_area.width as usize;

    let mut items: Vec<ListItem<'_>> = Vec::with_capacity(visible_height.min(rows.len()));

    for (vis_idx, (row_idx, row)) in rows
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_height.max(1))
        .enumerate()
    {
        let row_y = tree_area.y.saturating_add(vis_idx as u16);
        let row_rect = Rect::new(tree_area.x, row_y, tree_area.width, 1);
        let selected = row_idx == cursor;

        match row {
            SymbolTreeRow::SymbolHeader { sym_idx, expanded } => {
                let sym = &file.symbols[*sym_idx];
                let key = review_key(&file.path, Some(&sym.id));
                let reviewed = app.state.is_reviewed(&key, &sym.span_hash);
                let sym_threads: Vec<&ReviewThread> = app
                    .threads_for_symbol(&file.path, sym)
                    .into_iter()
                    .filter(|t| t.status != ThreadStatus::Resolved)
                    .collect();

                let pointer = if selected { "›" } else { " " };
                let caret = if *expanded { "▾" } else { "▸" };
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
                    right_spans.push((
                        format!("{line_span:>9}"),
                        Style::default().fg(Color::DarkGray),
                    ));
                }

                let sep_w = if compact { 1 } else { 2 };
                let right_w: usize = right_spans
                    .iter()
                    .map(|(s, _)| s.chars().count())
                    .sum::<usize>()
                    + right_spans.len().saturating_sub(1) * sep_w
                    + 1;
                // Prefix: " {pointer}{caret} {rev_icon} {tree_prefix}{kind_col} "
                let left_prefix_w =
                    1 + 1 + 1 + 1 + 1 + 1 + tree_prefix.chars().count() + kind_col.chars().count() + 1;
                let avail_sig = total_w.saturating_sub(left_prefix_w + right_w + 1).max(8);
                let display_sig = truncate_ellipsis(&sig_clean, avail_sig);
                let pad = total_w
                    .saturating_sub(left_prefix_w + display_sig.chars().count() + right_w)
                    .max(1);

                // Hit regions: whole row select -> caret expand -> checkmark toggle.
                {
                    let mut map = app.hit_map.borrow_mut();
                    map.push(
                        row_rect,
                        ClickTarget::SymbolSelectHeader {
                            row_idx,
                            sym_idx: *sym_idx,
                        },
                    );
                    map.push(
                        Rect::new(tree_area.x.saturating_add(1), row_y, 2, 1),
                        ClickTarget::SymbolToggleExpand {
                            row_idx,
                            sym_idx: *sym_idx,
                        },
                    );
                    map.push(
                        Rect::new(tree_area.x.saturating_add(4), row_y, 2, 1),
                        ClickTarget::SymbolToggleReviewed {
                            row_idx,
                            sym_idx: *sym_idx,
                        },
                    );
                }

                let sig_style = if sym.change == SymbolChange::Unchanged {
                    Style::default().fg(Color::DarkGray)
                } else {
                    Style::default().add_modifier(Modifier::BOLD)
                };

                let mut spans = vec![
                    Span::raw(" "),
                    Span::styled(pointer, Style::default().fg(Color::Cyan)),
                    Span::styled(caret, Style::default().fg(Color::Cyan)),
                    Span::raw(" "),
                    Span::styled(rev_icon, rev_style),
                    Span::raw(" "),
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

                items.push(ListItem::new(Line::from(spans)).style(row_style));
            }
            SymbolTreeRow::CodeLine {
                kind,
                old_line,
                new_line,
                text,
                emphasis,
                ..
            } => {
                let gutter_w: u16 = 15; // "  {ptr}{old:4} {new:4} │ {sigil} "
                {
                    let mut map = app.hit_map.borrow_mut();
                    map.push(row_rect, ClickTarget::SymbolCodeLineSelect { row_idx });
                    map.push(
                        Rect::new(tree_area.x, row_y, gutter_w.min(tree_area.width), 1),
                        ClickTarget::SymbolCodeLineGutter { row_idx },
                    );
                }

                let chips = if selected && focused && total_w >= 56 {
                    Some((
                        ClickTarget::SymbolCodeLineComment { row_idx },
                        ClickTarget::SymbolCodeLineExplain { row_idx },
                    ))
                } else {
                    None
                };

                let line = render_unified_code_line(
                    app,
                    &file.path,
                    "  ",
                    *kind,
                    *old_line,
                    *new_line,
                    text,
                    emphasis.clone(),
                    selected,
                    focused,
                    tree_area,
                    row_y,
                    chips,
                );
                items.push(ListItem::new(line));
            }
            SymbolTreeRow::ThreadHeader { thread_id, .. } => {
                app.hit_map
                    .borrow_mut()
                    .push(row_rect, ClickTarget::SymbolThreadRow { row_idx });
                let show_hints = active_thread_id == Some(thread_id.as_str());
                let line = render_thread_header_line(app, thread_id, "    ", show_hints);
                items.push(ListItem::new(line).style(thread_row_selection_style(selected, focused)));
            }
            SymbolTreeRow::ThreadBody { text, .. } => {
                app.hit_map
                    .borrow_mut()
                    .push(row_rect, ClickTarget::SymbolThreadRow { row_idx });
                let line = Line::from(vec![
                    Span::styled("    │ ", Style::default().fg(Color::Magenta)),
                    Span::raw(text.clone()),
                ]);
                items.push(ListItem::new(line).style(thread_row_selection_style(selected, focused)));
            }
            SymbolTreeRow::ThreadSuggestion { text, .. } => {
                app.hit_map
                    .borrow_mut()
                    .push(row_rect, ClickTarget::SymbolThreadRow { row_idx });
                let line = Line::from(vec![
                    Span::styled("    │ +suggest: ", Style::default().fg(Color::Green)),
                    Span::styled(text.clone(), Style::default().fg(Color::Green)),
                ]);
                items.push(ListItem::new(line).style(thread_row_selection_style(selected, focused)));
            }
            SymbolTreeRow::ThreadReply {
                author,
                round,
                text,
                ..
            } => {
                app.hit_map
                    .borrow_mut()
                    .push(row_rect, ClickTarget::SymbolThreadRow { row_idx });
                let line = render_thread_reply_line(*author, *round, text, "    ");
                items.push(ListItem::new(line).style(thread_row_selection_style(selected, focused)));
            }
            SymbolTreeRow::UnchangedToggle {
                hidden_count,
                showing_all,
            } => {
                app.hit_map
                    .borrow_mut()
                    .push(row_rect, ClickTarget::SymbolUnchangedToggle);
                let label = if *showing_all {
                    "▾ showing all symbols  (Enter/u to hide unchanged)".to_string()
                } else {
                    format!("▸ {hidden_count} unchanged symbols hidden  (Enter/u to show)")
                };
                let style = if selected && focused {
                    Style::default()
                        .bg(Color::Blue)
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                        .fg(Color::DarkGray)
                        .add_modifier(Modifier::ITALIC)
                };
                items.push(
                    ListItem::new(Line::from(vec![
                        Span::raw("     "),
                        Span::styled(label, style),
                    ]))
                    .style(if selected && !focused {
                        Style::default().add_modifier(Modifier::REVERSED)
                    } else {
                        Style::default()
                    }),
                );
            }
        }
    }

    frame.render_widget(List::new(items), tree_area);

    if let (Some(p_area), Some(sym)) = (preview_area, app.active_symbol()) {
        let preview_title = format!(
            " Preview · {} (L{}–{}) [Enter/l: expand · 2: sym diff · f: file] ",
            sym.id, sym.start_line, sym.end_line
        );
        let preview_block = Block::default()
            .title(preview_title)
            .borders(Borders::TOP)
            .border_style(Style::default().fg(Color::DarkGray));
        let preview_inner = preview_block.inner(p_area);
        frame.render_widget(preview_block, p_area);

        let preview_rows = app.preview_diff_rows_for_active_symbol();
        draw_diff_row_slice(
            frame,
            preview_inner,
            app,
            &preview_rows,
            None,
            false,
            false,
        );
    }
}

fn draw_diff_rows(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    focused: bool,
    frame_width: u16,
) {
    if app.effective_diff_layout(frame_width) == DiffLayout::Split {
        let split_rows = app.split_diff_rows();
        let cursor = app.diff_cursor.min(split_rows.len().saturating_sub(1));
        draw_split_diff_rows(frame, area, app, &split_rows, cursor, focused);
    } else {
        let rows = app.diff_rows();
        let cursor = app.diff_cursor.min(rows.len().saturating_sub(1));
        draw_diff_row_slice(frame, area, app, &rows, Some(cursor), focused, true);
    }
}

fn draw_diff_row_slice(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    rows: &[DiffRow],
    cursor: Option<usize>,
    focused: bool,
    record_hits: bool,
) {
    let visible_height = area.height as usize;
    let scroll = cursor.map_or(0, |c| compute_scroll(c, rows.len(), visible_height));
    let file_path = app
        .active_file()
        .map(|f| f.path.as_str())
        .unwrap_or("");
    let active_thread_id = cursor.and_then(|c| rows.get(c).and_then(|r| r.thread_id()));
    let total_w = area.width as usize;

    let mut items: Vec<ListItem<'_>> = Vec::with_capacity(visible_height.min(rows.len()));

    for (vis_idx, (row_idx, row)) in rows
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_height)
        .enumerate()
    {
        let row_y = area.y.saturating_add(vis_idx as u16);
        let row_rect = Rect::new(area.x, row_y, area.width, 1);
        let selected = cursor == Some(row_idx);

        match row {
            DiffRow::HunkHeader { text, .. } => {
                let line = Line::from(vec![
                    Span::raw(" "),
                    Span::styled(
                        text.clone(),
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::DIM),
                    ),
                ]);
                items.push(ListItem::new(line).style(thread_row_selection_style(selected, focused)));
            }
            DiffRow::ContextGap {
                gap_id,
                new_start,
                line_count,
                ..
            } => {
                if record_hits {
                    app.hit_map.borrow_mut().push(
                        row_rect,
                        ClickTarget::DiffContextGap {
                            row_idx,
                            gap_id: gap_id.clone(),
                        },
                    );
                }
                let end_ln = new_start.saturating_add((*line_count as u32).saturating_sub(1));
                let label = format!(
                    " ┈┈ ↕ Expand {line_count} unchanged line(s) (L{new_start}–{end_ln}) [Enter/e · E: all] ┈┈"
                );
                let style = if selected && focused {
                    Style::default()
                        .bg(Color::Blue)
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::DIM)
                };
                items.push(ListItem::new(Line::from(Span::styled(label, style))));
            }
            DiffRow::Line {
                kind,
                old_line,
                new_line,
                text,
                emphasis,
                ..
            } => {
                let gutter_w: u16 = 13; // "{ptr}{old:4} {new:4} │ {sigil} "
                if record_hits {
                    let mut map = app.hit_map.borrow_mut();
                    map.push(row_rect, ClickTarget::DiffLineSelect { row_idx });
                    map.push(
                        Rect::new(area.x, row_y, gutter_w.min(area.width), 1),
                        ClickTarget::DiffLineGutter {
                            row_idx,
                            prefer_left: false,
                        },
                    );
                }
                let chips = if record_hits && selected && focused && total_w >= 56 {
                    Some((
                        ClickTarget::DiffLineComment { row_idx },
                        ClickTarget::DiffLineExplain { row_idx },
                    ))
                } else {
                    None
                };

                let line = render_unified_code_line(
                    app,
                    file_path,
                    "",
                    *kind,
                    *old_line,
                    *new_line,
                    text,
                    emphasis.clone(),
                    selected,
                    focused,
                    area,
                    row_y,
                    chips,
                );
                items.push(ListItem::new(line));
            }
            DiffRow::ThreadHeader { thread_id } => {
                if record_hits {
                    app.hit_map
                        .borrow_mut()
                        .push(row_rect, ClickTarget::DiffThreadRow { row_idx });
                }
                let show_hints = active_thread_id == Some(thread_id.as_str());
                let line = render_thread_header_line(app, thread_id, "  ", show_hints);
                items.push(ListItem::new(line).style(thread_row_selection_style(selected, focused)));
            }
            DiffRow::ThreadBody { text, .. } => {
                if record_hits {
                    app.hit_map
                        .borrow_mut()
                        .push(row_rect, ClickTarget::DiffThreadRow { row_idx });
                }
                let line = Line::from(vec![
                    Span::styled("  │ ", Style::default().fg(Color::Magenta)),
                    Span::raw(text.clone()),
                ]);
                items.push(ListItem::new(line).style(thread_row_selection_style(selected, focused)));
            }
            DiffRow::ThreadSuggestion { text, .. } => {
                if record_hits {
                    app.hit_map
                        .borrow_mut()
                        .push(row_rect, ClickTarget::DiffThreadRow { row_idx });
                }
                let line = Line::from(vec![
                    Span::styled("  │ +suggest: ", Style::default().fg(Color::Green)),
                    Span::styled(text.clone(), Style::default().fg(Color::Green)),
                ]);
                items.push(ListItem::new(line).style(thread_row_selection_style(selected, focused)));
            }
            DiffRow::ThreadReply {
                author,
                round,
                text,
                ..
            } => {
                if record_hits {
                    app.hit_map
                        .borrow_mut()
                        .push(row_rect, ClickTarget::DiffThreadRow { row_idx });
                }
                let line = render_thread_reply_line(*author, *round, text, "  ");
                items.push(ListItem::new(line).style(thread_row_selection_style(selected, focused)));
            }
            DiffRow::EmptyNotice(msg) => {
                items.push(ListItem::new(Line::from(Span::styled(
                    format!(" {msg}"),
                    Style::default().fg(Color::DarkGray),
                ))));
            }
        }
    }

    frame.render_widget(List::new(items), area);
}

fn draw_split_diff_rows(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    rows: &[SplitRow],
    cursor: usize,
    focused: bool,
) {
    let visible_height = area.height as usize;
    let scroll = compute_scroll(cursor, rows.len(), visible_height);
    let file_path = app.active_file().map(|f| f.path.as_str()).unwrap_or("");
    let active_thread_id = rows.get(cursor).and_then(|r| r.thread_id());

    let sep_w: usize = 3; // " │ "
    let total_w = area.width as usize;
    let left_w = total_w.saturating_sub(sep_w) / 2;
    let right_w = total_w.saturating_sub(sep_w + left_w);

    let mut items: Vec<ListItem<'_>> = Vec::with_capacity(visible_height.min(rows.len()));

    for (vis_idx, (row_idx, row)) in rows
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_height)
        .enumerate()
    {
        let row_y = area.y.saturating_add(vis_idx as u16);
        let row_rect = Rect::new(area.x, row_y, area.width, 1);
        let selected = row_idx == cursor;

        match row {
            SplitRow::Full(inner_row) => match inner_row {
                DiffRow::HunkHeader { text, .. } => {
                    let line = Line::from(vec![
                        Span::raw(" "),
                        Span::styled(
                            text.clone(),
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::DIM),
                        ),
                    ]);
                    items.push(
                        ListItem::new(line).style(thread_row_selection_style(selected, focused)),
                    );
                }
                DiffRow::ContextGap {
                    gap_id,
                    new_start,
                    line_count,
                    ..
                } => {
                    app.hit_map.borrow_mut().push(
                        row_rect,
                        ClickTarget::DiffContextGap {
                            row_idx,
                            gap_id: gap_id.clone(),
                        },
                    );
                    let end_ln = new_start.saturating_add((*line_count as u32).saturating_sub(1));
                    let label = format!(
                        " ┈┈ ↕ Expand {line_count} unchanged line(s) (L{new_start}–{end_ln}) [Enter/e · E: all] ┈┈"
                    );
                    let style = if selected && focused {
                        Style::default()
                            .bg(Color::Blue)
                            .fg(Color::White)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::DIM)
                    };
                    items.push(ListItem::new(Line::from(Span::styled(label, style))));
                }
                DiffRow::ThreadHeader { thread_id } => {
                    app.hit_map
                        .borrow_mut()
                        .push(row_rect, ClickTarget::DiffThreadRow { row_idx });
                    let show_hints = active_thread_id == Some(thread_id.as_str());
                    let line = render_thread_header_line(app, thread_id, "  ", show_hints);
                    items.push(
                        ListItem::new(line).style(thread_row_selection_style(selected, focused)),
                    );
                }
                DiffRow::ThreadBody { text, .. } => {
                    app.hit_map
                        .borrow_mut()
                        .push(row_rect, ClickTarget::DiffThreadRow { row_idx });
                    let line = Line::from(vec![
                        Span::styled("  │ ", Style::default().fg(Color::Magenta)),
                        Span::raw(text.clone()),
                    ]);
                    items.push(
                        ListItem::new(line).style(thread_row_selection_style(selected, focused)),
                    );
                }
                DiffRow::ThreadSuggestion { text, .. } => {
                    app.hit_map
                        .borrow_mut()
                        .push(row_rect, ClickTarget::DiffThreadRow { row_idx });
                    let line = Line::from(vec![
                        Span::styled("  │ +suggest: ", Style::default().fg(Color::Green)),
                        Span::styled(text.clone(), Style::default().fg(Color::Green)),
                    ]);
                    items.push(
                        ListItem::new(line).style(thread_row_selection_style(selected, focused)),
                    );
                }
                DiffRow::ThreadReply {
                    author,
                    round,
                    text,
                    ..
                } => {
                    app.hit_map
                        .borrow_mut()
                        .push(row_rect, ClickTarget::DiffThreadRow { row_idx });
                    let line = render_thread_reply_line(*author, *round, text, "  ");
                    items.push(
                        ListItem::new(line).style(thread_row_selection_style(selected, focused)),
                    );
                }
                DiffRow::EmptyNotice(msg) => {
                    items.push(ListItem::new(Line::from(Span::styled(
                        format!(" {msg}"),
                        Style::default().fg(Color::DarkGray),
                    ))));
                }
                DiffRow::Line { .. } => {}
            },
            SplitRow::Pair { left, right } => {
                {
                    let mut map = app.hit_map.borrow_mut();
                    map.push(row_rect, ClickTarget::DiffLineSelect { row_idx });
                    if left.is_some() {
                        map.push(
                            Rect::new(area.x, row_y, 8.min(left_w as u16), 1),
                            ClickTarget::DiffLineGutter {
                                row_idx,
                                prefer_left: true,
                            },
                        );
                    }
                    if right.is_some() {
                        let rx = area.x.saturating_add((left_w + sep_w) as u16);
                        map.push(
                            Rect::new(rx, row_y, 8.min(right_w as u16), 1),
                            ClickTarget::DiffLineGutter {
                                row_idx,
                                prefer_left: false,
                            },
                        );
                    }
                }

                let mut spans = render_split_side(
                    app,
                    file_path,
                    left.as_ref(),
                    left_w,
                    selected,
                    focused,
                    true,
                );
                spans.push(Span::styled(" │ ", Style::default().fg(Color::DarkGray)));

                let show_chips = selected && focused && right_w >= 34;
                let right_code_w = if show_chips {
                    right_w.saturating_sub(24)
                } else {
                    right_w
                };
                spans.extend(render_split_side(
                    app,
                    file_path,
                    right.as_ref(),
                    right_code_w,
                    selected,
                    focused,
                    false,
                ));

                if show_chips {
                    let chip_x = area
                        .x
                        .saturating_add((left_w + sep_w + right_code_w) as u16);
                    push_inline_action_chips(
                        &mut spans,
                        app,
                        chip_x,
                        row_y,
                        ClickTarget::DiffLineComment { row_idx },
                        ClickTarget::DiffLineExplain { row_idx },
                    );
                }

                items.push(ListItem::new(Line::from(spans)));
            }
        }
    }

    frame.render_widget(List::new(items), area);
}

#[allow(clippy::too_many_arguments)]
fn render_unified_code_line(
    app: &App,
    file_path: &str,
    lead_indent: &str,
    kind: DiffLineKind,
    old_line: Option<u32>,
    new_line: Option<u32>,
    text: &str,
    emphasis: Option<Range<usize>>,
    selected: bool,
    focused: bool,
    area: Rect,
    row_y: u16,
    chips: Option<(ClickTarget, ClickTarget)>,
) -> Line<'static> {
    let base_bg = diff_base_bg(kind, selected, focused);
    let emph_bg = diff_emphasis_bg(kind);

    let pointer = if selected && focused { "▸" } else { " " };
    let old_s = old_line.map_or_else(|| "    ".into(), |n| format!("{n:>4}"));
    let new_s = new_line.map_or_else(|| "    ".into(), |n| format!("{n:>4}"));
    let (sigil, sigil_fg) = match kind {
        DiffLineKind::Add => ("+", Color::Green),
        DiffLineKind::Delete => ("-", Color::Red),
        DiffLineKind::Context => (" ", Color::DarkGray),
    };

    let mut gutter_style = Style::default().fg(Color::DarkGray);
    let mut sigil_style = Style::default().fg(sigil_fg);
    if matches!(kind, DiffLineKind::Add | DiffLineKind::Delete) {
        sigil_style = sigil_style.add_modifier(Modifier::BOLD);
    }
    if let Some(bg) = base_bg {
        gutter_style = gutter_style.bg(bg);
        sigil_style = sigil_style.bg(bg);
    }

    let mut ptr_style = Style::default().fg(Color::Cyan);
    if let Some(bg) = base_bg {
        ptr_style = ptr_style.bg(bg);
    }

    let mut spans: Vec<Span<'static>> = vec![
        Span::styled(lead_indent.to_string(), gutter_style),
        Span::styled(pointer.to_string(), ptr_style),
        Span::styled(format!("{old_s} {new_s} │ "), gutter_style),
        Span::styled(format!("{sigil} "), sigil_style),
    ];

    let gutter_chars = lead_indent.chars().count() + 1 + 4 + 1 + 4 + 3 + 2;
    let total_w = area.width as usize;
    let chip_w = if chips.is_some() { 24 } else { 0 };
    let code_budget = total_w.saturating_sub(gutter_chars + chip_w);

    let styled = highlight_code_line(app, file_path, kind, new_line, text, emphasis);
    let code_spans = styled_spans_to_ratatui(&styled, base_bg, emph_bg);
    let fitted = clip_and_pad_spans(code_spans, code_budget, base_bg);
    spans.extend(fitted);

    if let Some((comment_target, explain_target)) = chips {
        let chip_x = area.x.saturating_add((gutter_chars + code_budget) as u16);
        push_inline_action_chips(
            &mut spans,
            app,
            chip_x,
            row_y,
            comment_target,
            explain_target,
        );
    }

    if selected && !focused {
        Line::from(spans).style(Style::default().add_modifier(Modifier::REVERSED))
    } else {
        Line::from(spans)
    }
}

fn push_inline_action_chips(
    spans: &mut Vec<Span<'static>>,
    app: &App,
    start_x: u16,
    row_y: u16,
    comment_target: ClickTarget,
    explain_target: ClickTarget,
) {
    // " [c:Comment] [x:Explain]" -> 1 + 11 + 1 + 11 = 24 chars
    let mut map = app.hit_map.borrow_mut();
    map.push(Rect::new(start_x.saturating_add(1), row_y, 11, 1), comment_target);
    map.push(
        Rect::new(start_x.saturating_add(13), row_y, 11, 1),
        explain_target,
    );

    spans.push(Span::raw(" "));
    spans.push(Span::styled(
        "[c:Comment]",
        Style::default()
            .fg(Color::Black)
            .bg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::raw(" "));
    spans.push(Span::styled(
        "[x:Explain]",
        Style::default()
            .fg(Color::Black)
            .bg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    ));
}

fn render_split_side(
    app: &App,
    file_path: &str,
    side: Option<&SplitSide>,
    width: usize,
    selected: bool,
    focused: bool,
    is_left: bool,
) -> Vec<Span<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let Some(s) = side else {
        let mut style = Style::default().fg(Color::DarkGray);
        if selected && focused {
            style = style.bg(CTX_SEL_BG);
        }
        return vec![Span::styled(" ".repeat(width), style)];
    };

    let base_bg = diff_base_bg(s.kind, selected, focused);
    let emph_bg = diff_emphasis_bg(s.kind);

    let pointer = if selected && focused && is_left {
        "▸"
    } else {
        " "
    };
    let ln_str = s
        .line_no
        .map_or_else(|| "    ".into(), |n| format!("{n:>4}"));
    let (sigil, sigil_fg) = match s.kind {
        DiffLineKind::Add => ("+", Color::Green),
        DiffLineKind::Delete => ("-", Color::Red),
        DiffLineKind::Context => (" ", Color::DarkGray),
    };

    let mut gutter_style = Style::default().fg(Color::DarkGray);
    let mut sigil_style = Style::default().fg(sigil_fg);
    if matches!(s.kind, DiffLineKind::Add | DiffLineKind::Delete) {
        sigil_style = sigil_style.add_modifier(Modifier::BOLD);
    }
    let mut ptr_style = Style::default().fg(Color::Cyan);
    if let Some(bg) = base_bg {
        gutter_style = gutter_style.bg(bg);
        sigil_style = sigil_style.bg(bg);
        ptr_style = ptr_style.bg(bg);
    }

    // Gutter: "{pointer}{ln:4} {sigil} " = 8 chars
    let gutter_w = 8usize;
    let code_w = width.saturating_sub(gutter_w);

    let line_for_hl = if s.kind == DiffLineKind::Delete {
        None
    } else {
        s.line_no
    };
    let styled = highlight_code_line(
        app,
        file_path,
        s.kind,
        line_for_hl,
        &s.text,
        s.emphasis.clone(),
    );
    let code_spans = styled_spans_to_ratatui(&styled, base_bg, emph_bg);

    let mut spans = vec![
        Span::styled(pointer.to_string(), ptr_style),
        Span::styled(format!("{ln_str} "), gutter_style),
        Span::styled(format!("{sigil} "), sigil_style),
    ];
    spans.extend(clip_and_pad_spans(code_spans, code_w, base_bg));
    spans
}

fn highlight_code_line(
    app: &App,
    file_path: &str,
    kind: DiffLineKind,
    new_line: Option<u32>,
    text: &str,
    emphasis: Option<Range<usize>>,
) -> Vec<StyledSpan> {
    if kind != DiffLineKind::Delete
        && let Some(hl) = app.file_highlights_cache.get(file_path)
    {
        return hl.highlight_line(new_line, text, emphasis, file_path);
    }
    highlight::highlight_standalone_line(file_path, text, emphasis)
}

fn token_style(kind: TokenKind) -> Style {
    match kind {
        TokenKind::Keyword => Style::default().fg(Color::Magenta),
        TokenKind::Type => Style::default().fg(Color::Yellow),
        TokenKind::Function => Style::default().fg(Color::Cyan),
        TokenKind::String => Style::default().fg(Color::LightGreen),
        TokenKind::Comment => Style::default()
            .fg(Color::DarkGray)
            .add_modifier(Modifier::ITALIC),
        TokenKind::Number => Style::default().fg(Color::LightMagenta),
        TokenKind::Attribute => Style::default().fg(Color::LightBlue),
        TokenKind::Operator => Style::default().fg(Color::Gray),
        TokenKind::Plain => Style::default(),
    }
}

fn diff_base_bg(kind: DiffLineKind, selected: bool, focused: bool) -> Option<Color> {
    if selected && focused {
        Some(match kind {
            DiffLineKind::Add => ADD_SEL_BG,
            DiffLineKind::Delete => DEL_SEL_BG,
            DiffLineKind::Context => CTX_SEL_BG,
        })
    } else {
        match kind {
            DiffLineKind::Add => Some(ADD_BG),
            DiffLineKind::Delete => Some(DEL_BG),
            DiffLineKind::Context => None,
        }
    }
}

fn diff_emphasis_bg(kind: DiffLineKind) -> Option<Color> {
    match kind {
        DiffLineKind::Add => Some(ADD_EMPH_BG),
        DiffLineKind::Delete => Some(DEL_EMPH_BG),
        DiffLineKind::Context => None,
    }
}

fn styled_spans_to_ratatui(
    styled: &[StyledSpan],
    base_bg: Option<Color>,
    emph_bg: Option<Color>,
) -> Vec<Span<'static>> {
    styled
        .iter()
        .map(|sp| {
            let mut st = token_style(sp.kind);
            if sp.emphasized {
                if let Some(bg) = emph_bg {
                    st = st.bg(bg);
                }
                st = st.add_modifier(Modifier::BOLD);
            } else if let Some(bg) = base_bg {
                st = st.bg(bg);
            }
            let expanded = sp.text.replace('\t', "    ");
            Span::styled(expanded, st)
        })
        .collect()
}

fn clip_and_pad_spans(
    spans: Vec<Span<'static>>,
    max_width: usize,
    fill_bg: Option<Color>,
) -> Vec<Span<'static>> {
    if max_width == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(spans.len() + 1);
    let mut used = 0usize;

    for sp in spans {
        if used >= max_width {
            break;
        }
        let remain = max_width - used;
        let len = sp.content.chars().count();
        if len <= remain {
            used += len;
            out.push(sp);
        } else {
            let truncated: String = if remain > 1 {
                let mut s: String = sp.content.chars().take(remain - 1).collect();
                s.push('…');
                s
            } else {
                "…".to_string()
            };
            used = max_width;
            out.push(Span::styled(truncated, sp.style));
            break;
        }
    }

    if used < max_width {
        let mut pad_style = Style::default();
        if let Some(bg) = fill_bg {
            pad_style = pad_style.bg(bg);
        }
        out.push(Span::styled(" ".repeat(max_width - used), pad_style));
    }

    out
}

fn render_thread_header_line(
    app: &App,
    thread_id: &str,
    indent: &str,
    show_hints: bool,
) -> Line<'static> {
    if let Some(t) = app
        .state
        .threads
        .iter()
        .find(|t| t.id.as_str() == thread_id)
    {
        let mut spans = vec![
            Span::styled(format!("{indent}┌─ "), Style::default().fg(Color::Magenta)),
            Span::styled(
                format!("[{}] ", t.id),
                Style::default()
                    .fg(Color::Magenta)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("{} ", t.intent.label()), intent_style(t.intent)),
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
        if show_hints {
            spans.push(Span::styled(
                "   a:resolve  R:reopen  A:apply",
                Style::default().fg(Color::DarkGray),
            ));
        }
        Line::from(spans)
    } else {
        Line::from(format!("{indent}┌─ [{thread_id}]"))
    }
}

fn render_thread_reply_line(
    author: ReplyAuthor,
    round: u32,
    text: &str,
    indent: &str,
) -> Line<'static> {
    let (who, who_style) = match author {
        ReplyAuthor::Agent => ("agent", Style::default().fg(Color::Cyan)),
        ReplyAuthor::Human => ("human", Style::default().fg(Color::Yellow)),
    };
    Line::from(vec![
        Span::styled(format!("{indent}└─ "), Style::default().fg(Color::Magenta)),
        Span::styled(format!("[{who} R{round}] "), who_style),
        Span::raw(text.to_string()),
    ])
}

fn thread_row_selection_style(selected: bool, focused: bool) -> Style {
    if selected && focused {
        Style::default().bg(Color::DarkGray).fg(Color::White)
    } else if selected {
        Style::default().add_modifier(Modifier::REVERSED)
    } else {
        Style::default()
    }
}

fn draw_footer(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let text = if let Some(ref msg) = app.status_message {
        Line::from(vec![
            Span::styled(" ● ", Style::default().fg(Color::Yellow)),
            Span::raw(msg.as_str()),
            Span::styled("   [?:help  q:quit]", Style::default().fg(Color::DarkGray)),
        ])
    } else if area.width < NARROW_WIDTH_THRESHOLD {
        let hint = match app.view_mode {
            ViewMode::SymbolTree => " j/k:move l/Enter:expand f:file c:comment v:scope ?:help",
            ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
                " j/k:move e:gap |:split c:comment n/N:thread Esc:tree ?:help"
            }
        };
        Line::from(Span::styled(hint, Style::default().fg(Color::DarkGray)))
    } else {
        let hint = match (app.focus, app.view_mode) {
            (Focus::FileRail, _) => {
                " j/k:move h/l:folder Enter:open Space:mark file v:scope B:branch C:commit Tab:main ?:help"
            }
            (Focus::Main, ViewMode::SymbolTree) => {
                " j/k:move Enter/l:expand h:collapse f:file 2:diff c/x:comment Space:✓ u:all v:scope ?:help"
            }
            (Focus::Main, ViewMode::SymbolDiff | ViewMode::FullFileDiff) => {
                " j/k:move |:split e/E:context c/x:comment n/N:thread V:mark file v:scope Esc:tree ?:help"
            }
        };
        Line::from(Span::styled(hint, Style::default().fg(Color::DarkGray)))
    };
    frame.render_widget(Paragraph::new(text), area);
}

fn draw_composer_modal(frame: &mut Frame<'_>, area: Rect, app: &App, comp: &ComposerState) {
    let height = if comp.is_suggestion() { 13 } else { 10 };
    let modal = centered_rect(area, 84, height);
    app.hit_map.borrow_mut().overlay_modal_area = Some(modal);
    frame.render_widget(Clear, modal);

    let (title, quote_line, hint) = match &comp.mode {
        ComposerMode::NewThread {
            anchor,
            intent,
            line_kind,
        } => {
            let loc = match &anchor.symbol_path {
                Some(sym) => format!("{}:{} ({sym})", anchor.file, anchor.start_line),
                None => format!("{}:{}", anchor.file, anchor.start_line),
            };
            let (badge, prefix, badge_color) = match line_kind {
                Some(DiffLineKind::Add) => ("+ added", "+", Color::Green),
                Some(DiffLineKind::Delete) => ("- deleted", "-", Color::Red),
                Some(DiffLineKind::Context) => ("context", " ", Color::DarkGray),
                None => ("symbol", " ", Color::Cyan),
            };
            let title = format!(" New Thread [{}] · {loc} [{badge}] ", intent.label());
            let line_tag = if anchor.end_line > anchor.start_line {
                format!("L{}–{}", anchor.start_line, anchor.end_line)
            } else {
                format!("L{}", anchor.start_line)
            };
            let max_snip = (modal.width as usize).saturating_sub(14 + line_tag.len()).max(12);
            let snip = if anchor.snippet.is_empty() {
                "(empty line)".to_string()
            } else {
                truncate_ellipsis(anchor.snippet.trim_end(), max_snip)
            };
            let quote = Line::from(vec![
                Span::styled(
                    format!("> {line_tag}: "),
                    Style::default().fg(Color::DarkGray),
                ),
                Span::styled(
                    format!("{prefix} "),
                    Style::default()
                        .fg(badge_color)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(snip, Style::default().fg(Color::White)),
            ]);
            let hint = if *intent == ThreadIntent::Suggestion {
                "Tab: cycle intent · ↑/↓: comment/replacement · Enter: save · Esc: cancel"
            } else {
                "Tab: cycle intent (fix/question/explain/suggestion/nit) · Enter: save · Esc: cancel"
            };
            (title, Some(quote), hint)
        }
        ComposerMode::ReopenThread { thread_id } => (
            format!(" Reopen {thread_id} with follow-up "),
            None,
            "Enter: reopen thread · Esc: cancel",
        ),
    };

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Yellow));

    let mut lines: Vec<Line<'_>> = Vec::new();
    if let Some(q) = quote_line {
        lines.push(q);
        lines.push(Line::raw(""));
    }

    lines.push(Line::from(vec![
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
    ]));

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

fn draw_scope_menu_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    selected: usize,
    commits: &[CommitInfo],
) {
    let items_data = app.scope_menu_items(commits);
    let desired_h = (items_data.len() as u16 + 4).clamp(10, 22);
    let modal = centered_rect(area, 82, area.height.saturating_sub(2).min(desired_h));
    app.hit_map.borrow_mut().overlay_modal_area = Some(modal);
    frame.render_widget(Clear, modal);

    let block = Block::default()
        .title(" Diff Scope [Enter/click: select  B: branches  C: commits  Esc: close] ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Yellow));
    let inner = block.inner(modal);
    frame.render_widget(block, modal);

    let visible_height = inner.height as usize;
    let clamped = selected.min(items_data.len().saturating_sub(1));
    let scroll = compute_scroll(clamped, items_data.len(), visible_height);
    let max_w = inner.width as usize;

    let mut list_items: Vec<ListItem<'_>> = Vec::new();
    for (vis_idx, (idx, item)) in items_data
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_height)
        .enumerate()
    {
        let row_y = inner.y.saturating_add(vis_idx as u16);
        app.hit_map.borrow_mut().push(
            Rect::new(inner.x, row_y, inner.width, 1),
            ClickTarget::OverlayItem(idx),
        );

        let line = match item {
            ScopeMenuItem::Branch { base_label } => Line::from(vec![
                Span::styled("  All Changes ", Style::default().add_modifier(Modifier::BOLD)),
                Span::styled(
                    format!("(Branch vs {base_label})"),
                    Style::default().fg(Color::Cyan),
                ),
            ]),
            ScopeMenuItem::Uncommitted => Line::from(vec![
                Span::styled("  Uncommitted changes ", Style::default().add_modifier(Modifier::BOLD)),
                Span::styled("(working tree vs HEAD)", Style::default().fg(Color::DarkGray)),
            ]),
            ScopeMenuItem::LastCommit => Line::from(vec![
                Span::styled("  Last Commit ", Style::default().add_modifier(Modifier::BOLD)),
                Span::styled("(HEAD)", Style::default().fg(Color::DarkGray)),
            ]),
            ScopeMenuItem::LastTurn => Line::from(vec![
                Span::styled("  Last Turn ", Style::default().add_modifier(Modifier::BOLD)),
                Span::styled("(since previous snapshot)", Style::default().fg(Color::DarkGray)),
            ]),
            ScopeMenuItem::Interdiff => Line::from(vec![
                Span::styled("  Round Interdiff ", Style::default().add_modifier(Modifier::BOLD)),
                Span::styled("(changes since last dispatch)", Style::default().fg(Color::Magenta)),
            ]),
            ScopeMenuItem::PickBranch => Line::from(vec![
                Span::styled("  Compare with Branch... ", Style::default().fg(Color::Yellow)),
                Span::styled("[B]", Style::default().fg(Color::DarkGray)),
            ]),
            ScopeMenuItem::PickCommit => Line::from(vec![
                Span::styled("  Pick Commit... ", Style::default().fg(Color::Yellow)),
                Span::styled("[C]", Style::default().fg(Color::DarkGray)),
            ]),
            ScopeMenuItem::RecentCommit(c) => {
                let subj_max = max_w.saturating_sub(24).max(12);
                Line::from(vec![
                    Span::styled("  commit ", Style::default().fg(Color::DarkGray)),
                    Span::styled(
                        format!("{} ", c.short_sha),
                        Style::default().fg(Color::Yellow),
                    ),
                    Span::raw(truncate_ellipsis(&c.subject, subj_max)),
                    Span::styled(
                        if c.relative_time.is_empty() {
                            String::new()
                        } else {
                            format!("  ({})", c.relative_time)
                        },
                        Style::default().fg(Color::DarkGray),
                    ),
                ])
            }
        };

        let style = if idx == clamped {
            Style::default()
                .bg(Color::Blue)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        list_items.push(ListItem::new(line).style(style));
    }

    frame.render_widget(List::new(list_items), inner);
}

fn draw_branch_picker_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    selected: usize,
    filter: &str,
    branches: &[BranchInfo],
) {
    let modal = centered_rect(area, 82, area.height.saturating_sub(4).min(20));
    app.hit_map.borrow_mut().overlay_modal_area = Some(modal);
    frame.render_widget(Clear, modal);

    let block = Block::default()
        .title(" Compare with Branch [type: filter  Enter/click: select  Esc: close] ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan));
    let inner = block.inner(modal);
    frame.render_widget(block, modal);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(inner);

    let filter_line = Line::from(vec![
        Span::styled(" Filter > ", Style::default().fg(Color::Cyan)),
        Span::raw(if filter.is_empty() {
            "(type branch name)"
        } else {
            filter
        }),
    ]);
    frame.render_widget(Paragraph::new(filter_line), chunks[0]);

    let filtered = App::filtered_branches(branches, filter);
    if filtered.is_empty() {
        frame.render_widget(
            Paragraph::new(" No matching branches.").style(Style::default().fg(Color::DarkGray)),
            chunks[1],
        );
        return;
    }

    let visible_height = chunks[1].height as usize;
    let clamped = selected.min(filtered.len().saturating_sub(1));
    let scroll = compute_scroll(clamped, filtered.len(), visible_height);
    let max_w = chunks[1].width as usize;

    let mut items = Vec::new();
    for (vis_idx, (idx, b)) in filtered
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_height)
        .enumerate()
    {
        let row_y = chunks[1].y.saturating_add(vis_idx as u16);
        app.hit_map.borrow_mut().push(
            Rect::new(chunks[1].x, row_y, chunks[1].width, 1),
            ClickTarget::OverlayItem(idx),
        );

        let tag = if b.is_current {
            "* "
        } else if b.is_remote {
            "R "
        } else {
            "  "
        };
        let subj_max = max_w.saturating_sub(b.name.chars().count() + 8).max(8);
        let line = Line::from(vec![
            Span::styled(format!(" {tag}"), Style::default().fg(Color::Green)),
            Span::styled(b.name.clone(), Style::default().add_modifier(Modifier::BOLD)),
            Span::raw("  "),
            Span::styled(
                truncate_ellipsis(&b.subject, subj_max),
                Style::default().fg(Color::DarkGray),
            ),
        ]);
        let style = if idx == clamped {
            Style::default()
                .bg(Color::Blue)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        items.push(ListItem::new(line).style(style));
    }

    frame.render_widget(List::new(items), chunks[1]);
}

fn draw_commit_picker_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    selected: usize,
    filter: &str,
    commits: &[CommitInfo],
) {
    let modal = centered_rect(area, 86, area.height.saturating_sub(4).min(22));
    app.hit_map.borrow_mut().overlay_modal_area = Some(modal);
    frame.render_widget(Clear, modal);

    let block = Block::default()
        .title(" Pick Commit [type: filter sha/subject/author  Enter/click: inspect  Esc: close] ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Yellow));
    let inner = block.inner(modal);
    frame.render_widget(block, modal);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(inner);

    let filter_line = Line::from(vec![
        Span::styled(" Filter > ", Style::default().fg(Color::Yellow)),
        Span::raw(if filter.is_empty() {
            "(type sha, message, or author)"
        } else {
            filter
        }),
    ]);
    frame.render_widget(Paragraph::new(filter_line), chunks[0]);

    let filtered = App::filtered_commits(commits, filter);
    if filtered.is_empty() {
        frame.render_widget(
            Paragraph::new(" No matching commits.").style(Style::default().fg(Color::DarkGray)),
            chunks[1],
        );
        return;
    }

    let visible_height = chunks[1].height as usize;
    let clamped = selected.min(filtered.len().saturating_sub(1));
    let scroll = compute_scroll(clamped, filtered.len(), visible_height);
    let max_w = chunks[1].width as usize;

    let mut items = Vec::new();
    for (vis_idx, (idx, c)) in filtered
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_height)
        .enumerate()
    {
        let row_y = chunks[1].y.saturating_add(vis_idx as u16);
        app.hit_map.borrow_mut().push(
            Rect::new(chunks[1].x, row_y, chunks[1].width, 1),
            ClickTarget::OverlayItem(idx),
        );

        let subj_max = max_w.saturating_sub(28).max(10);
        let meta = if c.relative_time.is_empty() {
            c.author.clone()
        } else {
            format!("{} · {}", c.author, c.relative_time)
        };
        let line = Line::from(vec![
            Span::raw(" "),
            Span::styled(
                format!("{} ", c.short_sha),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(truncate_ellipsis(&c.subject, subj_max)),
            Span::raw("  "),
            Span::styled(meta, Style::default().fg(Color::DarkGray)),
        ]);
        let style = if idx == clamped {
            Style::default()
                .bg(Color::Blue)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        items.push(ListItem::new(line).style(style));
    }

    frame.render_widget(List::new(items), chunks[1]);
}

fn draw_threads_overlay(frame: &mut Frame<'_>, area: Rect, app: &App, selected: usize) {
    let modal = centered_rect(area, 88, area.height.saturating_sub(4).min(22));
    app.hit_map.borrow_mut().overlay_modal_area = Some(modal);
    frame.render_widget(Clear, modal);

    let block = Block::default()
        .title(format!(
            " Threads ({}) [Enter/click: jump  a: resolve  R: reopen  Esc: close] ",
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

    let mut items = Vec::new();
    for (vis_idx, (idx, t)) in app
        .state
        .threads
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_height)
        .enumerate()
    {
        let row_y = inner.y.saturating_add(vis_idx as u16);
        app.hit_map.borrow_mut().push(
            Rect::new(inner.x, row_y, inner.width, 1),
            ClickTarget::OverlayItem(idx),
        );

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
        items.push(ListItem::new(Line::from(spans)).style(style));
    }

    frame.render_widget(List::new(items), inner);
}

fn draw_help_overlay(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let modal = centered_rect(area, 82, area.height.saturating_sub(2).min(24));
    app.hit_map.borrow_mut().overlay_modal_area = Some(modal);
    frame.render_widget(Clear, modal);

    let block = Block::default()
        .title(" Rex Scope Keybindings & Mouse [Esc or ? to close] ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan));

    let lines = vec![
        Line::from(Span::styled(
            "Navigation, Symbols & Diff",
            Style::default().add_modifier(Modifier::BOLD),
        )),
        Line::from("  j / k / ↑ / ↓   Move cursor        g / G      Top / Bottom"),
        Line::from("  Enter / l / →   Expand symbol in place / toggle folder / open file"),
        Line::from("  h / ←           Collapse symbol or folder / jump to parent"),
        Line::from("  f               Open symbol or code line in Full File Diff"),
        Line::from("  1 / 2 / 3 (F)   Symbol Tree / Symbol Diff / Full Diff (Esc: back)"),
        Line::from("  |               Toggle Unified / Split diff (auto-Unified <100 cols)"),
        Line::from("  e / E           Expand context gap / toggle all unchanged context"),
        Line::from("  u / [ / ] / z   All symbols / Prev-Next file / Toggle rail   M: Muted  b: Brief"),
        Line::raw(""),
        Line::from(Span::styled(
            "Scopes, Review & Agent Loop",
            Style::default().add_modifier(Modifier::BOLD),
        )),
        Line::from("  v / Shift+Tab   Scope menu / Cycle scope    B: Branch picker   C: Commit picker"),
        Line::from("  Space / V       Mark symbol (or file/folder in rail) / Mark active file viewed"),
        Line::from("  c / x           Comment (fix) / Explain at line or symbol (Tab cycles intent)"),
        Line::from("  n / N / d       Next / Prev thread in view / Threads drawer"),
        Line::from("  a / A / R       Resolve / Apply suggestion / Reopen thread"),
        Line::from("  s / S / o / r   Dispatch (paste / submit) / Rex viewer / Reload   q: Quit"),
        Line::raw(""),
        Line::from(Span::styled(
            "Mouse  (hold Shift or Option to drag-select native terminal text)",
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        )),
        Line::from("  Click header tabs/scope/layout · Click rail folders/files/✓ · Wheel scrolls"),
        Line::from("  Click code line to select · Click line-number gutter or [c:Comment]/[x:Explain]"),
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
    use crate::tui::{App, ClickTarget, DiffLayout, LaunchOptions};
    use crate::vcs::{self, RepoContext};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::collections::BTreeMap;
    use std::fs;
    use std::process::Command;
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
                annotations: Vec::new(),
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

    fn sample_app_with_source_file(width: u16) -> (TempDir, App) {
        let (tmp, mut app) = sample_app(width);
        let src_dir = tmp.path().join("src");
        fs::create_dir_all(&src_dir).unwrap();
        let mut lines = Vec::new();
        for i in 1..=9 {
            lines.push(format!("// header line {i}"));
        }
        lines.push("pub fn verify_token(tok: &str) -> bool {".to_string()); // 10
        lines.push("    constant_time_eq(tok.as_bytes(), b\"secret\")".to_string()); // 11
        lines.push("}".to_string()); // 12
        for i in 13..=19 {
            lines.push(format!("// middle line {i}"));
        }
        lines.push("fn helper() {".to_string()); // 20
        lines.push("    let answer = 42;".to_string()); // 21
        lines.push("    let _ = answer;".to_string()); // 22
        lines.push("    let ok = true;".to_string()); // 23
        lines.push("    let _ = ok;".to_string()); // 24
        lines.push("}".to_string()); // 25
        fs::write(src_dir.join("auth.rs"), lines.join("\n") + "\n").unwrap();
        app.file_lines_cache.clear();
        app.file_highlights_cache.clear();
        app.ensure_active_file_cached();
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

    fn click_left(col: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn find_hit_rect(app: &App, pred: impl Fn(&ClickTarget) -> bool) -> Rect {
        app.hit_map
            .borrow()
            .regions
            .iter()
            .rev()
            .find(|(_, t)| pred(t))
            .map(|(r, _)| *r)
            .expect("expected clickable region in hit_map")
    }

    #[test]
    fn renders_wide_layout_with_file_rail_brief_and_symbol_tree() {
        let (_tmp, app) = sample_app(120);
        let screen = render_to_string(&app, 120, 35);

        assert!(screen.contains("Files (2)"), "expected file rail:\n{screen}");
        assert!(screen.contains("src/auth.rs"), "expected file in viewport:\n{screen}");
        assert!(screen.contains("src/"), "expected folder row in rail:\n{screen}");
        assert!(screen.contains("auth.rs"), "expected file leaf in rail:\n{screen}");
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
            "expected symbol row or preview:\n{screen}"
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

        // Focus Main, press `2` to open focused SymbolDiff for verify_token.
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.focus, Focus::Main);
        app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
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

        // Move onto line 11 (`+ constant_time_eq`), open composer with `c`, cycle intent, type body, submit.
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)); // L10
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)); // L11 del
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)); // L11 add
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
            composer_screen.contains("[+ added]"),
            "expected added badge in composer:\n{composer_screen}"
        );
        assert!(
            composer_screen.contains("> L11: +"),
            "expected quoted anchored code line in composer:\n{composer_screen}"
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
        assert_eq!(app.state.threads[1].anchor.start_line, 11);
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

        // Toggle file reviewed mark from FileRail with Space and verify persistence + progress 100%.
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
        assert!(help_screen.contains("Shift or Option"));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.overlay, Overlay::None);

        // Ctrl+C sets should_quit WITHOUT explicit_quit.
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(app.should_quit);
        assert!(!app.explicit_quit);

        // Explicit `q` sets explicit_quit.
        app.should_quit = false;
        app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert!(app.should_quit);
        assert!(app.explicit_quit);
    }

    #[test]
    fn in_place_symbol_expansion_syntax_highlighting_and_open_in_file() {
        let (_tmp, mut app) = sample_app_with_source_file(130);
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)); // Focus Main
        assert_eq!(app.view_mode, ViewMode::SymbolTree);

        // Before expanding, bottom preview is shown.
        let before = render_to_string(&app, 130, 36);
        assert!(before.contains("Preview · verify_token"), "expected preview before expand:\n{before}");

        // Press `l` to expand verify_token in place.
        app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        assert!(app.is_active_symbol_expanded());
        let expanded_screen = render_to_string(&app, 130, 36);
        assert!(
            !expanded_screen.contains("Preview · verify_token"),
            "preview must hide when active symbol is expanded:\n{expanded_screen}"
        );
        assert!(
            expanded_screen.contains("constant_time_eq"),
            "expected expanded added line in SymbolTree:\n{expanded_screen}"
        );
        assert!(
            expanded_screen.contains("Reject empty token explicitly."),
            "expected inline thread inside expanded symbol:\n{expanded_screen}"
        );

        // Verify syntax highlighting produced colored tokens for the cached Rust file.
        let hl = app.file_highlights_cache.get("src/auth.rs").unwrap();
        let spans = hl.highlight_line(
            Some(10),
            "pub fn verify_token(tok: &str) -> bool {",
            None,
            "src/auth.rs",
        );
        assert!(spans.iter().any(|s| s.kind == TokenKind::Keyword && s.text == "fn"));
        assert!(spans.iter().any(|s| s.kind == TokenKind::Function && s.text == "verify_token"));

        // Move down onto the added CodeLine (L11) and press `c` to comment directly from SymbolTree.
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)); // L10
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)); // L11 del
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)); // L11 add
        app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        let comp = app.composer.as_ref().expect("composer should open on CodeLine");
        assert!(matches!(
            &comp.mode,
            ComposerMode::NewThread {
                anchor,
                intent: ThreadIntent::Explain,
                line_kind: Some(DiffLineKind::Add),
            } if anchor.start_line == 11 && anchor.symbol_path.as_deref() == Some("verify_token")
        ));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        // Press `h` on CodeLine to collapse symbol and jump back to SymbolHeader.
        app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
        assert!(!app.is_active_symbol_expanded());
        assert_eq!(app.symbol_row_cursor, 0);

        // Show unchanged symbols (`u`), move to `helper` (L20-25, outside hunks), press `f` ("Open in File").
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)); // helper
        assert_eq!(app.active_symbol().map(|s| s.id.as_str()), Some("helper"));
        app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
        assert_eq!(app.view_mode, ViewMode::FullFileDiff);
        let rows = app.diff_rows();
        assert!(matches!(
            rows.get(app.diff_cursor),
            Some(DiffRow::Line { new_line: Some(20), text, .. }) if text.contains("fn helper()")
        ));
    }

    #[test]
    fn split_diff_wide_vs_narrow_fallback_and_context_gap_expansion() {
        let (_tmp, mut app) = sample_app_with_source_file(140);
        app.handle_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE)); // FullFileDiff
        assert_eq!(app.view_mode, ViewMode::FullFileDiff);

        // Before expanding, context gap before hunk 0 (L1-9) and after last hunk (L13-25) exist.
        let rows = app.diff_rows();
        assert!(matches!(
            rows.first(),
            Some(DiffRow::ContextGap { new_start: 1, line_count: 9, .. })
        ));
        let screen_gap = render_to_string(&app, 140, 36);
        assert!(
            screen_gap.contains("Expand 9 unchanged line(s)"),
            "expected ContextGap row:\n{screen_gap}"
        );

        // Press `e` on the first ContextGap to expand L1-9 inline.
        app.diff_cursor = 0;
        app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        let expanded_rows = app.diff_rows();
        assert!(matches!(
            expanded_rows.first(),
            Some(DiffRow::Line { new_line: Some(1), text, .. }) if text.contains("// header line 1")
        ));

        // Press `E` to expand all remaining context (L13-25).
        app.handle_key(KeyEvent::new(KeyCode::Char('E'), KeyModifiers::NONE));
        assert!(app.expand_all_context);
        let all_rows = app.diff_rows();
        assert!(all_rows
            .iter()
            .any(|r| matches!(r, DiffRow::Line { new_line: Some(21), text, .. } if text.contains("let answer = 42;"))));

        // Toggle Split diff with `|` at wide 140x36.
        app.handle_key(KeyEvent::new(KeyCode::Char('|'), KeyModifiers::NONE));
        assert_eq!(app.diff_layout, DiffLayout::Split);
        assert_eq!(app.effective_diff_layout(140), DiffLayout::Split);
        let wide_split = render_to_string(&app, 140, 36);
        assert!(wide_split.contains("[Unified|Split |]"), "expected Split header:\n{wide_split}");
        // Both deleted and added sides of line 11 render side by side on one row!
        assert!(
            wide_split
                .lines()
                .any(|l| l.contains("tok == \"secret\"") && l.contains("constant_time_eq")),
            "expected paired delete + add on same split row:\n{wide_split}"
        );

        // On narrow 60x28, Split automatically degrades to Unified and shows `Split→Unified`.
        app.on_resize(60);
        app.handle_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE));
        assert_eq!(app.effective_diff_layout(60), DiffLayout::Unified);
        assert!(app.is_split_degraded(60));
        let narrow_screen = render_to_string(&app, 60, 28);
        assert!(
            narrow_screen.contains("Split→Unified"),
            "expected Split→Unified indicator on narrow terminal:\n{narrow_screen}"
        );

        // Jump to thread with `n` / `N`.
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        let rows_after = app.diff_rows();
        assert!(matches!(
            rows_after.get(app.diff_cursor),
            Some(DiffRow::ThreadHeader { thread_id }) if thread_id == "T1"
        ));
    }

    #[test]
    fn collapsible_folder_tree_and_real_git_scope_branch_commit_pickers() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        let git = |args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(root)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .unwrap();
            assert!(status.success(), "git {:?} failed", args);
        };

        git(&["init", "-b", "main"]);
        fs::create_dir_all(root.join("src/tui")).unwrap();
        fs::write(root.join("src/tui/mod.rs"), "pub fn one() -> i32 { 1 }\n").unwrap();
        fs::write(root.join("src/tui/render.rs"), "pub fn draw() {}\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-m", "initial commit"]);

        // Earlier commit we will pick explicitly via CommitPicker.
        fs::write(root.join("src/tui/mod.rs"), "pub fn one() -> i32 { 2 }\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-m", "feat: update mod to two"]);

        // Latest commit touching render.rs.
        fs::write(root.join("src/tui/render.rs"), "pub fn draw() { /* v2 */ }\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-m", "feat: update render v2"]);

        // Create another branch to test BranchPicker.
        git(&["branch", "release/v1"]);

        // Make both files modified in working tree to verify compacted `src/tui/` folder.
        fs::write(root.join("src/tui/mod.rs"), "pub fn one() -> i32 { 3 }\n").unwrap();
        fs::write(root.join("src/tui/render.rs"), "pub fn draw() { /* v3 */ }\n").unwrap();

        let repo = vcs::detect_repo(root).unwrap();
        let store_tmp = TempDir::new().unwrap();
        let store = Store::with_root(store_tmp.path().join("state"));
        let state = store
            .load_or_create(&root.to_string_lossy(), repo.vcs, DiffScope::Uncommitted)
            .unwrap();
        let diffs = vcs::load_diffs(&repo, DiffScope::Uncommitted, None, None).unwrap();
        let mut app = App::new(repo, store, state, diffs, None, 130, &LaunchOptions::default());

        // Single-child directory chain `src/tui/` is compacted into one folder row.
        let entries = app.rail_entries();
        assert!(matches!(
            entries.first(),
            Some(RailEntry::Folder { key, label, collapsed: false, total_count: 2, .. })
                if key == "src/tui" && label == "src/tui/"
        ));

        // Collapse folder with `h` from child file -> jumps to folder -> `h` collapses it.
        app.focus = Focus::FileRail;
        app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
        assert_eq!(app.rail_index, 0);
        app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
        assert!(app.collapsed_folders.contains("src/tui"));
        assert_eq!(app.rail_entries().len(), 1);

        // Press Space on folder to mark all files inside folder reviewed!
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert_eq!(app.review_progress().2, 100);

        // Expand folder again with `l`.
        app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        assert!(!app.collapsed_folders.contains("src/tui"));
        assert_eq!(app.rail_entries().len(), 3);

        // Open Scope Menu with `v` and verify recent commits appear.
        app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
        let scope_screen = render_to_string(&app, 130, 36);
        assert!(scope_screen.contains("Compare with Branch..."), "\n{scope_screen}");
        assert!(scope_screen.contains("feat: update mod to two"), "\n{scope_screen}");
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        // Open BranchPicker with `B`, filter for `release`, select it.
        app.handle_key(KeyEvent::new(KeyCode::Char('B'), KeyModifiers::NONE));
        for ch in "release".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let branch_screen = render_to_string(&app, 130, 36);
        assert!(branch_screen.contains("release/v1"), "\n{branch_screen}");
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.state.scope, DiffScope::Branch);
        assert_eq!(app.state.base_ref.as_deref(), Some("release/v1"));

        // Open CommitPicker with `C`, filter for `update mod to two`, select it!
        app.handle_key(KeyEvent::new(KeyCode::Char('C'), KeyModifiers::NONE));
        for ch in "update mod".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let commit_screen = render_to_string(&app, 130, 36);
        assert!(commit_screen.contains("feat: update mod to two"), "\n{commit_screen}");
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.state.scope, DiffScope::Commit);
        assert!(app.state.commit_ref.is_some());
        assert_eq!(app.diffs.len(), 1);
        assert_eq!(app.diffs[0].path, "src/tui/mod.rs");
    }

    #[test]
    fn mouse_clicks_drive_header_tabs_rail_folders_and_gutter_comment() {
        let (_tmp, mut app) = sample_app_with_source_file(130);

        // 1. Render initial view and click `3:FullDiff` in header.
        let _ = render_to_string(&app, 130, 36);
        let full_tab = find_hit_rect(&app, |t| matches!(t, ClickTarget::SetView(ViewMode::FullFileDiff)));
        app.handle_mouse(click_left(full_tab.x, full_tab.y));
        assert_eq!(app.view_mode, ViewMode::FullFileDiff);

        // 2. Render FullFileDiff and click `[Unified|Split |]` in header.
        let _ = render_to_string(&app, 130, 36);
        let split_pill = find_hit_rect(&app, |t| matches!(t, ClickTarget::ToggleDiffLayout));
        app.handle_mouse(click_left(split_pill.x, split_pill.y));
        assert_eq!(app.diff_layout, DiffLayout::Split);

        // Toggle back to Unified to test direct unified code line + gutter click.
        let _ = render_to_string(&app, 130, 36);
        let split_pill = find_hit_rect(&app, |t| matches!(t, ClickTarget::ToggleDiffLayout));
        app.handle_mouse(click_left(split_pill.x, split_pill.y));
        assert_eq!(app.diff_layout, DiffLayout::Unified);

        // 3. Click the `src/` folder in File Rail to collapse it, then click again to expand.
        let _ = render_to_string(&app, 130, 36);
        let folder_rect = find_hit_rect(&app, |t| {
            matches!(t, ClickTarget::RailFolder { key, .. } if key == "src")
        });
        app.handle_mouse(click_left(folder_rect.x + 2, folder_rect.y));
        assert!(app.collapsed_folders.contains("src"));
        let _ = render_to_string(&app, 130, 36);
        let folder_rect = find_hit_rect(&app, |t| {
            matches!(t, ClickTarget::RailFolder { key, .. } if key == "src")
        });
        app.handle_mouse(click_left(folder_rect.x + 2, folder_rect.y));
        assert!(!app.collapsed_folders.contains("src"));

        // 4. Click a specific code line (row with `+ constant_time_eq`) to select it, then click its gutter to open Composer!
        let _ = render_to_string(&app, 130, 36);
        let rows = app.diff_rows();
        let add_row_idx = rows
            .iter()
            .position(|r| matches!(r, DiffRow::Line { kind: DiffLineKind::Add, new_line: Some(11), .. }))
            .expect("expected added line 11");
        let line_rect = find_hit_rect(&app, |t| {
            matches!(t, ClickTarget::DiffLineSelect { row_idx } if *row_idx == add_row_idx)
        });
        // Click code body area (past gutter) -> selects that line without opening composer yet.
        app.handle_mouse(click_left(line_rect.x + 20, line_rect.y));
        assert_eq!(app.focus, Focus::Main);
        assert_eq!(app.diff_cursor, add_row_idx);
        assert!(app.composer.is_none());

        // Re-render and verify clickable `[c:Comment]` chip appears, and click the line-number gutter!
        let selected_screen = render_to_string(&app, 130, 36);
        assert!(selected_screen.contains("[c:Comment]"), "\n{selected_screen}");
        let gutter_rect = find_hit_rect(&app, |t| {
            matches!(t, ClickTarget::DiffLineGutter { row_idx, .. } if *row_idx == add_row_idx)
        });
        app.handle_mouse(click_left(gutter_rect.x + 2, gutter_rect.y));
        let comp = app.composer.as_ref().expect("clicking gutter must open comment composer");
        assert!(matches!(
            &comp.mode,
            ComposerMode::NewThread {
                anchor,
                intent: ThreadIntent::Fix,
                line_kind: Some(DiffLineKind::Add),
            } if anchor.start_line == 11
        ));

        // Render composer modal, then dismiss by clicking outside modal, then click `[x:Explain]` chip!
        let _ = render_to_string(&app, 130, 36);
        app.handle_mouse(click_left(0, 0));
        assert!(app.composer.is_none());
        let _ = render_to_string(&app, 130, 36);
        let explain_chip = find_hit_rect(&app, |t| {
            matches!(t, ClickTarget::DiffLineExplain { row_idx } if *row_idx == add_row_idx)
        });
        app.handle_mouse(click_left(explain_chip.x + 1, explain_chip.y));
        assert!(matches!(
            app.composer.as_ref().map(|c| &c.mode),
            Some(ComposerMode::NewThread {
                intent: ThreadIntent::Explain,
                ..
            })
        ));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        // 5. Click scope pill in header -> opens ScopeMenu -> click outside dismisses it.
        let _ = render_to_string(&app, 130, 36);
        let scope_pill = find_hit_rect(&app, |t| matches!(t, ClickTarget::OpenScopeMenu));
        app.handle_mouse(click_left(scope_pill.x + 1, scope_pill.y));
        assert!(matches!(app.overlay, Overlay::ScopeMenu { .. }));
        let _ = render_to_string(&app, 130, 36);
        app.handle_mouse(click_left(0, 0));
        assert_eq!(app.overlay, Overlay::None);

        // 6. Scroll wheel in Main viewport moves cursor by 3 rows.
        app.diff_cursor = 0;
        let main_rect = app.hit_map.borrow().main_area.unwrap();
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: main_rect.x + 5,
            row: main_rect.y + 3,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.diff_cursor, 3);
    }

    #[test]
    fn empty_state_card_and_shift_v_file_reviewed_and_symbol_mouse_controls() {
        let (_tmp, mut app) = sample_app_with_source_file(120);

        // Focus Main in SymbolTree and press Shift+V to mark active file reviewed from anywhere.
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.focus, Focus::Main);
        app.handle_key(KeyEvent::new(KeyCode::Char('V'), KeyModifiers::SHIFT));
        assert_eq!(app.review_progress(), (1, 1, 100));

        // Click the symbol expand caret in SymbolTree to expand in place via mouse.
        let _ = render_to_string(&app, 120, 35);
        let caret_rect = find_hit_rect(&app, |t| {
            matches!(t, ClickTarget::SymbolToggleExpand { sym_idx: 0, .. })
        });
        app.handle_mouse(click_left(caret_rect.x, caret_rect.y));
        assert!(app.is_active_symbol_expanded());

        // Clear diffs to verify the structured empty state card renders all 1-key hints.
        app.diffs.clear();
        let empty_screen = render_to_string(&app, 120, 35);
        assert!(empty_screen.contains("No changed files in `uncommitted` scope."), "\n{empty_screen}");
        assert!(empty_screen.contains("Open scope menu"), "\n{empty_screen}");
        assert!(empty_screen.contains("Compare against another branch"), "\n{empty_screen}");
        assert!(empty_screen.contains("Pick a specific commit"), "\n{empty_screen}");
    }
}
