use super::super::input::TextInput;
use super::super::keymap::{self, Binding, Command, Command::*, Group};
use super::*;

fn key_for(app: &App, command: Command) -> &str {
    let key = app.keymap.primary_key(command);
    if key.is_empty() { "—" } else { key }
}

const KEY_COLUMN: usize = 22;
const COLUMN_GAP: u16 = 3;
/// Both columns fit their labels from this screen width on.
const TWO_COLUMN_WIDTH: u16 = 110;

fn pretty(key: &str) -> String {
    let (modifiers, name) = match key.rfind('+') {
        Some(i) if i + 1 < key.len() => key.split_at(i + 1),
        _ => ("", key),
    };
    let name = match name {
        "PageDown" => "PgDn",
        "PageUp" => "PgUp",
        "Down" => "↓",
        "Up" => "↑",
        "Left" => "←",
        "Right" => "→",
        other => other,
    };
    format!("{modifiers}{name}")
}

/// Key text and label of each row. Bindings that share a label share a row.
fn rows(app: &App, group: Group) -> Vec<(String, &'static str)> {
    let bindings: Vec<&Binding> = keymap::BINDINGS.iter().filter(|b| b.group == group).collect();
    bindings
        .chunk_by(|a, b| a.label == b.label)
        .map(|pair| {
            let keys = |i: usize| {
                let keys: Vec<String> = pair
                    .iter()
                    .filter_map(|b| app.keymap.keys_for(b.command).get(i))
                    .map(|key| pretty(key))
                    .collect();
                keys.join(" ")
            };
            // Alternatives that do not fit the key column are left to the README.
            let mut text = keys(0);
            let alternatives = keys(1);
            if !alternatives.is_empty() && text.width() + 1 + alternatives.width() <= KEY_COLUMN {
                text = format!("{text} {alternatives}");
            }
            if text.is_empty() {
                text = "—".to_string();
            }
            (text, pair[0].label)
        })
        .collect()
}

