use super::super::{BinaryImageMeta, UiHitMap, input};
use super::super::keymap::{Command, Command::*};
use super::*;

type Hint = (String, &'static str);

fn key_for(app: &App, command: Command) -> String {
    app.keymap.primary_key(command).to_string()
}

fn push_cmd(out: &mut Vec<Hint>, app: &App, command: Command, label: &'static str) {
    let key = key_for(app, command);
    if !key.is_empty() {
        out.push((key, label));
    }
}

fn pair_keys(app: &App, a: Command, b: Command, sep: &str) -> String {
    let ka = app.keymap.primary_key(a);
    let kb = app.keymap.primary_key(b);
    match (ka.is_empty(), kb.is_empty()) {
        (true, true) => String::new(),
        (false, true) => ka.to_string(),
        (true, false) => kb.to_string(),
        (false, false) => format!("{ka}{sep}{kb}"),
    }
}

fn push_pair(out: &mut Vec<Hint>, app: &App, a: Command, b: Command, sep: &str, label: &'static str) {
    let pair = pair_keys(app, a, b, sep);
    if !pair.is_empty() {
        out.push((pair, label));
    }
}

fn actions(
    app: &App,
    hits: &UiHitMap,
    area: Rect,
    image_meta: Option<&BinaryImageMeta>,
) -> Vec<Hint> {
    let rail_visible = app.is_rail_visible(area.width);
    let multi_files = app.has_multiple_visible_files();
    let multi_hunks = app.visible_hunks().take(2).count() > 1;
    let can_fold = app.can_fold_file();
    let esc_key = key_for(app, Leave);
    let esc_hint = if esc_key.is_empty() {
        None
    } else if app.active_file_has_symbols() {
        Some((esc_key, "symbols"))
    } else if rail_visible && app.focus == Focus::Main {
        Some((esc_key, "files"))
    } else {
        None
    };

    let mut out = Vec::with_capacity(6);
    match (app.focus, app.view_mode, rail_visible) {
        (Focus::FileRail, _, true) if app.browse.tree.is_some() => {
            push_cmd(&mut out, app, Activate, "open");
            push_cmd(&mut out, app, AllFiles, "changes");
            push_cmd(&mut out, app, SwitchPane, "code");
            push_cmd(&mut out, app, SearchWorktree, "search");
        }
        _ if app.preview.is_some() => {
            push_cmd(&mut out, app, Preview, "source");
            push_cmd(&mut out, app, Comment, "comment");
            if app.markdown_selected_has_link() {
                push_cmd(&mut out, app, Activate, "link");
            }
            push_pair(&mut out, app, MoveDown, MoveUp, "/", "move");
        }
        (Focus::FileRail, _, true) => match hits.active_rail_entry.as_ref() {
            Some(RailEntry::MutedHeader(_)) => {
                push_cmd(
                    &mut out,
                    app,
                    Activate,
                    if app.show_muted { "hide" } else { "show" },
                );
                push_cmd(&mut out, app, SwitchPane, "code");
            }
            Some(RailEntry::Folder { collapsed, .. }) => {
                push_cmd(
                    &mut out,
                    app,
                    Activate,
                    if *collapsed { "expand" } else { "collapse" },
                );
                push_cmd(&mut out, app, MarkReviewed, "reviewed");
                push_cmd(&mut out, app, SwitchPane, "code");
                if multi_files {
                    push_pair(&mut out, app, PreviousFile, NextFile, " / ", "file");
                }
            }
            Some(RailEntry::File { file_idx, .. }) => {
                push_cmd(&mut out, app, Activate, "open");
                let is_transient = app
                    .diffs
                    .get(*file_idx)
                    .is_none_or(|f| app.transient_paths.contains(&f.path));
                if !is_transient {
                    push_cmd(&mut out, app, MarkReviewed, "reviewed");
                }
                push_cmd(&mut out, app, SwitchPane, "code");
                if multi_files {
                    push_pair(&mut out, app, PreviousFile, NextFile, " / ", "file");
                }
            }
            Some(RailEntry::Gap) | None => {
                push_cmd(&mut out, app, SwitchPane, "code");
            }
        },
        _ if hits.note_outdated => {
            push_cmd(&mut out, app, DismissNote, "dismiss");
            push_cmd(&mut out, app, NextNote, "next note");
            push_cmd(&mut out, app, ToggleNotes, "hide");
            push_cmd(&mut out, app, PreviousNote, "previous");
        }
        _ if hits.active_note.is_some() => {
            push_cmd(&mut out, app, AskNote, "ask");
            push_cmd(&mut out, app, PromoteNote, "promote");
            push_cmd(&mut out, app, DismissNote, "dismiss");
            push_cmd(&mut out, app, NextNote, "next note");
            push_cmd(&mut out, app, ToggleNotes, "hide");
        }
        _ if app.svg_preview_active && app.is_active_file_svg() => {
            push_cmd(&mut out, app, Preview, "XML diff");
            if app.image_viewport.is_zoomed() {
                out.push(("0".to_string(), "reset"));
            }
            if image_meta.is_some_and(BinaryImageMeta::has_both) {
                push_cmd(&mut out, app, SwitchPane, "mode");
            }
            if app.can_open_rex_viewer() {
                push_cmd(&mut out, app, OpenViewer, "Rex viewer");
            }
            push_cmd(&mut out, app, Comment, "comment");
            if !app.diffs.is_empty() && image_meta.is_some_and(|m| !m.transient) {
                push_cmd(&mut out, app, MarkReviewed, "reviewed");
            }
            if multi_files {
                push_pair(&mut out, app, PreviousFile, NextFile, " / ", "file");
            }
        }
        _ if let Some(meta) = image_meta => {
            if app.image_viewport.is_zoomed() {
                out.push(("0".to_string(), "reset"));
            }
            if meta.has_both() {
                push_cmd(&mut out, app, Preview, "mode");
            }
            if app.can_open_rex_viewer() {
                push_cmd(&mut out, app, OpenViewer, "Rex viewer");
            }
            push_cmd(&mut out, app, Comment, "comment");
            if !app.diffs.is_empty() && !meta.transient {
                push_cmd(&mut out, app, MarkReviewed, "reviewed");
            }
            if multi_files {
                push_pair(&mut out, app, PreviousFile, NextFile, " / ", "file");
            }
        }
        _ if let Some(thread) = app.thread_under_cursor() => {
            match thread.status {
                ThreadStatus::Resolved => {
                    push_cmd(&mut out, app, Activate, "open or fold");
                    push_cmd(&mut out, app, Reopen, "reopen");
                }
                status if status.is_pending_send() => push_cmd(&mut out, app, PreviewBatch, "send"),
                status => {
                    push_cmd(&mut out, app, Resolve, "resolve");
                    if thread.suggestion.as_deref().is_some_and(|s| !s.is_empty()) {
                        push_cmd(&mut out, app, ApplySuggestion, "apply");
                    }
                    if status.is_waiting_on_human() {
                        push_cmd(&mut out, app, Reopen, "reply");
                    }
                }
            }
            push_cmd(&mut out, app, NextThread, "next thread");
            push_cmd(&mut out, app, Threads, "all threads");
            push_cmd(&mut out, app, MarkReviewed, "reviewed");
        }
        (_, ViewMode::SymbolTree, _) => {
            let active_transient = app
                .active_file()
                .is_none_or(|f| app.transient_paths.contains(&f.path));
            match hits.active_symbol_row.as_ref() {
                Some(SymbolTreeRow::SymbolHeader { expanded, .. }) => {
                    push_cmd(
                        &mut out,
                        app,
                        Activate,
                        if *expanded { "collapse" } else { "expand" },
                    );
                    if !active_transient {
                        push_cmd(&mut out, app, MarkReviewed, "reviewed");
                    }
                    if can_fold {
                        push_cmd(&mut out, app, FoldFile, "fold file");
                    }
                    push_cmd(&mut out, app, OpenInFile, "diff");
                    push_cmd(&mut out, app, ToggleRail, "files");
                }
                Some(SymbolTreeRow::CodeLine { .. }) => {
                    push_cmd(&mut out, app, Comment, "comment");
                    push_cmd(&mut out, app, Activate, "open diff");
                    push_cmd(&mut out, app, Collapse, "collapse");
                    push_cmd(&mut out, app, ToggleRail, "files");
                }
                Some(SymbolTreeRow::UnchangedToggle { showing_all, .. }) => {
                    push_cmd(
                        &mut out,
                        app,
                        Activate,
                        if *showing_all {
                            "hide unchanged"
                        } else {
                            "show unchanged"
                        },
                    );
                    push_cmd(&mut out, app, OpenInFile, "diff");
                    push_cmd(&mut out, app, ToggleRail, "files");
                }
                Some(
                    SymbolTreeRow::ThreadHeader { .. }
                    | SymbolTreeRow::ThreadBody { .. }
                    | SymbolTreeRow::ThreadSuggestion { .. }
                    | SymbolTreeRow::ThreadReply { .. },
                ) => {}
                None => {
                    if can_fold {
                        push_cmd(&mut out, app, FoldFile, "fold file");
                    }
                    push_cmd(&mut out, app, OpenInFile, "diff");
                    push_cmd(&mut out, app, ToggleRail, "files");
                }
            }
        }
        _ if hits.regions.iter().any(|(_, target)| {
            matches!(target, ClickTarget::ToggleHunkFold { row_idx } if *row_idx == app.diff_cursor)
        }) => {
            push_cmd(&mut out, app, Comment, "comment");
            push_cmd(&mut out, app, Activate, "toggle hunk");
            if can_fold {
                push_cmd(&mut out, app, FoldFile, "fold file");
            }
            if multi_hunks {
                push_pair(&mut out, app, PreviousHunk, NextHunk, " / ", "hunk");
            }
            if multi_files {
                push_pair(&mut out, app, PreviousFile, NextFile, " / ", "file");
            }
        }
        _ if hits.regions.iter().any(|(_, target)| {
            matches!(target, ClickTarget::DiffContextGap { row_idx, .. } if *row_idx == app.diff_cursor)
        }) => {
            push_cmd(&mut out, app, ExpandGap, "context");
            push_cmd(&mut out, app, Activate, "expand gap");
            if let Some(esc) = esc_hint {
                out.push(esc);
            }
            if multi_files {
                push_pair(&mut out, app, PreviousFile, NextFile, " / ", "file");
            }
        }
        _ => {
            if app.active_file().is_some() {
                push_cmd(&mut out, app, Comment, "comment");
            } else {
                push_cmd(&mut out, app, ScopeMenu, "scope");
            }
            if app.state.threads.iter().any(|tr| tr.status.is_waiting_on_human()) {
                push_cmd(&mut out, app, NextThread, "next reply");
            }
            if multi_hunks {
                push_pair(&mut out, app, PreviousHunk, NextHunk, " / ", "hunk");
            }
            if let Some(esc) = esc_hint {
                out.push(esc);
            }
            if multi_files {
                push_pair(&mut out, app, PreviousFile, NextFile, " / ", "file");
            }
        }
    }
    out
}

fn after_g(app: &App, command: Command) -> Option<String> {
    let key = app.keymap.primary_key(command);
    key.strip_prefix('g')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn hints(
    t: &Theme,
    choices: impl IntoIterator<Item = Hint>,
    width: usize,
    help_key: Option<&str>,
) -> Line<'static> {
    let key_style = Style::default().fg(t.text).add_modifier(Modifier::BOLD);
    let label_style = Style::default().fg(t.text_dim);
    let mut line = Line::default();
    let help_key = help_key.filter(|k| !k.is_empty());
    let help_reserve = help_key.map_or(0, |k| 3 + k.width() + 5);
    let mut room = width.saturating_sub(help_reserve);
    for (key, label) in choices {
        if key.is_empty() {
            continue;
        }
        let gap = if line.spans.is_empty() { "" } else { "   " };
        let len = gap.len() + key.width() + 1 + label.width();
        if len <= room {
            line.push_span(Span::styled(format!("{gap}{key}"), key_style));
            line.push_span(Span::styled(format!(" {label}"), label_style));
            room -= len;
        }
    }
    if let Some(hk) = help_key {
        line.push_span(Span::styled(
            if line.spans.is_empty() {
                hk.to_string()
            } else {
                format!("   {hk}")
            },
            key_style,
        ));
        line.push_span(Span::styled(" more", label_style));
    }
    line
}

pub(super) fn draw(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let t = &app.theme;
    let pad = if area.width >= 50 { 2 } else { 1 };
    let row = area.inner(ratatui::layout::Margin::new(pad, 0));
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
        let (tail, tail_w) = input_text.window(max_cols);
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

    if app.overlay == Overlay::Finish {
        let keys = [
            ("Enter".to_string(), "close review"),
            ("y".to_string(), "copy summary"),
            ("Esc".to_string(), "keep looking"),
        ];
        frame.render_widget(hints(t, keys, width, None), row);
        return;
    }
    if let Some(comp) = &app.composer {
        let mut keys: Vec<Hint> = vec![("Enter".to_string(), "save draft")];
        if app.store.is_some() {
            keys.push(("Ctrl+Enter".to_string(), "send now"));
        }
        if comp.intent().is_some() {
            keys.push(("Tab".to_string(), "change type"));
        }
        keys.push(("Esc".to_string(), "cancel"));
        if comp.is_suggestion() {
            keys.push(("↑/↓".to_string(), "field"));
        }
        keys.push(("Shift+Enter".to_string(), "new line"));
        if comp.needs_text && comp.body.trim().is_empty() {
            let warning = truncate_ellipsis("!  Write something first", width);
            let room = width.saturating_sub(warning.width() + 3);
            frame.render_widget(hints(t, keys, room, None), row);
            frame.render_widget(
                Line::styled(warning, Style::default().fg(t.changed_fg)).right_aligned(),
                row,
            );
        } else {
            frame.render_widget(hints(t, keys, width, None), row);
        }
        return;
    }

    let help_key = app.keymap.primary_key(Help);
    if app.pending_g {
        frame.render_widget(Line::styled("g …", Style::default().fg(t.accent)), row);
        let mut keys: Vec<Hint> = Vec::with_capacity(10);
        let mut push_g = |cmd: Command, label: &'static str| {
            if let Some(k) = after_g(app, cmd) {
                keys.push((k, label));
            }
        };
        if app.has_in_scope_notes() {
            push_g(NextNote, "notes");
        }
        if app.state.brief.as_ref().is_some_and(|b| !b.steps.is_empty()) {
            push_g(NextStep, "walk");
        }
        let (rev, tot, _) = app.review_progress();
        if rev < tot {
            push_g(NextUnreviewed, "next");
        }
        if !app.state.snapshots.is_empty() {
            push_g(Rounds, "re-review");
        }
        if app.history.has_back() {
            push_g(JumpBack, "back");
        }
        if !app.diffs.is_empty() {
            push_g(FilterPaths, "paths");
        }
        if app.active_file().is_some() {
            push_g(CommentFile, "file comment");
        }
        if app.active_file_has_symbols() {
            push_g(Definition, "definition");
        }
        if app.hit_map.borrow().active_note.is_some() {
            push_g(PromoteNote, "promote");
        }
        if app.view_mode != ViewMode::SymbolTree {
            push_g(CycleSkim, "skim");
        }
        if app.state.brief.as_ref().is_some_and(|b| !b.steps.is_empty()) {
            push_g(ToggleStepLens, "step lens");
        }
        push_g(ToggleTests, "tests");
        push_g(ToggleHideReviewed, "unreviewed");
        frame.render_widget(
            hints(t, keys, width.saturating_sub(5), Some(help_key)).right_aligned(),
            row,
        );
        return;
    }
    if let Some(line) = &app.goto_line {
        let prefix = "Go to line  :";
        let keys = [("Esc".to_string(), "cancel"), ("Enter".to_string(), "jump")];
        let max_cols = width.saturating_sub(prefix.width() + 1);
        let (tail, tail_w) = line.window(max_cols);
        let prompt_w = prefix.width() + usize::from(tail_w);
        frame.render_widget(
            hints(t, keys, width.saturating_sub(prompt_w + 2), None).right_aligned(),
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

    let status = app.status_message.as_deref().map(|message| {
        let (marker, color) = match app.status_severity {
            StatusSeverity::Error => ("✕  ", t.deleted_fg),
            StatusSeverity::Warning => ("!  ", t.changed_fg),
            StatusSeverity::Info => ("", t.text_dim),
        };
        let message = truncate_ellipsis(message, width.saturating_sub(9 + marker.width()));
        Line::styled(format!("{marker}{message}"), Style::default().fg(color))
    });
    let room = width.saturating_sub(status.as_ref().map_or(0, |line| line.width() + 3));
    let image_meta = app.active_binary_image_meta();
    let is_image_view = image_meta.is_some();
    let hits = app.hit_map.borrow();
    let pan_pair = pair_keys(app, PanLeft, PanRight, "/");
    let pan = if is_image_view || pan_pair.is_empty() {
        None
    } else if app.display.wrap_offset > 0 || hits.wrap_extra > 0 {
        Some((pan_pair, "scroll line"))
    } else if app.code_offset > 0 {
        Some((pan_pair, "pan (0 reset)"))
    } else if hits.max_code_offset > 0 {
        Some((pan_pair, "pan"))
    } else {
        None
    };
    let unwrap_key = key_for(app, ToggleWrap);
    let unwrap = (pan.is_none() && !is_image_view && app.wraps_code() && !unwrap_key.is_empty())
        .then_some((unwrap_key, "unwrap"));
    let next_note_key = key_for(app, NextNote);
    let next_note = (app.guidance.visible && hits.active_note.is_none() && !next_note_key.is_empty())
        .then_some((next_note_key, if room >= 20 { "next note" } else { "next" }));
    let threads_key = key_for(app, ToggleThreads);
    let threads = (app.inline_threads.hidden && !threads_key.is_empty())
        .then_some((threads_key, if room >= 22 { "show threads" } else { "show" }));
    let drawer_key = key_for(app, Threads);
    let drawer = (app.inline_threads.hidden && !drawer_key.is_empty())
        .then_some((drawer_key, "drawer"));
    let actions = actions(app, &hits, area, image_meta.as_ref());
    let send_key = key_for(app, PreviewBatch);
    let send = (!send_key.is_empty()).then_some((send_key, "send"));
    let send = send.filter(|s| app.pending_send_count() > 0 && !actions.contains(s));
    let match_pair = pair_keys(app, PreviousMatch, NextMatch, " / ");
    let matches = (app.active_match_idx.is_some() && !match_pair.is_empty())
        .then_some((match_pair, "match"));
    let choices = next_note
        .into_iter()
        .chain(threads)
        .chain(drawer)
        .chain(matches)
        .chain(pan)
        .chain(send)
        .chain(actions)
        .chain(unwrap)
        .take(5);
    let hints = hints(t, choices, room, Some(help_key));
    frame.render_widget(hints, row);
    if let Some(status) = status {
        frame.render_widget(status.right_aligned(), row);
    }
}
