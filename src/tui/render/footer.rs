use super::super::{BinaryImageMeta, UiHitMap, input};
use super::super::keymap::{Command::*, key_for};
use super::*;

type Hint = (&'static str, &'static str);

const HUNKS: &str = "( / )";
const FILES: &str = "[ / ]";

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
    let esc_hint = if app.active_file_has_symbols() {
        Some((key_for(Leave), "symbols"))
    } else if rail_visible && app.focus == Focus::Main {
        Some((key_for(Leave), "files"))
    } else {
        None
    };

    let mut out = Vec::with_capacity(6);
    match (app.focus, app.view_mode, rail_visible) {
        (Focus::FileRail, _, true) if app.browse.tree.is_some() => {
            out.extend([
                (key_for(Activate), "open"),
                (key_for(AllFiles), "changes"),
                (key_for(SwitchPane), "code"),
                (key_for(SearchWorktree), "search"),
            ]);
        }
        _ if app.preview.is_some() => {
            out.push((key_for(Preview), "source"));
            out.push((key_for(Comment), "comment"));
            if app.markdown_selected_has_link() {
                out.push((key_for(Activate), "link"));
            }
            out.push(("j/k", "move"));
        }
        (Focus::FileRail, _, true) => match hits.active_rail_entry.as_ref() {
            Some(RailEntry::MutedHeader(_)) => {
                out.push((key_for(Activate), if app.show_muted { "hide" } else { "show" }));
                out.push((key_for(SwitchPane), "code"));
            }
            Some(RailEntry::Folder { collapsed, .. }) => {
                out.push((key_for(Activate), if *collapsed { "expand" } else { "collapse" }));
                out.push((key_for(MarkReviewed), "reviewed"));
                out.push((key_for(SwitchPane), "code"));
                if multi_files {
                    out.push((FILES, "file"));
                }
            }
            Some(RailEntry::File { file_idx, .. }) => {
                out.push((key_for(Activate), "open"));
                let is_transient = app
                    .diffs
                    .get(*file_idx)
                    .is_none_or(|f| app.transient_paths.contains(&f.path));
                if !is_transient {
                    out.push((key_for(MarkReviewed), "reviewed"));
                }
                out.push((key_for(SwitchPane), "code"));
                if multi_files {
                    out.push((FILES, "file"));
                }
            }
            Some(RailEntry::Gap) | None => {
                out.push((key_for(SwitchPane), "code"));
            }
        },
        _ if hits.note_outdated => {
            out.extend([
                (key_for(DismissNote), "dismiss"),
                (key_for(NextNote), "next note"),
                (key_for(ToggleNotes), "hide"),
                (key_for(PreviousNote), "previous"),
            ]);
        }
        _ if hits.active_note.is_some() => {
            out.extend([
                (key_for(AskNote), "ask"),
                (key_for(DismissNote), "dismiss"),
                (key_for(NextNote), "next note"),
                (key_for(ToggleNotes), "hide"),
            ]);
        }
        _ if app.svg_preview_active && app.is_active_file_svg() => {
            out.push((key_for(Preview), "XML diff"));
            if image_meta.is_some_and(BinaryImageMeta::has_both) {
                out.push((key_for(SwitchPane), "mode"));
            }
            if app.can_open_rex_viewer() {
                out.push((key_for(OpenViewer), "Rex viewer"));
            }
            out.push((key_for(Comment), "comment"));
            if !app.diffs.is_empty() && image_meta.is_some_and(|m| !m.transient) {
                out.push((key_for(MarkReviewed), "reviewed"));
            }
            if multi_files {
                out.push((FILES, "file"));
            }
        }
        _ if let Some(meta) = image_meta => {
            if meta.has_both() {
                out.push((key_for(Preview), "mode"));
            }
            if app.can_open_rex_viewer() {
                out.push((key_for(OpenViewer), "Rex viewer"));
            }
            out.push((key_for(Comment), "comment"));
            if !app.diffs.is_empty() && !meta.transient {
                out.push((key_for(MarkReviewed), "reviewed"));
            }
            if multi_files {
                out.push((FILES, "file"));
            }
        }
        _ if let Some(thread) = app.thread_under_cursor() => {
            match thread.status {
                ThreadStatus::Resolved => {
                    out.push((key_for(Activate), "open or fold"));
                    out.push((key_for(Reopen), "reopen"));
                }
                status if status.is_pending_send() => out.push((key_for(PreviewBatch), "send")),
                status => {
                    out.push((key_for(Resolve), "resolve"));
                    if thread.suggestion.as_deref().is_some_and(|s| !s.is_empty()) {
                        out.push((key_for(ApplySuggestion), "apply"));
                    }
                    if status.is_waiting_on_human() {
                        out.push((key_for(Reopen), "reply"));
                    }
                }
            }
            out.push((key_for(NextThread), "next thread"));
            out.push((key_for(Threads), "all threads"));
            out.push((key_for(MarkReviewed), "reviewed"));
        }
        (_, ViewMode::SymbolTree, _) => {
            let active_transient = app
                .active_file()
                .is_none_or(|f| app.transient_paths.contains(&f.path));
            match hits.active_symbol_row.as_ref() {
                Some(SymbolTreeRow::SymbolHeader { expanded, .. }) => {
                    out.push((key_for(Activate), if *expanded { "collapse" } else { "expand" }));
                    if !active_transient {
                        out.push((key_for(MarkReviewed), "reviewed"));
                    }
                    if can_fold {
                        out.push((key_for(FoldFile), "fold file"));
                    }
                    out.push((key_for(OpenInFile), "diff"));
                    out.push((key_for(ToggleRail), "files"));
                }
                Some(SymbolTreeRow::CodeLine { .. }) => {
                    out.extend([
                        (key_for(Comment), "comment"),
                        (key_for(Activate), "open diff"),
                        (key_for(Collapse), "collapse"),
                        (key_for(ToggleRail), "files"),
                    ]);
                }
                Some(SymbolTreeRow::UnchangedToggle { showing_all, .. }) => {
                    out.push((key_for(Activate), if *showing_all {
                            "hide unchanged"
                        } else {
                            "show unchanged"
                        },
                    ));
                    out.push((key_for(OpenInFile), "diff"));
                    out.push((key_for(ToggleRail), "files"));
                }
                Some(
                    SymbolTreeRow::ThreadHeader { .. }
                    | SymbolTreeRow::ThreadBody { .. }
                    | SymbolTreeRow::ThreadSuggestion { .. }
                    | SymbolTreeRow::ThreadReply { .. },
                ) => {}
                None => {
                    if can_fold {
                        out.push((key_for(FoldFile), "fold file"));
                    }
                    out.push((key_for(OpenInFile), "diff"));
                    out.push((key_for(ToggleRail), "files"));
                }
            }
        }
        _ if hits.regions.iter().any(|(_, target)| {
            matches!(target, ClickTarget::ToggleHunkFold { row_idx } if *row_idx == app.diff_cursor)
        }) => {
            out.push((key_for(Comment), "comment"));
            out.push((key_for(Activate), "toggle hunk"));
            if can_fold {
                out.push((key_for(FoldFile), "fold file"));
            }
            if multi_hunks {
                out.push((HUNKS, "hunk"));
            }
            if multi_files {
                out.push((FILES, "file"));
            }
        }
        _ if hits.regions.iter().any(|(_, target)| {
            matches!(target, ClickTarget::DiffContextGap { row_idx, .. } if *row_idx == app.diff_cursor)
        }) => {
            out.push((key_for(ExpandGap), "context"));
            out.push((key_for(Activate), "expand gap"));
            if let Some(esc) = esc_hint {
                out.push(esc);
            }
            if multi_files {
                out.push((FILES, "file"));
            }
        }
        _ => {
            if app.active_file().is_some() {
                out.push((key_for(Comment), "comment"));
            } else {
                out.push((key_for(ScopeMenu), "scope"));
            }
            if app.state.threads.iter().any(|tr| tr.status.is_waiting_on_human()) {
                out.push((key_for(NextThread), "next reply"));
            }
            if multi_hunks {
                out.push((HUNKS, "hunk"));
            }
            if let Some(esc) = esc_hint {
                out.push(esc);
            }
            if multi_files {
                out.push((FILES, "file"));
            }
        }
    }
    out
}

