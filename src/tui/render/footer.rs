use super::super::{BinaryImageMeta, UiHitMap, input};
use super::*;

type Hint = (&'static str, &'static str);

fn actions(
    app: &App,
    hits: &UiHitMap,
    area: Rect,
    image_meta: Option<&BinaryImageMeta>,
) -> Vec<Hint> {
    let rail_visible = app.is_rail_visible(area.width);
    let multi_files = app.visible_file_count() > 1;
    let multi_hunks = app.visible_hunks().take(2).count() > 1;
    let can_fold = app.file_folded().is_some();
    let esc_hint = if app.active_file_has_symbols() {
        Some(("Esc", "symbols"))
    } else if rail_visible && app.focus == Focus::Main {
        Some(("Esc", "files"))
    } else {
        None
    };

    let mut out = Vec::with_capacity(6);
    match (app.focus, app.view_mode, rail_visible) {
        (Focus::FileRail, _, true) if app.browse.tree.is_some() => {
            out.extend([
                ("Enter", "open"),
                ("4", "changes"),
                ("Tab", "code"),
                ("Ctrl+G", "search"),
            ]);
        }
        _ if app.preview.is_some() => {
            out.push(("m", "source"));
            out.push(("c", "comment"));
            if app.markdown_selected_has_link() {
                out.push(("Enter", "link"));
            }
            out.push(("j/k", "move"));
        }
        (Focus::FileRail, _, true) => match app.rail_entries().get(app.rail_index) {
            Some(RailEntry::MutedHeader(_)) => {
                out.push((
                    "Enter",
                    if app.show_muted {
                        "hide muted"
                    } else {
                        "show muted"
                    },
                ));
                out.push(("Tab", "code"));
            }
            Some(RailEntry::Folder { collapsed, .. }) => {
                out.push(("Enter", if *collapsed { "expand" } else { "collapse" }));
                out.push(("Space", "reviewed"));
                out.push(("Tab", "code"));
                if multi_files {
                    out.push(("[ / ]", "file"));
                }
            }
            Some(RailEntry::File { file_idx, .. }) => {
                out.push(("Enter", "open"));
                let is_transient = app
                    .diffs
                    .get(*file_idx)
                    .is_none_or(|f| app.transient_paths.contains(&f.path));
                if !is_transient {
                    out.push(("Space", "reviewed"));
                }
                out.push(("Tab", "code"));
                if multi_files {
                    out.push(("[ / ]", "file"));
                }
            }
            None => {
                out.push(("Tab", "code"));
            }
        },
        _ if hits.note_outdated => {
            out.extend([
                ("gx", "dismiss"),
                ("gn", "next note"),
                ("ga", "hide"),
                ("gN", "previous"),
            ]);
        }
        _ if hits.active_note.is_some() => {
            out.extend([
                ("gq", "ask"),
                ("gx", "dismiss"),
                ("gn", "next note"),
                ("ga", "hide"),
            ]);
        }
        _ if app.svg_preview_active && app.is_active_file_svg() => {
            out.push(("m", "XML diff"));
            if image_meta.is_some_and(BinaryImageMeta::has_both) {
                out.push(("Tab", "mode"));
            }
            if app.can_open_rex_viewer() {
                out.push(("o", "Rex viewer"));
            }
            out.push(("c", "comment"));
            if !app.diffs.is_empty() && image_meta.is_some_and(|m| !m.transient) {
                out.push(("Space", "reviewed"));
            }
            if multi_files {
                out.push(("[ / ]", "file"));
            }
        }
        _ if let Some(meta) = image_meta => {
            if meta.has_both() {
                out.push(("m", "mode"));
            }
            if app.can_open_rex_viewer() {
                out.push(("o", "Rex viewer"));
            }
            out.push(("c", "comment"));
            if !app.diffs.is_empty() && !meta.transient {
                out.push(("Space", "reviewed"));
            }
            if multi_files {
                out.push(("[ / ]", "file"));
            }
        }
        (_, ViewMode::SymbolTree, _) => {
            let active_transient = app
                .active_file()
                .is_none_or(|f| app.transient_paths.contains(&f.path));
            let rows = app.symbol_tree_rows();
            match rows.get(app.symbol_row_cursor) {
                Some(SymbolTreeRow::SymbolHeader { expanded, .. }) => {
                    out.push(("Enter", if *expanded { "collapse" } else { "expand" }));
                    if !active_transient {
                        out.push(("Space", "reviewed"));
                    }
                    if can_fold {
                        out.push(("Z", "fold file"));
                    }
                    out.push(("f", "diff"));
                    out.push(("z", "files"));
                }
                Some(SymbolTreeRow::CodeLine { .. }) => {
                    out.extend([
                        ("c", "comment"),
                        ("Enter", "open diff"),
                        ("h", "collapse"),
                        ("z", "files"),
                    ]);
                }
                Some(SymbolTreeRow::UnchangedToggle { showing_all, .. }) => {
                    out.push((
                        "Enter",
                        if *showing_all {
                            "hide unchanged"
                        } else {
                            "show unchanged"
                        },
                    ));
                    out.push(("f", "diff"));
                    out.push(("z", "files"));
                }
                Some(
                    SymbolTreeRow::ThreadHeader { thread_id, .. }
                    | SymbolTreeRow::ThreadBody { thread_id, .. }
                    | SymbolTreeRow::ThreadSuggestion { thread_id, .. }
                    | SymbolTreeRow::ThreadReply { thread_id, .. },
                ) => {
                    let thread = app
                        .state
                        .threads
                        .iter()
                        .find(|t| t.id.as_str() == thread_id.as_str());
                    if thread.is_some_and(|t| t.status == ThreadStatus::Resolved) {
                        out.extend([("Enter", "toggle"), ("R", "reopen"), ("d", "drawer")]);
                    } else {
                        out.push(("a", "resolve"));
                        if thread
                            .and_then(|t| t.suggestion.as_deref())
                            .is_some_and(|s| !s.is_empty())
                        {
                            out.push(("A", "apply"));
                        }
                        out.push(("R", "follow-up"));
                        out.push(("d", "drawer"));
                    }
                }
                None => {
                    if can_fold {
                        out.push(("Z", "fold file"));
                    }
                    out.push(("f", "diff"));
                    out.push(("z", "files"));
                }
            }
        }
        _ if hits.regions.iter().any(|(_, target)| {
            matches!(target, ClickTarget::ToggleHunkFold { row_idx } if *row_idx == app.diff_cursor)
        }) => {
            out.push(("c", "comment"));
            out.push(("Enter", "toggle hunk"));
            if can_fold {
                out.push(("Z", "fold file"));
            }
            if multi_hunks {
                out.push(("( / )", "hunk"));
            }
            if multi_files {
                out.push(("[ / ]", "file"));
            }
        }
        _ if hits.regions.iter().any(|(_, target)| {
            matches!(target, ClickTarget::DiffContextGap { row_idx, .. } if *row_idx == app.diff_cursor)
        }) => {
            out.push(("e", "context"));
            out.push(("Enter", "expand gap"));
            if let Some(esc) = esc_hint {
                out.push(esc);
            }
            if multi_files {
                out.push(("[ / ]", "file"));
            }
        }
        _ => {
            if app.active_file().is_some() {
                out.push(("c", "comment"));
            } else {
                out.push(("v", "scope"));
            }
            if multi_hunks {
                out.push(("( / )", "hunk"));
            }
            if let Some(esc) = esc_hint {
                out.push(esc);
            }
            if multi_files {
                out.push(("[ / ]", "file"));
            }
        }
    }
    out
}