fn sections(app: &App) -> Vec<(String, Vec<(String, &'static str)>)> {
    let here = match (app.focus, app.view_mode) {
        (Focus::FileRail, _) if app.is_rail_visible(app.last_width) => Group::Files,
        (_, ViewMode::SymbolTree) => Group::Symbols,
        _ => Group::Diff,
    };
    let mut sections = vec![(format!("Here · {}", here.title()), rows(app, here))];
    sections.extend(
        Group::ALL
            .into_iter()
            .filter(|group| *group != here)
            .map(|group| (group.title().to_string(), rows(app, group))),
    );
    sections.extend(keymap::OTHER_KEYS.iter().map(|(title, keys)| {
        let rows = keys
            .iter()
            .map(|(keys, label)| {
                let keys: Vec<String> = keys.split(' ').map(pretty).collect();
                (keys.join(" "), *label)
            })
            .collect();
        ((*title).to_string(), rows)
    }));
    sections
}

type Section = Vec<Line<'static>>;

fn layout_sections(
    t: &Theme,
    sections: Vec<(String, Vec<(String, &'static str)>)>,
    width: usize,
    needle: &str,
) -> Vec<Section> {
    let heading = Style::default().fg(t.accent).add_modifier(Modifier::BOLD);
    let key_column = KEY_COLUMN.min(width * 2 / 5);
    let matches = |text: &str| text.to_lowercase().contains(needle);
    let mut out = Vec::new();
    for (title, rows) in sections {
        let whole_section = matches(&title);
        let mut lines = vec![Line::styled(title, heading)];
        for (keys, label) in rows {
            if !whole_section && !matches(&keys) && !matches(label) {
                continue;
            }
            let row = vec![
                Span::styled(format!(" {keys:<key_column$} "), Style::default().fg(t.text)),
                Span::styled(label, Style::default().fg(t.text_dim)),
            ];
            let indent = vec![Span::raw(" ".repeat(key_column + 2))];
            lines.extend(wrap_styled_spans(row, Vec::new(), indent, width));
        }
        if lines.len() > 1 {
            out.push(lines);
        }
    }
    out
}

/// Joins sections into columns of similar height without splitting a section.
fn columns(sections: Vec<Section>, count: usize) -> Vec<Section> {
    let height = |parts: &[Section]| {
        parts.iter().map(Vec::len).sum::<usize>() + parts.len().saturating_sub(1)
    };
    let split = if count == 1 {
        sections.len()
    } else {
        (0..=sections.len())
            .min_by_key(|&i| height(&sections[..i]).max(height(&sections[i..])))
            .unwrap_or(0)
    };
    [&sections[..split], &sections[split..]]
        .into_iter()
        .filter(|parts| !parts.is_empty())
        .map(|parts| parts.join(&Line::default()))
        .collect()
}

/// The keys that matter for the row under the cursor. `?` again lists every shortcut.
pub(super) fn draw_short(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let t = &app.theme;
    let explain = format!("ask {} to explain", app.agent_name());
    let explain = explain.as_str();
    let files = app.focus == Focus::FileRail && app.is_rail_visible(app.last_width);
    let (title, act) = if files {
        ("Keys for this file", [
            (key_for(app, Activate), "open"),
            (key_for(app, MarkReviewed), "mark reviewed"),
            (key_for(app, FilterPaths), "filter by path"),
            (key_for(app, ToggleTests), "hide tests"),
            (key_for(app, ToggleHideReviewed), "hide reviewed files"),
            (key_for(app, AllFiles), "browse all files"),
        ])
    } else if app.thread_under_cursor().is_some() {
        ("Keys for this thread", [
            (key_for(app, Resolve), "resolve"),
            (key_for(app, Reopen), "reply"),
            (key_for(app, ApplySuggestion), "apply the suggestion"),
            (key_for(app, MarkReviewed), "mark reviewed"),
            (key_for(app, ToggleThreads), "hide threads"),
            (key_for(app, Threads), "list all threads"),
        ])
    } else if app.view_mode == ViewMode::SymbolTree {
        ("Keys for this symbol", [
            (key_for(app, Activate), "show or hide code"),
            (key_for(app, MarkReviewed), "mark reviewed"),
            (key_for(app, Comment), "comment"),
            (key_for(app, Explain), explain),
            (key_for(app, ToggleUnchangedSymbols), "show unchanged"),
            (key_for(app, FileDiff), "open the file diff"),
        ])
    } else {
        ("Keys for this line", [
            (key_for(app, Comment), "comment"),
            (key_for(app, Question), "ask a question"),
            (key_for(app, Explain), explain),
            (key_for(app, MarkReviewed), "mark reviewed"),
            (key_for(app, ExpandGap), "show more lines"),
            (key_for(app, Hover), "docs and references"),
        ])
    };
    let pair = |a, b| format!("{} {}", key_for(app, a), key_for(app, b));
    let (threads, hunks) = (pair(NextThread, PreviousThread), pair(PreviousHunk, NextHunk));
    let (names, unreviewed) =
        (pair(PreviousFile, NextFile), pair(PreviousUnreviewed, NextUnreviewed));
    let go = [
        (threads.as_str(), "next, previous thread"),
        (hunks.as_str(), "previous, next change"),
        (names.as_str(), "previous, next file"),
        (unreviewed.as_str(), "not yet reviewed"),
        (key_for(app, QuickOpen), "open any file"),
        (key_for(app, ScopeMenu), "choose what to review"),
    ];
    let popup = Popup::picker(area, 80);
    let width = popup.capacity().width;
    let columns = if width >= 64 { 2 } else { 1 };
    let rows = if columns == 2 { 7 } else { 15 };
    let inner = popup.draw(frame, app, title, "? all keys   / find   Esc close", rows);
    let heading = Style::default().fg(t.accent).add_modifier(Modifier::BOLD);
    for (i, (title, keys)) in [("Act", act), ("Move", go)].into_iter().enumerate() {
        let (x, y) = if columns == 2 { (i as u16 * (width / 2), 0) } else { (0, i as u16 * 8) };
        let mut lines = vec![Line::styled(title, heading)];
        lines.extend(keys.into_iter().map(|(key, label)| {
            let bold = Style::default().fg(t.text).add_modifier(Modifier::BOLD);
            Line::from(vec![
                Span::styled(format!("{key:<8}"), bold),
                Span::styled(label.to_owned(), Style::default().fg(t.text_dim)),
            ])
        }));
        let col_w = if columns == 2 && i == 0 {
            (width / 2).saturating_sub(2)
        } else {
            inner.width.saturating_sub(x)
        };
        let rect = Rect::new(inner.x + x, inner.y + y, col_w, 7);
        frame.render_widget(Paragraph::new(lines), rect.intersection(inner));
    }
}

pub(super) fn draw(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    scroll: usize,
    filter: Option<&TextInput>,
) {
    let t = &app.theme;
    let two_columns = area.width >= TWO_COLUMN_WIDTH;
    let popup = Popup::tall(area, if two_columns { 132 } else { 72 });
    let capacity = popup.capacity();
    let (count, width) = if two_columns {
        (2, usize::from(capacity.width - COLUMN_GAP) / 2)
    } else {
        (1, usize::from(capacity.width))
    };
    let lay_out = |needle: &str| columns(layout_sections(t, sections(app), width, needle), count);
    let height = |columns: &[Section]| columns.iter().map(Vec::len).max().unwrap_or(0);

    let all = lay_out("");
    let header = if capacity.height >= 8 { 2 } else { 1 };
    // The top edge fits the full list, so the query stays put while results come and go.
    let popup = popup.pin_top(height(&all) + usize::from(header));
    let shown = match filter.map(|f| f.trim().to_lowercase()) {
        Some(needle) if !needle.is_empty() => lay_out(&needle),
        _ => all,
    };

    let needed = height(&shown).max(1) + usize::from(header);

    let visible = usize::from(capacity.height.saturating_sub(header));
    let max_scroll = height(&shown).saturating_sub(visible);
    {
        let mut map = app.hit_map.borrow_mut();
        map.help_max_scroll = max_scroll;
        map.help_page = visible.saturating_sub(1).max(1);
    }
    let scroll = scroll.min(max_scroll);
    let mut hint = if filter.is_some() {
        "Esc all shortcuts".to_string()
    } else {
        "/ find   Esc close".to_string()
    };
    if max_scroll > 0 {
        let keys = if filter.is_some() { "↑↓" } else { "j/k" };
        hint = format!("{keys} scroll {}/{}   {hint}", scroll + 1, max_scroll + 1);
    }
    let inner = popup.draw(frame, app, "Shortcuts", &hint, needed);
    match filter {
        Some(filter) => popup::render_query(frame, inner, t, filter, "Find a shortcut"),
        None => frame.render_widget(
            Line::styled("/ Find a shortcut", Style::default().fg(t.text_muted)),
            inner,
        ),
    }
    let body = Rect {
        y: inner.y + header.min(inner.height),
        height: inner.height.saturating_sub(header),
        ..inner
    };
    if shown.is_empty() {
        frame.render_widget(
            Line::styled("No matching shortcut", Style::default().fg(t.text_dim)),
            body,
        );
    }
    for (i, lines) in shown.into_iter().enumerate() {
        let x = body.x + i as u16 * (width as u16 + COLUMN_GAP);
        let column = Rect::new(x, body.y, width as u16, body.height);
        frame.render_widget(Paragraph::new(lines).scroll((scroll as u16, 0)), column);
    }
}