fn after_g(command: super::super::keymap::Command) -> &'static str {
    key_for(command).trim_start_matches('g')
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
    let mut room = width.saturating_sub(if help { 9 } else { 0 });
    for (key, label) in choices {
        let gap = if line.spans.is_empty() { "" } else { "   " };
        let len = gap.len() + key.width() + 1 + label.width();
        if len <= room {
            line.push_span(Span::styled(format!("{gap}{key}"), key_style));
            line.push_span(Span::styled(format!(" {label}"), label_style));
            room -= len;
        }
    }
    if help {
        line.push_span(Span::styled(
            if line.spans.is_empty() { "?" } else { "   ?" },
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
        let keys = [("Enter", "close review"), ("y", "copy summary"), ("Esc", "keep looking")];
        frame.render_widget(hints(t, keys, width, false), row);
        return;
    }
    if let Some(comp) = &app.composer {
        let mut keys: Vec<Hint> = vec![("Enter", "save draft")];
        if app.store.is_some() {
            keys.push(("Ctrl+Enter", "send now"));
        }
        if comp.intent().is_some() {
            keys.push(("Tab", "change type"));
        }
        keys.push(("Esc", "cancel"));
        if comp.is_suggestion() {
            keys.push(("↑/↓", "field"));
        }
        keys.push(("Shift+Enter", "new line"));
        if comp.needs_text && comp.body.trim().is_empty() {
            let warning = truncate_ellipsis("!  Write something first", width);
            let room = width.saturating_sub(warning.width() + 3);
            frame.render_widget(hints(t, keys, room, false), row);
            frame.render_widget(
                Line::styled(warning, Style::default().fg(t.changed_fg)).right_aligned(),
                row,
            );
        } else {
            frame.render_widget(hints(t, keys, width, false), row);
        }
        return;
    }

    if app.pending_g {
        frame.render_widget(Line::styled("g …", Style::default().fg(t.accent)), row);
        let mut keys: Vec<Hint> = Vec::with_capacity(10);
        if app.has_in_scope_notes() {
            keys.push((after_g(NextNote), "notes"));
        }
        if app.state.brief.as_ref().is_some_and(|b| !b.steps.is_empty()) {
            keys.push((after_g(NextStep), "walk"));
        }
        let (rev, tot, _) = app.review_progress();
        if rev < tot {
            keys.push((after_g(NextUnreviewed), "next"));
        }
        if !app.state.snapshots.is_empty() {
            keys.push((after_g(Rounds), "re-review"));
        }
        if app.history.has_back() {
            keys.push((after_g(JumpBack), "back"));
        }
        if !app.diffs.is_empty() {
            keys.push((after_g(FilterPaths), "paths"));
        }
        if app.active_file().is_some() {
            keys.push((after_g(CommentFile), "file comment"));
        }
        if app.active_file_has_symbols() {
            keys.push((after_g(Definition), "definition"));
        }
        keys.push((after_g(ToggleTests), "tests"));
        keys.push((after_g(ToggleHideReviewed), "unreviewed"));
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
        let (tail, tail_w) = line.window(max_cols);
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
    let pan = if is_image_view {
        None
    } else if app.display.wrap_offset > 0 || hits.wrap_extra > 0 {
        Some(("H/L", "scroll line"))
    } else if app.code_offset > 0 {
        Some(("H/L", "pan (0 reset)"))
    } else if hits.max_code_offset > 0 {
        Some(("H/L", "pan"))
    } else {
        None
    };
    let unwrap = (pan.is_none() && !is_image_view && app.wraps_code())
        .then_some((key_for(ToggleWrap), "unwrap"));
    let next_note = (app.guidance.visible && hits.active_note.is_none())
        .then_some((key_for(NextNote), if room >= 20 { "next note" } else { "next" }));
    let threads = app
        .inline_threads
        .hidden
        .then_some((key_for(ToggleThreads), if room >= 22 { "show threads" } else { "show" }));
    let actions = actions(app, &hits, area, image_meta.as_ref());
    let send = (key_for(PreviewBatch), "send");
    let send = (app.pending_send_count() > 0 && !actions.contains(&send)).then_some(send);
    let matches = app.active_match_idx.map(|_| ("{ / }", "match"));
    let choices = next_note
        .into_iter()
        .chain(threads)
        .chain(app.inline_threads.hidden.then_some((key_for(Threads), "drawer")))
        .chain(matches)
        .chain(pan)
        .chain(send)
        .chain(actions)
        .chain(unwrap)
        .take(5);
    let hints = hints(t, choices, room, true);
    frame.render_widget(hints, row);
    if let Some(status) = status {
        frame.render_widget(status.right_aligned(), row);
    }
}
