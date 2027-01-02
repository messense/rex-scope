use super::super::{UiHitMap, input};
use super::*;

type Hint = (&'static str, &'static str);

fn actions(app: &App, hits: &UiHitMap, area: Rect, is_image_view: bool) -> [Hint; 4] {
    let rail_visible = app.is_rail_visible(area.width);
    match (app.focus, app.view_mode, rail_visible) {
        (Focus::FileRail, _, true) if app.browse.tree.is_some() => [
            ("Enter", "open"), ("4", "changes"), ("Tab", "code"), ("Ctrl+G", "search"),
        ],
        _ if app.preview.is_some() => [
            ("m", "source"), ("c", "comment"), ("Enter", "link"), ("j/k", "move"),
        ],
        (Focus::FileRail, _, true) => [
            ("Enter", "open"), ("Space", "reviewed"), ("Tab", "code"), ("[ / ]", "file"),
        ],
        _ if hits.note_outdated => [
            ("gx", "dismiss"), ("gn", "next note"), ("ga", "hide"), ("gN", "previous"),
        ],
        _ if hits.active_note.is_some() => [
            ("gq", "ask"), ("gx", "dismiss"), ("gn", "next note"), ("ga", "hide"),
        ],
        _ if app.svg_preview_active && app.is_active_file_svg() => [
            ("m", "XML diff"), ("Tab", "mode"), ("c", "comment"), ("[ / ]", "file"),
        ],
        _ if is_image_view => [
            ("m", "mode"), ("c", "comment"), ("Space", "reviewed"), ("[ / ]", "file"),
        ],
        (_, ViewMode::SymbolTree, _) => [
            ("Enter", "expand"), ("Z", "fold file"), ("f", "diff"), ("z", "files"),
        ],
        _ if hits.regions.iter().any(|(_, target)| {
            matches!(target, ClickTarget::ToggleHunkFold { row_idx } if *row_idx == app.diff_cursor)
        }) => [
            ("c", "comment"), ("Enter", "toggle hunk"), ("Z", "fold file"), ("( / )", "hunk"),
        ],
        _ if hits.regions.iter().any(|(_, target)| {
            matches!(target, ClickTarget::DiffContextGap { row_idx, .. } if *row_idx == app.diff_cursor)
        }) => [
            ("e", "context"), ("Enter", "expand gap"), ("Esc", "symbols"), ("[ / ]", "file"),
        ],
        _ => [
            ("c", "comment"), ("( / )", "hunk"), ("Esc", "symbols"), ("[ / ]", "file"),
        ],
    }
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
        frame.render_widget(Line::styled(status, muted), row);
        frame.render_widget(
            hints(t, keys.iter().copied(), width - status.width() - 2, false).right_aligned(),
            row,
        );
        return;
    }

    if app.pending_g {
        frame.render_widget(Line::styled("g …", Style::default().fg(t.accent)), row);
        let keys = [
            ("n", "notes"),
            ("w", "walk"),
            ("]", "next"),
            ("/", "paths"),
            ("R", "re-review"),
        ];
        frame.render_widget(hints(t, keys, width - 5, true).right_aligned(), row);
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
    let (marker, color) = match message.map(classify_status_severity) {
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
    let is_image_view = app.active_binary_image_meta().is_some();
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
        .chain(actions(app, &hits, area, is_image_view))
        .take(4);
    frame.render_widget(left, row);
    frame.render_widget(hints(t, choices, room, true).right_aligned(), row);
}