fn hints(
    t: &Theme,
    choices: impl IntoIterator<Item = Hint>,
    width: usize,
    help: bool,
) -> Line<'static> {
    let key_style = Style::default().fg(t.text).add_modifier(Modifier::BOLD);
    let label_style = Style::default().fg(t.text_dim);
    let mut line = Line::default();
    let mut room = width.saturating_sub(if help { 8 } else { 0 });
    for (key, label) in choices {
        let gap = if line.spans.is_empty() { "" } else { "  " };
        let len = gap.len() + key.width() + 1 + label.width();
        if len <= room {
            line.push_span(Span::styled(format!("{gap}{key}"), key_style));
            line.push_span(Span::styled(format!(" {label}"), label_style));
            room -= len;
        }
    }
    if help {
        line.push_span(Span::styled(
            if line.spans.is_empty() { "?" } else { "  ?" },
            key_style,
        ));
        line.push_span(Span::styled(" help", label_style));
    }
    line
}

pub(super) fn draw(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let t = &app.theme;
    frame.render_widget(Block::default().style(modal_block_style(t)), area);
    let row = area.inner(ratatui::layout::Margin::new(1, 0));
    let width = usize::from(row.width);
    let muted = Style::default().fg(t.text_dim);

    if let Some(input_text) = &app.nav.draft {
        let count = app.diffs.iter().filter(|f| app.passes_filters(f)).count();
        let prefix = format!("Paths {count}  ");
        let hint = if width >= 60 {
            "!exclude  Enter apply  Esc cancel"
        } else {
            "Esc cancel"
        };
        let max_cols = width
            .saturating_sub(prefix.width() + hint.width() + 2)
            .min(width.saturating_sub(prefix.width() + 1));
        let (tail, tail_w) = input::tail_graphemes(input_text, max_cols);
        let x = row.x.saturating_add(prefix.width() as u16 + tail_w);
        input::set_hardware_cursor(frame, row, x, row.y);
        frame.render_widget(
            Line::from(vec![
                Span::styled(prefix, Style::default().fg(t.accent)),
                Span::styled(tail, Style::default().fg(t.text)),
            ]),
            row,
        );
        frame.render_widget(Line::styled(hint, muted).right_aligned(), row);
        return;
    }

    if let Some(comp) = &app.composer {
        let (status, keys): (&str, &[Hint]) = match &comp.mode {
            ComposerMode::ReopenThread { .. } => (
                "Follow-up",
                &[("Esc", "cancel"), ("Shift+Enter", "newline")],
            ),
            _ if comp.is_suggestion() => (
                "Suggestion",
                &[("Tab", "intent"), ("Esc", "cancel"), ("↑/↓", "field")],
            ),
            _ => (
                if comp.editing.is_some() {
                    "Edit draft"
                } else if comp.intent() == Some(ThreadIntent::Question) {
                    "Question"
                } else {
                    "Comment"
                },
                &[
                    ("Tab", "intent"),
                    ("Esc", "cancel"),
                    ("Shift+Enter", "newline"),
                ],
            ),
        };
        let (status, style) = if comp.needs_text && comp.body.trim().is_empty() {
            ("Write something first", Style::default().fg(t.changed_fg))
        } else {
            (status, muted)
        };
        frame.render_widget(Line::styled(status, style), row);
        frame.render_widget(
            hints(t, keys.iter().copied(), width - status.width() - 2, false).right_aligned(),
            row,
        );
        return;
    }

    if app.pending_g {
        frame.render_widget(Line::styled("g …", Style::default().fg(t.accent)), row);
        let mut keys: Vec<Hint> = Vec::with_capacity(10);
        if app.has_in_scope_notes() {
            keys.push(("n", "notes"));
        }
        if app.state.brief.as_ref().is_some_and(|b| !b.steps.is_empty()) {
            keys.push(("w", "walk"));
        }
        let (rev, tot, _) = app.review_progress();
        if rev < tot {
            keys.push(("]", "next"));
        }
        if !app.state.snapshots.is_empty() {
            keys.push(("R", "re-review"));
        }
        if app.history.has_back() {
            keys.push(("b", "back"));
        }
        if !app.diffs.is_empty() {
            keys.push(("/", "paths"));
        }
        if app.active_file().is_some() {
            keys.push(("f", "file comment"));
        }
        if app.active_file_has_symbols() {
            keys.push(("d", "definition"));
        }
        keys.push(("t", "tests"));
        keys.push(("U", "unreviewed"));
        frame.render_widget(
            hints(t, keys, width.saturating_sub(5), true).right_aligned(),
            row,
        );
        return;
    }
    if let Some(line) = &app.goto_line {
        let prefix = "Go to line  :";
        let keys = [("Esc", "cancel"), ("Enter", "jump")];
        let max_cols = width.saturating_sub(prefix.width() + 1);
        let (tail, tail_w) = input::tail_graphemes(line, max_cols);
        let prompt_w = prefix.width() + usize::from(tail_w);
        frame.render_widget(
            hints(t, keys, width.saturating_sub(prompt_w + 2), false).right_aligned(),
            row,
        );
        frame.render_widget(
            Line::from(vec![
                Span::styled(prefix, muted),
                Span::styled(tail, Style::default().fg(t.text)),
            ]),
            row,
        );
        input::set_hardware_cursor(
            frame,
            row,
            row.x.saturating_add(prefix.width() as u16 + tail_w),
            row.y,
        );
        return;
    }

    let message = app.status_message.as_deref();
    let (marker, color) = match message.map(|_| app.status_severity) {
        Some(StatusSeverity::Error) => ("✕ ", t.deleted_fg),
        Some(StatusSeverity::Warning) => ("! ", t.changed_fg),
        _ => ("", t.text_dim),
    };
    let status = message.unwrap_or_else(|| app.active_file().map_or("", |f| &f.path));
    let budget = if message.is_none() {
        width / 3
    } else {
        width - 9
    };
    let status = truncate_ellipsis(status, budget.saturating_sub(marker.width()));
    let left = Line::styled(format!("{marker}{status}"), Style::default().fg(color));
    let room = width.saturating_sub(left.width() + 3);
    let image_meta = app.active_binary_image_meta();
    let is_image_view = image_meta.is_some();
    let hits = app.hit_map.borrow();
    let pan = if is_image_view {
        None
    } else if app.display.wrap_offset > 0 || hits.wrap_extra > 0 {
        Some(("H/L", "scroll line"))
    } else if app.wraps_code() {
        Some(("w", "unwrap"))
    } else if app.code_offset > 0 {
        Some(("H/L", "pan (0 reset)"))
    } else if hits.max_code_offset > 0 {
        Some(("H/L", "pan"))
    } else {
        None
    };
    let next_note = (app.guidance.visible && hits.active_note.is_none())
        .then_some(("gn", if room >= 20 { "next note" } else { "next" }));
    let threads = app
        .inline_threads
        .hidden
        .then_some(("t", if room >= 22 { "show threads" } else { "show" }));
    let preview = (app.pending_send_count() > 0).then_some(("p", "preview"));
    let matches = app.active_match_idx.map(|_| ("{ / }", "match"));
    let choices = next_note
        .into_iter()
        .chain(threads)
        .chain(app.inline_threads.hidden.then_some(("d", "drawer")))
        .chain(matches)
        .chain(pan)
        .chain(preview)
        .chain(actions(app, &hits, area, image_meta.as_ref()))
        .take(4);
    frame.render_widget(left, row);
    frame.render_widget(hints(t, choices, room, true).right_aligned(), row);
}
