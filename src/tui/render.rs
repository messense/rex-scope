mod batch;
use super::input::TextInput;
use super::status::StatusSeverity;
mod notes;
mod threads;
pub(super) mod popup;
use popup::Popup;
mod cards;
mod composer;
mod finish;
pub(super) use finish::summary as finish_summary;
mod footer;
mod header;
mod help;

use super::display::{CodeRow, gutter_width, line_num_width, pane_padding, wrap_spans};
use crate::highlight::{self, StyledSpan, TokenKind};
use crate::lsp::{HoverInfo, LspLocation};
use crate::model::{
    DiffLineKind, FileDiff, ReplyAuthor, ReviewBrief, ReviewSalience, ReviewThread, SymbolChange,
    SymbolNode, ThreadIntent, ThreadStatus, review_key,
};
use crate::rex::AgentPane;
use crate::symbols::LOOSE_KIND;
use crate::theme::Theme;
use crate::tui::{
    App, ClickTarget, ComposerField, ComposerMode, ComposerState, ContentMatch, DiffLayout,
    DiffRow, FileSearchHit, Focus, NARROW_WIDTH_THRESHOLD, Overlay, QuickSearchState, RailEntry,
    ScopeMenuItem, SearchMode, SplitRow, SplitSide, SymbolTreeRow, ViewMode, rail_grouped, rail_indent,
};
use crate::vcs::{BranchInfo, CommitInfo};
use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Borders, Clear, List, ListItem, Padding, Paragraph, Wrap};
use std::cell::Cell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

fn opt_bg(color: Color) -> Option<Color> {
    (color != Color::Reset).then_some(color)
}

fn with_opt_bg(style: Style, bg: Option<Color>) -> Style {
    match bg {
        Some(c) => style.bg(c),
        None => style,
    }
}






/// A choice in a row of tabs or switches.
fn tab_style(t: &Theme, active: bool) -> Style {
    if !active {
        return Style::default().fg(t.text_dim);
    }
    let style = Style::default().fg(t.accent).add_modifier(Modifier::BOLD);
    if t.uses_no_color() { style.add_modifier(Modifier::UNDERLINED) } else { style }
}

/// The one filled button of a card or popup.
fn button_style(t: &Theme, color: Color) -> Style {
    let style = Style::default().add_modifier(Modifier::BOLD);
    if t.uses_no_color() {
        style.add_modifier(Modifier::REVERSED)
    } else {
        style.fg(t.button_fg).bg(color)
    }
}

/// `key label`, with the key in bold text. A label that starts with a space is a button.
fn key_label(t: &Theme, text: &str, style: Style) -> Line<'static> {
    match text.split_once(' ') {
        Some((key, label)) if !key.is_empty() => Line::from(vec![
            Span::styled(key.to_owned(), Style::default().fg(t.text).add_modifier(Modifier::BOLD)),
            Span::styled(format!(" {label}"), style),
        ]),
        _ => Line::styled(text.to_owned(), style),
    }
}

pub(super) fn list_selection_style(t: &Theme, selected: bool, focused: bool) -> Style {
    if !selected {
        Style::default().fg(t.text)
    } else if t.uses_no_color() {
        Style::default().add_modifier(Modifier::REVERSED)
    } else if focused {
        Style::default().bg(t.selected_bg).fg(t.selected_fg)
    } else {
        Style::default().bg(t.selected_unfocused_bg).fg(t.text)
    }
}

/// `left`, then `right` against the right edge with two spaces between its parts. Drops parts of
/// `right` from its start until the row fits.
fn spread(
    mut left: Vec<Span<'static>>,
    mut right: Vec<(String, Style)>,
    width: usize,
) -> Line<'static> {
    let used: usize = left.iter().map(Span::width).sum();
    let size = |right: &[(String, Style)]| {
        right.iter().map(|(s, _)| s.width()).sum::<usize>() + right.len().saturating_sub(1) * 2
    };
    while !right.is_empty() && used + 2 + size(&right) > width {
        right.remove(0);
    }
    left.push(Span::raw(" ".repeat(width.saturating_sub(used + size(&right)))));
    for (i, (text, style)) in right.into_iter().enumerate() {
        if i > 0 {
            left.push(Span::raw("  "));
        }
        left.push(Span::styled(text, style));
    }
    Line::from(left)
}

/// `+added` and `−deleted`, each right-aligned to `width` cells.
fn counts(t: &Theme, added: usize, deleted: usize, width: usize) -> [Span<'static>; 2] {
    [("+", added, t.added_fg), ("−", deleted, t.deleted_fg)].map(|(sign, count, color)| {
        let text = if count > 0 { format!("{sign}{count}") } else { String::new() };
        Span::styled(format!("{text:>width$}"), Style::default().fg(color))
    })
}

fn count_width(count: usize) -> usize {
    if count > 0 { decimal_digits(count) + 1 } else { 0 }
}

/// `+added` and `−deleted`, each right-aligned to its own column with one space between them.
fn counts_aligned(t: &Theme, added: usize, deleted: usize, add_w: usize, del_w: usize) -> Vec<Span<'static>> {
    let mut out = Vec::with_capacity(2);
    if add_w > 0 {
        let text = if added > 0 { format!("+{added}") } else { String::new() };
        out.push(Span::styled(format!("{text:>add_w$}"), Style::default().fg(t.added_fg)));
    }
    if del_w > 0 {
        let slot = del_w + usize::from(add_w > 0);
        let text = if deleted > 0 { format!("−{deleted}") } else { String::new() };
        out.push(Span::styled(format!("{text:>slot$}"), Style::default().fg(t.deleted_fg)));
    }
    out
}

pub(super) fn counts_width(added: usize, deleted: usize) -> usize {
    (decimal_digits(added.max(deleted)) + 2).max(4)
}

/// Shows that an item was reviewed, or else whether it was added, deleted or renamed.
fn review_mark(t: &Theme, reviewed: bool, change: &'static str) -> Span<'static> {
    let (mark, color) = match change {
        _ if reviewed => ("✓", t.added_fg),
        "A" => ("A", t.added_fg),
        "D" => ("D", t.deleted_fg),
        "R" => ("R", t.changed_fg),
        "Δ" => ("M", t.changed_fg),
        _ => ("·", t.text_dim),
    };
    Span::styled(mark, Style::default().fg(color))
}

/// Who spoke last in the open threads, if anyone.
fn thread_icon<'a>(threads: impl Iterator<Item = &'a ReviewThread>) -> Option<Span<'static>> {
    let mut open = threads.filter(|tr| tr.status != ThreadStatus::Resolved).peekable();
    open.peek()?;
    Some(if open.any(|tr| tr.status.is_waiting_on_human()) {
        Span::raw(cards::AGENT)
    } else {
        Span::raw(cards::YOU)
    })
}

pub(super) fn modal_block_style(t: &Theme) -> Style {
    with_opt_bg(Style::default().fg(t.text), opt_bg(t.surface_bg))
}

pub fn draw(frame: &mut Frame<'_>, app: &App) {
    app.hit_map.borrow_mut().clear();

    let area = frame.area();
    if area.width < 40 || area.height < 10 {
        frame.render_widget(
            Paragraph::new("Terminal too small. Resize to 40×10.")
                .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    if let Some(rounds) = &app.rounds {
        rounds.draw(frame, area, app);
        return;
    }

    let [header, body, footer] = Layout::vertical([
        Constraint::Length(header::height(area)),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(area);

    app.refresh_natural_rail_width();
    header::draw(frame, header, app, area.width);
    draw_body(frame, body, app, area.width);
    app.highlight_drag(frame);
    footer::draw(frame, footer, app);

    if app.has_blocking_modal() && app.overlay != Overlay::Finish {
        app.hit_map.borrow_mut().clear_for_modal();
    } else if app.composer.is_some() {
        app.hit_map.borrow_mut().regions.retain(|(_, target)| {
            matches!(target, ClickTarget::ComposerAddDraft | ClickTarget::ComposerSendNow)
        });
    }

    if let Some(picker) = &app.checkout {
        picker.draw(frame, area, app);
    } else if let Some(search) = &app.repo_search {
        search.draw(frame, area, app);
    } else {
        match &app.overlay {
            Overlay::None | Overlay::Finish => {}
            Overlay::Preview { scroll, edit } => batch::draw(frame, area, app, *scroll, edit.as_ref()),
            Overlay::PullRequest => super::pr::draw(frame, area, app),
            Overlay::Threads { selected, scroll } => threads::draw(frame, area, app, *selected, *scroll),
            Overlay::Help { all: false, .. } => help::draw_short(frame, area, app),
            Overlay::Help { scroll, filter, .. } => help::draw(frame, area, app, *scroll, filter.as_ref()),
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
                endpoint,
            } => draw_commit_picker_overlay(frame, area, app, *selected, filter, commits, *endpoint),
            Overlay::QuickSearch(qs) => draw_quick_search_overlay(frame, area, app, qs),
            Overlay::AgentPicker { selected, panes } => {
                draw_agent_picker_overlay(frame, area, app, *selected, panes);
            }
            Overlay::LspHover { info, selected_ref, scroll } => {
                draw_lsp_hover_overlay(frame, area, app, info, *selected_ref, *scroll);
            }
            Overlay::LspDefinitions {
                server_name,
                symbol_hint,
                locations,
                selected,
            } => {
                draw_lsp_definitions_overlay(
                    frame,
                    area,
                    app,
                    server_name,
                    symbol_hint,
                    locations,
                    *selected,
                );
            }
        }
    }
}




fn draw_body(frame: &mut Frame<'_>, area: Rect, app: &App, frame_width: u16) {
    // Lines up with the last header row, so the divider meets the rule above it.
    let inset = |area: Rect| {
        let top = u16::from(area.height >= 20);
        let bottom = u16::from(area.height >= 28);
        Rect { y: area.y + top, height: area.height - top - bottom, ..area }
    };
    if app.is_rail_visible(area.width) {
        let rail_width = app.display.rail_width(area.width);
        let [rail, main] =
            Layout::horizontal([Constraint::Length(rail_width), Constraint::Min(24)]).areas(area);
        let color = if app.focus == Focus::FileRail {
            app.theme.border_active
        } else {
            app.theme.border_inactive
        };
        let divider = Block::default()
            .borders(Borders::RIGHT)
            .border_style(Style::default().fg(color));
        frame.render_widget(divider, rail);
        draw_file_rail(frame, inset(rail), app, frame_width);
        draw_main_pane(frame, inset(main), app, frame_width);
    } else {
        draw_main_pane(frame, inset(area), app, frame_width);
    }
}

pub(super) fn muted_label(count: usize, shown: bool) -> String {
    format!("{}{}", plural(count, "generated file"), if shown { "" } else { " hidden" })
}

fn draw_file_rail(frame: &mut Frame<'_>, area: Rect, app: &App, frame_width: u16) {
    let t = &app.theme;
    app.hit_map.borrow_mut().rail_area = Some(area);
    if let Some(tree) = &app.browse.tree {
        tree.draw(frame, area, app, frame_width);
        return;
    }

    let dim = Style::default().fg(t.text_dim);
    let title_style = dim.add_modifier(Modifier::BOLD);
    let entries = app.rail_entries();
    let grouped = rail_grouped(&entries);
    let mut inner = Rect { width: area.width.saturating_sub(1), ..area };
    let show_close = frame_width < NARROW_WIDTH_THRESHOLD && area.width >= 10 && area.height >= 4;
    let mut title = match filter_label(app) {
        filter if !filter.is_empty() => format!("  Files · {filter}"),
        _ if app.focus_only => "  Only where to start".into(),
        _ if grouped && !show_close => String::new(),
        _ => format!("  Files ({})", app.diffs.len()),
    };
    if !title.is_empty() {
        let row = Rect { height: 1, ..inner };
        let mut close = Vec::new();
        if show_close {
            close.push(("× ".to_owned(), dim));
            title = truncate_ellipsis(&title, usize::from(row.width).saturating_sub(4));
            app.hit_map
                .borrow_mut()
                .push(Rect::new(row.right().saturating_sub(3), row.y, 3, 1), ClickTarget::ToggleRail);
        }
        let title = Span::styled(truncate_ellipsis(&title, row.width.into()), title_style);
        frame.render_widget(spread(vec![title], close, row.width.into()), row);
        inner.y += 1;
        inner.height = inner.height.saturating_sub(1);
    }
    if entries.is_empty() {
        let msg = if app.nav.hide_tests {
            "  gt show tests"
        } else if app.nav.filtered() {
            "  No matches · g/ paths"
        } else if app.focus_only {
            "  Nothing marked · I shows all"
        } else {
            "  No changed files"
        };
        frame.render_widget(Paragraph::new(msg).style(dim), inner);
        return;
    }

    let visible = entries
        .iter()
        .enumerate()
        .skip(keep_visible(
            &app.display.rail_top,
            app.rail_index,
            entries.len(),
            inner.height.into(),
            app.config.diff.scrolloff,
        ))
        .take(inner.height.into());
    app.hit_map.borrow_mut().active_rail_entry = entries.get(app.rail_index).cloned();
    let count_w = visible
        .clone()
        .map(|(_, entry)| match entry {
            RailEntry::File { file_idx, .. } => {
                counts_width(app.diffs[*file_idx].added, app.diffs[*file_idx].deleted)
            }
            RailEntry::Folder { added, deleted, .. } if !grouped => counts_width(*added, *deleted),
            _ => 4,
        })
        .max()
        .unwrap_or(4);
    // One cell stays free before the divider.
    let width = usize::from(inner.width).saturating_sub(1);

    for (row, (entry_idx, entry)) in inner.rows().zip(visible) {
        let selected = entry_idx == app.rail_index;
        let (left, right) = match entry {
            RailEntry::Gap => continue,
            RailEntry::MutedHeader(count) => {
                app.hit_map.borrow_mut().push(row, ClickTarget::RailMutedToggle { entry_idx });
                let label = muted_label(*count, app.show_muted);
                (vec![Span::styled(format!("  {label}"), dim)], Vec::new())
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
                app.hit_map
                    .borrow_mut()
                    .push(row, ClickTarget::RailFolder { entry_idx, key: key.clone() });
                let done = reviewed_count == total_count;
                let mut left = vec![Span::raw(" ".repeat(2 + rail_indent(&entries, *depth)))];
                let mut right = Vec::new();
                if *collapsed || !grouped {
                    let caret = if *collapsed { "▸ " } else { "▾ " };
                    left.push(Span::styled(
                        caret,
                        if done { dim.fg(t.added_fg) } else { dim },
                    ));
                    right.extend(counts(t, *added, *deleted, count_w));
                }
                left.push(Span::styled(label.clone(), title_style));
                (left, right)
            }
            RailEntry::File { file_idx, depth, name } => {
                let file_idx = *file_idx;
                let file = &app.diffs[file_idx];
                let indent = 2 + rail_indent(&entries, *depth);
                {
                    let mut map = app.hit_map.borrow_mut();
                    map.push(row, ClickTarget::RailFileSelect { entry_idx, file_idx });
                    let mark = Rect { x: row.x + indent as u16, width: 2, ..row };
                    map.push(mark.intersection(row), ClickTarget::RailFileToggleReviewed { entry_idx, file_idx });
                }
                let reviewed = app.is_file_reviewed(file);
                let mut right = Vec::new();
                if let Some(icon) = thread_icon(app.threads_for_file(&file.path).into_iter()) {
                    right.extend([icon, Span::raw(" ")]);
                }
                if app.transient_paths.contains(&file.path) {
                    right.push(Span::styled("repo", dim));
                } else {
                    right.extend(counts(t, file.added, file.deleted, count_w));
                }
                let (dir, base) = name.rfind('/').map_or(("", name.as_str()), |i| name.split_at(i + 1));
                let room = width.saturating_sub(indent + 2);
                let size = |spans: &[Span<'_>]| 1 + spans.iter().map(Span::width).sum::<usize>();
                // The name matters most, then who is waiting, then the counts, then the folder.
                let dir = if name.width() + size(&right) > room { "" } else { dir };
                if base.width() + size(&right) > room {
                    let keep = usize::from(right.len() == 4) * 2;
                    right.truncate(keep);
                    if base.width() + size(&right) > room {
                        right.clear();
                    }
                }
                let base_style = if reviewed {
                    dim
                } else if file_idx == app.active_file_idx {
                    Style::default().add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                let base = truncate_ellipsis(base, room.max(3));
                let left = vec![
                    Span::raw(" ".repeat(indent)),
                    review_mark(t, reviewed, file.status.marker()),
                    Span::raw(" "),
                    Span::styled(dir.to_owned(), dim),
                    Span::styled(base, base_style),
                ];
                (left, right)
            }
        };
        let used: usize = left.iter().chain(&right).map(Span::width).sum();
        let mut line = left;
        line.push(Span::raw(" ".repeat(width.saturating_sub(used))));
        line.extend(right);
        let style = list_selection_style(t, selected, app.focus == Focus::FileRail);
        frame.render_widget(Block::default().style(style), row);
        frame.render_widget(Line::from(line).style(style), row);
    }
}

fn decimal_digits(n: usize) -> usize {
    n.checked_ilog10().map_or(1, |d| d as usize + 1)
}

fn line_span(sym: &SymbolNode) -> String {
    if sym.end_line > sym.start_line {
        format!("{}–{}", sym.start_line, sym.end_line)
    } else {
        sym.start_line.to_string()
    }
}




fn draw_main_pane(frame: &mut Frame<'_>, area: Rect, app: &App, frame_width: u16) {
    if app.nav.hide_tests && app.active_file().is_none() && !app.diffs.is_empty() {
        frame.render_widget(Paragraph::new("No visible files · gt show tests").centered()
            .style(Style::default().fg(app.theme.text_dim)),area);
        return;
    }
    let (left, right) = pane_padding(app.is_rail_visible(frame_width), area.width);
    let area = Rect {
        x: area.x + left,
        width: area.width.saturating_sub(left + right),
        ..area
    };
    if app.overlay == Overlay::Finish {
        finish::draw(frame, area, app);
        return;
    }
    let mut prebuilt_brief = None;
    let width = usize::from(area.width);
    let brief_height = app.state.brief.as_ref().map_or(0, |brief| {
        if area.height < 12 && (app.composer.is_some() || (app.guidance.visible && !app.brief_expanded)) {
            return 0;
        }
        if app.brief_expanded {
            let max_h = (area.height * 55 / 100).max(6).min(area.height.saturating_sub(5));
            let built = build_expanded_brief_lines(app, brief, brief_text_width(width));
            let content_rows = built.0.len();
            prebuilt_brief = Some(built);
            ((content_rows + 2) as u16).clamp(5, max_h.max(5))
        } else {
            brief_summary(&app.theme, brief, width, area.height).len() as u16 + 2
        }
    });

    let [top, rest] =
        Layout::vertical([Constraint::Length(brief_height), Constraint::Min(3)]).areas(area);
    if brief_height > 0 && let Some(brief) = &app.state.brief {
        draw_brief_banner(frame, top, app, brief, app.brief_expanded, prebuilt_brief);
    }
    draw_viewport(frame, rest, app, frame_width);
}

/// Brief text lines up with the agent's name, after its icon.
const BRIEF_INDENT: u16 = 3;

fn brief_text_width(width: usize) -> usize {
    width.saturating_sub(usize::from(BRIEF_INDENT) + 2).clamp(12, 100)
}

/// The first summary line in at most two rows.
fn brief_summary(t: &Theme, brief: &ReviewBrief, width: usize, room: u16) -> Vec<Line<'static>> {
    let first = brief
        .summary
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("```"))
        .unwrap_or(brief.summary.as_str())
        .trim_start_matches('#')
        .trim();
    let width = brief_text_width(width);
    let limit = if room >= 18 { 2 } else { 1 };
    let spans = parse_inline_markdown(first, Style::default().fg(t.text), t);
    let mut lines = wrap_styled_spans(spans, Vec::new(), Vec::new(), width);
    if lines.len() > limit {
        lines.truncate(limit);
        let text: String = lines[limit - 1].iter().map(|s| s.content.as_ref()).collect();
        let cut = truncate_ellipsis(&format!("{text}…"), width);
        lines[limit - 1] = Line::styled(cut, Style::default().fg(t.text));
    }
    lines
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MarkdownImageRef<'a> {
    pub(crate) alt: &'a str,
    pub(crate) target: &'a str,
    pub(crate) end: usize,
}

pub(crate) fn is_http_url(target: &str) -> bool {
    let lower = target.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

pub(crate) fn is_remote_or_external_image_target(target: &str) -> bool {
    let lower = target.trim().to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("data:")
}

pub(crate) fn parse_markdown_image_at(text: &str, start: usize) -> Option<MarkdownImageRef<'_>> {
    let bytes = text.as_bytes();
    if start + 4 >= bytes.len() || bytes[start] != b'!' || bytes[start + 1] != b'[' {
        return None;
    }

    let mut i = start + 2;
    let mut bracket_depth = 0usize;
    let mut alt_end = None;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' | b'\r' => return None,
            b'\\' if i + 1 < bytes.len() => {
                i += 2;
                continue;
            }
            b'[' => bracket_depth += 1,
            b']' => {
                if bracket_depth == 0 {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'(' {
                        alt_end = Some(i);
                        break;
                    }
                    return None;
                }
                bracket_depth -= 1;
            }
            _ => {}
        }
        i += 1;
    }
    let alt_end = alt_end?;
    let alt = &text[start + 2..alt_end];

    let mut pos = alt_end + 2;
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    if pos >= bytes.len() {
        return None;
    }

    let (target_start, target_end) = if bytes[pos] == b'<' {
        pos += 1;
        let t_start = pos;
        while pos < bytes.len() && bytes[pos] != b'>' && !matches!(bytes[pos], b'\n' | b'\r') {
            pos += 1;
        }
        if pos >= bytes.len() || bytes[pos] != b'>' {
            return None;
        }
        let t_end = pos;
        pos += 1;
        (t_start, t_end)
    } else {
        let t_start = pos;
        let mut paren_depth = 0usize;
        while pos < bytes.len() {
            match bytes[pos] {
                b'\n' | b'\r' | b' ' | b'\t' => break,
                b'(' => paren_depth += 1,
                b')' => {
                    if paren_depth == 0 {
                        break;
                    }
                    paren_depth -= 1;
                }
                _ => {}
            }
            pos += 1;
        }
        (t_start, pos)
    };

    let target = text[target_start..target_end].trim();
    if target.is_empty() {
        return None;
    }

    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }

    if pos < bytes.len() && matches!(bytes[pos], b'"' | b'\'') {
        let quote = bytes[pos];
        pos += 1;
        while pos < bytes.len() && bytes[pos] != quote {
            if bytes[pos] == b'\\' && pos + 1 < bytes.len() {
                pos += 2;
                continue;
            }
            if matches!(bytes[pos], b'\n' | b'\r') {
                return None;
            }
            pos += 1;
        }
        if pos >= bytes.len() || bytes[pos] != quote {
            return None;
        }
        pos += 1;
        while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
            pos += 1;
        }
    }

    if pos >= bytes.len() || bytes[pos] != b')' {
        return None;
    }

    Some(MarkdownImageRef {
        alt,
        target,
        end: pos + 1,
    })
}

pub(crate) fn parse_standalone_markdown_image(trimmed_line: &str) -> Option<MarkdownImageRef<'_>> {
    let img = parse_markdown_image_at(trimmed_line, 0)?;
    if trimmed_line[img.end..].trim().is_empty() {
        Some(img)
    } else {
        None
    }
}

pub(crate) fn parse_inline_markdown(
    text: &str,
    base: Style,
    t: &Theme,
) -> Vec<Span<'static>> {
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut plain = String::new();
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    let flush_plain = |buf: &mut String, dst: &mut Vec<Span<'static>>, style: Style| {
        if !buf.is_empty() {
            dst.push(Span::styled(std::mem::take(buf), style));
        }
    };

    while i < len {
        if bytes[i] == b'\\'
            && i + 1 < len
            && matches!(bytes[i + 1], b'*' | b'_' | b'`' | b'[' | b']' | b'\\' | b'!')
        {
            plain.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }

        // Inline code: `code`
        if bytes[i] == b'`'
            && let Some(end_rel) = text[i + 1..].find('`')
            && end_rel > 0
        {
            flush_plain(&mut plain, &mut out, base);
            let code = &text[i + 1..i + 1 + end_rel];
            let code_style = with_opt_bg(
                Style::default()
                    .fg(t.accent)
                    .add_modifier(Modifier::BOLD),
                opt_bg(t.accent_soft_bg),
            );
            out.push(Span::styled(code.to_string(), code_style));
            i += end_rel + 2;
            continue;
        }

        if bytes[i] == b'!'
            && let Some(img) = parse_markdown_image_at(text, i)
        {
            flush_plain(&mut plain, &mut out, base);
            let alt = img.alt.trim();
            if is_http_url(img.target) {
                let badge = if alt.is_empty() {
                    "[Image]".to_string()
                } else {
                    format!("[Image: {alt}]")
                };
                out.push(Span::styled(
                    badge,
                    Style::default()
                        .fg(t.accent)
                        .add_modifier(Modifier::UNDERLINED),
                ));
                out.push(Span::styled(
                    format!(" ({})", img.target),
                    Style::default().fg(t.text_dim),
                ));
            } else {
                let badge = if alt.is_empty() {
                    format!("[Image: {}]", img.target)
                } else {
                    format!("[Image: {alt} ({})]", img.target)
                };
                out.push(Span::styled(badge, Style::default().fg(t.accent)));
            }
            i = img.end;
            continue;
        }

        // Markdown link: [label](url)
        if bytes[i] == b'['
            && let Some(close_bracket) = text[i + 1..].find("](")
        {
            let url_start = i + 1 + close_bracket + 2;
            if let Some(close_paren) = text[url_start..].find(')') {
                let label = &text[i + 1..i + 1 + close_bracket];
                let url = &text[url_start..url_start + close_paren];
                if !label.is_empty() && !url.is_empty() {
                    flush_plain(&mut plain, &mut out, base);
                    out.push(Span::styled(
                        label.to_string(),
                        Style::default()
                            .fg(t.accent)
                            .add_modifier(Modifier::UNDERLINED),
                    ));
                    out.push(Span::styled(
                        format!(" ({url})"),
                        Style::default().fg(t.text_dim),
                    ));
                    i = url_start + close_paren + 1;
                    continue;
                }
            }
        }

        // Bold: **text** or __text__
        if i + 1 < len
            && ((bytes[i] == b'*' && bytes[i + 1] == b'*')
                || (bytes[i] == b'_' && bytes[i + 1] == b'_'))
        {
            let delim = &text[i..i + 2];
            if let Some(end_rel) = text[i + 2..].find(delim)
                && end_rel > 0
            {
                flush_plain(&mut plain, &mut out, base);
                let inner = &text[i + 2..i + 2 + end_rel];
                let bold_style = base.add_modifier(Modifier::BOLD);
                out.extend(parse_inline_markdown(inner, bold_style, t));
                i += end_rel + 4;
                continue;
            }
        }

        // Italic: *text* (or word-boundary _text_ so snake_case identifiers stay intact)
        if bytes[i] == b'*'
            && (i + 1 < len && bytes[i + 1] != b' ')
            && let Some(end_rel) = text[i + 1..].find('*')
            && end_rel > 0
        {
            let inner = &text[i + 1..i + 1 + end_rel];
            if !inner.ends_with(' ') {
                flush_plain(&mut plain, &mut out, base);
                let italic_style = base.add_modifier(Modifier::ITALIC);
                out.extend(parse_inline_markdown(inner, italic_style, t));
                i += end_rel + 2;
                continue;
            }
        }

        let ch = text[i..].chars().next().unwrap();
        plain.push(ch);
        i += ch.len_utf8();
    }

    flush_plain(&mut plain, &mut out, base);
    out
}

/// Wraps styled spans across multiple visual `Line`s using Unicode display widths (`unicode-width`),
/// preserving all inline styles across line breaks and prepending `first_prefix` / `cont_prefix`.
fn wrap_styled_spans(
    spans: Vec<Span<'static>>,
    first_prefix: Vec<Span<'static>>,
    cont_prefix: Vec<Span<'static>>,
    total_w: usize,
) -> Vec<Line<'static>> {
    let first_pref_w: usize = first_prefix
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum();
    let cont_pref_w: usize = cont_prefix
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum();
    let first_limit = total_w.saturating_sub(first_pref_w).max(8);
    let cont_limit = total_w.saturating_sub(cont_pref_w).max(8);

    // Flatten into styled characters while keeping atomic word chunks for clean English wrapping.
    let mut lines: Vec<Vec<Span<'static>>> = Vec::new();
    let mut cur_spans: Vec<Span<'static>> = first_prefix;
    let mut cur_w: usize = 0;
    let mut limit = first_limit;

    let push_styled_char = |dst: &mut Vec<Span<'static>>, ch: char, style: Style| {
        if let Some(last) = dst.last_mut()
            && last.style == style
        {
            last.content.to_mut().push(ch);
        } else {
            dst.push(Span::styled(ch.to_string(), style));
        }
    };

    // Split spans into whitespace-delimited styled tokens so words wrap cleanly at spaces.
    type StyledToken = (Vec<(char, Style)>, usize, bool);
    let mut tokens: Vec<StyledToken> = Vec::new();
    let mut cur_tok: Vec<(char, Style)> = Vec::new();
    let mut cur_tok_w = 0usize;
    let mut cur_tok_ws = false;

    for sp in spans {
        let style = sp.style;
        for ch in sp.content.chars() {
            let is_ws = ch.is_whitespace();
            let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
            if !cur_tok.is_empty() && is_ws != cur_tok_ws {
                tokens.push((std::mem::take(&mut cur_tok), cur_tok_w, cur_tok_ws));
                cur_tok_w = 0;
            }
            cur_tok_ws = is_ws;
            cur_tok.push((ch, style));
            cur_tok_w += cw;
        }
    }
    if !cur_tok.is_empty() {
        tokens.push((cur_tok, cur_tok_w, cur_tok_ws));
    }

    for (tok_chars, tok_w, is_ws) in tokens {
        if cur_w > 0 && cur_w + tok_w > limit {
            if is_ws {
                // Drop trailing whitespace at wrap boundary.
                lines.push(std::mem::replace(&mut cur_spans, cont_prefix.clone()));
                cur_w = 0;
                limit = cont_limit;
                continue;
            }
            if tok_w <= cont_limit {
                lines.push(std::mem::replace(&mut cur_spans, cont_prefix.clone()));
                cur_w = 0;
                limit = cont_limit;
            }
        }

        for (ch, style) in tok_chars {
            let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
            if cur_w + cw > limit && cur_w > 0 {
                lines.push(std::mem::replace(&mut cur_spans, cont_prefix.clone()));
                cur_w = 0;
                limit = cont_limit;
                if ch.is_whitespace() {
                    continue;
                }
            }
            push_styled_char(&mut cur_spans, ch, style);
            cur_w += cw;
        }
    }

    lines.push(cur_spans);
    lines.into_iter().map(Line::from).collect()
}

pub(super) enum DeferredGraphicKind {
    LocalImage { target: String },
    SvgFence { source: String },
    MermaidFence { source: String },
}

pub(super) struct DeferredMarkdownGraphic {
    pub(super) row_start: usize,
    pub(super) max_cols: u16,
    pub(super) max_rows: u16,
    pub(super) placeholder_rows: usize,
    pub(super) kind: DeferredGraphicKind,
    pub(super) uploaded_slot: Option<crate::kitty::ImageSlotId>,
}

pub(super) struct MarkdownRenderContext<'a> {
    pub(super) app: &'a App,
    pub(super) base_doc_path: Option<&'a str>,
    pub(super) max_image_rows: u16,
    pub(super) allow_kitty_graphics: bool,
    pub(super) allow_svg_fences: bool,
    pub(super) allow_mermaid_fences: bool,
    pub(super) deferred: Option<&'a std::cell::RefCell<Vec<DeferredMarkdownGraphic>>>,
}

#[cfg(test)]
pub(super) fn markdown_rows<'a>(
    source: impl Iterator<Item = &'a str>,
    total_w: usize,
    t: &Theme,
    base_style: Style,
    begin_line: impl FnMut(usize),
) -> Vec<Line<'static>> {
    markdown_rows_with_context(source, total_w, t, base_style, None, begin_line)
}

fn image_display_label<'a>(alt: &'a str, fallback_path: &'a str) -> &'a str {
    let trimmed = alt.trim();
    if !trimmed.is_empty() {
        return trimmed;
    }
    std::path::Path::new(fallback_path)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_path)
}

fn render_standalone_local_image(
    ctx: &MarkdownRenderContext<'_>,
    img: MarkdownImageRef<'_>,
    total_w: usize,
    t: &Theme,
    out: &mut Vec<Line<'static>>,
) {
    let max_cols = (total_w as u16).saturating_sub(4).max(1);
    let max_rows = ctx.max_image_rows.max(1);
    let defer_upload = ctx.deferred.is_some();
    let resolved = ctx.app.resolve_markdown_image(
        ctx.base_doc_path,
        img.target,
        max_cols,
        max_rows,
        ctx.allow_kitty_graphics && !defer_upload,
    );
    match resolved {
        super::ResolvedMarkdownImage::OutsideRepo => {
            let label = image_display_label(img.alt, img.target);
            let text = truncate_ellipsis(
                &format!(" ▪ [Image: {label} (path outside repository)]"),
                total_w,
            );
            out.push(Line::from(Span::styled(
                text,
                Style::default().fg(t.changed_fg),
            )));
        }
        super::ResolvedMarkdownImage::Unavailable => {
            let label = image_display_label(img.alt, img.target);
            let text = truncate_ellipsis(
                &format!(" ▪ [Image: {label} ({} · unavailable)]", img.target),
                total_w,
            );
            out.push(Line::from(Span::styled(
                text,
                Style::default().fg(t.text_muted),
            )));
        }
        super::ResolvedMarkdownImage::Loaded {
            rel_path,
            dims,
            byte_len,
            kitty_renderable,
            placement,
        } => {
            let label = image_display_label(img.alt, &rel_path);
            if let Some(placement) = placement {
                let caption = truncate_ellipsis(
                    &format!(
                        " ▪ Image: {label} ({}×{})",
                        placement.source_width, placement.source_height
                    ),
                    total_w,
                );
                out.push(Line::from(Span::styled(
                    caption,
                    Style::default().fg(t.text_dim),
                )));
                for line in placement.placeholder_lines() {
                    let mut spans = Vec::with_capacity(line.spans.len() + 1);
                    spans.push(Span::raw("  "));
                    spans.extend(line.spans);
                    out.push(Line::from(spans));
                }
            } else if let Some(deferred) = ctx.deferred
                && ctx.allow_kitty_graphics
                && ctx.app.kitty.is_supported()
                && kitty_renderable
                && let Some((w, h)) = dims
            {
                let (_, rows) = crate::kitty::fit_image_cells(
                    w,
                    h,
                    max_cols,
                    max_rows,
                    ctx.app.kitty.cell_pixel_size(),
                );
                let placeholder_rows = usize::from(rows.max(1));
                let caption = truncate_ellipsis(&format!(" ▪ Image: {label} ({w}×{h})"), total_w);
                out.push(Line::from(Span::styled(
                    caption,
                    Style::default().fg(t.text_dim),
                )));
                let row_start = out.len();
                for _ in 0..placeholder_rows {
                    out.push(Line::default());
                }
                deferred.borrow_mut().push(DeferredMarkdownGraphic {
                    row_start,
                    max_cols,
                    max_rows,
                    placeholder_rows,
                    kind: DeferredGraphicKind::LocalImage {
                        target: img.target.to_owned(),
                    },
                    uploaded_slot: None,
                });
            } else {
                let size_str = crate::kitty::format_byte_size(byte_len);
                let fallback = match dims {
                    Some((w, h)) => {
                        format!(" ▪ [Image: {label} ({rel_path} · {w}×{h} · {size_str})]")
                    }
                    None => format!(" ▪ [Image: {label} ({rel_path} · {size_str})]"),
                };
                out.push(Line::from(Span::styled(
                    truncate_ellipsis(&fallback, total_w),
                    Style::default().fg(t.text_dim),
                )));
            }
        }
    }
}

pub(super) fn markdown_rows_with_context<'a>(
    source: impl Iterator<Item = &'a str>,
    total_w: usize,
    t: &Theme,
    base_style: Style,
    ctx: Option<&MarkdownRenderContext<'_>>,
    mut begin_line: impl FnMut(usize),
) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut in_fence = false;
    let mut fence_path = String::new();
    let mut svg_fence_buf: Option<String> = None;
    let mut mermaid_fence: Option<(String, Vec<String>)> = None;

    let emit_fenced_code_block = |fence_lang: &str,
                                  body_lines: &[String],
                                  closed: bool,
                                  out: &mut Vec<Line<'static>>,
                                  begin_line: &mut dyn FnMut(usize)| {
        let f_path = crate::languages::fence_path(fence_lang);
        let code_bg = opt_bg(t.surface_bg);
        let code_budget = total_w.saturating_sub(5).max(10);
        begin_line(out.len());
        let header = if fence_lang.is_empty() {
            "  ┌ code".to_string()
        } else {
            format!("  ┌ {fence_lang}")
        };
        out.push(Line::from(Span::styled(
            header,
            Style::default().fg(t.text_muted),
        )));
        for code_line in body_lines {
            begin_line(out.len());
            for wrapped_code in wrap_display_text(code_line, code_budget, code_budget) {
                let mut spans = vec![Span::styled(
                    "  │ ",
                    with_opt_bg(Style::default().fg(t.text_muted), code_bg),
                )];
                let styled = highlight::highlight_fenced_line(&f_path, &wrapped_code);
                spans.extend(styled_spans_to_ratatui(t, &styled, code_bg, None));
                out.push(Line::from(spans));
            }
        }
        if closed {
            begin_line(out.len());
        }
        out.push(Line::from(Span::styled(
            "  └",
            Style::default().fg(t.text_muted),
        )));
    };

    for raw_line in source {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim_start();

        if let Some((_, body_lines)) = mermaid_fence.as_mut() {
            if trimmed.starts_with("```") {
                let (fence_lang, body_lines) = mermaid_fence.take().unwrap();
                in_fence = false;
                let mermaid_src = body_lines.join("\n");
                let max_cols = (total_w as u16).saturating_sub(4).max(1);
                let max_rows = ctx.map_or(14, |c| c.max_image_rows.max(1));
                let defer_upload = ctx.is_some_and(|c| c.deferred.is_some());
                let state = ctx.map_or(super::MermaidRenderState::Unavailable, |c| {
                    c.app.lookup_or_enqueue_mermaid(
                        &mermaid_src,
                        max_cols,
                        max_rows,
                        !defer_upload,
                    )
                });
                match state {
                    super::MermaidRenderState::Ready {
                        width,
                        height,
                        rows,
                        placement,
                    } => {
                        let diagram_start = out.len();
                        let caption = truncate_ellipsis(
                            &format!("  ▪ Mermaid diagram ({width}×{height})"),
                            total_w,
                        );
                        out.push(Line::from(Span::styled(
                            caption,
                            Style::default().fg(t.text_dim),
                        )));
                        let row_start = out.len();
                        if let Some(deferred) = ctx.and_then(|c| c.deferred) {
                            let placeholder_rows = usize::from(rows.max(1));
                            for _ in 0..placeholder_rows {
                                out.push(Line::default());
                            }
                            deferred.borrow_mut().push(DeferredMarkdownGraphic {
                                row_start,
                                max_cols,
                                max_rows,
                                placeholder_rows,
                                kind: DeferredGraphicKind::MermaidFence {
                                    source: mermaid_src,
                                },
                                uploaded_slot: None,
                            });
                        } else if let Some(placement) = placement {
                            for pl in placement.placeholder_lines() {
                                let mut spans = Vec::with_capacity(pl.spans.len() + 1);
                                spans.push(Span::raw("  "));
                                spans.extend(pl.spans);
                                out.push(Line::from(spans));
                            }
                        }
                        let diagram_end = out.len();
                        // Map the opening fence to the caption row, the first diagram source line
                        // to the placeholder block, and remaining lines to diagram_end so pressing
                        // `c` anywhere on the diagram anchors to the diagram's source lines.
                        begin_line(diagram_start);
                        for (idx, _) in body_lines.iter().enumerate() {
                            begin_line(if idx == 0 { row_start } else { diagram_end });
                        }
                        begin_line(diagram_end);
                    }
                    super::MermaidRenderState::Pending => {
                        emit_fenced_code_block(
                            &fence_lang,
                            &body_lines,
                            true,
                            &mut out,
                            &mut begin_line,
                        );
                        out.push(Line::from(Span::styled(
                            "  ▪ Rendering Mermaid diagram…",
                            Style::default().fg(t.text_muted),
                        )));
                    }
                    super::MermaidRenderState::Unavailable => {
                        emit_fenced_code_block(
                            &fence_lang,
                            &body_lines,
                            true,
                            &mut out,
                            &mut begin_line,
                        );
                    }
                }
            } else {
                body_lines.push(line.to_string());
            }
            continue;
        }

        if let Some(after_fence) = trimmed.strip_prefix("```") {
            if !in_fence {
                let fence_lang = after_fence.trim();
                if fence_lang.eq_ignore_ascii_case("mermaid")
                    && ctx.is_some_and(|c| {
                        c.allow_mermaid_fences
                            && c.allow_kitty_graphics
                            && c.app.kitty.is_supported()
                            && !t.uses_no_color()
                            && crate::kitty::svg_preview_compiled()
                    })
                {
                    in_fence = true;
                    mermaid_fence = Some((fence_lang.to_string(), Vec::new()));
                    continue;
                }
                begin_line(out.len());
                in_fence = true;
                fence_path = crate::languages::fence_path(fence_lang);
                if fence_lang.eq_ignore_ascii_case("svg")
                    && ctx.is_some_and(|c| {
                        c.allow_svg_fences
                            && c.allow_kitty_graphics
                            && c.app.kitty.is_supported()
                            && crate::kitty::svg_preview_compiled()
                    })
                {
                    svg_fence_buf = Some(String::new());
                }
                let header = if fence_lang.is_empty() {
                    "  ┌ code".to_string()
                } else {
                    format!("  ┌ {fence_lang}")
                };
                out.push(Line::from(Span::styled(
                    header,
                    Style::default().fg(t.text_muted),
                )));
            } else {
                begin_line(out.len());
                in_fence = false;
                out.push(Line::from(Span::styled(
                    "  └",
                    Style::default().fg(t.text_muted),
                )));
                if let (Some(svg_src), Some(c)) = (svg_fence_buf.take(), ctx) {
                    let max_cols = (total_w as u16).saturating_sub(4).max(1);
                    let max_rows = c.max_image_rows.max(1);
                    if let Some(deferred) = c.deferred {
                        if let Some((w, h)) = crate::kitty::probe_svg_dimensions(svg_src.as_bytes()) {
                            let (_, rows) = crate::kitty::fit_image_cells(
                                w,
                                h,
                                max_cols,
                                max_rows,
                                c.app.kitty.cell_pixel_size(),
                            );
                            let placeholder_rows = usize::from(rows.max(1));
                            let caption = truncate_ellipsis(
                                &format!("  ▪ SVG preview ({w}×{h})"),
                                total_w,
                            );
                            out.push(Line::from(Span::styled(
                                caption,
                                Style::default().fg(t.text_dim),
                            )));
                            let row_start = out.len();
                            for _ in 0..placeholder_rows {
                                out.push(Line::default());
                            }
                            deferred.borrow_mut().push(DeferredMarkdownGraphic {
                                row_start,
                                max_cols,
                                max_rows,
                                placeholder_rows,
                                kind: DeferredGraphicKind::SvgFence { source: svg_src },
                                uploaded_slot: None,
                            });
                        }
                    } else if let Some(placement) =
                        c.app
                            .prepare_markdown_svg_fence(&svg_src, max_cols, max_rows)
                    {
                        let caption = truncate_ellipsis(
                            &format!(
                                "  ▪ SVG preview ({}×{})",
                                placement.source_width, placement.source_height
                            ),
                            total_w,
                        );
                        out.push(Line::from(Span::styled(
                            caption,
                            Style::default().fg(t.text_dim),
                        )));
                        for line in placement.placeholder_lines() {
                            let mut spans = Vec::with_capacity(line.spans.len() + 1);
                            spans.push(Span::raw("  "));
                            spans.extend(line.spans);
                            out.push(Line::from(spans));
                        }
                    }
                }
            }
            continue;
        }

        begin_line(out.len());

        if in_fence {
            if let Some(buf) = &mut svg_fence_buf {
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(line);
            }
            let code_bg = opt_bg(t.surface_bg);
            let code_budget = total_w.saturating_sub(5).max(10);
            for wrapped_code in wrap_display_text(line, code_budget, code_budget) {
                let mut spans = vec![Span::styled(
                    "  │ ",
                    with_opt_bg(Style::default().fg(t.text_muted), code_bg),
                )];
                let styled = highlight::highlight_fenced_line(&fence_path, &wrapped_code);
                spans.extend(styled_spans_to_ratatui(t, &styled, code_bg, None));
                out.push(Line::from(spans));
            }
            continue;
        }

        if trimmed.is_empty() {
            out.push(Line::raw(""));
            continue;
        }

        if let Some(c) = ctx
            && let Some(img) = parse_standalone_markdown_image(trimmed)
            && !is_remote_or_external_image_target(img.target)
        {
            render_standalone_local_image(c, img, total_w, t, &mut out);
            continue;
        }

        // Headings: `# `, `## `, `### `
        if let Some(h1) = trimmed.strip_prefix("# ") {
            let h_style = Style::default()
                .fg(t.accent)
                .add_modifier(Modifier::BOLD);
            let spans = parse_inline_markdown(h1.trim(), h_style, t);
            out.extend(wrap_styled_spans(
                spans,
                vec![Span::raw(" ")],
                vec![Span::raw(" ")],
                total_w,
            ));
            continue;
        }
        if let Some(h2) = trimmed
            .strip_prefix("## ")
            .or_else(|| trimmed.strip_prefix("### "))
        {
            let h_style = Style::default()
                .fg(t.changed_fg)
                .add_modifier(Modifier::BOLD);
            let spans = parse_inline_markdown(h2.trim(), h_style, t);
            out.extend(wrap_styled_spans(
                spans,
                vec![Span::raw(" ")],
                vec![Span::raw(" ")],
                total_w,
            ));
            continue;
        }

        // Unordered list items: `- item` or `* item`
        if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            let spans = parse_inline_markdown(item, base_style, t);
            out.extend(wrap_styled_spans(
                spans,
                vec![Span::styled("  • ", Style::default().fg(t.accent))],
                vec![Span::raw("    ")],
                total_w,
            ));
            continue;
        }

        // Ordered list items: `1. item`
        let digit_count = trimmed.bytes().take_while(u8::is_ascii_digit).count();
        if digit_count > 0 && trimmed[digit_count..].starts_with(". ") {
            let num_prefix = format!("  {} ", &trimmed[..=digit_count]);
            let cont_pad = " ".repeat(UnicodeWidthStr::width(num_prefix.as_str()));
            let rest = &trimmed[digit_count + 2..];
            let spans = parse_inline_markdown(rest, base_style, t);
            out.extend(wrap_styled_spans(
                spans,
                vec![Span::styled(
                    num_prefix,
                    Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
                )],
                vec![Span::raw(cont_pad)],
                total_w,
            ));
            continue;
        }

        // Blockquotes: `> text`
        if let Some(quote) = trimmed.strip_prefix("> ") {
            let q_style = Style::default()
                .fg(t.text_dim)
                .add_modifier(Modifier::ITALIC);
            let spans = parse_inline_markdown(quote, q_style, t);
            out.extend(wrap_styled_spans(
                spans,
                vec![Span::styled("  ▎ ", Style::default().fg(t.text_muted))],
                vec![Span::styled("  ▎ ", Style::default().fg(t.text_muted))],
                total_w,
            ));
            continue;
        }

        // Normal paragraph line with inline Markdown
        let spans = parse_inline_markdown(trimmed, base_style, t);
        out.extend(wrap_styled_spans(
            spans,
            vec![Span::raw(" ")],
            vec![Span::raw(" ")],
            total_w,
        ));
    }

    if let Some((fence_lang, body_lines)) = mermaid_fence.take() {
        emit_fenced_code_block(&fence_lang, &body_lines, false, &mut out, &mut begin_line);
    } else if in_fence {
        out.push(Line::from(Span::styled(
            "  └",
            Style::default().fg(t.text_muted),
        )));
    }
    if out.is_empty() {
        out.push(Line::raw(""));
    }
    out
}

/// Builds all wrapped lines for an expanded Brief along with `(start_row, end_row_exclusive, step_idx)`
/// spans so clickable step hitboxes align cleanly even when steps wrap or scroll.
fn build_expanded_brief_lines(
    app: &App,
    brief: &ReviewBrief,
    inner_w: usize,
) -> (Vec<Line<'static>>, Vec<(usize, usize, usize)>) {
    let t = &app.theme;
    let md_ctx = MarkdownRenderContext {
        app,
        base_doc_path: None,
        max_image_rows: 8,
        allow_kitty_graphics: app.kitty.is_supported(),
        allow_svg_fences: true,
        allow_mermaid_fences: true,
        deferred: None,
    };
    let mut lines = markdown_rows_with_context(
        brief.summary.lines(),
        inner_w,
        t,
        Style::default().fg(t.text),
        Some(&md_ctx),
        |_| {},
    );
    // Markdown indents by a cell, which the brief's own indent already covers.
    for line in &mut lines {
        if let Some(first) = line.spans.first_mut()
            && let Some(text) = first.content.strip_prefix(' ')
        {
            first.content = text.to_owned().into();
        }
    }
    let mut step_ranges: Vec<(usize, usize, usize)> = Vec::new();
    let section_gap = |lines: &mut Vec<Line<'static>>| {
        if inner_w >= 80 && lines.last().is_some_and(|line| line.width() > 0) {
            lines.push(Line::default());
        }
    };

    let step_num_w = decimal_digits(brief.steps.len().max(1));
    for (i, step) in brief.steps.iter().enumerate() {
        if let Some(group) = &step.group
            && (i == 0 || brief.steps[i - 1].group.as_ref() != Some(group))
        {
            section_gap(&mut lines);
            lines.push(Line::styled(
                truncate_ellipsis(group, inner_w),
                Style::default().fg(t.text).add_modifier(Modifier::BOLD),
            ));
        }
        let start_row = lines.len();
        let loc = match &step.symbol {
            Some(sym) => format!("{}:{sym}", step.file),
            None => step.file.clone(),
        };
        let prefix = format!("{:>step_num_w$}  ", i + 1);
        let cont_pad = " ".repeat(UnicodeWidthStr::width(prefix.as_str()));
        let mut step_spans = vec![
            Span::styled(loc, Style::default().fg(t.accent)),
            Span::raw("  "),
        ];
        step_spans.extend(parse_inline_markdown(
            &step.note,
            Style::default().fg(t.text),
            t,
        ));
        lines.extend(wrap_styled_spans(
            step_spans,
            vec![Span::styled(
                prefix,
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            )],
            vec![Span::raw(cont_pad)],
            inner_w,
        ));
        step_ranges.push((start_row, lines.len(), i));
    }

    for (items, title, sign, color) in [
        (&brief.risks, "Risks", "!  ", t.changed_fg),
        (&brief.checks_run, "Checks the agent ran", "✓  ", t.added_fg),
    ] {
        if items.is_empty() {
            continue;
        }
        section_gap(&mut lines);
        lines.push(Line::styled(title, Style::default().fg(t.text_dim).add_modifier(Modifier::BOLD)));
        for item in items {
            lines.extend(wrap_styled_spans(
                parse_inline_markdown(item, Style::default().fg(t.text), t),
                vec![Span::styled(sign, Style::default().fg(color))],
                vec![Span::raw("   ")],
                inner_w,
            ));
        }
    }

    let coverage = crate::brief_coverage::compute_brief_coverage(&app.diffs, brief);
    if !coverage.uncovered.is_empty() {
        section_gap(&mut lines);
        lines.push(Line::styled(
            format!("Not covered ({})", plural(coverage.uncovered.len(), "file")),
            Style::default()
                .fg(t.changed_fg)
                .add_modifier(Modifier::BOLD),
        ));
        for item in coverage.uncovered.iter().take(8) {
            let detail = if item.symbols.is_empty() {
                item.path.clone()
            } else {
                let shown: Vec<&str> = item.symbols.iter().take(3).map(String::as_str).collect();
                let extra = item.symbols.len().saturating_sub(3);
                if extra > 0 {
                    format!("{}: {} (+{extra})", item.path, shown.join(", "))
                } else {
                    format!("{}: {}", item.path, shown.join(", "))
                }
            };
            lines.extend(wrap_styled_spans(
                vec![Span::styled(detail, Style::default().fg(t.text))],
                vec![Span::styled("·  ", Style::default().fg(t.changed_fg))],
                vec![Span::raw("   ")],
                inner_w,
            ));
        }
        if coverage.uncovered.len() > 8 {
            lines.push(Line::styled(
                format!("   … and {} more", coverage.uncovered.len() - 8),
                Style::default().fg(t.text_dim),
            ));
        }
    } else if coverage.import_only_files > 0 && !brief.steps.is_empty() {
        section_gap(&mut lines);
        lines.push(Line::styled(
            format!(
                "Covered (everything except imports in {})",
                plural(coverage.import_only_files, "file")
            ),
            Style::default().fg(t.text_dim),
        ));
    }

    let signals = crate::guardrails::scan_guardrails(&app.diffs);
    if !signals.is_empty() {
        section_gap(&mut lines);
        lines.push(Line::styled(
            format!("Review signals ({})", signals.len()),
            Style::default()
                .fg(t.changed_fg)
                .add_modifier(Modifier::BOLD),
        ));
        for sig in signals.iter().take(8) {
            let loc = match sig.line {
                Some(ln) => format!("{}:{ln}", sig.file),
                None => sig.file.clone(),
            };
            let text = format!("{} · {loc} — {}", sig.kind.label(), sig.detail);
            lines.extend(wrap_styled_spans(
                vec![Span::styled(text, Style::default().fg(t.text))],
                vec![Span::styled("!  ", Style::default().fg(t.changed_fg))],
                vec![Span::raw("   ")],
                inner_w,
            ));
        }
        if signals.len() > 8 {
            lines.push(Line::styled(
                format!("   … and {} more", signals.len() - 8),
                Style::default().fg(t.text_dim),
            ));
        }
    }

    (lines, step_ranges)
}

pub(super) fn step_scroll(app: &App, step: usize) -> usize {
    let Some(brief) = app.state.brief.as_ref() else { return 0 };
    let Some(area) = app.hit_map.borrow().brief_area else { return 0 };
    let width = brief_text_width(area.width.into());
    build_expanded_brief_lines(app, brief, width).1.get(step)
        .map_or(0, |(start, _, _)| start.saturating_sub(1))
}

type ExpandedBriefLayout = (Vec<Line<'static>>, Vec<(usize, usize, usize)>);

fn draw_brief_banner(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    brief: &ReviewBrief,
    expanded: bool,
    prebuilt: Option<ExpandedBriefLayout>,
) {
    let t = &app.theme;
    let width = usize::from(area.width);
    let title_row = Rect { height: 1, ..area };
    {
        let mut map = app.hit_map.borrow_mut();
        map.brief_area = Some(area);
        map.push(title_row, ClickTarget::ToggleBrief);
    }
    let dim = Style::default().fg(t.text_dim);
    let agent = Style::default().fg(t.accent);
    let title = vec![
        Span::styled(format!("{} ", cards::AGENT), agent),
        Span::styled(
            format!("{}’s brief", app.agent_name()),
            agent.add_modifier(Modifier::BOLD),
        ),
    ];
    let body = Rect {
        x: area.x + BRIEF_INDENT,
        y: area.y + 1,
        width: area.width.saturating_sub(BRIEF_INDENT),
        height: area.height.saturating_sub(2),
    };
    let mut right = Vec::new();

    if !expanded {
        if !brief.risks.is_empty() {
            let count = plural(brief.risks.len(), "risk");
            right.push((count, Style::default().fg(t.changed_fg)));
        }
        let signals = crate::guardrails::scan_guardrails(&app.diffs);
        if !signals.is_empty() {
            right.push((
                plural(signals.len(), "signal"),
                Style::default().fg(t.changed_fg),
            ));
        }
        let cov = crate::brief_coverage::compute_brief_coverage(&app.diffs, brief);
        if !cov.uncovered.is_empty() {
            right.push((format!("{} uncovered", cov.uncovered.len()), dim));
        }
        match (app.guidance.step, brief.steps.len()) {
            (_, 0) => {}
            (Some(step), count) => right.push((format!("step {} of {count}", step + 1), dim)),
            (None, count) => right.push((plural(count, "step"), dim)),
        }
        right.push(("b open".into(), dim));
        frame.render_widget(spread(title, right, width), title_row);
        frame.render_widget(
            Paragraph::new(brief_summary(t, brief, width, if area.height > 3 { u16::MAX } else { 0 })),
            body,
        );
        return;
    }

    let (mut all_lines, step_ranges) =
        prebuilt.unwrap_or_else(|| build_expanded_brief_lines(app, brief, brief_text_width(width)));
    if let Some((start, end, _)) = app.guidance.step.and_then(|idx| step_ranges.get(idx)) {
        for line in &mut all_lines[*start..*end] {
            line.style = list_selection_style(t, true, false);
        }
    }
    let inner_h = usize::from(body.height);
    let max_scroll = all_lines.len().saturating_sub(inner_h);
    let scroll = app.brief_scroll.min(max_scroll);
    app.hit_map.borrow_mut().brief_max_scroll = max_scroll;

    if max_scroll > 0 {
        right.push((format!("Ctrl+↑↓ scroll {}/{}", scroll + 1, max_scroll + 1), dim));
    }
    if !brief.steps.is_empty() {
        right.push(("1-9 go to step".into(), dim));
    }
    right.push(("b close".into(), dim));
    frame.render_widget(spread(title, right, width), title_row);

    for (start_row, end_row, step_idx) in step_ranges {
        let vis_start = start_row.max(scroll);
        let vis_end = end_row.min(scroll + inner_h);
        if vis_start < vis_end {
            let y = body.y.saturating_add((vis_start - scroll) as u16);
            app.hit_map.borrow_mut().push(
                Rect::new(body.x, y, body.width, (vis_end - vis_start) as u16),
                ClickTarget::JumpBriefStep(step_idx),
            );
        }
    }
    frame.render_widget(Paragraph::new(all_lines).scroll((scroll as u16, 0)), body);
}

pub(super) fn plural(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

fn draw_viewport(frame: &mut Frame<'_>, area: Rect, app: &App, frame_width: u16) {
    let t = &app.theme;
    app.hit_map.borrow_mut().main_area = Some(area);
    if let Some(preview) = &app.preview {
        preview.draw(frame, area, app);
        return;
    }

    let focused = app.focus == Focus::Main;
    let [title_row, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    frame.render_widget(file_title(app, title_row, frame_width), title_row);

    if app.diffs.is_empty() {
        if app.composer.is_some() {
            InlineLayout::new(app, body).draw(frame, app, Vec::new());
            return;
        }
        draw_empty_state_card(frame, body, app);
        return;
    }

    // White space goes first when the pane is short, and the reason goes while writing in it.
    let gap = u16::from(body.height >= 18);
    let reason = app
        .active_salience_banner()
        .filter(|_| body.height >= 4 && (gap > 0 || app.composer.is_none()));
    let [reason_row, _, content_area] = Layout::vertical([
        Constraint::Length(reason.is_some().into()),
        Constraint::Length(gap),
        Constraint::Min(0),
    ])
    .areas(body);
    if let Some((priority, reason)) = reason {
        let (label, color) = if priority == ReviewSalience::Focus {
            ("Start here  ", t.accent)
        } else {
            ("Skim  ", t.text_dim)
        };
        let mut spans = vec![Span::styled(
            label,
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        )];
        let reason = truncate_ellipsis(&reason, usize::from(reason_row.width).saturating_sub(label.len()));
        spans.extend(parse_inline_markdown(&reason, Style::default().fg(t.text_dim), t));
        frame.render_widget(Line::from(spans), reason_row);
    }
    match app.view_mode {
        ViewMode::SymbolTree => draw_symbol_tree(frame, content_area, app, focused),
        ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
            draw_diff_rows(frame, content_area, app, focused, frame_width);
        }
    }
}

/// The open file with its line counts, and what is unusual about it on the right.
fn file_title(app: &App, area: Rect, frame_width: u16) -> Line<'static> {
    let t = &app.theme;
    let dim = Style::default().fg(t.text_dim);
    let bold = Style::default().fg(t.text).add_modifier(Modifier::BOLD);
    let mut right = Vec::new();
    if app.nav.filtered() && !app.is_rail_visible(frame_width) {
        right.push((truncate_ellipsis(&filter_label(app), 16), dim));
    }
    let Some(file) = app.active_file() else {
        return spread(vec![Span::styled(app.scope_pill_label(), bold)], right, area.width.into());
    };
    if let Some(meta) = app.active_binary_image_meta() {
        right.push((
            if meta.format == crate::kitty::ImageFormat::Svg {
                "SVG preview".into()
            } else {
                format!("{} image", meta.format.label())
            },
            dim,
        ));
    } else if app.transient_paths.contains(&file.path) {
        right.push(("not in this review".into(), dim));
    } else if let Some(old) = &file.old_path {
        right.push((format!("was {old}"), dim));
    } else if matches!(file.status.marker(), "A" | "D") {
        let label = if file.status.marker() == "A" { "new file" } else { "deleted file" };
        right.push((label.into(), dim));
    }
    if app.view_mode != ViewMode::SymbolTree && app.is_split_degraded(frame_width) {
        right.push(("too narrow to split".into(), dim));
    }

    let folded = app.file_folded();
    if folded.is_some() {
        app.hit_map.borrow_mut().push(area, ClickTarget::ToggleFileFold);
    }
    let (dir, name) = file.path.rsplit_once('/').map_or(("", file.path.as_str()), |(d, n)| (d, n));
    let symbol = (app.view_mode == ViewMode::SymbolDiff)
        .then(|| app.active_symbol())
        .flatten();
    let mut counted = (file.added, file.deleted);
    let mut left = Vec::new();
    if folded == Some(true) && app.view_mode != ViewMode::SymbolTree {
        left.push(Span::styled("▸ ", dim));
    }
    let room = usize::from(area.width).saturating_sub(name.width() + 14);
    if !dir.is_empty() && dir.width() < room {
        left.push(Span::styled(format!("{dir}/"), dim));
    }
    left.push(Span::styled(truncate_ellipsis(name, area.width.into()), bold));
    if let Some(symbol) = symbol {
        left.push(Span::styled(format!(" › {}", symbol.name), bold));
        counted = (symbol.added, symbol.deleted);
    }
    let mut gap = "  ";
    for count in counts(t, counted.0, counted.1, 0) {
        if !count.content.is_empty() {
            left.push(Span::raw(gap));
            left.push(count);
            gap = " ";
        }
    }
    spread(left, right, area.width.into())
}

fn draw_empty_state_card(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let t = &app.theme;
    let key_style = Style::default().fg(t.accent).add_modifier(Modifier::BOLD);
    let lines = vec![
        Line::raw(""),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "No changed files here.".to_string(),
                Style::default()
                    .fg(t.changed_fg)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::raw(""),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("v", key_style),
            Span::raw("         Open scope menu (branch, uncommitted, recent commits)"),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("B", key_style),
            Span::raw("         Compare against another branch"),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("C", key_style),
            Span::raw("         Pick a specific commit to review"),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("Ctrl+P", key_style),
            Span::raw("    Jump to any repository file"),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("r", key_style),
            Span::raw("         Reload diffs and review state"),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("gv / gV", key_style),
            Span::raw("   Cycle diff scope"),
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
    } else if kind_lower == "impl" && s_lower.starts_with("impl<") {
        s = &s[4..];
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

pub(super) fn truncate_ellipsis(text: &str, max_width: usize) -> String {
    if text.width() <= max_width {
        return text.to_owned();
    }
    let Some(mut remaining) = max_width.checked_sub(1) else {
        return String::new();
    };
    let mut out: String = text
        .chars()
        .take_while(|ch| {
            let width = ch.width().unwrap_or(0);
            if width > remaining {
                return false;
            }
            remaining -= width;
            true
        })
        .collect();
    out.push('…');
    out
}

fn active_multiline_range(app: &App) -> Option<(usize, usize, u32, u32)> {
    let (lo, hi) = app.active_selection_range()?;
    if lo == hi {
        return None;
    }
    let (start_ln, end_ln) = app.selected_line_span()?;
    Some((lo, hi, start_ln, end_ln))
}

fn render_range_action_strip(
    app: &App,
    area: Rect,
    row_y: u16,
    start_ln: u32,
    end_ln: u32,
    record_hits: bool,
) -> Line<'static> {
    let t = &app.theme;
    let base = modal_block_style(t);
    let key = base.add_modifier(Modifier::BOLD);
    let range = if end_ln > start_ln {
        format!("  lines {start_ln}–{end_ln}")
    } else {
        format!("  line {start_ln}")
    };
    let mut x = area.x + range.width() as u16;
    let mut spans = vec![Span::styled(range, key.fg(t.accent))];
    for (name, label, target) in [
        ("c", "comment", Some(ClickTarget::RangeComment)),
        ("Q", "ask", Some(ClickTarget::RangeQuestion)),
        ("x", "explain", Some(ClickTarget::RangeExplain)),
        ("Esc", "clear", None),
    ] {
        let width = (name.len() + 1 + label.len()) as u16;
        x += 3;
        if x + width > area.right() {
            break;
        }
        if let Some(target) = target.filter(|_| record_hits) {
            app.hit_map.borrow_mut().push(Rect::new(x, row_y, width, 1), target);
        }
        spans.push(Span::styled(format!("   {name}"), key));
        spans.push(Span::styled(format!(" {label}"), base.fg(t.text_dim)));
        x += width;
    }
    Line::from(spans).style(base)
}

fn draw_symbol_tree(frame: &mut Frame<'_>, area: Rect, app: &App, focused: bool) {
    let t = &app.theme;
    let Some(file) = app.active_file() else {
        draw_empty_state_card(frame, area, app);
        return;
    };

    if file.symbols.is_empty() {
        if app.composer.is_some() {
            InlineLayout::new(app, area).draw(frame, app, Vec::new());
            return;
        }
        frame.render_widget(
            Paragraph::new("No symbols in this file. 3 opens the file diff.")
                .style(Style::default().fg(t.text_muted)),
            area,
        );
        return;
    }

    let rows = app.symbol_tree_rows();
    let cursor = app.symbol_row_cursor.min(rows.len().saturating_sub(1));
    app.hit_map.borrow_mut().active_symbol_row = rows.get(cursor).cloned();
    let range_info = active_multiline_range(app);

    // Bottom preview ONLY when the active symbol is NOT currently expanded in place.
    let show_preview = app.composer.is_none() && area.width >= 60
        && area.height >= 16
        && app.active_symbol().is_some()
        && !app.is_active_symbol_expanded();
    let preview_rows = show_preview.then(|| app.preview_diff_rows_for_active_symbol());
    let (tree_area, preview_area) = if let Some(ref p_rows) = preview_rows {
        let desired_tree = (rows.len() + 1) as u16;
        let max_preview = (area.height * 55 / 100).max(6);
        let desired_preview = ((p_rows.len() + 1) as u16).clamp(6, max_preview);
        // When the preview is short, give unused vertical room back to the symbol tree so
        // large files do not show an empty void beneath a 6-line preview.
        let max_tree = area.height.saturating_sub(desired_preview).max(6);
        let tree_h = desired_tree.min(max_tree);
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(tree_h), Constraint::Min(6)])
            .split(area);
        (chunks[0], Some(chunks[1]))
    } else {
        (area, None)
    };

    let mut layout = InlineLayout::new(app, tree_area);
    let visible_height = layout.visible_rows();
    let total_w = tree_area.width as usize;
    let scroll_budget = if range_info.is_some() && app.composer.is_none() {
        visible_height.saturating_sub(1).max(1)
    } else {
        visible_height.max(1)
    };
    let ln_w = file_gutter_width(app);
    let gutter = gutter_width(ln_w);
    let mut row_heights = viewport_heights(&rows, cursor, visible_height, |idx, r| match r {
            SymbolTreeRow::CodeLine { text, .. } => {
                app.code_height(text, total_w.saturating_sub(gutter), visible_height)
            }
            _ => thread_height(app, &rows, idx, gutter, total_w),
        });
    let mut notes = notes::Notes::prepare(app, &rows, 0, Some(cursor), tree_area);
    let scroll = notes.scroll(app, 0, cursor, &mut row_heights, scroll_budget);

    // Columns line up across the symbols on screen.
    let mut kind_w_by_depth: std::collections::BTreeMap<usize, usize> =
        std::collections::BTreeMap::new();
    let (mut add_w, mut del_w, mut span_w) = (0, 0, 0);
    for row in rows.iter().skip(scroll).take(visible_height) {
        if let SymbolTreeRow::SymbolHeader { sym_idx, .. } = row {
            let sym = &file.symbols[*sym_idx];
            let entry = kind_w_by_depth.entry(sym.depth).or_insert(0);
            *entry = (*entry).max(sym.kind.width() + 1);
            add_w = add_w.max(count_width(sym.added));
            del_w = del_w.max(count_width(sym.deleted));
            span_w = span_w.max(line_span(sym).width());
        }
    }

    let mut items: Vec<ListItem<'_>> = Vec::with_capacity(visible_height.min(rows.len() + 1));
    let mut screen_row: usize = 0;
    let mut range_bar_rendered = app.composer.is_some();

    for (row_idx, row) in rows.iter().enumerate().skip(scroll) {
        if screen_row >= visible_height {
            break;
        }
        // If a range bar still needs to be shown at the bottom row, leave 1 slot.
        if range_info.is_some()
            && !range_bar_rendered
            && screen_row + 1 == visible_height
            && row_idx > range_info.map_or(usize::MAX, |(_, hi, _, _)| hi)
        {
            break;
        }

        let remaining_h = visible_height.saturating_sub(screen_row);
        let row_y = tree_area.y.saturating_add(screen_row as u16);
        let row_rect = Rect::new(tree_area.x, row_y, tree_area.width, 1);
        let selected = row_idx == cursor;
        let in_range = range_info.is_some_and(|(lo, hi, _, _)| row_idx >= lo && row_idx <= hi);
        let mut item_h: usize = 1;

        match row {
            SymbolTreeRow::SymbolHeader { sym_idx, .. } => {
                let sym = &file.symbols[*sym_idx];
                let key = review_key(&file.path, Some(&sym.id));
                let reviewed = app.state.is_reviewed(&key, &sym.span_hash);
                let unchanged = sym.change == SymbolChange::Unchanged;
                let skim = app
                    .symbol_salience(&file.path, &sym.id)
                    .is_some_and(|(p, _)| p == ReviewSalience::Low);
                let indent = "  ".repeat(sym.depth);
                let kind_w = kind_w_by_depth
                    .get(&sym.depth)
                    .copied()
                    .unwrap_or_else(|| sym.kind.width() + 1);
                {
                    let (row_idx, sym_idx) = (row_idx, *sym_idx);
                    let mut map = app.hit_map.borrow_mut();
                    map.push(row_rect, ClickTarget::SymbolSelectHeader { row_idx, sym_idx });
                    map.push(
                        Rect::new(row_rect.x + 2, row_y, (indent.len() + kind_w) as u16, 1),
                        ClickTarget::SymbolToggleExpand { row_idx, sym_idx },
                    );
                    map.push(
                        Rect::new(row_rect.x, row_y, 2, 1),
                        ClickTarget::SymbolToggleReviewed { row_idx, sym_idx },
                    );
                }

                let dim = Style::default().fg(t.text_dim);
                let mut right = vec![Span::raw(" ")];
                if app.state.agent_notes.iter().any(|note| !note.dismissed
                    && note.anchor.file == file.path
                    && note.anchor.symbol_path.as_ref() == Some(&sym.id)
                    && !note.is_stale(file))
                {
                    right.push(Span::styled("◆ ", Style::default().fg(t.accent)));
                }
                if let Some(icon) = thread_icon(app.threads_for_symbol(file, sym).into_iter()) {
                    right.extend([icon, Span::raw(" ")]);
                }
                right.extend(counts_aligned(t, sym.added, sym.deleted, add_w, del_w));
                if total_w >= 72 {
                    right.push(Span::styled(format!("  {:>span_w$}", line_span(sym)), dim));
                }
                let right_w: usize = right.iter().map(Span::width).sum();

                let mark = if unchanged && !reviewed {
                    Span::raw(" ")
                } else {
                    let code = if sym.change == SymbolChange::Changed && sym.declaration_changed {
                        "Δ"
                    } else {
                        sym.change.code()
                    };
                    review_mark(t, reviewed, code)
                };
                let used = 2 + indent.len() + kind_w + right_w;
                let signature = truncate_ellipsis(
                    &clean_symbol_signature(&sym.kind, &sym.name, &sym.signature),
                    total_w.saturating_sub(used).max(8),
                );
                let pad = total_w.saturating_sub(used + signature.width());
                let mut spans = vec![
                    mark,
                    Span::raw(" "),
                    Span::raw(indent),
                    Span::styled(
                        format!("{:<kind_w$}", sym.kind),
                        if sym.kind == LOOSE_KIND || skim { dim } else { t.token_style(TokenKind::Keyword).remove_modifier(Modifier::BOLD) },
                    ),
                ];
                spans.extend(render_symbol_signature_spans(
                    t,
                    &file.path,
                    &sym.kind,
                    &signature,
                    !selected && (unchanged || skim || sym.kind == LOOSE_KIND),
                    selected && focused,
                ));
                spans.push(Span::raw(" ".repeat(pad)));
                spans.extend(right);
                items.push(
                    ListItem::new(Line::from(spans))
                        .style(list_selection_style(t, selected, focused)),
                );
            }
            SymbolTreeRow::CodeLine {
                kind,
                old_line,
                new_line,
                text,
                emphasis,
                ..
            } => {
                item_h = row_heights[row_idx].min(remaining_h);
                let code_rect = Rect { height: item_h as u16, ..row_rect };
                let gutter_w = gutter as u16;
                {
                    let mut map = app.hit_map.borrow_mut();
                    map.push(code_rect, ClickTarget::SymbolCodeLineSelect { row_idx });
                    map.push(
                        Rect::new(tree_area.x, row_y, gutter_w.min(tree_area.width), item_h as u16),
                        ClickTarget::SymbolCodeLineGutter { row_idx },
                    );
                }

                let lines = render_unified_code_line(
                    app,
                    &file.path,
                    *kind,
                    crate::syntax_diff::LineOrigin::Changed,
                    *old_line,
                    *new_line,
                    ln_w,
                    text,
                    emphasis,
                    selected,
                    in_range,
                    focused,
                    tree_area,
                    row_y,
                    item_h,
                );
                items.extend(lines.into_iter().map(ListItem::new));
            }
            SymbolTreeRow::ThreadHeader { .. }
            | SymbolTreeRow::ThreadBody { .. }
            | SymbolTreeRow::ThreadSuggestion { .. }
            | SymbolTreeRow::ThreadReply { .. } => {
                item_h = push_thread_row(
                    app,
                    &rows,
                    row_idx,
                    gutter,
                    Rect { height: remaining_h as u16, ..row_rect },
                    selected,
                    focused,
                    Some(ClickTarget::SymbolThreadRow { row_idx }),
                    &mut items,
                );
            }
            SymbolTreeRow::UnchangedToggle {
                hidden_count,
                showing_all,
            } => {
                app.hit_map
                    .borrow_mut()
                    .push(row_rect, ClickTarget::SymbolUnchangedToggle);
                let label = match (*showing_all, *hidden_count) {
                    (true, _) => "Showing unchanged symbols".to_owned(),
                    (false, count) => plural(count, "unchanged symbol"),
                };
                let style = if selected { Style::default() } else { Style::default().fg(t.text_dim) };
                items.push(
                    ListItem::new(Line::styled(format!("  {label}"), style))
                        .style(list_selection_style(t, selected, focused)),
                );
            }
        }

        screen_row += item_h;
        notes.append(app, row_idx, tree_area, &mut screen_row, &mut items);
        if selected {
            layout.place_after(items.len(), screen_row);
        }

        if let Some((_, hi, start_ln, end_ln)) = range_info
            && !range_bar_rendered
            && row_idx == hi
            && screen_row < visible_height
        {
            let strip_y = tree_area.y.saturating_add(screen_row as u16);
            let strip = render_range_action_strip(app, tree_area, strip_y, start_ln, end_ln, true);
            items.push(ListItem::new(strip));
            screen_row += 1;
            range_bar_rendered = true;
        }
    }

    if let Some((_, _, start_ln, end_ln)) = range_info
        && !range_bar_rendered
        && visible_height > 0
    {
        let strip_y = tree_area
            .y
            .saturating_add(screen_row.min(visible_height - 1) as u16);
        let strip = render_range_action_strip(app, tree_area, strip_y, start_ln, end_ln, true);
        if items.len() >= visible_height {
            items.pop();
        }
        items.push(ListItem::new(strip));
    }

    layout.draw(frame, app, items);

    if let (Some(p_area), Some(p_rows)) = (preview_area, preview_rows) {
        draw_diff_row_slice(
            frame,
            p_area,
            app,
            &p_rows,
            None,
            false,
            0,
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
    if let Some(meta) = app.active_binary_image_meta() {
        draw_binary_image_view(frame, area, app, &meta, focused);
        return;
    }

    let is_split = app.effective_diff_layout(frame_width) == DiffLayout::Split;
    // One screen on either side preserves centering and end-of-file backfill.
    if let Some(hunk) = app.whole_file_hunk() {
        let cursor = app.diff_cursor.min(hunk.lines.len());
        let height = area.height as usize;
        let first = cursor.saturating_sub(height);
        let end = (cursor + height + 1).min(hunk.lines.len() + 1);
        let rows: Vec<DiffRow> = (first..end)
            .map(|idx| {
                if idx == 0 {
                    return DiffRow::HunkHeader {
                        hunk_idx: 0,
                        text: hunk.header.clone(),
                    };
                }
                let line = &hunk.lines[idx - 1];
                DiffRow::Line {
                    hunk_idx: Some(0),
                    hunk_hash: hunk.hash.clone(),
                    kind: line.kind,
                    origin: crate::syntax_diff::LineOrigin::Changed,
                    old_line: line.old_line,
                    new_line: line.new_line,
                    text: line.text.clone(),
                    emphasis: Vec::new(),
                }
            })
            .collect();
        if is_split {
            let split_rows = super::build_split_rows(&app.aligned_blocks, &rows);
            let cursor = app
                .diff_cursor
                .min(first + split_rows.len().saturating_sub(1));
            draw_split_diff_rows(frame, area, app, &split_rows, cursor, focused, first);
        } else {
            let cursor = app.diff_cursor.min(first + rows.len().saturating_sub(1));
            draw_diff_row_slice(frame, area, app, &rows, Some(cursor), focused, first);
        }
    } else if is_split {
        let split_rows = app.split_diff_rows();
        let cursor = app.diff_cursor.min(split_rows.len().saturating_sub(1));
        draw_split_diff_rows(frame, area, app, &split_rows, cursor, focused, 0);
    } else {
        let rows = app.diff_rows();
        let cursor = app.diff_cursor.min(rows.len().saturating_sub(1));
        draw_diff_row_slice(frame, area, app, &rows, Some(cursor), focused, 0);
    }
}

fn image_mode_pill_style(t: &Theme, active: bool) -> Style {
    if active {
        if t.source == crate::theme::ThemeSource::NoColor {
            Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            with_opt_bg(
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
                opt_bg(t.accent_soft_bg),
            )
        }
    } else {
        Style::default().fg(t.text_dim)
    }
}

fn binary_image_status_label(meta: &super::BinaryImageMeta) -> &'static str {
    use crate::model::FileStatus;
    if meta.transient {
        return "Asset";
    }
    match meta.status {
        FileStatus::Added => "Added",
        FileStatus::Untracked => "Untracked",
        FileStatus::Deleted => "Deleted",
        FileStatus::Renamed => "Renamed",
        FileStatus::Modified => "Modified",
    }
}

#[derive(Debug, Clone, Copy)]
struct ImageModePill {
    rel_x: u16,
    rel_y: u16,
    width: u16,
    mode: super::ImageDiffViewMode,
}

struct BinaryImageCard {
    lines: Vec<Line<'static>>,
    pills: Vec<ImageModePill>,
}

fn append_image_mode_pills(
    spans: &mut Vec<Span<'static>>,
    pills_out: &mut Vec<ImageModePill>,
    t: &Theme,
    active_mode: super::ImageDiffViewMode,
    origin: (usize, u16),
    compact: bool,
    max_w: usize,
) {
    use super::ImageDiffViewMode;
    let (mut col, rel_y) = origin;
    let modes = [
        ImageDiffViewMode::Compare,
        ImageDiffViewMode::PixelDiff,
        ImageDiffViewMode::After,
        ImageDiffViewMode::Before,
    ];
    for (idx, mode) in modes.into_iter().enumerate() {
        let sep = if idx == 0 { "" } else { " " };
        let text = format!(
            "[{}]",
            if compact {
                mode.short_label()
            } else {
                mode.label()
            }
        );
        let needed = sep.len() + text.width();
        if col + needed > max_w {
            break;
        }
        if !sep.is_empty() {
            spans.push(Span::raw(sep));
            col += sep.len();
        }
        let pill_w = text.width() as u16;
        pills_out.push(ImageModePill {
            rel_x: col as u16,
            rel_y,
            width: pill_w,
            mode,
        });
        spans.push(Span::styled(
            text,
            image_mode_pill_style(t, active_mode == mode),
        ));
        col += usize::from(pill_w);
    }
}

fn indent_placeholder_lines(lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .map(|line| {
            let mut spans = Vec::with_capacity(line.spans.len() + 1);
            spans.push(Span::raw(" "));
            spans.extend(line.spans);
            Line::from(spans)
        })
        .collect()
}

fn build_binary_image_card(
    app: &App,
    meta: &super::BinaryImageMeta,
    area: Rect,
    avail_card_h: usize,
) -> BinaryImageCard {
    use super::ImageDiffViewMode;
    use crate::kitty::{
        format_byte_delta, format_byte_size, format_dimensions, format_pixel_count,
    };

    let t = &app.theme;
    let total_w = usize::from(area.width);
    let inner_w = total_w.saturating_sub(2).max(1);
    let effective_mode = meta.effective_mode(app.image_diff_mode);

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut pills: Vec<ImageModePill> = Vec::new();

    let badge = if app.image_viewport.is_zoomed() {
        format!(
            " {} · {} · {}%",
            meta.format.label(),
            binary_image_status_label(meta),
            app.image_viewport.zoom_percent()
        )
    } else {
        format!(" {} · {}", meta.format.label(), binary_image_status_label(meta))
    };
    let badge_w = badge.width();
    let mut header_spans = vec![Span::styled(
        badge,
        Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
    )];
    if meta.has_both() {
        let full_pills_w = "  [Compare] [Pixel Diff] [After] [Before]".width();
        if badge_w + full_pills_w <= total_w {
            header_spans.push(Span::raw("  "));
            append_image_mode_pills(
                &mut header_spans,
                &mut pills,
                t,
                effective_mode,
                (badge_w + 2, 0),
                false,
                total_w,
            );
            lines.push(Line::from(header_spans));
        } else {
            lines.push(Line::from(header_spans));
            let mut pill_spans = vec![Span::raw(" ")];
            let compact = total_w < 44;
            append_image_mode_pills(
                &mut pill_spans,
                &mut pills,
                t,
                effective_mode,
                (1, 1),
                compact,
                total_w,
            );
            lines.push(Line::from(pill_spans));
        }
    } else {
        lines.push(Line::from(header_spans));
    }

    let meta_style = Style::default().fg(t.text_dim);
    match (meta.old_len, meta.new_len) {
        (Some(old_len), Some(new_len)) => {
            let before_str = format!(
                "Before: {} · {}",
                format_dimensions(meta.old_dims),
                format_byte_size(old_len)
            );
            let after_str = format!(
                "After: {} · {} ({})",
                format_dimensions(meta.new_dims),
                format_byte_size(new_len),
                format_byte_delta(old_len, new_len)
            );
            let combined = format!("{before_str}  →  {after_str}");
            if combined.width() <= inner_w {
                lines.push(Line::from(Span::styled(format!(" {combined}"), meta_style)));
            } else {
                for line in wrap_display_text(&before_str, inner_w, inner_w) {
                    lines.push(Line::from(Span::styled(format!(" {line}"), meta_style)));
                }
                for line in wrap_display_text(&after_str, inner_w, inner_w) {
                    lines.push(Line::from(Span::styled(format!(" {line}"), meta_style)));
                }
            }
        }
        (None, Some(new_len)) => {
            let after_str = format!(
                "After: {} · {}",
                format_dimensions(meta.new_dims),
                format_byte_size(new_len)
            );
            for line in wrap_display_text(&after_str, inner_w, inner_w) {
                lines.push(Line::from(Span::styled(format!(" {line}"), meta_style)));
            }
        }
        (Some(old_len), None) => {
            let before_str = format!(
                "Before: {} · {}",
                format_dimensions(meta.old_dims),
                format_byte_size(old_len)
            );
            for line in wrap_display_text(&before_str, inner_w, inner_w) {
                lines.push(Line::from(Span::styled(format!(" {line}"), meta_style)));
            }
        }
        (None, None) => {}
    }

    let kitty_enabled = app.kitty.is_supported()
        && if meta.format == crate::kitty::ImageFormat::Svg {
            crate::kitty::svg_preview_compiled()
        } else {
            cfg!(feature = "kitty-images")
        }
        && meta.load_error.is_none();
    let header_len = lines.len();
    let mut rendered_visual = false;
    let mut visual_error: Option<String> = None;

    if kitty_enabled && area.width >= 16 && avail_card_h >= header_len + 4 {
        let img_budget_h = avail_card_h.saturating_sub(header_len + 1) as u16;
        match effective_mode {
            ImageDiffViewMode::Compare if meta.has_both() => {
                if area.width >= 80 {
                    let col_w = area.width.saturating_sub(4) / 2;
                    let max_rows = img_budget_h.saturating_sub(1).clamp(1, 28);
                    let before = app.prepare_active_image_side(false, col_w, max_rows);
                    let after = app.prepare_active_image_side(true, col_w, max_rows);
                    match (before, after) {
                        (Ok(Some(bp)), Ok(Some(ap))) => {
                            let left_cap = truncate_ellipsis(
                                &format!("Before ({}×{})", bp.source_width, bp.source_height),
                                usize::from(col_w),
                            );
                            let right_cap = truncate_ellipsis(
                                &format!("After ({}×{})", ap.source_width, ap.source_height),
                                usize::from(col_w),
                            );
                            let left_pad =
                                " ".repeat(usize::from(col_w).saturating_sub(left_cap.width()));
                            lines.push(Line::from(vec![
                                Span::raw(" "),
                                Span::styled(left_cap, Style::default().fg(t.deleted_fg)),
                                Span::raw(left_pad),
                                Span::styled(" │ ", Style::default().fg(t.border_inactive)),
                                Span::styled(right_cap, Style::default().fg(t.added_fg)),
                            ]));

                            let before_rows = bp.placeholder_lines();
                            let after_rows = ap.placeholder_lines();
                            let row_count = before_rows.len().max(after_rows.len());
                            for r in 0..row_count {
                                let mut row_spans = Vec::with_capacity(5);
                                row_spans.push(Span::raw(" "));
                                if let Some(b_line) = before_rows.get(r) {
                                    row_spans.extend(b_line.spans.iter().cloned());
                                    let pad =
                                        usize::from(col_w).saturating_sub(usize::from(bp.cols));
                                    if pad > 0 {
                                        row_spans.push(Span::raw(" ".repeat(pad)));
                                    }
                                } else {
                                    row_spans.push(Span::raw(" ".repeat(usize::from(col_w))));
                                }
                                row_spans.push(Span::styled(
                                    " │ ",
                                    Style::default().fg(t.border_inactive),
                                ));
                                if let Some(a_line) = after_rows.get(r) {
                                    row_spans.extend(a_line.spans.iter().cloned());
                                }
                                lines.push(Line::from(row_spans));
                            }
                            rendered_visual = true;
                        }
                        (Err(e), _) | (_, Err(e)) => visual_error = Some(e),
                        _ => {}
                    }
                } else {
                    let max_cols = area.width.saturating_sub(4).max(1);
                    let per_img_rows = (img_budget_h.saturating_sub(3) / 2).clamp(1, 16);
                    let before = app.prepare_active_image_side(false, max_cols, per_img_rows);
                    let after = app.prepare_active_image_side(true, max_cols, per_img_rows);
                    match (before, after) {
                        (Ok(Some(bp)), Ok(Some(ap))) => {
                            let b_cap = format!(
                                " Before ({}×{})",
                                bp.source_width, bp.source_height
                            );
                            lines.push(Line::from(Span::styled(
                                truncate_ellipsis(&b_cap, total_w),
                                Style::default().fg(t.deleted_fg),
                            )));
                            lines.extend(indent_placeholder_lines(bp.placeholder_lines()));
                            if lines.len() + usize::from(ap.rows) + 3 <= avail_card_h {
                                lines.push(Line::default());
                            }
                            let a_cap = format!(
                                " After ({}×{})",
                                ap.source_width, ap.source_height
                            );
                            lines.push(Line::from(Span::styled(
                                truncate_ellipsis(&a_cap, total_w),
                                Style::default().fg(t.added_fg),
                            )));
                            lines.extend(indent_placeholder_lines(ap.placeholder_lines()));
                            rendered_visual = true;
                        }
                        (Err(e), _) | (_, Err(e)) => visual_error = Some(e),
                        _ => {}
                    }
                }
            }
            ImageDiffViewMode::PixelDiff if meta.has_both() => {
                let max_cols = area.width.saturating_sub(4).max(1);
                let max_rows = img_budget_h.saturating_sub(1).clamp(1, 30);
                match app.prepare_active_image_pixel_diff(max_cols, max_rows) {
                    Ok(Some((placement, changed_px, total_px))) => {
                        let pct = if total_px == 0 {
                            0.0
                        } else {
                            (changed_px as f64 * 100.0) / (total_px as f64)
                        };
                        let badge_text = format!(
                            "Pixel diff: {} / {} px changed ({pct:.2}%)",
                            format_pixel_count(changed_px),
                            format_pixel_count(total_px),
                        );
                        for line in wrap_display_text(&badge_text, inner_w, inner_w) {
                            lines.push(Line::from(Span::styled(
                                format!(" {line}"),
                                Style::default().fg(t.changed_fg),
                            )));
                        }
                        lines.extend(indent_placeholder_lines(placement.placeholder_lines()));
                        rendered_visual = true;
                    }
                    Err(e) => visual_error = Some(e),
                    Ok(None) => {}
                }
            }
            ImageDiffViewMode::After | ImageDiffViewMode::Before | ImageDiffViewMode::Compare | ImageDiffViewMode::PixelDiff => {
                let is_after = effective_mode != ImageDiffViewMode::Before;
                let max_cols = area.width.saturating_sub(4).max(1);
                let max_rows = img_budget_h.saturating_sub(1).clamp(1, 30);
                match app.prepare_active_image_side(is_after, max_cols, max_rows) {
                    Ok(Some(placement)) => {
                        let label = if is_after { "After" } else { "Before" };
                        let color = if is_after { t.added_fg } else { t.deleted_fg };
                        lines.push(Line::from(Span::styled(
                            truncate_ellipsis(
                                &format!(
                                    " {label} ({}×{})",
                                    placement.source_width, placement.source_height
                                ),
                                total_w,
                            ),
                            Style::default().fg(color),
                        )));
                        lines.extend(indent_placeholder_lines(placement.placeholder_lines()));
                        rendered_visual = true;
                    }
                    Err(e) => visual_error = Some(e),
                    Ok(None) => {}
                }
            }
        }
    }

    let can_open_rex = app.can_open_rex_viewer();
    let can_mark_reviewed = !meta.transient && !app.diffs.is_empty();
    if rendered_visual {
        let mut parts: Vec<&'static str> = Vec::with_capacity(7);
        if meta.format == crate::kitty::ImageFormat::Svg {
            parts.push("m/Esc XML diff");
            if meta.has_both() {
                parts.push("Tab mode");
            }
        } else if meta.has_both() {
            parts.push("m cycle view");
        }
        if app.image_viewport.is_zoomed() {
            parts.push("+/- zoom");
            parts.push("Alt+←→↑↓ pan");
            parts.push("0 reset");
        } else {
            parts.push("+/- zoom");
        }
        if can_open_rex {
            parts.push("o Rex viewer");
        }
        parts.push("c/gf comment");
        if can_mark_reviewed {
            parts.push("Space reviewed");
        }
        let hint = parts.join(" · ");
        if lines.len() < avail_card_h {
            lines.push(Line::from(Span::styled(
                format!(" {}", truncate_ellipsis(&hint, inner_w)),
                Style::default().fg(t.text_muted),
            )));
        }
    } else if visual_error.is_none() && meta.load_error.is_none() && app.graphics_loading() {
        lines.push(Line::from(Span::styled(
            " Rendering image…",
            Style::default().fg(t.text_muted),
        )));
    } else {
        if let Some(err) = meta.load_error.as_deref().or(visual_error.as_deref()) {
            for line in wrap_display_text(
                &format!("Image preview unavailable: {err}"),
                inner_w,
                inner_w,
            ) {
                lines.push(Line::from(Span::styled(
                    format!(" {line}"),
                    Style::default().fg(t.changed_fg),
                )));
            }
        } else if meta.old_dims.is_none() && meta.new_dims.is_none() {
            for line in wrap_display_text(
                "Image preview unavailable (unreadable or corrupted image data).",
                inner_w,
                inner_w,
            ) {
                lines.push(Line::from(Span::styled(
                    format!(" {line}"),
                    Style::default().fg(t.changed_fg),
                )));
            }
        }
        let mut parts: Vec<&'static str> = Vec::with_capacity(3);
        if can_open_rex {
            parts.push("Press o to open in Rex viewer");
        }
        parts.push("c/gf to comment");
        if can_mark_reviewed {
            parts.push("Space to mark reviewed");
        }
        let fallback_hint = parts.join(" · ");
        for line in wrap_display_text(&fallback_hint, inner_w, inner_w) {
            lines.push(Line::from(Span::styled(
                format!(" {line}"),
                Style::default().fg(t.text_muted),
            )));
        }
    }

    BinaryImageCard { lines, pills }
}

fn draw_binary_image_view(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    meta: &super::BinaryImageMeta,
    focused: bool,
) {
    let t = &app.theme;
    let rows = if meta.format == crate::kitty::ImageFormat::Svg {
        std::rc::Rc::from(app.svg_preview_thread_rows())
    } else {
        app.diff_rows()
    };
    let cursor = app.diff_cursor.min(rows.len().saturating_sub(1));
    let mut layout = InlineLayout::new(app, area);
    let visible_height = layout.visible_rows();
    let total_w = usize::from(area.width);
    let gutter = gutter_width(line_num_width(0));

    let thread_rows_est: usize = rows
        .iter()
        .enumerate()
        .skip(1)
        .map(|(idx, _)| diff_row_visual_height(app, &rows, idx, gutter, total_w))
        .sum();
    let extra_reserve = thread_rows_est.min(visible_height / 3);
    let avail_card_h = visible_height
        .saturating_sub(extra_reserve)
        .max(visible_height.min(8));

    let BinaryImageCard {
        lines: card_lines,
        pills: mode_pills,
    } = build_binary_image_card(app, meta, area, avail_card_h);

    let mut row_heights: Vec<usize> = Vec::with_capacity(rows.len());
    for idx in 0..rows.len() {
        if idx == 0 {
            row_heights.push(card_lines.len().max(1));
        } else {
            row_heights.push(diff_row_visual_height(app, &rows, idx, gutter, total_w));
        }
    }
    let mut notes = notes::Notes::prepare(app, &rows, 0, Some(cursor), area);
    let scroll = notes.scroll(app, 0, cursor, &mut row_heights, visible_height.max(1));

    let mut items: Vec<ListItem<'_>> = Vec::with_capacity(visible_height.min(rows.len() + 1));
    let mut screen_row: usize = 0;

    for (idx, row) in rows.iter().enumerate().skip(scroll) {
        if screen_row >= visible_height {
            break;
        }
        let remaining_h = visible_height.saturating_sub(screen_row);
        let row_y = area.y.saturating_add(screen_row as u16);
        let row_rect = Rect::new(area.x, row_y, area.width, 1);
        let selected = idx == cursor;
        let item_h: usize;

        if idx == 0 {
            let mut visible_card = card_lines.clone();
            visible_card.truncate(remaining_h.max(1));
            item_h = visible_card.len().max(1);
            if app.composer.is_none() {
                let mut map = app.hit_map.borrow_mut();
                for pill in &mode_pills {
                    if usize::from(pill.rel_y) < item_h {
                        map.push(
                            Rect::new(
                                area.x.saturating_add(pill.rel_x),
                                row_y.saturating_add(pill.rel_y),
                                pill.width,
                                1,
                            ),
                            ClickTarget::SetImageDiffMode(pill.mode),
                        );
                    }
                }
            }
            items.push(ListItem::new(Text::from(visible_card)));
        } else {
            match row {
                DiffRow::ThreadHeader { .. }
                | DiffRow::ThreadBody { .. }
                | DiffRow::ThreadSuggestion { .. }
                | DiffRow::ThreadReply { .. } => {
                    item_h = push_thread_row(
                        app,
                        &rows,
                        idx,
                        gutter,
                        Rect { height: remaining_h as u16, ..row_rect },
                        selected,
                        focused,
                        Some(ClickTarget::DiffThreadRow { row_idx: idx }),
                        &mut items,
                    );
                }
                DiffRow::EmptyNotice(msg) => {
                    let lines = render_empty_notice_lines(t, msg, total_w, remaining_h);
                    item_h = lines.len().max(1);
                    items.push(ListItem::new(Text::from(lines)));
                }
                _ => {
                    item_h = 1;
                }
            }
        }

        screen_row += item_h;
        notes.append(app, idx, area, &mut screen_row, &mut items);
        if selected {
            layout.place_after(items.len(), screen_row);
        }
    }

    layout.draw(frame, app, items);
}

/// The code around a hunk, without what only the full declaration needs.
fn hunk_context(header: &str) -> String {
    let context = header.rfind("@@").map_or("", |i| &header[i + 2..]).trim();
    let mut name = context;
    for prefix in ["pub(crate) ", "pub(super) ", "pub ", "export default ", "export ", "async ", "unsafe "] {
        name = name.strip_prefix(prefix).unwrap_or(name);
    }
    let end = name
        .char_indices()
        .find(|&(i, c)| {
            matches!(c, '(' | '{' | '=')
                || (c == ':' && !name[i + 1..].starts_with(':') && !name[..i].ends_with(':'))
        })
        .map_or(name.len(), |(i, _)| i);
    let short = name[..end].trim();
    if short.is_empty() { context.to_owned() } else { short.to_owned() }
}

/// The symbol a hunk changes. Git only names what is above the hunk, which is often another one.
fn hunk_name(app: &App, hunk: &crate::model::DiffHunk, text: &str) -> String {
    let mut at = hunk.new_start;
    for line in hunk.lines.iter().take_while(|l| l.kind == DiffLineKind::Context) {
        at = line.new_line.map_or(at, |n| n + 1);
    }
    let has_add = hunk.lines.iter().any(|l| l.kind == DiffLineKind::Add);
    let shown = (app.view_mode != ViewMode::FullFileDiff).then(|| app.active_symbol()).flatten();
    shown
        .or_else(|| {
            let symbols = &app.active_file()?.symbols;
            if !has_add {
                if let Some(removed) = hunk.lines.iter()
                    .filter(|l| l.kind == DiffLineKind::Delete)
                    .filter_map(|l| l.old_line)
                    .find_map(|old_at| {
                        symbols.iter()
                            .filter(|s| s.change == SymbolChange::Removed && s.kind != LOOSE_KIND)
                            .filter(|s| (s.start_line..=s.end_line).contains(&old_at))
                            .min_by_key(|s| s.end_line - s.start_line)
                    }) {
                    return Some(removed);
                }
                if hunk.new_count == 0 {
                    return None;
                }
            }
            symbols
                .iter()
                .filter(|s| s.change != SymbolChange::Removed && s.kind != LOOSE_KIND)
                .filter(|s| {
                    if has_add {
                        (s.start_line..=s.end_line).contains(&at)
                    } else {
                        s.start_line < at && at <= s.end_line
                    }
                })
                .min_by_key(|s| s.end_line - s.start_line)
        })
        .filter(|s| s.kind != LOOSE_KIND)
        .map_or_else(|| hunk_context(text), |s| format!("{} {}", s.kind, s.name))
}

fn hunk_header(
    app: &App,
    hunk_idx: usize,
    text: &str,
    target: Option<(Rect, usize)>,
    width: usize,
    last_name: &mut Option<String>,
) -> Line<'static> {
    let t = &app.theme;
    let dim = Style::default().fg(t.text_dim);
    let rule = Style::default().fg(t.border_inactive);
    let mut left = Vec::new();
    if let Some((rect, row_idx)) = target {
        app.hit_map.borrow_mut().push(rect, ClickTarget::ToggleHunkFold { row_idx });
        if app.hunk_folded(hunk_idx) {
            left.push(Span::styled("▸ ", dim));
        }
    }
    let mut right = vec![Span::raw(" ")];
    let mut name = String::new();
    if let Some(hunk) = app.active_file().and_then(|f| f.hunks.get(hunk_idx)) {
        let resolved = hunk_name(app, hunk, text);
        let repeat = !resolved.is_empty() && last_name.as_deref() == Some(resolved.as_str());
        *last_name = (!resolved.is_empty()).then_some(resolved.clone());
        if !repeat {
            name = resolved;
        }
        let scoped_sym = (app.view_mode != ViewMode::FullFileDiff)
            .then(|| app.active_symbol())
            .flatten()
            .filter(|sym| {
                if sym.is_removed() {
                    hunk.old_start < sym.start_line
                        || hunk.old_start.saturating_add(hunk.old_count)
                            > sym.end_line.saturating_add(1)
                } else {
                    hunk.new_start < sym.start_line
                        || hunk.new_start.saturating_add(hunk.new_count)
                            > sym.end_line.saturating_add(1)
                }
            });
        let (added, deleted, line) = if let Some(sym) = scoped_sym {
            (sym.added, sym.deleted, sym.start_line)
        } else {
            let (_, added, deleted) = hunk.change();
            let line = if hunk.new_count == 0 {
                hunk.old_start
            } else {
                hunk.new_start
            };
            (added, deleted, line)
        };
        for count in counts(t, added, deleted, 0) {
            if !count.content.is_empty() {
                right.extend([count, Span::raw(" ")]);
            }
        }
        right.push(Span::styled(format!(" line {line}"), dim));
    }
    let used = |spans: &[Span<'_>]| spans.iter().map(Span::width).sum::<usize>();
    let room = width.saturating_sub(used(&left) + used(&right) + 4);
    let name = truncate_ellipsis(&name, room);
    if !name.is_empty() {
        let bold = Style::default().fg(t.text).add_modifier(Modifier::BOLD);
        left.push(Span::styled(format!("{name} "), bold));
    }
    let fill = width.saturating_sub(used(&left) + used(&right));
    left.push(Span::styled("─".repeat(fill), rule));
    left.extend(right);
    Line::from(left)
}

fn context_gap(t: &Theme, gutter: usize, count: usize, selected: bool, focused: bool) -> ListItem<'static> {
    let noun = if count == 1 { "line" } else { "lines" };
    let style = if selected { Style::default() } else { Style::default().fg(t.text_dim) };
    let label = format!("{}⋯  {count} unchanged {noun}", " ".repeat(gutter));
    ListItem::new(Line::styled(label, style)).style(list_selection_style(t, selected, focused))
}

fn skim_fold_row(
    t: &Theme,
    gutter: usize,
    count: usize,
    label: &str,
    selected: bool,
    focused: bool,
) -> ListItem<'static> {
    let noun = if count == 1 { "line" } else { "lines" };
    let style = if selected { Style::default() } else { Style::default().fg(t.text_dim) };
    let text = format!(
        "{}▸  {count} {noun} folded ({label}) · Enter shows",
        " ".repeat(gutter)
    );
    ListItem::new(Line::styled(text, style)).style(list_selection_style(t, selected, focused))
}




fn file_gutter_width(app: &App) -> usize {
    let Some(file) = app.active_file() else {
        return line_num_width(0);
    };
    let in_hunks = file.hunks.iter().map(|h| {
        h.old_start.saturating_add(h.old_count).max(h.new_start.saturating_add(h.new_count))
    });
    let in_file = app.file_lines_cache.get(&file.path).map(|lines| lines.len() as u32);
    line_num_width(in_hunks.chain(in_file).max().unwrap_or(0))
}

fn draw_diff_row_slice(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    rows: &[DiffRow],
    cursor: Option<usize>,
    focused: bool,
    first: usize,
) {
    let record_hits = cursor.is_some();
    let t = &app.theme;
    let mut layout = InlineLayout::new(app, area);
    let visible_height = layout.visible_rows();
    let space_hunks = area.height >= 22;
    let range_info = if record_hits {
        active_multiline_range(app)
    } else {
        None
    };
    let total_w = area.width as usize;
    let scroll_budget = if range_info.is_some() && app.composer.is_none() {
        visible_height.saturating_sub(1).max(1)
    } else {
        visible_height.max(1)
    };
    let ln_w = file_gutter_width(app);
    let gutter = gutter_width(ln_w);
    let mut row_heights = viewport_heights(rows, cursor.unwrap_or(first) - first, visible_height, |idx, r| match r {
            DiffRow::Line { text, .. } => {
                app.code_height(text, total_w.saturating_sub(gutter), visible_height)
            }
            _ => diff_row_visual_height(app, rows, idx, gutter, total_w)
                + usize::from(space_hunks && matches!(r, DiffRow::HunkHeader { .. })),
        });
    let mut notes = notes::Notes::prepare(app, rows, first, cursor, area);
    let scroll = cursor.map_or(0, |c| notes.scroll(app, first, c - first, &mut row_heights, scroll_budget));
    let file_path = app.active_file().map(|f| f.path.as_str()).unwrap_or("");

    let mut items: Vec<ListItem<'_>> = Vec::with_capacity(visible_height.min(rows.len() + 1));
    let mut screen_row: usize = 0;
    let mut range_bar_rendered = app.composer.is_some();
    let mut last_hunk_name: Option<String> = None;

    for (idx, row) in rows.iter().enumerate().skip(scroll) {
        let row_idx = first + idx;
        if screen_row >= visible_height {
            break;
        }
        if range_info.is_some()
            && !range_bar_rendered
            && screen_row + 1 == visible_height
            && row_idx > range_info.map_or(usize::MAX, |(_, hi, _, _)| hi)
        {
            break;
        }

        if space_hunks && screen_row > 0 && matches!(row, DiffRow::HunkHeader { .. }) {
            if screen_row + 1 == visible_height {
                break;
            }
            items.push(ListItem::new(Line::default()));
            screen_row += 1;
        }

        let remaining_h = visible_height.saturating_sub(screen_row);
        let row_y = area.y.saturating_add(screen_row as u16);
        let row_rect = Rect::new(area.x, row_y, area.width, 1);
        let selected = cursor == Some(row_idx);
        let in_range = range_info.is_some_and(|(lo, hi, _, _)| row_idx >= lo && row_idx <= hi);
        let mut item_h: usize = 1;

        match row {
            DiffRow::HunkHeader { hunk_idx, text } => {
                let line = hunk_header(
                    app,
                    *hunk_idx,
                    text,
                    record_hits.then_some((row_rect, row_idx)),
                    total_w,
                    &mut last_hunk_name,
                );
                items.push(
                    ListItem::new(line).style(list_selection_style(t, selected, focused)),
                );
            }
            DiffRow::ContextGap {
                gap_id,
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
                items.push(context_gap(t, gutter, *line_count, selected, focused));
            }
            DiffRow::SkimFold {
                fold_id,
                line_count,
                label,
                ..
            } => {
                if record_hits {
                    app.hit_map.borrow_mut().push(
                        row_rect,
                        ClickTarget::DiffSkimFold {
                            row_idx,
                            fold_id: fold_id.clone(),
                        },
                    );
                }
                items.push(skim_fold_row(t, gutter, *line_count, label, selected, focused));
            }
            DiffRow::Line {
                kind,
                origin,
                old_line,
                new_line,
                text,
                emphasis,
                ..
            } => {
                item_h = row_heights[idx].min(remaining_h);
                let code_rect = Rect { height: item_h as u16, ..row_rect };
                let gutter_w = gutter as u16;
                if record_hits {
                    let mut map = app.hit_map.borrow_mut();
                    map.push(code_rect, ClickTarget::DiffLineSelect { row_idx });
                    map.push(
                        Rect::new(area.x, row_y, gutter_w.min(area.width), item_h as u16),
                        ClickTarget::DiffLineGutter {
                            row_idx,
                            prefer_left: false,
                        },
                    );
                }
                let lines = render_unified_code_line(
                    app,
                    file_path,
                    *kind,
                    *origin,
                    *old_line,
                    *new_line,
                    ln_w,
                    text,
                    emphasis,
                    selected,
                    in_range,
                    focused,
                    area,
                    row_y,
                    item_h,
                );
                items.extend(lines.into_iter().map(ListItem::new));
            }
            DiffRow::ThreadHeader { .. }
            | DiffRow::ThreadBody { .. }
            | DiffRow::ThreadSuggestion { .. }
            | DiffRow::ThreadReply { .. } => {
                item_h = push_thread_row(
                    app,
                    rows,
                    idx,
                    gutter,
                    Rect { height: remaining_h as u16, ..row_rect },
                    selected,
                    focused,
                    record_hits.then_some(ClickTarget::DiffThreadRow { row_idx }),
                    &mut items,
                );
            }
            DiffRow::EmptyNotice(msg) => {
                let lines = render_empty_notice_lines(t, msg, total_w, remaining_h);
                item_h = lines.len().max(1);
                items.push(ListItem::new(Text::from(lines)));
            }
        }

        screen_row += item_h;
        notes.append(app, idx, area, &mut screen_row, &mut items);
        if selected {
            layout.place_after(items.len(), screen_row);
        }

        if let Some((_, hi, start_ln, end_ln)) = range_info
            && !range_bar_rendered
            && row_idx == hi
            && screen_row < visible_height
        {
            let strip_y = area.y.saturating_add(screen_row as u16);
            let strip =
                render_range_action_strip(app, area, strip_y, start_ln, end_ln, record_hits);
            items.push(ListItem::new(strip));
            screen_row += 1;
            range_bar_rendered = true;
        }
    }

    if let Some((_, _, start_ln, end_ln)) = range_info
        && !range_bar_rendered
        && visible_height > 0
    {
        let strip_y = area
            .y
            .saturating_add(screen_row.min(visible_height - 1) as u16);
        let strip = render_range_action_strip(app, area, strip_y, start_ln, end_ln, record_hits);
        if items.len() >= visible_height {
            items.pop();
        }
        items.push(ListItem::new(strip));
    }

    layout.draw(frame, app, items);
}

fn draw_split_diff_rows(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    rows: &[SplitRow],
    cursor: usize,
    focused: bool,
    first: usize,
) {
    let t = &app.theme;
    let mut layout = InlineLayout::new(app, area);
    let visible_height = layout.visible_rows();
    let space_hunks = area.height >= 22;
    let range_info = active_multiline_range(app);
    let sep_w: usize = 3; // " │ "
    let total_w = area.width as usize;
    let left_w = total_w.saturating_sub(sep_w) / 2;
    let right_w = total_w.saturating_sub(sep_w + left_w);

    let scroll_budget = if range_info.is_some() && app.composer.is_none() {
        visible_height.saturating_sub(1).max(1)
    } else {
        visible_height.max(1)
    };
    let ln_w = file_gutter_width(app);
    let gutter = gutter_width(ln_w);
    let mut row_heights = viewport_heights(rows, cursor - first, visible_height, |idx, r| match r {
            SplitRow::Full(inner) => {
                let height = match inner {
                    DiffRow::EmptyNotice(_) => {
                        diff_row_visual_height(app, std::slice::from_ref(inner), 0, gutter, total_w)
                    }
                    _ => thread_height(app, rows, idx, gutter, total_w),
                };
                height
                    + usize::from(space_hunks && matches!(inner, DiffRow::HunkHeader { .. }))
            }
            SplitRow::Pair { left, right } => {
                let height = |side: &Option<SplitSide>, width: usize| {
                    side.as_ref().map_or(1, |s| {
                        let budget = width.saturating_sub(gutter);
                        app.code_height(&s.text, budget, visible_height)
                    })
                };
                height(left, left_w).max(height(right, right_w))
            }
        });
    let mut notes = notes::Notes::prepare(app, rows, first, Some(cursor), area);
    let scroll = notes.scroll(app, first, cursor - first, &mut row_heights, scroll_budget);
    let file_path = app.active_file().map(|f| f.path.as_str()).unwrap_or("");

    let mut items: Vec<ListItem<'_>> = Vec::with_capacity(visible_height.min(rows.len() + 1));
    let mut screen_row: usize = 0;
    let mut range_bar_rendered = app.composer.is_some();
    let mut last_hunk_name: Option<String> = None;

    for (idx, row) in rows.iter().enumerate().skip(scroll) {
        let row_idx = first + idx;
        if screen_row >= visible_height {
            break;
        }
        if range_info.is_some()
            && !range_bar_rendered
            && screen_row + 1 == visible_height
            && row_idx > range_info.map_or(usize::MAX, |(_, hi, _, _)| hi)
        {
            break;
        }

        if space_hunks && screen_row > 0 && matches!(row, SplitRow::Full(DiffRow::HunkHeader { .. })) {
            if screen_row + 1 == visible_height {
                break;
            }
            items.push(ListItem::new(Line::default()));
            screen_row += 1;
        }

        let remaining_h = visible_height.saturating_sub(screen_row);
        let row_y = area.y.saturating_add(screen_row as u16);
        let row_rect = Rect::new(area.x, row_y, area.width, 1);
        let selected = row_idx == cursor;
        let in_range = range_info.is_some_and(|(lo, hi, _, _)| row_idx >= lo && row_idx <= hi);
        let mut item_h: usize = 1;

        match row {
            SplitRow::Full(inner_row) => match inner_row {
                DiffRow::HunkHeader { hunk_idx, text } => {
                    let line = hunk_header(
                        app,
                        *hunk_idx,
                        text,
                        Some((row_rect, row_idx)),
                        total_w,
                        &mut last_hunk_name,
                    );
                    items.push(
                        ListItem::new(line).style(list_selection_style(t, selected, focused)),
                    );
                }
                DiffRow::ContextGap {
                    gap_id,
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
                    items.push(context_gap(t, gutter, *line_count, selected, focused));
                }
                DiffRow::SkimFold {
                    fold_id,
                    line_count,
                    label,
                    ..
                } => {
                    app.hit_map.borrow_mut().push(
                        row_rect,
                        ClickTarget::DiffSkimFold {
                            row_idx,
                            fold_id: fold_id.clone(),
                        },
                    );
                    items.push(skim_fold_row(t, gutter, *line_count, label, selected, focused));
                }
                DiffRow::ThreadHeader { .. }
                | DiffRow::ThreadBody { .. }
                | DiffRow::ThreadSuggestion { .. }
                | DiffRow::ThreadReply { .. } => {
                    item_h = push_thread_row(
                        app,
                        rows,
                        idx,
                        gutter,
                        Rect { height: remaining_h as u16, ..row_rect },
                        selected,
                        focused,
                        Some(ClickTarget::DiffThreadRow { row_idx }),
                        &mut items,
                    );
                }
                DiffRow::EmptyNotice(msg) => {
                    let lines = render_empty_notice_lines(t, msg, total_w, remaining_h);
                    item_h = lines.len().max(1);
                    items.push(ListItem::new(Text::from(lines)));
                }
                DiffRow::Line { .. } => {}
            },
            SplitRow::Pair { left, right } => {
                item_h = row_heights[idx].min(remaining_h);
                {
                    let mut map = app.hit_map.borrow_mut();
                    map.push(Rect { height: item_h as u16, ..row_rect }, ClickTarget::DiffLineSelect { row_idx });
                    if left.is_some() {
                        let gutter = gutter.min(left_w) as u16;
                        map.push(
                            Rect::new(area.x, row_y, gutter, item_h as u16),
                            ClickTarget::DiffLineGutter {
                                row_idx,
                                prefer_left: true,
                            },
                        );
                    }
                    if right.is_some() {
                        let gutter = gutter.min(right_w) as u16;
                        let rx = area.x.saturating_add((left_w + sep_w) as u16);
                        map.push(
                            Rect::new(rx, row_y, gutter, item_h as u16),
                            ClickTarget::DiffLineGutter {
                                row_idx,
                                prefer_left: false,
                            },
                        );
                    }
                }

                let left_rows = render_split_side(
                    app,
                    file_path,
                    left.as_ref(),
                    ln_w,
                    Rect::new(area.x, row_y, left_w as u16, item_h as u16),
                    selected,
                    in_range,
                    focused,
                    true,
                    true,
                );

                let right_rows = render_split_side(
                    app,
                    file_path,
                    right.as_ref(),
                    ln_w,
                    Rect::new(area.x + (left_w + sep_w) as u16, row_y, right_w as u16, item_h as u16),
                    selected,
                    in_range,
                    focused,
                    false,
                    left.is_none(),
                );

                for (mut spans, right) in left_rows.into_iter().zip(right_rows) {
                    spans.push(Span::styled(" │ ", Style::default().fg(t.border_inactive)));
                    spans.extend(right);

                    items.push(ListItem::new(Line::from(spans)));
                }
            }
        }

        screen_row += item_h;
        notes.append(app, idx, area, &mut screen_row, &mut items);
        if selected {
            layout.place_after(items.len(), screen_row);
        }

        if let Some((_, hi, start_ln, end_ln)) = range_info
            && !range_bar_rendered
            && row_idx == hi
            && screen_row < visible_height
        {
            let strip_y = area.y.saturating_add(screen_row as u16);
            let strip = render_range_action_strip(app, area, strip_y, start_ln, end_ln, true);
            items.push(ListItem::new(strip));
            screen_row += 1;
            range_bar_rendered = true;
        }
    }

    if let Some((_, _, start_ln, end_ln)) = range_info
        && !range_bar_rendered
        && visible_height > 0
    {
        let strip_y = area
            .y
            .saturating_add(screen_row.min(visible_height - 1) as u16);
        let strip = render_range_action_strip(app, area, strip_y, start_ln, end_ln, true);
        if items.len() >= visible_height {
            items.pop();
        }
        items.push(ListItem::new(strip));
    }

    layout.draw(frame, app, items);
}

#[allow(clippy::too_many_arguments)]
fn render_unified_code_line(
    app: &App,
    file_path: &str,
    kind: DiffLineKind,
    origin: crate::syntax_diff::LineOrigin,
    old_line: Option<u32>,
    new_line: Option<u32>,
    ln_w: usize,
    text: &str,
    emphasis: &[Range<usize>],
    selected: bool,
    in_range: bool,
    focused: bool,
    area: Rect,
    row_y: u16,
    limit: usize,
) -> Vec<Line<'static>> {
    let t = &app.theme;
    let bg = if origin == crate::syntax_diff::LineOrigin::Changed {
        code_bg(t, kind, selected, in_range, focused)
    } else {
        code_bg(t, DiffLineKind::Context, selected, in_range, focused)
    };
    let gutter = gutter_spans(
        t,
        ln_w,
        new_line.or(old_line),
        kind,
        origin,
        bg,
        selected,
        in_range,
        focused,
    );
    let gutter_w = gutter_width(ln_w) as u16;
    let styled = highlight_code_line(app, file_path, kind, new_line, text, emphasis);
    let code = styled_spans_to_ratatui(t, &styled, bg, diff_emphasis_bg(t, kind));
    let code_area =
        Rect::new(area.x + gutter_w, row_y, area.width.saturating_sub(gutter_w), limit as u16);
    code_rows(app, gutter, code, code_area, bg, false, selected, text)
        .into_iter()
        .map(Line::from)
        .collect()
}

/// A line number, the range marker and the `+`, `−`, `~`, or `»` sign, before code in every layout.
#[allow(clippy::too_many_arguments)]
fn gutter_spans(
    t: &Theme,
    ln_w: usize,
    line_no: Option<u32>,
    kind: DiffLineKind,
    origin: crate::syntax_diff::LineOrigin,
    bg: Option<Color>,
    selected: bool,
    in_range: bool,
    focused: bool,
) -> Vec<Span<'static>> {
    let base = with_opt_bg(Style::default(), bg);
    let number = line_no.map_or_else(|| " ".repeat(ln_w), |n| format!("{n:>ln_w$}"));
    let number_style = if in_range {
        base.fg(t.accent)
    } else if selected {
        base.fg(t.text).add_modifier(Modifier::BOLD)
    } else {
        base.fg(t.text_dim)
    };
    let marker = if in_range {
        "┃ "
    } else if selected && focused && t.uses_no_color() {
        "▸ "
    } else {
        "  "
    };
    let (sign, color) = match (kind, origin) {
        (DiffLineKind::Context, _) => ("  ", t.text_dim),
        (_, crate::syntax_diff::LineOrigin::Reformatted) => ("~ ", t.text_dim),
        (_, crate::syntax_diff::LineOrigin::Moved) => ("» ", t.accent),
        (DiffLineKind::Add, crate::syntax_diff::LineOrigin::Changed) => ("+ ", t.added_fg),
        (DiffLineKind::Delete, crate::syntax_diff::LineOrigin::Changed) => ("− ", t.deleted_fg),
    };
    vec![
        Span::styled(number, number_style),
        Span::styled(marker, base.fg(t.accent)),
        Span::styled(sign, base.fg(color).add_modifier(Modifier::BOLD)),
    ]
}




#[allow(clippy::too_many_arguments)]
fn render_split_side(
    app: &App,
    file_path: &str,
    side: Option<&SplitSide>,
    ln_w: usize,
    area: Rect,
    selected: bool,
    in_range: bool,
    focused: bool,
    is_left: bool,
    show_pointer: bool,
) -> Vec<Vec<Span<'static>>> {
    let t = &app.theme;
    if area.width == 0 {
        return Vec::new();
    }
    let Some(s) = side else {
        let bg = diff_selection_bg(t, selected, in_range, focused);
        let blank = Span::styled(" ".repeat(area.width.into()), with_opt_bg(Style::default(), bg));
        return vec![vec![blank]; area.height.into()];
    };

    let bg = if s.origin == crate::syntax_diff::LineOrigin::Changed {
        code_bg(t, s.kind, selected, in_range, focused)
    } else {
        code_bg(t, DiffLineKind::Context, selected, in_range, focused)
    };
    let gutter = gutter_spans(
        t,
        ln_w,
        s.line_no,
        s.kind,
        s.origin,
        bg,
        selected,
        in_range && show_pointer,
        focused && show_pointer,
    );
    let gutter_w = gutter_width(ln_w) as u16;
    let line = s.line_no.filter(|_| s.kind != DiffLineKind::Delete);
    let styled = highlight_code_line(app, file_path, s.kind, line, &s.text, &s.emphasis);
    let code = styled_spans_to_ratatui(t, &styled, bg, diff_emphasis_bg(t, s.kind));
    let code_area = Rect {
        x: area.x + gutter_w,
        width: area.width.saturating_sub(gutter_w),
        ..area
    };
    code_rows(app, gutter, code, code_area, bg, is_left, selected, &s.text)
}

#[allow(clippy::too_many_arguments)]
fn code_rows(
    app: &App,
    mut spans: Vec<Span<'static>>,
    code_spans: Vec<Span<'static>>,
    area: Rect,
    base_bg: Option<Color>,
    left: bool,
    selected: bool,
    text: &str,
) -> Vec<Vec<Span<'static>>> {
    let source = text.contains("http").then(|| std::sync::Arc::<str>::from(text.replace('\t', "    ")));
    let width = area.width as usize;
    let height = area.height as usize;
    let gutter_w = spans.iter().map(Span::width).sum();
    let fill = with_opt_bg(Style::default(), base_bg);
    if !app.wraps_code() || width < 2 {
        let (body, content) = code_window(app, code_spans, width, base_bg);
        let text = body[content.clone()].iter().map(|s| s.content.as_ref()).collect();
        let x = area.x + content.start as u16;
        app.hit_map.borrow_mut().code_rows.push(CodeRow {
            area: Rect::new(x, area.y, area.right().saturating_sub(x), 1),
            left,
            continuation: false,
            source,
            source_column: app.code_offset,
            text,
        });
        spans.extend(body);
        return vec![spans];
    }

    let skip = if selected { app.display.wrap_offset } else { 0 };
    let ahead = if selected { height.min(8) } else { 0 };
    let (mut rows, mut source_column) = wrap_spans(code_spans, width, height + ahead, skip);
    if rows.len() > height {
        let mut map = app.hit_map.borrow_mut();
        map.wrap_extra = map.wrap_extra.max(rows.len() - height);
        rows.truncate(height);
    }
    for (i, row) in rows.iter_mut().enumerate() {
        let text: String = row.iter().map(|s| s.content.as_ref()).collect();
        let used = text.width();
        let indent = if skip + i > 0 { super::display::continuation_indent(width) } else { 0 };
        // Spaces that hang past the row would push the other side of a split over.
        let mut shown_w = used;
        let mut over = (shown_w + indent).saturating_sub(width);
        while over > 0 && let Some(last) = row.last_mut() {
            match last.content.to_mut().pop() {
                Some(space) => {
                    let w = space.width().unwrap_or(0);
                    shown_w = shown_w.saturating_sub(w);
                    over = over.saturating_sub(w);
                }
                None => drop(row.pop()),
            }
        }
        if indent > 0 {
            row.insert(0, Span::styled(" ".repeat(indent), fill));
        }
        let padding = width.saturating_sub(shown_w + indent);
        if padding > 0 {
            row.push(Span::styled(" ".repeat(padding), fill));
        }
        app.hit_map.borrow_mut().code_rows.push(CodeRow {
            area: Rect::new(area.x + indent as u16, area.y + i as u16, area.width - indent as u16, 1),
            left,
            continuation: i > 0,
            source: source.clone(),
            source_column,
            text,
        });
        source_column += used;
    }
    rows.resize_with(height, || vec![Span::styled(" ".repeat(width), fill)]);
    for (i, row) in rows.iter_mut().enumerate() {
        let mut prefix = if i == 0 {
            std::mem::take(&mut spans)
        } else {
            vec![Span::styled(" ".repeat(gutter_w), fill)]
        };
        prefix.append(row);
        *row = prefix;
    }
    rows
}

fn highlight_code_line(
    app: &App,
    file_path: &str,
    kind: DiffLineKind,
    new_line: Option<u32>,
    text: &str,
    emphasis: &[Range<usize>],
) -> Vec<StyledSpan> {
    if text.len() > highlight::MAX_HIGHLIGHT_LINE_BYTES {
        // Include one pan step beyond the viewport so the scroll limit can
        // advance without measuring or styling an entire embedded output.
        let limit = if app.wraps_code() {
            let viewport = app.hit_map.borrow().main_area.map_or(1, |r| r.height as usize);
            app.last_width as usize * (viewport + app.display.wrap_offset + 8)
        } else {
            app.code_offset + app.last_width as usize + 8
        };
        let mut prefix = String::new();
        let mut cells = 0;
        for g in Span::raw(text).styled_graphemes(Style::default()) {
            prefix.push_str(g.symbol);
            cells += g.symbol.width();
            if cells >= limit {
                break;
            }
        }
        return vec![StyledSpan { text: prefix, kind: TokenKind::Plain, emphasized: false }];
    }
    if kind != DiffLineKind::Delete
        && let Some(hl) = app.file_highlights_cache.get(file_path)
    {
        return hl.highlight_line(new_line, text, emphasis, file_path);
    }
    highlight::highlight_standalone_line(file_path, text, emphasis)
}

fn diff_selection_bg(
    t: &Theme,
    selected: bool,
    in_range: bool,
    focused: bool,
) -> Option<Color> {
    if in_range {
        opt_bg(t.accent_soft_bg).or_else(|| opt_bg(t.selected_unfocused_bg))
    } else if selected && focused {
        opt_bg(t.selected_bg)
    } else if selected {
        opt_bg(t.selected_unfocused_bg)
    } else {
        None
    }
}


/// Added and deleted rows are tinted from edge to edge. The cursor and a range cover the tint.
fn code_bg(
    t: &Theme,
    kind: DiffLineKind,
    selected: bool,
    in_range: bool,
    focused: bool,
) -> Option<Color> {
    diff_selection_bg(t, selected, in_range, focused).or(match kind {
        DiffLineKind::Add => opt_bg(t.added_bg),
        DiffLineKind::Delete => opt_bg(t.deleted_bg),
        DiffLineKind::Context => None,
    })
}

fn diff_emphasis_bg(t: &Theme, kind: DiffLineKind) -> Option<Color> {
    match kind {
        DiffLineKind::Add => opt_bg(t.added_word_bg),
        DiffLineKind::Delete => opt_bg(t.deleted_word_bg),
        DiffLineKind::Context => None,
    }
}

fn styled_spans_to_ratatui(
    t: &Theme,
    styled: &[StyledSpan],
    base_bg: Option<Color>,
    emph_bg: Option<Color>,
) -> Vec<Span<'static>> {
    styled
        .iter()
        .map(|sp| {
            let mut st = t.token_style(sp.kind);
            if sp.emphasized {
                if let Some(bg) = emph_bg {
                    st = st.bg(bg);
                }
                st = st.add_modifier(Modifier::BOLD);
                if t.uses_no_color() {
                    st = st.add_modifier(Modifier::UNDERLINED);
                }
            } else if let Some(bg) = base_bg {
                st = st.bg(bg);
            }
            let expanded = sp.text.replace('\t', "    ");
            Span::styled(expanded, st)
        })
        .collect()
}

fn code_window(
    app: &App,
    spans: Vec<Span<'static>>,
    width: usize,
    fill_bg: Option<Color>,
) -> (Vec<Span<'static>>, Range<usize>) {
    if width == 0 {
        return (Vec::new(), 0..0);
    }
    let total_width: usize = spans.iter().map(Span::width).sum();
    if total_width > width {
        let mut map = app.hit_map.borrow_mut();
        map.max_code_offset = map.max_code_offset.max(total_width - width + 1);
    }

    let offset = app.code_offset;
    let has_left = offset > 0 && total_width > 0;
    let visible_width = width - usize::from(has_left);
    let has_right = visible_width > 0 && total_width > offset.saturating_add(visible_width);
    let body_width = visible_width - usize::from(has_right);
    let fill = with_opt_bg(Style::default(), fill_bg);
    let marker = fill.fg(app.theme.text_dim);
    let mut out = Vec::with_capacity(spans.len() + 2);
    if has_left {
        out.push(Span::styled("‹", marker));
    }

    if offset == 0 && !has_right {
        let count = spans.len();
        out.extend(spans);
        if total_width < width {
            out.push(Span::styled(" ".repeat(width - total_width), fill));
        }
        return (out, 0..count);
    }

    // Keep both split sides on the same display columns even when a wide glyph
    // crosses an edge. Render the intersecting cells as padding in that case.
    let end = offset.saturating_add(body_width);
    let mut col = 0;
    let mut used = 0;
    for span in spans {
        let span_width = span.width();
        if col + span_width <= offset {
            col += span_width;
            continue;
        }
        if col >= end {
            break;
        }
        let mut visible = String::new();
        for grapheme in span.styled_graphemes(Style::default()) {
            if col >= end {
                break;
            }
            let next = col + grapheme.symbol.width();
            if next > offset {
                let cells = next.min(end) - col.max(offset);
                if col >= offset && next <= end {
                    visible.push_str(grapheme.symbol);
                } else {
                    visible.push_str(&" ".repeat(cells));
                }
                used += cells;
            }
            col = next;
        }
        if !visible.is_empty() {
            out.push(Span::styled(visible, span.style));
        }
    }
    let content = usize::from(has_left)..out.len();
    if used < body_width {
        out.push(Span::styled(" ".repeat(body_width - used), fill));
    }
    if has_right {
        out.push(Span::styled("…", marker));
    }
    (out, content)
}


/// Wraps `text` (preserving explicit `\n` breaks) using Unicode display widths (`unicode-width`),
/// preferring word boundaries when possible and safely breaking long unbroken/CJK segments.
pub(crate) fn wrap_display_text(
    text: &str,
    first_line_width: usize,
    cont_line_width: usize,
) -> Vec<String> {
    let first_w = first_line_width.max(8);
    let cont_w = cont_line_width.max(8);
    let mut out: Vec<String> = Vec::new();
    let mut is_first = true;

    let raw_paragraphs: Vec<&str> = if text.is_empty() {
        vec![""]
    } else {
        text.split('\n').collect()
    };

    for para in raw_paragraphs {
        let trimmed_para = para.trim_end_matches('\r');
        if trimmed_para.is_empty() {
            out.push(String::new());
            is_first = false;
            continue;
        }

        let mut cur = String::new();
        let mut cur_w: usize = 0;
        let mut limit = if is_first { first_w } else { cont_w };

        // Track last breakable whitespace position in `cur`.
        let mut last_ws_byte: Option<usize> = None;

        for ch in trimmed_para.chars() {
            let ch_w = UnicodeWidthChar::width(ch).unwrap_or(0);
            if cur_w + ch_w > limit && !cur.is_empty() {
                if let Some(ws_pos) = last_ws_byte {
                    let head = cur[..ws_pos].trim_end().to_string();
                    let tail = cur[ws_pos..].trim_start().to_string();
                    out.push(head);
                    limit = cont_w;
                    cur = tail;
                    cur_w = UnicodeWidthStr::width(cur.as_str());
                    last_ws_byte = None;
                    if ch.is_whitespace() && cur.is_empty() {
                        continue;
                    }
                    if cur_w + ch_w > limit && !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                        cur_w = 0;
                    }
                } else {
                    out.push(std::mem::take(&mut cur));
                    limit = cont_w;
                    cur_w = 0;
                    if ch.is_whitespace() {
                        continue;
                    }
                }
            }

            if ch.is_whitespace() {
                last_ws_byte = Some(cur.len());
            }
            cur.push(ch);
            cur_w += ch_w;
        }

        out.push(cur);
        is_first = false;
    }

    if out.is_empty() {
        out.push(String::new());
    }
    out
}






fn render_empty_notice_lines(
    t: &Theme,
    msg: &str,
    total_w: usize,
    remaining_h: usize,
) -> Vec<Line<'static>> {
    let inner_w = total_w.saturating_sub(2).max(1);
    let mut wrapped = wrap_display_text(msg, inner_w, inner_w);
    if wrapped.is_empty() {
        return vec![Line::from(Span::styled(" ", Style::default().fg(t.text_muted)))];
    }
    let limit = remaining_h.max(1);
    if wrapped.len() > limit {
        wrapped.truncate(limit);
        if let Some(last) = wrapped.last_mut() {
            *last = truncate_ellipsis(&format!("{last}…"), inner_w);
        }
    }
    wrapped
        .into_iter()
        .map(|s| Line::from(Span::styled(format!(" {s}"), Style::default().fg(t.text_muted))))
        .collect()
}

fn diff_row_visual_height(
    app: &App,
    rows: &[DiffRow],
    idx: usize,
    indent: usize,
    total_w: usize,
) -> usize {
    if let DiffRow::EmptyNotice(msg) = &rows[idx] {
        let inner_w = total_w.saturating_sub(2).max(1);
        return wrap_display_text(msg, inner_w, inner_w).len().max(1);
    }
    thread_height(app, rows, idx, indent, total_w)
}

fn thread_height(
    app: &App,
    rows: &[impl cards::ThreadRow],
    idx: usize,
    indent: usize,
    total_w: usize,
) -> usize {
    cards::lines(app, rows, idx, indent, total_w, None).map_or(1, |lines| lines.len())
}

/// Draws one row of a thread and returns its height.
#[allow(clippy::too_many_arguments)]
fn push_thread_row(
    app: &App,
    rows: &[impl cards::ThreadRow],
    idx: usize,
    indent: usize,
    rect: Rect,
    selected: bool,
    focused: bool,
    target: Option<ClickTarget>,
    items: &mut Vec<ListItem<'_>>,
) -> usize {
    let selection = selected.then(|| list_selection_style(&app.theme, selected, focused));
    let total_w = usize::from(rect.width);
    let mut lines = cards::lines(app, rows, idx, indent, total_w, selection).unwrap_or_default();
    lines.truncate(usize::from(rect.height).max(1));
    if let Some(target) = target {
        let mut map = app.hit_map.borrow_mut();
        map.push(Rect { height: lines.len() as u16, ..rect }, target);
        if let Some((id, _)) = rows[idx].part()
            && let Some(y) = lines.iter().position(|line| {
                line.spans.iter().any(|span| span.content == cards::DISMISS)
            })
        {
            let width = cards::DISMISS.len() as u16;
            map.push(
                Rect::new(rect.right().saturating_sub(width + 2), rect.y + y as u16, width, 1),
                ClickTarget::DismissThread(id.to_owned()),
            );
        }
    }
    let height = lines.len();
    items.push(ListItem::new(Text::from(lines)));
    height
}

/// Computes the top row index so that `selected` (with variable-height wrapped rows) stays
/// fully visible inside `visible_height`.
// Every logical row occupies at least one line. Only neighbors within one
// screen of the cursor can affect centering or appear in the viewport.
fn viewport_heights<T>(
    rows: &[T],
    cursor: usize,
    height: usize,
    measure: impl Fn(usize, &T) -> usize,
) -> Vec<usize> {
    let mut heights = vec![1; rows.len()];
    let start = cursor.saturating_sub(height).min(rows.len());
    let end = cursor.saturating_add(height + 1).min(rows.len());
    for idx in start..end {
        heights[idx] = measure(idx, &rows[idx]);
    }
    heights
}

/// The first row to draw. Keeps `top` while the cursor stays `margin` rows inside the screen,
/// follows short moves by the least amount, and centers the cursor after a jump.
fn compute_visual_scroll(
    top: Option<usize>,
    selected: usize,
    row_heights: &[usize],
    visible_height: usize,
    margin: usize,
) -> usize {
    if row_heights.is_empty() || visible_height == 0 {
        return 0;
    }
    let sel = selected.min(row_heights.len() - 1);
    let sel_h = row_heights[sel].max(1);
    // The first row that leaves at most `budget` screen lines above the cursor.
    let back_from_cursor = |budget: usize| {
        let mut used = 0;
        let above = row_heights[..sel].iter().rev().take_while(|h| {
            used += (**h).max(1);
            used <= budget
        });
        sel - above.count()
    };
    let room = visible_height.saturating_sub(sel_h);
    let margin = margin.min(room / 2);
    let highest = back_from_cursor(room - margin);
    let lowest = back_from_cursor(margin);
    let mut start = match top {
        Some(top) if (highest..=lowest).contains(&top) => top,
        Some(top) if top < highest && highest - top <= visible_height / 2 => highest,
        Some(top) if top > lowest && top - lowest <= visible_height / 2 => lowest,
        _ => back_from_cursor(room / 2),
    };

    // Never leave blank space below the last row while rows above could fill it.
    let mut tail_h: usize = 0;
    for h in &row_heights[start..] {
        tail_h += (*h).max(1);
        if tail_h >= visible_height {
            break;
        }
    }
    while start > 0 && tail_h < visible_height {
        tail_h += row_heights[start - 1].max(1);
        if tail_h > visible_height {
            break;
        }
        start -= 1;
    }
    start
}



fn render_symbol_signature_spans(
    t: &Theme,
    file_path: &str,
    sym_kind: &str,
    display_sig: &str,
    muted: bool,
    selected_focused: bool,
) -> Vec<Span<'static>> {
    if muted {
        return vec![Span::styled(
            display_sig.to_string(),
            Style::default().fg(t.text_muted),
        )];
    }

    let styled = highlight::highlight_symbol_signature(file_path, sym_kind, display_sig);
    let mut out = Vec::with_capacity(styled.len());
    let mut primary_bolded = false;

    for sp in styled {
        let mut style = if sp.text == "…" {
            Style::default().fg(if selected_focused {
                t.selected_fg
            } else {
                t.text_muted
            })
        } else {
            t.token_style(sp.kind)
        };

        // Bold the primary symbol identifier so names scan cleanly at a glance.
        if !primary_bolded
            && matches!(sp.kind, TokenKind::Function | TokenKind::Type)
            && !sp.text.trim().is_empty()
        {
            style = style.add_modifier(Modifier::BOLD);
            primary_bolded = true;
        }

        // Guarantee contrast on focused selected rows (including ANSI-16 where selected_bg is Blue).
        if selected_focused
            && (sp.kind == TokenKind::Plain
                || style.fg == Some(t.selected_bg)
                || style.fg == Some(Color::Reset)
                || style.fg.is_none())
        {
            style = style.fg(t.selected_fg);
        }

        out.push(Span::styled(sp.text, style));
    }

    if out.is_empty() {
        out.push(Span::styled(
            display_sig.to_string(),
            Style::default().fg(if selected_focused {
                t.selected_fg
            } else {
                t.text
            }),
        ));
    }
    out
}

fn filter_label(app: &App) -> String {
    let paths = app.nav.query();
    let filter = match (app.nav.hide_reviewed, paths.is_empty()) {
        (true, true) => "Unreviewed".into(),
        (true, false) => format!("Unreviewed · {paths}"),
        (false, _) => paths.to_owned(),
    };
    if app.nav.hide_tests {
        if filter.is_empty() { "Tests hidden".into() } else { format!("Tests hidden · {filter}") }
    } else { filter }
}

/// Keep the draft out of logical row indices so selecting and saving still use source rows.
pub(super) struct InlineLayout {
    editor: Option<composer::InlineComposer>,
    area: Rect,
    after: (usize, u16),
}

impl InlineLayout {
    pub(super) fn new(app: &App, area: Rect) -> Self {
        Self {
            editor: app.composer.as_ref().map(|c| composer::InlineComposer::new(app, c, area)),
            area,
            after: (0, 0),
        }
    }

    pub(super) fn visible_rows(&self) -> usize {
        let reserved = self.editor.as_ref().map_or(0, |editor| editor.height());
        usize::from(self.area.height.saturating_sub(reserved))
    }

    pub(super) fn place_after(&mut self, items: usize, rows: usize) {
        if self.editor.as_ref().is_some_and(|editor| !editor.whole_file) {
            self.after = (items, rows as u16);
        }
    }

    pub(super) fn draw(self, frame: &mut Frame<'_>, app: &App, mut items: Vec<ListItem<'_>>) {
        let Some(editor) = self.editor else {
            frame.render_widget(List::new(items), self.area);
            return;
        };
        let (index, above) = self.after;
        let below = items.split_off(index);
        let area = self.area;
        let field = Rect::new(area.x, area.y + above, area.width, editor.height());
        frame.render_widget(List::new(items), Rect { height: above, ..area });
        frame.render_widget(
            List::new(below),
            Rect::new(area.x, field.bottom(), area.width, area.bottom().saturating_sub(field.bottom())),
        );
        app.hit_map.borrow_mut().overlay_modal_area = Some(field);
        editor.draw(frame, app, field);
    }
}

fn draw_scope_menu_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    selected: usize,
    commits: &[CommitInfo],
) {
    let t = &app.theme;
    let items_data = app.scope_menu_items(commits);
    let popup = Popup::new(area, 84);
    let hint = if popup.capacity().width >= 52 {
        "Enter select   B branches   C commits   Esc close"
    } else { "Enter select  B/C pick  Esc close" };
    let inner = popup.draw(frame, app, "Diff Scope", hint, items_data.len());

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

        let (name, detail) = match item {
            ScopeMenuItem::Branch { base_label } => ("All Changes", format!("Branch vs {base_label}")),
            ScopeMenuItem::Uncommitted => ("Uncommitted changes", "Working tree vs HEAD".into()),
            ScopeMenuItem::LastCommit => ("Last Commit", "HEAD".into()),
            ScopeMenuItem::LastTurn => ("Last Turn", "Since the agent last started".into()),
            ScopeMenuItem::Interdiff => ("Round Interdiff", "Since last dispatch".into()),
            ScopeMenuItem::PickBranch => ("Compare with Branch...", "B".into()),
            ScopeMenuItem::PickCommit => ("Pick Commit...", "C".into()),
            ScopeMenuItem::PickPullRequest => ("Pull request…", "PR".into()),
            ScopeMenuItem::RecentCommit(c) => {
                let detail = if max_w >= 56 && !c.relative_time.is_empty() {
                    let subject = truncate_ellipsis(&c.subject, max_w.saturating_sub(c.short_sha.width() + c.relative_time.width() + 5));
                    format!("{subject} · {}", c.relative_time)
                } else { c.subject.clone() };
                (c.short_sha.as_str(), detail)
            }
        };
        let recent = matches!(item, ScopeMenuItem::RecentCommit(_));
        let column = if max_w >= 50 && !recent { 25 } else { name.width() + 2 };
        let line = Line::from(vec![
            Span::styled(format!("{name:<column$}"), Style::default().fg(if recent { t.accent } else { t.text })),
            Span::styled(truncate_ellipsis(&detail, max_w.saturating_sub(column)), Style::default().fg(t.text_dim)),
        ]);
        list_items.push(popup::item(line, t, idx == clamped));
    }

    frame.render_widget(List::new(list_items), inner);
}

fn draw_branch_picker_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    selected: usize,
    filter: &TextInput,
    branches: &[BranchInfo],
) {
    let t = &app.theme;
    let filtered = App::filtered_branches(branches, filter);
    let title = "Compare with Branch";
    let hint = "↑↓ select   Enter use   Esc close";
    let gap = u16::from(area.height >= 16);
    let has_local = filtered.iter().any(|b| !b.is_remote);
    let has_remote = filtered.iter().any(|b| b.is_remote);
    let show_sections = has_local && has_remote;
    let extra_headers = if show_sections { 2 } else { 0 };
    let inner = Popup::picker(area, 84).draw(
        frame,
        app,
        title,
        hint,
        filtered.len().max(1) + extra_headers + 1 + gap as usize,
    );
    let chunks = Layout::vertical([Constraint::Length(1 + gap), Constraint::Min(1)]).split(inner);
    popup::render_query_with_chip(frame, chunks[0], t, "Branches", filter, "Filter by branch name");
    if filtered.is_empty() {
        frame.render_widget(
            Paragraph::new(" No matching branches.").style(Style::default().fg(t.text_muted)),
            chunks[1],
        );
        return;
    }

    enum BranchRow<'a> {
        Header(&'static str),
        Item { idx: usize, branch: &'a BranchInfo },
    }
    let clamped = selected.min(filtered.len().saturating_sub(1));
    let mut rows: Vec<BranchRow<'_>> = Vec::with_capacity(filtered.len() + extra_headers);
    let mut selected_display_idx = 0usize;
    let mut inserted_local = false;
    let mut inserted_remote = false;
    for (idx, b) in filtered.iter().enumerate() {
        if show_sections {
            if !b.is_remote && !inserted_local {
                rows.push(BranchRow::Header("Local"));
                inserted_local = true;
            } else if b.is_remote && !inserted_remote {
                rows.push(BranchRow::Header("Remote"));
                inserted_remote = true;
            }
        }
        if idx == clamped {
            selected_display_idx = rows.len();
        }
        rows.push(BranchRow::Item { idx, branch: b });
    }

    let visible_height = chunks[1].height as usize;
    let mut scroll = compute_scroll(selected_display_idx, rows.len(), visible_height);
    if scroll > 0
        && scroll == selected_display_idx
        && matches!(rows.get(scroll - 1), Some(BranchRow::Header(_)))
    {
        scroll -= 1;
    }

    let mut items = Vec::new();
    for (vis_idx, row) in rows.iter().skip(scroll).take(visible_height).enumerate() {
        let row_y = chunks[1].y.saturating_add(vis_idx as u16);
        match row {
            BranchRow::Header(name) => items.push(popup::section_header(name, t)),
            BranchRow::Item { idx, branch } => {
                app.hit_map.borrow_mut().push(
                    Rect::new(chunks[1].x, row_y, chunks[1].width, 1),
                    ClickTarget::OverlayItem(*idx),
                );
                let icon = if branch.is_remote { "R" } else { "⎇" };
                items.push(popup::picker_row(
                    icon,
                    &branch.name,
                    &branch.subject,
                    branch.is_current,
                    chunks[1].width,
                    t,
                    *idx == clamped,
                ));
            }
        }
    }

    frame.render_widget(List::new(items), chunks[1]);
}

fn draw_commit_picker_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    selected: usize,
    filter: &TextInput,
    commits: &[CommitInfo],
    endpoint: Option<usize>,
) {
    let t = &app.theme;
    let filtered = App::filtered_commits(commits, filter);
    let pinned = endpoint.and_then(|i| commits.get(i));
    let title = pinned.map_or_else(|| "Pick Commit".into(), |c| format!("Range {} → …", c.short_sha));
    let hint = if pinned.is_some() {
        "Enter compare   Esc cancel"
    } else if app.repo.vcs != crate::model::VcsKind::Git {
        "Enter inspect   Esc close"
    } else if filter.is_empty() {
        "Space range  Enter inspect  Esc"
    } else {
        "Ctrl+Space range  Enter open  Esc"
    };
    let gap = u16::from(area.height >= 16);
    let inner = Popup::picker(area, 98).draw(frame, app, &title, hint,
        filtered.len().max(1) + 1 + gap as usize);
    let chunks = Layout::vertical([Constraint::Length(1 + gap), Constraint::Min(1)]).split(inner);
    popup::render_query_with_chip(
        frame,
        chunks[0],
        t,
        "Commits",
        filter,
        "Filter by SHA, message or author",
    );
    if filtered.is_empty() {
        frame.render_widget(
            Paragraph::new(" No matching commits.").style(Style::default().fg(t.text_muted)),
            chunks[1],
        );
        return;
    }

    let visible_height = chunks[1].height as usize;
    let clamped = selected.min(filtered.len().saturating_sub(1));
    let scroll = compute_scroll(clamped, filtered.len(), visible_height);

    let mut items = Vec::new();
    for (vis_idx, (idx, &(original, c))) in filtered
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

        let is_pinned = endpoint == Some(original);
        let meta = if chunks[1].width >= 55 {
            if c.relative_time.is_empty() {
                c.author.clone()
            } else {
                format!("{} · {}", c.author, c.relative_time)
            }
        } else {
            String::new()
        };
        let label = format!("{}  {}", c.short_sha, c.subject);
        items.push(popup::picker_row(
            if is_pinned { "◆" } else { "○" },
            &label,
            &meta,
            is_pinned,
            chunks[1].width,
            t,
            idx == clamped,
        ));
    }

    frame.render_widget(List::new(items), chunks[1]);
}

enum ContentDisplayRow<'a> {
    FileHeader { file: &'a str, count: usize },
    Match { match_idx: usize, item: &'a ContentMatch },
}

fn draw_quick_search_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    qs: &QuickSearchState,
) {
    let t = &app.theme;
    // Precompute results so we can display counts in the tab header.
    let file_hits = if qs.mode == SearchMode::Files {
        app.quick_file_hits(&qs.query)
    } else {
        Vec::new()
    };
    let content_matches = if qs.mode != SearchMode::Files {
        app.content_search_matches(qs)
    } else {
        Vec::new()
    };

    let popup = Popup::picker(area, 104);
    let width = popup.capacity().width;
    let narrow = width < 52;
    let title = match qs.mode {
        SearchMode::Files => "Quick Open",
        SearchMode::Find => "Find in File",
        SearchMode::Content => "Search Changed Files",
    };
    let hint = match qs.mode {
        SearchMode::Files => "Tab content   Enter open   Esc",
        _ if width >= 59 => "Tab files   Ctrl+R case   Ctrl+D changed   Enter jump   Esc",
        _ => "Tab files   Enter jump   Esc",
    };
    let distinct_files = content_matches.iter().enumerate()
        .filter(|(i, m)| *i == 0 || content_matches[*i - 1].file != m.file).count();
    let results = file_hits.len() + content_matches.len() + distinct_files;
    let gap = u16::from(area.height >= 16);
    let inner = popup.draw(frame, app, title, hint, results.max(1) + 2 + gap as usize);
    let chunks = Layout::vertical([Constraint::Length(1), Constraint::Length(1 + gap), Constraint::Min(1)]).split(inner);

    let mut tab_spans: Vec<Span<'static>> = Vec::new();
    let mut tx = chunks[0].x;
    let ty = chunks[0].y;
    let mut push_tab = |text: String, style: Style, target: Option<ClickTarget>| {
        let w = text.chars().count() as u16;
        if let Some(tg) = target
            && tx < chunks[0].x.saturating_add(chunks[0].width)
        {
            let clamped = w.min(chunks[0].x.saturating_add(chunks[0].width).saturating_sub(tx));
            app.hit_map
                .borrow_mut()
                .push(Rect::new(tx, ty, clamped, 1), tg);
        }
        tx = tx.saturating_add(w);
        tab_spans.push(Span::styled(text, style));
    };

    let files_style = tab_style(t, qs.mode == SearchMode::Files);
    let content_style = tab_style(t, qs.mode != SearchMode::Files);
    push_tab(
        "Files".into(),
        files_style,
        Some(ClickTarget::QuickSearchSetMode(SearchMode::Files)),
    );
    push_tab("   ".into(), Style::default(), None);
    push_tab(
        if qs.mode == SearchMode::Find { "This file" } else { "Content" }.into(),
        content_style,
        Some(ClickTarget::QuickSearchSetMode(SearchMode::Content)),
    );


    if qs.mode != SearchMode::Files {
        push_tab("      ".into(), Style::default(), None);
        let aa_style = tab_style(t, qs.case_sensitive);
        let chg_style = tab_style(t, qs.changed_only);
        push_tab(
            "Aa".into(),
            aa_style,
            Some(ClickTarget::QuickSearchToggleCase),
        );
        push_tab("   ".into(), Style::default(), None);
        push_tab(
            if narrow { "Δ" } else { "Changed only" }.into(),
            chg_style,
            Some(ClickTarget::QuickSearchToggleChangedOnly),
        );

    }

    let available = usize::from(chunks[0].right().saturating_sub(tx));
    let count = if qs.mode == SearchMode::Files { file_hits.len() } else { content_matches.len() };
    let noun = match (qs.mode, count) {
        (SearchMode::Files, 1) => "hit",
        (SearchMode::Files, _) => "hits",
        (_, 1) => "match",
        _ => "matches",
    };
    let short = format!("{count} {noun}");
    let files = if distinct_files == 1 { "file" } else { "files" };
    let full = format!("{short} in {distinct_files} {files}");
    let label = if qs.mode == SearchMode::Content && full.width() + 2 <= available {
        full
    } else if short.width() + 2 <= available {
        short
    } else {
        count.to_string()
    };
    if label.width() + 1 < available && (qs.mode == SearchMode::Files || !qs.query.trim().is_empty()) {
        tab_spans.push(Span::styled(format!("{label:>available$}"), Style::default().fg(t.text_dim)));
    }

    frame.render_widget(Paragraph::new(Line::from(tab_spans)), chunks[0]);

    // Row 1: Query input.
    let (chip, placeholder) = match qs.mode {
        SearchMode::Files => ("Quick Open", "File path or symbol"),
        SearchMode::Find => ("Find", "Find in this file"),
        SearchMode::Content => ("Search", "Search changed files"),
    };
    popup::render_query_with_chip(frame, chunks[1], t, chip, &qs.query, placeholder);

    // Row 2+: Results list.
    let list_area = chunks[2];
    let visible_height = list_area.height as usize;
    let max_w = list_area.width as usize;

    match qs.mode {
        SearchMode::Files => {
            if file_hits.is_empty() {
                frame.render_widget(
                    Paragraph::new(" No matching files or symbols.")
                        .style(Style::default().fg(t.text_muted)),
                    list_area,
                );
                return;
            }
            let clamped = qs.selected.min(file_hits.len().saturating_sub(1));
            let scroll = compute_scroll(clamped, file_hits.len(), visible_height);
            let mut items = Vec::new();
            for (vis_idx, (idx, hit)) in file_hits
                .iter()
                .enumerate()
                .skip(scroll)
                .take(visible_height)
                .enumerate()
            {
                let row_y = list_area.y.saturating_add(vis_idx as u16);
                app.hit_map.borrow_mut().push(
                    Rect::new(list_area.x, row_y, list_area.width, 1),
                    ClickTarget::OverlayItem(idx),
                );
                let item = match hit {
                    FileSearchHit::ChangedFile { path, detail, .. } => popup::picker_row(
                        "●",
                        path,
                        detail,
                        false,
                        list_area.width,
                        t,
                        idx == clamped,
                    ),
                    FileSearchHit::ChangedSymbol {
                        file,
                        symbol,
                        line,
                        detail,
                        ..
                    } => {
                        let meta = format!("{file}:{line} ({detail})");
                        popup::picker_row(
                            "◈",
                            symbol,
                            &meta,
                            false,
                            list_area.width,
                            t,
                            idx == clamped,
                        )
                    }
                    FileSearchHit::RepoFile { path } => {
                        popup::picker_row("·", path, "", false, list_area.width, t, idx == clamped)
                    }
                };
                items.push(item);
            }
            frame.render_widget(List::new(items), list_area);
        }
        SearchMode::Content | SearchMode::Find => {
            if qs.query.trim().is_empty() {
                frame.render_widget(
                    Paragraph::new(if qs.mode == SearchMode::Find { "Type to find matches in this file." } else { "Type to search changed files." })
                        .style(Style::default().fg(t.text_muted)),
                    list_area,
                );
                return;
            }
            if content_matches.is_empty() {
                frame.render_widget(
                    Paragraph::new(" No matching lines.")
                        .style(Style::default().fg(t.text_muted)),
                    list_area,
                );
                return;
            }

            let mut per_file_counts: HashMap<&str, usize> = HashMap::new();
            for m in &content_matches {
                *per_file_counts.entry(m.file.as_str()).or_insert(0) += 1;
            }

            let mut display_rows: Vec<ContentDisplayRow<'_>> =
                Vec::with_capacity(content_matches.len() + per_file_counts.len());
            let mut last_file: Option<&str> = None;
            let clamped = qs.selected.min(content_matches.len().saturating_sub(1));
            let mut selected_display_idx = 0usize;

            for (match_idx, item) in content_matches.iter().enumerate() {
                if last_file != Some(item.file.as_str()) {
                    let count = *per_file_counts.get(item.file.as_str()).unwrap_or(&0);
                    display_rows.push(ContentDisplayRow::FileHeader {
                        file: item.file.as_str(),
                        count,
                    });
                    last_file = Some(item.file.as_str());
                }
                if match_idx == clamped {
                    selected_display_idx = display_rows.len();
                }
                display_rows.push(ContentDisplayRow::Match { match_idx, item });
            }

            let mut scroll = compute_scroll(selected_display_idx, display_rows.len(), visible_height);
            if scroll > 0
                && scroll == selected_display_idx
                && matches!(display_rows.get(scroll - 1), Some(ContentDisplayRow::FileHeader { .. }))
            {
                scroll -= 1;
            }

            let mut items = Vec::new();
            for (vis_idx, drow) in display_rows
                .iter()
                .skip(scroll)
                .take(visible_height)
                .enumerate()
            {
                let row_y = list_area.y.saturating_add(vis_idx as u16);
                match drow {
                    ContentDisplayRow::FileHeader { file, count } => {
                        items.push(popup::section_header(&format!("{file} ({count})"), t));
                    }
                    ContentDisplayRow::Match { match_idx, item } => {
                        app.hit_map.borrow_mut().push(
                            Rect::new(list_area.x, row_y, list_area.width, 1),
                            ClickTarget::OverlayItem(*match_idx),
                        );
                        let is_sel = *match_idx == clamped;
                        let tag = if item.is_changed_line { "+" } else { " " };
                        let tag_style = if item.is_changed_line {
                            Style::default().fg(t.added_fg).add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(t.text_muted)
                        };
                        let prefix = format!("L{:>4}: ", item.line);
                        let mut spans = vec![
                            Span::raw("   "),
                            Span::styled(tag, tag_style),
                            Span::styled(prefix.clone(), Style::default().fg(t.text_muted)),
                        ];
                        let text = item.text.trim();
                        let needle = qs.query.trim();
                        let at = if qs.case_sensitive {
                            text.find(needle)
                        } else {
                            text.to_ascii_lowercase().find(&needle.to_ascii_lowercase())
                        };
                        let budget = max_w.saturating_sub(4 + prefix.width());
                        if let Some(i) = at {
                            let end = i + needle.len();
                            let highlight = Style::default().fg(t.accent).add_modifier(Modifier::UNDERLINED);
                            spans.extend(popup::snippet(&text[..i], &text[i..end], &text[end..], budget, highlight));
                        } else {
                            spans.push(Span::raw(truncate_ellipsis(text, budget)));
                        }
                        items.push(popup::item(Line::from(spans), t, is_sel));
                    }
                }
            }
            frame.render_widget(List::new(items), list_area);
        }
    }
}

fn draw_agent_picker_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    selected: usize,
    panes: &[AgentPane],
) {
    let t = &app.theme;
    let queued = app.queued_thread_count();
    let header_rows = usize::from(!panes.is_empty());
    let inner = Popup::new(area, 94).draw(
        frame,
        app,
        "Link Agent Pane",
        "↑↓ select   Enter link   Esc close",
        panes.len().max(1) + header_rows + usize::from(queued > 0),
    );

    let list_area = if queued > 0 && inner.height >= 3 {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(1)])
            .split(inner);
        app.hit_map
            .borrow_mut()
            .push(chunks[0], ClickTarget::AgentPickerFlushQueued);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!(" f  Send {} now ", plural(queued, "queued thread")),
                button_style(t, t.accent),
            ))),
            chunks[0],
        );
        chunks[1]
    } else {
        inner
    };

    if panes.is_empty() {
        frame.render_widget(
            Paragraph::new("No Rex agent panes detected.")
                .style(Style::default().fg(t.text_muted))
                .wrap(Wrap { trim: false }),
            list_area,
        );
        return;
    }

    let show_section = list_area.height >= 2;
    let visible_height = (list_area.height as usize).saturating_sub(usize::from(show_section));
    let clamped = selected.min(panes.len().saturating_sub(1));
    let scroll = compute_scroll(clamped, panes.len(), visible_height.max(1));

    let mut items = Vec::new();
    let mut y_offset = 0u16;
    if show_section {
        items.push(popup::section_header("Agents", t));
        y_offset = 1;
    }
    for (vis_idx, (idx, pane)) in panes
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_height)
        .enumerate()
    {
        let row_y = list_area.y.saturating_add(y_offset + vis_idx as u16);
        app.hit_map.borrow_mut().push(
            Rect::new(list_area.x, row_y, list_area.width, 1),
            ClickTarget::OverlayItem(idx),
        );

        let is_linked = app.state.rex.agent_block_id.as_deref() == Some(pane.block_id.as_str());
        let display = pane.display_name();
        let cwd_extra = if list_area.width >= 64 && pane.title.is_some() {
            pane.cwd
                .as_deref()
                .and_then(|c| Path::new(c).file_name())
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .map(|dir| format!(" ({dir})"))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let label = format!("{display}{cwd_extra}");
        let detail = format!("[{}] #{}", pane.status.label(), pane.short_id());
        items.push(popup::picker_row(
            if is_linked { "●" } else { "○" },
            &label,
            &detail,
            is_linked,
            list_area.width,
            t,
            idx == clamped,
        ));
    }

    frame.render_widget(List::new(items), list_area);
}

fn location_line(t: &Theme, loc: &LspLocation, width: u16) -> Line<'static> {
    let suffix = format!(":{}:{}", loc.line, loc.col);
    let budget = (width as usize).saturating_sub(suffix.width() + 2);
    let path = if loc.file.width() > budget {
        format!("…{}", popup::tail(&loc.file, budget.saturating_sub(1)))
    } else { loc.file.clone() };
    Line::from(vec![
        Span::styled("→ ", Style::default().fg(t.accent)),
        Span::raw(path),
        Span::styled(suffix, Style::default().fg(t.text_dim)),
    ])
}

fn draw_lsp_hover_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    info: &HoverInfo,
    selected_ref: usize,
    scroll: usize,
) {
    let t = &app.theme;
    let popup = Popup::new(area, 96);
    let capacity = popup.capacity();
    let docs_text = if info.signature_and_docs.trim().is_empty() {
        "(No hover documentation returned.)".to_string()
    } else {
        info.signature_and_docs.clone()
    };

    let width = capacity.width as usize;
    let docs = wrap_display_text(&docs_text, width, width);
    let refs = info.references.len();
    let available = capacity.height as usize;
    let docs_h = if refs == 0 { available } else { available - 1 - refs.min(available / 2) }.min(docs.len());
    let max = docs.len().saturating_sub(docs_h);
    let offset = scroll.min(max);
    let mut title = format!("LSP Hover · {}", info.server_name);
    if max > 0 {
        title = format!("LSP Hover · {}/{}", offset + 1, max + 1);
    }
    let hint = match (max > 0, refs > 0) {
        (true, true) => "PgUp/Dn docs  Enter ref  d def Esc",
        (true, false) => "PgUp/Dn docs   d definition   Esc",
        (false, true) => "j/k refs  Enter jump  d def  Esc",
        _ => "d definition   Esc close",
    };
    let inner = popup.draw(frame, app, &title, hint, docs_h + usize::from(refs > 0) + refs);
    let mut map = app.hit_map.borrow_mut();
    map.hover_page = docs_h;
    map.hover_max_scroll = max;
    drop(map);
    let chunks = Layout::vertical([
        Constraint::Length(docs_h as u16), Constraint::Length(u16::from(refs > 0)), Constraint::Min(0)
    ]).split(inner);
    let text = docs.into_iter().skip(offset).take(docs_h).map(Line::raw).collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(text), chunks[0]);
    if refs == 0 { return; }
    frame.render_widget(Block::default().borders(Borders::TOP)
        .border_style(Style::default().fg(t.border_inactive))
        .title(Line::styled(format!(" References ({refs}) "), Style::default().fg(t.accent))), chunks[1]);

    let ref_area = chunks[2];
    let visible_height = ref_area.height as usize;
    let clamped = selected_ref.min(info.references.len().saturating_sub(1));
    let scroll = compute_scroll(clamped, info.references.len(), visible_height);
    let mut items = Vec::new();
    for (vis_idx, (idx, loc)) in info
        .references
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_height)
        .enumerate()
    {
        let row_y = ref_area.y.saturating_add(vis_idx as u16);
        app.hit_map.borrow_mut().push(
            Rect::new(ref_area.x, row_y, ref_area.width, 1),
            ClickTarget::OverlayItem(idx),
        );
        let line = location_line(t, loc, ref_area.width);
        items.push(popup::item(line, t, idx == clamped));
    }
    frame.render_widget(List::new(items), ref_area);
}

fn draw_lsp_definitions_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    server_name: &str,
    symbol_hint: &str,
    locations: &[LspLocation],
    selected: usize,
) {
    let t = &app.theme;
    let sym_part = if symbol_hint.is_empty() {
        String::new()
    } else {
        format!(" `{symbol_hint}`")
    };
    let title = format!("Go to Definition{sym_part} · {server_name}");
    let inner = Popup::new(area, 92).draw(frame, app, &title, "j/k select   Enter jump   Esc", locations.len());
    if locations.is_empty() {
        frame.render_widget("No definitions found.", inner);
        return;
    }

    let visible_height = inner.height as usize;
    let clamped = selected.min(locations.len().saturating_sub(1));
    let scroll = compute_scroll(clamped, locations.len(), visible_height);
    let mut items = Vec::new();
    for (vis_idx, (idx, loc)) in locations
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
        let line = location_line(t, loc, inner.width);
        items.push(popup::item(line, t, idx == clamped));
    }
    frame.render_widget(List::new(items), inner);
}

pub(super) fn compute_scroll(selected: usize, total: usize, visible: usize) -> usize {
    if visible == 0 || total <= visible {
        return 0;
    }
    if selected < visible / 2 {
        return 0;
    }
    (selected - visible / 2).min(total.saturating_sub(visible))
}

/// `compute_scroll` for lists with one-line rows that remember where they were scrolled to,
/// keeping up to `scrolloff` context rows above and below `selected` (clamped to `visible / 2`).
pub(super) fn keep_visible(
    top: &Cell<usize>,
    selected: usize,
    total: usize,
    visible: usize,
    scrolloff: usize,
) -> usize {
    let start = if total <= visible {
        0
    } else {
        let off = scrolloff.min(visible / 2);
        let min_top = (selected + 1 + off).saturating_sub(visible);
        let max_top = selected.saturating_sub(off);
        let lo = min_top.min(max_top);
        let hi = min_top.max(max_top);
        top.get().clamp(lo, hi).min(total - visible)
    };
    top.set(start);
    start
}


#[cfg(test)]
mod reference;
#[cfg(test)]
mod tests {
    use crate::rex::AgentActivity;
    use super::*;
    use crate::highlight::TokenKind;
    use crate::lsp::LspLocation;
    use crate::model::{
        BriefAnnotation, BriefStep, DiffHunk, DiffLine, DiffScope, FileImportance, FileStatus,
        ReviewId, ReviewState, RexLink, SymbolNode, ThreadAnchor, ThreadId, ThreadReply, VcsKind,
    };
    use crate::store::Store;
    use crate::tui::{App, ClickTarget, DiffLayout, LaunchOptions};
    use crate::vcs::{self, RepoContext};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use sha2::{Digest, Sha256};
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
                        declaration_changed: false,
                        is_test: false,
                        body_range: None,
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
                        declaration_changed: false,
                        is_test: false,
                        body_range: None,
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
            name: None,
            branch: None,
            status: Default::default(),
            id: ReviewId::new("rev_test01"),
            vcs: VcsKind::Git,
            repo_root: tmp.path().to_string_lossy().into_owned(),
            scope: DiffScope::Uncommitted,
            base_ref: None,
            commit_ref: None,
            pr_scope: None,
            round: 1,
            snapshots: vec![],
            turn: None,
            rex: RexLink {
                agent_block_id: Some("blk-agent-3058c816".into()),
                ..Default::default()
            },
            threads: vec![ReviewThread {
                review_note: None,
                id: ThreadId::from_index(1),
                anchor: ThreadAnchor {
                    kind: crate::model::AnchorKind::Lines,
                    file: "src/auth.rs".into(),
                    symbol_path: Some("verify_token".into()),
                    start_line: 11,
                    end_line: 11,
                    hunk_hash: "hunk-verify".into(),
                    snippet: "constant_time_eq(tok.as_bytes(), b\"secret\")".into(),
                    context_before: Vec::new(),
                    context_after: Vec::new(),
                    file_sha: Some("sha-auth".into()),
                },
                intent: ThreadIntent::Fix,
                status: ThreadStatus::Addressed,
                body: "Reject empty token explicitly.".into(),
                suggestion: None,
                drift: None,
                auto_submit: false,
                visibility: crate::model::ThreadVisibility::Private,
                host_ref: None,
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
            agent_notes: Vec::new(),
            brief: Some(ReviewBrief {
                summary: "Switched token validation to constant-time compare.".into(),
                steps: vec![BriefStep {
                    group: None,
                    file: "src/auth.rs".into(),
                    symbol: Some("verify_token".into()),
                    note: "Core timing-safe comparison".into(),
                }],
                annotations: Vec::new(),
                risks: vec!["Empty tokens now return false earlier".into()],
                checks_run: vec!["cargo test".into()],
                updated_at: 1_700_000_000,
            }),
            commit_proposal: None,
            created_at: 1_700_000_000,
            updated_at: 1_700_000_010,
        };
        store.create(&state).unwrap();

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

    #[test]
    fn pull_request_lookup_survives_branch_failure_and_cancels_at_narrow_width() {
        let (_tmp, mut app) = sample_app(40);
        let (tx, rx) = std::sync::mpsc::channel();
        app.pr = crate::tui::pr::Panel::receiving(Default::default(), rx);
        app.overlay = Overlay::PullRequest;
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        app.handle_key(key(KeyCode::Char('/')));
        app.handle_paste("https://github.com/org/project/pull/12345\nq".into());
        tx.send(Err(anyhow::anyhow!("No current PR"))).unwrap();
        assert!(app.poll_pr());
        let page = render_to_string(&app, 40, 12);
        assert!(page.contains("No current PR") && page.contains("/pull/12345"), "{page}");
        app.handle_key(key(KeyCode::Backspace));
        assert!(!render_to_string(&app, 40, 12).contains("12345"));
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.overlay, Overlay::PullRequest);
        assert!(render_to_string(&app, 40, 12).contains("/ find PR"));
        app.handle_key(key(KeyCode::Char('/')));
        app.handle_paste("--help".into());
        app.handle_key(key(KeyCode::Enter));
        let invalid = render_to_string(&app, 40, 12);
        assert!(invalid.contains("Enter a PR number"), "{invalid}");
        app.handle_key(key(KeyCode::Esc));
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.overlay, Overlay::None);
    }

    #[test]
    fn pull_request_overlay_reflows_and_follows_comments_on_both_sides() {
        use crate::forge::{Check, Comment, Location, PullRequest};
        use crate::tui::pr::Panel;
        let (_tmp, mut app) = sample_app_with_source_file(110);
        let (tx, rx) = std::sync::mpsc::channel();
        app.pr = Panel::receiving(Default::default(), rx);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        app.handle_key(key(KeyCode::Char('P')));
        assert!(!app.poll_pr());
        assert!(render_to_string(&app, 110, 28).contains("Finding this branch"));
        let comment = |path: &str, old_side| Comment {
            author: "reviewer".into(),
            body: "Confirm this **logic**".into(),
            review_state: None,
            location: Some(Location {
                path: path.into(),
                line: Some(11),
                old_side,
                outdated: false,
            }),
            comment_id: None,
            thread_node_id: None,
            resolved: None,
        };
        tx.send(Ok(PullRequest {
            allow_local_jumps: true,
            number: 73,
            title: "Check authentication".into(),
            url: "https://git.example.org/team/repo/pull/73".into(),
            author: "author".into(),
            source: "feature".into(),
            target: "main".into(),
            head_sha: Some("sha73".into()),
            state: "OPEN".into(),
            body: "## Summary\nVerify a token".into(),
            checks: vec![Check {
                name: "tests".into(),
                status: "SUCCESS".into(),
                ..Default::default()
            }],
            discussion: vec![
                comment("../outside", false),
                comment("src/auth.rs", true),
                comment("src/auth.rs", false),
            ],
            warnings: vec![],
        }))
        .unwrap();
        assert!(app.poll_pr());
        let wide = render_to_string(&app, 110, 28);
        for expected in ["#73", "Summary", "SUCCESS  tests", "src/auth.rs:11  [old]"] {
            assert!(wide.contains(expected), "{wide}");
        }
        app.on_resize(40);
        app.handle_key(key(KeyCode::Char('n')));
        app.handle_key(key(KeyCode::Enter));
        assert!(render_to_string(&app, 40, 10).contains("Path outside"));
        app.handle_key(key(KeyCode::Char('n')));
        assert!(render_to_string(&app, 40, 10).contains("src/auth.rs:11"));
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.overlay, Overlay::None);
        assert_eq!(app.view_mode, ViewMode::FullFileDiff);
        assert!(matches!(
            app.diff_rows()[app.diff_cursor],
            DiffRow::Line {
                old_line: Some(11),
                kind: DiffLineKind::Delete,
                ..
            }
        ));
        app.overlay = Overlay::PullRequest;
        app.handle_key(key(KeyCode::Char('n')));
        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(
            app.diff_rows()[app.diff_cursor],
            DiffRow::Line {
                new_line: Some(11),
                kind: DiffLineKind::Add,
                ..
            }
        ));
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

    #[test]
    fn navigate_by_line_hunk_and_file_search() {
        let (_tmp, mut app) = sample_app(130);
        for ch in ":11".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.current_diff_cursor_line(), Some(11));
        app.handle_key(KeyEvent::new(KeyCode::Char('('), KeyModifiers::NONE));
        assert!(matches!(app.diff_rows()[app.diff_cursor], DiffRow::HunkHeader { .. }));
        app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
        assert!(render_to_string(&app, 100, 30).contains("Find in File"));
        for ch in "constant_time".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.current_diff_cursor_line(), Some(11));
    }

    #[test]
    fn edit_delete_and_recover_only_drafts() {
        let (_tmp, mut app) = sample_app(130);
        app.store = None;
        app.change_draft(0, true);
        assert_eq!(app.state.threads.len(), 1);
        let mut press = |key| app.handle_key(KeyEvent::new(key, KeyModifiers::NONE));
        press(KeyCode::Char('c'));
        press(KeyCode::Char('A'));
        press(KeyCode::Enter);
        let original = app.state.threads[1].clone();
        app.change_draft(1, false);
        app.handle_key(KeyEvent::new(KeyCode::Char('B'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.state.threads[1].body, "AB");
        assert_eq!(app.state.threads[1].id, original.id);
        app.change_draft(1, true);
        assert_eq!(app.state.threads.len(), 1);
        app.handle_key(KeyEvent::new(KeyCode::Char('U'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.state.threads[1].anchor, original.anchor);
        assert_eq!(app.state.threads[1].body, "AB");
    }

    #[test]
    fn file_and_hunk_comments_keep_distinct_targets() {
        let (_tmp, mut app) = sample_app(130);
        app.store = None;
        for c in ['g', 'f', 'a', '\n', ')', 'c', 'b', '\n'] {
            let code = if c == '\n' { KeyCode::Enter } else { KeyCode::Char(c) };
            app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        }
        let threads = &app.state.threads;
        assert_eq!(threads[1].anchor.location(), "src/auth.rs (whole file)");
        assert_eq!(threads[2].anchor.location(), "src/auth.rs:10-16 (hunk)");
        assert!(threads[2].anchor.snippet.contains("+    constant_time_eq"));
        for tr in &threads[1..] {
            assert_eq!(app.diff_rows().iter().filter(|row| matches!(row,
                DiffRow::ThreadHeader { thread_id } if thread_id == tr.id.as_str())).count(), 1);
        }
    }

    #[test]
    fn batch_selection_is_stable_and_limits_copy_note_and_pointer() {
        let (_tmp, mut app) = sample_app(80);
        app.store = None;
        let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
        app.state.threads[0].status = ThreadStatus::Draft;
        let mut second = app.state.threads[0].clone();
        second.id = ThreadId::from_index(2);
        second.body = "Excluded follow-up".into();
        second.status = ThreadStatus::Reopened;
        app.state.threads.push(second.clone());
        app.handle_key(key('p'));
        let screen = render_to_string(&app, 80, 24);
        assert!(screen.contains("2 of 2 selected"));
        let second_row = find_hit_rect(&app, |target| matches!(target,
            ClickTarget::PreviewItem(id) if id == &second.id));
        app.handle_mouse(click_left(second_row.x + 2, second_row.y));
        assert!(render_to_string(&app, 80, 24).contains("1 of 2 selected"));
        app.handle_key(key('D'));
        assert_eq!(app.state.threads[1], second);
        app.handle_key(key('k'));
        app.handle_key(key('l'));
        assert!(render_to_string(&app, 80, 24).contains("T1  src/auth.rs"));
        app.handle_key(key('e'));
        app.handle_paste("For selected only".into());
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        let mut third = second.clone();
        third.id = ThreadId::from_index(3);
        app.state.threads.insert(0, third);
        app.handle_key(key('p'));
        assert!(render_to_string(&app, 80, 24).contains("1 of 3 selected"));
        app.handle_key(key('y'));
        let copy = crate::rex::TEST_CLIPBOARD.take();
        assert!(copy.contains("For selected only") && copy.contains("verify_token"));
        assert!(!copy.contains("Excluded follow-up"));
        let pointer = crate::agent::build_dispatch_prompt(&app.state,
            &app.selected_drafts().collect::<Vec<_>>(),crate::agent::DispatchMode::Pointer);
        assert!(pointer.contains("--threads T1`") && !pointer.contains("T2"));
        assert_eq!(app.state.threads[2], second);
        app.handle_key(key(' '));
        for ch in ['y','s','S','Q'] { app.handle_key(key(ch)); }
        assert!(crate::rex::TEST_CLIPBOARD.take().is_empty());
        assert_eq!(app.pending_send_count(), 3);
        app.handle_key(key('A'));
        assert_eq!(app.selected_drafts().count(), 3);
        app.handle_key(key('D'));
        assert_eq!(app.pending_send_count(), 2);
        assert!(app.recoverable.is_some());
    }

    #[test]
    fn stale_batch_edits_cannot_overwrite_other_reviews() {
        let (_tmp, mut app) = sample_app(80);
        app.state.threads[0].status = ThreadStatus::Draft;
        let store = app.store.clone().unwrap();
        store.save(&app.state).unwrap();
        app.open_preview();
        let mut disk = app.state.clone();
        disk.threads[0].body = "updated in another pane".into();
        store.save(&disk).unwrap();
        app.handle_key(KeyEvent::new(KeyCode::Char('D'), KeyModifiers::NONE));
        assert!(app.recoverable.is_none());
        assert_eq!(store.load_by_id(disk.id.as_str()).unwrap().threads,disk.threads);
        app.reconcile_batch(&disk);
        assert_eq!(app.overlay,Overlay::None);
        assert_eq!(app.selected_drafts().count(),0);
    }

    #[test]
    fn test_visibility_is_repo_local_and_preserves_progress_and_direct_jumps() {
        let (_tmp, mut app) = sample_app(120);
        let mut test = app.diffs[0].clone();
        test.path = "tests/test_auth.py".into();
        test.importance = FileImportance::Tests;
        app.diffs.push(test);
        let idx = app.diffs.len()-1;
        let store = app.store.clone().unwrap();
        let original = store.load_by_id(app.state.id.as_str()).unwrap();
        let progress = app.review_progress();
        for ch in ['g','t'] { app.handle_key(KeyEvent::new(KeyCode::Char(ch),KeyModifiers::NONE)); }
        assert!(app.nav.hide_tests && !app.passes_filters(&app.diffs[idx]));
        assert_eq!(app.review_progress(),progress);
        assert!(store.tests_hidden(&app.state.repo_root));
        assert!(!store.tests_hidden("another-checkout"));
        assert_eq!(store.load_by_id(app.state.id.as_str()).unwrap(),original);
        let mut next = App::new(app.repo.clone(),store.clone(),app.state.clone(),app.diffs.clone(),None,120,&LaunchOptions::default());
        assert!(next.nav.hide_tests);
        let mut thread = app.state.threads[0].clone();
        thread.anchor.file = next.diffs[idx].path.clone();
        next.jump_to_thread(&thread);
        assert_eq!(next.active_file().unwrap().path,thread.anchor.file);
        next.select_file_by_idx(0);
        assert!(!next.passes_filters(&next.diffs[idx]));
        next.store = None;
        next.toggle_tests();
        assert!(store.tests_hidden(&next.state.repo_root));
        app.toggle_tests();
        assert!(!store.tests_hidden(&app.state.repo_root));
        app.diffs = vec![app.diffs[idx].clone()];
        app.toggle_tests();
        assert!(render_to_string(&app,60,14).contains("gt show tests"));
        app.toggle_tests();
        assert!(app.active_file().is_some());
    }

    #[test]
    fn adaptive_wrap_respects_manual_mode_and_bounds_measurement() {
        let (_tmp, mut app) = sample_app(150);
        app.view_mode = ViewMode::FullFileDiff;
        app.state.brief = None;
        app.state.threads.clear();
        app.diffs[0].hunks[0].lines[2].text = format!("{}END", "界".repeat(52));
        assert!(!app.wraps_code());
        app.on_resize(60);
        assert!(app.wraps_code());
        assert!(render_to_string(&app,60,24).contains("END"));
        let press = |ch| KeyEvent::new(KeyCode::Char(ch),KeyModifiers::NONE);
        app.handle_key(press('w'));
        app.on_resize(150);
        app.on_resize(60);
        assert!(!app.wraps_code());
        app.handle_key(press('g'));
        app.handle_key(press('~'));
        assert!(app.wraps_code());
        app.on_resize(140);
        app.diff_layout = DiffLayout::Split;
        assert_eq!(app.effective_diff_layout(140),DiffLayout::Split);
        app.resize_rail(60);
        assert_eq!(app.effective_diff_layout(140),DiffLayout::Unified);
        app.toggle_rail();
        assert_eq!(app.effective_diff_layout(140),DiffLayout::Split);
        let calls = std::cell::Cell::new(0);
        let heights = viewport_heights(&[(); 100_000],50_000,24,|_, ()| {
            calls.set(calls.get()+1);
            2
        });
        assert_eq!(calls.get(),49);
        assert_eq!(heights[50_000],2);
    }

    #[test]
    fn preview_note_survives_queue_and_copy() {
        let (_tmp, mut app) = sample_app(130);
        app.store = None;
        app.state.threads[0].status = ThreadStatus::Draft;
        for ch in "peRun tests".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let output = render_to_string(&app, 70, 20);
        assert!(output.contains("Run tests"));
        assert!(output.contains("Reject empty token"));
        app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert!(crate::rex::TEST_CLIPBOARD.take().contains("Review note (T1): Run tests"));
        assert_eq!(app.state.threads[0].status, ThreadStatus::Draft);
        crate::store::mark_threads_queued(&mut app.state, &[ThreadId::from_index(1)], true);
        let state: ReviewState = serde_json::from_str(&serde_json::to_string(&app.state).unwrap()).unwrap();
        let refs = [&state.threads[0]];
        for mode in [crate::agent::DispatchMode::Inline, crate::agent::DispatchMode::Pointer] {
            let prompt = crate::agent::build_dispatch_prompt(&state, &refs, mode);
            assert!(prompt.contains("Review note (T1): Run tests"));
        }
    }

    #[test]
    fn pasted_review_text_never_triggers_shortcuts() {
        let (_tmp, mut app) = sample_app(100);
        app.state.threads[0].status = ThreadStatus::Draft;
        app.handle_paste("yS".into());
        app.open_preview();
        app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        app.handle_paste("check\r\nySend".into());
        assert!(matches!(app.overlay, Overlay::Preview { edit: Some(ref body), .. } if body == "check\nySend"));
        render_to_string(&app, 100, 28);
        app.handle_mouse(click_left(1, 0));
        assert_eq!(app.state.threads[0].status, ThreadStatus::Draft);
        assert!(crate::rex::TEST_CLIPBOARD.take().is_empty());
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        app.handle_paste("test\rS".into());
        render_to_string(&app, 100, 28);
        app.handle_mouse(click_left(1, 0));
        app.handle_key(KeyEvent::new(KeyCode::Char('U'), KeyModifiers::NONE));
        assert_eq!(app.composer.unwrap().body, "test\nS");
    }

    #[test]
    fn overall_note_follows_new_and_recovered_drafts() {
        let (_tmp, mut app) = sample_app(100);
        app.store = None;
        app.state.threads[0].status = ThreadStatus::Draft;
        app.state.threads[0].review_note = Some("Batch note".into());
        app.change_draft(0, true);
        for ch in ['U', '\n', 'g', 'f', 'x', '\n', 'p'] {
            let key = if ch == '\n' { KeyCode::Enter } else { KeyCode::Char(ch) };
            app.handle_key(KeyEvent::new(key, KeyModifiers::NONE));
            if ch == 'f' {
                let screen = render_to_string(&app, 100, 30);
                assert!(screen.contains("whole file") && !screen.contains("line 0"), "{screen}");
            }
        }
        assert_eq!(app.state.threads.len(), 2);
        assert!(app.state.threads.iter().all(|t| t.review_note.as_deref() == Some("Batch note")));
        let screen = render_to_string(&app, 70, 24);
        assert_eq!(screen.matches("Batch note").count(), 1);
        assert!(!screen.contains("S Send"));
    }

    #[test]
    fn compact_preview_buttons_edit_and_save_without_dispatch() {
        let (_tmp, mut app) = sample_app(40);
        app.state.threads[0].status = ThreadStatus::Draft;
        app.store.as_ref().unwrap().save(&app.state).unwrap();
        app.open_preview();
        render_to_string(&app, 40, 10);
        let edit = find_hit_rect(&app, |t| matches!(t, ClickTarget::PreviewAction(KeyCode::Char('e'))));
        app.handle_mouse(click_left(edit.x, edit.y));
        app.handle_paste("Ship together".into());
        render_to_string(&app, 40, 10);
        let save = find_hit_rect(&app, |t| matches!(t, ClickTarget::PreviewAction(KeyCode::Enter)));
        app.handle_mouse(click_left(save.x, save.y));
        assert_eq!(app.state.pending_note().as_deref(), Some("Ship together"));
        assert_eq!(app.pending_send_count(), 1);
    }

    #[test]
    fn pull_request_keeps_selected_comment_across_reflow_and_jumps_to_source() {
        use crate::forge::{Comment, Location, PullRequest};
        let (_tmp, mut app) = sample_app(130);
        let (tx, rx) = std::sync::mpsc::channel();
        app.overlay = Overlay::PullRequest;
        app.pr = crate::tui::pr::Panel::receiving(Default::default(), rx);
        tx.send(Ok(PullRequest {
            allow_local_jumps: true,
            number: 12,
            title: "Verify token".into(),
            url: "https://git.example.org/org/project/pull/12".into(),
            author: "dev".into(),
            state: "OPEN".into(),
            source: "topic".into(),
            target: "main".into(),
            head_sha: Some("sha12".into()),
            body: "Review this change carefully. ".repeat(16),
            checks: vec![],
            discussion: vec![Comment {
                author: "reviewer".into(),
                body: "Check this line".into(),
                review_state: None,
                location: Some(Location {
                    path: "src/auth.rs".into(),
                    line: Some(11),
                    old_side: false,
                    outdated: false,
                }),
                comment_id: None,
                thread_node_id: None,
                resolved: None,
            }],
            warnings: vec![],
        })).unwrap();
        assert!(app.poll_pr());
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        app.on_resize(40);
        let output = render_to_string(&app, 40, 10);
        assert!(output.contains("src/auth.rs:11"), "{output}");
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.overlay, Overlay::None);
        assert_eq!(app.current_diff_cursor_line(), Some(11));
    }

    #[test]
    fn backspace_collapses_code_but_edits_an_open_comment() {
        let (_tmp, mut app) = sample_app(120);
        app.focus = Focus::Main;
        let press = |key| KeyEvent::new(key, KeyModifiers::NONE);
        app.handle_key(press(KeyCode::Enter));
        app.handle_key(press(KeyCode::Down));
        assert!(app.is_active_symbol_expanded());
        app.handle_key(press(KeyCode::Char('c')));
        assert!(render_to_string(&app, 120, 24).contains("Write a comment…"));
        app.handle_key(press(KeyCode::Char('x')));
        app.handle_key(press(KeyCode::Backspace));
        assert!(app.composer.as_ref().unwrap().body.is_empty());
        assert!(app.is_active_symbol_expanded());
        app.handle_key(press(KeyCode::Esc));
        app.handle_key(press(KeyCode::Backspace));
        assert!(!app.is_active_symbol_expanded());
        assert_eq!(app.symbol_row_cursor, 0);
    }

    #[test]
    fn inline_draft_follows_code_across_layouts_and_saves_by_click() {
        let (_tmp, mut app) = sample_app(120);
        app.focus = Focus::Main;
        app.view_mode = ViewMode::FullFileDiff;
        app.diff_layout = DiffLayout::Split;
        app.state.brief = None;
        app.position_diff_cursor_at_line(12);
        let press = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
        app.handle_key(press('c'));
        app.handle_key(press('a'));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
        app.handle_key(press('b'));
        for width in [120, 42, 120] {
            app.on_resize(width);
            let screen = render_to_string(&app, width, 14);
            let rows: Vec<_> = screen.lines().collect();
            let i = rows.iter().position(|row| row.contains("line 12")).unwrap_or_else(|| panic!("{screen}"));
            assert!(rows[i - 1].contains('}'), "{screen}");
            let text = |row: &str| row.rsplit('▎').next().unwrap().trim().to_owned();
            assert_eq!((text(rows[i + 1]), text(rows[i + 2])), ("a".into(), "b".into()), "{screen}");
        }
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        app.position_diff_cursor_at_line(10);
        app.handle_key(press('U'));
        assert_eq!(app.current_diff_cursor_line(), Some(12));
        assert!(render_to_string(&app, 120, 14).contains("▎    b"));
        let save = find_hit_rect(&app, |t| matches!(t, ClickTarget::ComposerAddDraft));
        app.handle_mouse(click_left(save.x + 1, save.y));
        assert!(app.composer.is_none());
        let draft = app.state.threads.last().unwrap();
        assert_eq!(draft.body, "a\nb");
        assert_eq!(draft.anchor.start_line, 12);
    }

    #[test]
    fn composer_reserves_four_input_rows_and_positions_the_terminal_cursor() {
        let (_tmp, mut app) = sample_app(88);
        app.focus = Focus::Main;
        app.view_mode = ViewMode::FullFileDiff;
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        let mut terminal = Terminal::new(TestBackend::new(88, 25)).unwrap();
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let area = app.hit_map.borrow().overlay_modal_area.unwrap();
        assert_eq!(area.height, 6);
        let x = area.x + 14;
        let y = area.y + 1;
        terminal.backend_mut().assert_cursor_position((x, y));
        let width = app.hit_map.borrow().composer_width;
        for (text, col, row) in [
            ("界 ".to_owned(), 3, 0),
            ("first\n界".to_owned(), 2, 1),
            ("x".repeat(width), 0, 1),
        ] {
            app.composer.as_mut().unwrap().body = text.into();
            terminal.draw(|frame| draw(frame, &app)).unwrap();
            terminal.backend_mut().assert_cursor_position((x + col, y + row));
            assert_eq!(app.hit_map.borrow().overlay_modal_area, Some(area));
        }
    }

    #[test]
    fn fold_hunks_and_files_in_both_layouts_without_changing_review_progress() {
        for layout in [DiffLayout::Unified, DiffLayout::Split] {
            let (_tmp, mut app) = sample_app(130);
            app.state.brief = None;
            app.focus = Focus::Main;
            app.view_mode = ViewMode::FullFileDiff;
            app.diff_layout = layout;
            app.diffs[0].hunks.push(DiffHunk {
                header: "@@ -30 +30 @@".into(),
                hash: "another".into(),
                old_start: 30,
                new_start: 30,
                old_count: 1,
                new_count: 1,
                lines: vec![DiffLine {
                    kind: DiffLineKind::Context,
                    text: "second change".into(),
                    old_line: Some(30),
                    new_line: Some(30),
                }],
            });
            let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
            app.position_diff_cursor_at_line(11);
            app.handle_key(key(KeyCode::Backspace));
            assert!(app.hunk_folded(0) && !app.hunk_folded(1));
            let screen = render_to_string(&app, 130, 30);
            assert!(screen.contains("▸ fn verify_token") && screen.contains("line 30"), "{screen}");
            assert!(!screen.contains("constant_time_eq") && screen.contains("second change"));
            assert!(screen.contains("T1"));
            app.handle_key(key(KeyCode::Char('c')));
            let ComposerMode::NewThread { anchor, .. } = &app.composer.as_ref().unwrap().mode else { panic!() };
            assert_eq!(anchor.kind, crate::model::AnchorKind::Hunk);
            assert!(anchor.snippet.contains("constant_time_eq"));
            app.handle_key(key(KeyCode::Esc));
            app.handle_key(key(KeyCode::Right));
            assert!(!app.hunk_folded(0));
            app.handle_key(key(KeyCode::Char(')')));
            app.handle_key(key(KeyCode::Enter));
            assert!(!app.hunk_folded(0) && app.hunk_folded(1));
            app.handle_key(key(KeyCode::Char('|')));
            assert_eq!(app.header_at_cursor(), Some(1));
            app.handle_key(key(KeyCode::Char('|')));
            app.handle_key(key(KeyCode::Char('Z')));
            let screen = render_to_string(&app, 130, 30);
            assert!(!screen.contains("second change") && !screen.contains("constant_time_eq"));
            assert_eq!(app.hunk_headers()[1].0, app.diff_cursor);
            let header = find_hit_rect(&app, |t| matches!(t, ClickTarget::ToggleHunkFold { .. }));
            app.handle_mouse(click_left(header.x, header.y));
            assert_eq!(app.file_folded(), Some(false));
            render_to_string(&app, 130, 30);
            let title = find_hit_rect(&app, |t| matches!(t, ClickTarget::ToggleFileFold));
            app.handle_mouse(click_left(title.x + 1, title.y));
            assert_eq!(app.file_folded(), Some(true));
            app.open_in_full_file_at(30);
            assert_eq!(app.current_diff_cursor_line(), Some(30));
            assert!(app.hunk_folded(0) && !app.hunk_folded(1));
            app.jump_to_thread(&app.state.threads[0].clone());
            assert!(!app.hunk_folded(0));
            assert!(app.state.reviewed_hashes.is_empty());
        }
    }

    #[test]
    fn file_fold_toggles_visible_symbols_and_keeps_active_symbol() {
        let (_tmp, mut app) = sample_app(120);
        app.show_unchanged_symbols = true;
        app.symbol_index = 1;
        app.sync_symbol_row_cursor_to_symbol();
        let toggle = KeyEvent::new(KeyCode::Char('Z'), KeyModifiers::SHIFT);
        app.handle_key(toggle);
        assert!(app.is_symbol_expanded("src/auth.rs", "verify_token"));
        assert!(app.is_symbol_expanded("src/auth.rs", "helper"));
        app.handle_key(toggle);
        assert_eq!(app.file_folded(), Some(true));
        assert_eq!(app.symbol_row_cursor, 1);
        assert_eq!(app.symbol_index, 1);
    }

    #[test]
    fn unchanged_context_does_not_fold_the_preceding_hunk() {
        for layout in [DiffLayout::Unified, DiffLayout::Split] {
            let (_tmp, mut app) = sample_app_with_source_file(130);
            app.diff_layout = layout;
            app.open_in_full_file_at(21);
            app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
            assert!(!app.hunk_folded(0));
            assert_eq!(app.current_diff_cursor_line(), Some(21));
        }
    }

    #[test]
    fn history_restores_expanded_symbol_and_diff_layout_both_ways() {
        let (_tmp, mut app) = sample_app(130);
        app.focus = Focus::Main;
        app.toggle_symbol_expanded(0);
        app.set_symbol_row_cursor(1);
        app.code_offset = 4;
        app.push_jump_origin();
        app.open_in_full_file_at(12);
        app.diff_layout = DiffLayout::Split;
        app.jump_back();
        assert_eq!(app.view_mode, ViewMode::SymbolTree);
        assert_eq!(app.symbol_row_cursor, 1);
        assert_eq!(app.code_offset, 4);
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));
        assert_eq!(app.view_mode, ViewMode::FullFileDiff);
        assert_eq!(app.diff_layout, DiffLayout::Split);
        assert_eq!(app.current_diff_cursor_line(), Some(12));
    }

    #[test]
    fn agent_notes_follow_the_added_line_and_only_create_questions_on_request() {
        for (width, layout) in [(60, DiffLayout::Unified), (80, DiffLayout::Unified), (130, DiffLayout::Split)] {
            let (_tmp, mut app) = sample_app(width);
            app.store = None;
            app.diff_layout = layout;
            let anchor = app.state.threads[0].anchor.clone();
            app.state.agent_notes.push(crate::model::AgentNote {
                id: "N1".into(), anchor: anchor.clone(), kind: crate::model::NoteKind::Risk,
                evidence: None, body: "Check the boundary".into(), dismissed: false,
            });
            app.state.threads.clear();
            let press = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
            assert!(!render_to_string(&app, width, 24).contains("Check the boundary"));
            app.handle_key(press('g'));
            app.handle_key(press('n'));
            let screen = render_to_string(&app, width, 24);
            let lines: Vec<_> = screen.lines().collect();
            let idx = lines.iter().position(|line|line.contains("▎ 🤖 Agent")).unwrap_or_else(||panic!("{screen}"));
            assert!(lines[..idx].iter().rev().take(2).any(|l| l.contains("constant_time_eq")), "{screen}");
            let inset = lines[idx].find("▎ 🤖 Agent").unwrap();
            assert!(lines[idx].trim_end().ends_with("risk"), "{screen}");
            assert!(lines[idx+1][inset..].starts_with("▎    Check the boundary"), "{screen}");
            let note = find_hit_rect(&app, |t| matches!(t, ClickTarget::AgentNote(_)));
            assert_eq!(usize::from(note.y), idx);
            assert!(note.height >= 2);
            if width == 60 {
                app.on_resize(40);
                let compact = render_to_string(&app, 40, 10);
                assert!(compact.contains("Check the boundary"), "{compact}");
                app.on_resize(width);
                render_to_string(&app, width, 24);
            }
            assert!(app.state.threads.is_empty() && app.state.reviewed_hashes.is_empty());
            app.handle_key(press('g'));
            app.handle_key(press('q'));
            let comp = app.composer.as_ref().unwrap();
            assert_eq!(comp.intent(), Some(ThreadIntent::Question));
            assert!(comp.body.contains("Check the boundary"));
            app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            app.diffs[0].hunks[0].hash = "changed".into();
            assert!(render_to_string(&app, width, 24).contains("outdated"));
            app.handle_key(press('g'));
            app.handle_key(press('n'));
            let outdated = render_to_string(&app, width, 24);
            assert!(!outdated.contains("gq ask"));
            app.handle_key(press('g'));
            app.handle_key(press('x'));
            assert!(app.state.agent_notes[0].dismissed);
            assert!(app.state.threads.is_empty());
        }
    }

    #[test]
    fn path_filter_is_reversible_and_review_navigation_preserves_totals() {
        let (_tmp, mut app) = sample_app(120);
        app.store = None;
        app.focus = Focus::Main;
        app.diffs[0].symbols[1].change = SymbolChange::Changed;
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let command = |app: &mut App, ch| {
            app.handle_key(key(KeyCode::Char('g')));
            app.handle_key(key(KeyCode::Char(ch)));
        };
        command(&mut app, '/');
        app.handle_paste("src/ !auth".into());
        assert!(render_to_string(&app, 60, 24).contains("Paths 0"));
        app.handle_key(key(KeyCode::Esc));
        assert!(!app.nav.filtered());
        command(&mut app, '/');
        app.handle_paste("auth".into());
        app.handle_key(key(KeyCode::Enter));
        assert!(render_to_string(&app, 120, 24).contains("Files · auth"));
        command(&mut app, ']');
        assert_eq!(app.symbol_index, 1);
        command(&mut app, 'A');
        app.handle_key(key(KeyCode::Char(' ')));
        assert_eq!(app.symbol_index, 0);
        assert_eq!(app.review_progress(), (1, 2, 50));
        command(&mut app, 'U');
        app.handle_key(key(KeyCode::Char(' ')));
        assert_eq!(app.review_progress(), (2, 2, 100));
        assert!(app.rail_entries().iter().any(|e| matches!(e, RailEntry::File{..})));
        app.state.threads.clear();
        assert!(app.rail_entries().is_empty());
        assert_eq!(app.review_progress(), (2, 2, 100));
    }

    #[test]
    fn repeated_context_expansion_stays_on_the_remaining_gap() {
        for layout in [DiffLayout::Unified, DiffLayout::Split] {
            let (_tmp, mut app) = sample_app_with_source_file(130);
            app.view_mode = ViewMode::FullFileDiff;
            app.diff_layout = layout;
            app.focus = Focus::Main;
            app.file_lines_cache.get_mut("src/auth.rs").unwrap().extend(vec!["line".into(); 24]);
            app.diff_cursor = app.active_diff_row_count() - 1;
            for count in [23, 13] {
                app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
                assert_eq!(app.diff_cursor + 1, app.active_diff_row_count());
                assert!(matches!(app.diff_rows().last(), Some(DiffRow::ContextGap { line_count, .. }) if *line_count == count));
            }
            app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            assert!(matches!(app.diff_rows().last(), Some(DiffRow::Line { new_line: Some(49), .. })));
        }
    }

    #[test]
    fn guided_steps_reach_groups_past_nine_and_keep_independent_navigation() {
        let (_tmp, mut app) = sample_app(80);
        app.brief_expanded = true;
        let brief = app.state.brief.as_mut().unwrap();
        let mut step = brief.steps[0].clone();
        step.group = Some("Authentication".into());
        brief.steps = vec![step.clone(); 10];
        step.group = Some("Supporting tests".into());
        step.symbol = Some("helper".into());
        brief.steps.push(step);
        render_to_string(&app, 80, 24);
        let press = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
        app.handle_key(press('g'));
        app.handle_key(press('W'));
        assert_eq!(app.guidance.step, Some(10));
        assert_eq!(app.active_symbol().unwrap().id, "helper");
        assert!(app.is_active_symbol_expanded());
        assert!(render_to_string(&app, 80, 24).contains("Supporting tests"));
        app.handle_key(press('g'));
        app.handle_key(press('w'));
        assert_eq!(app.guidance.step, Some(0));
        assert_eq!(app.active_symbol().unwrap().id, "verify_token");
    }

    fn buffer_to_string(buf: &ratatui::buffer::Buffer) -> String {
        let mut out = String::new();
        for y in 0..buf.area.height {
            let mut x = 0;
            while x < buf.area.width {
                let symbol = buf[(x, y)].symbol();
                out.push_str(symbol);
                x = x.saturating_add(symbol.width().max(1) as u16);
            }
            out.push('\n');
        }
        out
    }

    fn render_to_string(app: &App, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        buffer_to_string(terminal.backend().buffer())
    }

    fn git_cmd(dir: &std::path::Path) -> Command {
        let mut cmd = Command::new("git");
        cmd.current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "commit.gpgsign=false"]);
        cmd
    }

    fn click_left(col: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn release_left(col: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn drag_left(col: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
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
    fn all_files_rail_folds_and_opens_unchanged_files_without_losing_focus_on_changes() {
        let (tmp, mut app) = sample_app(120);
        fs::create_dir_all(tmp.path().join("docs")).unwrap();
        fs::write(tmp.path().join("docs/demo.md"), "# Hello from the worktree").unwrap();
        assert!(git_cmd(tmp.path()).args(["init", "-q"]).status().unwrap().success());
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        app.handle_key(key(KeyCode::Char('4')));
        assert!(render_to_string(&app, 120, 25).contains("demo.md"));
        app.handle_key(key(KeyCode::Enter));
        assert!(!render_to_string(&app, 120, 25).contains("demo.md"));
        app.handle_key(key(KeyCode::Enter));
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Enter));
        let screen = render_to_string(&app, 120, 25);
        assert!(screen.contains("All Files") && screen.contains("Hello from the worktree"), "{screen}");
        assert_eq!(app.focus, Focus::Main);
        app.handle_key(key(KeyCode::Char('4')));
        assert!(!render_to_string(&app, 120, 25).contains("All Files"));
    }

    #[test]
    fn worktree_search_opens_unchanged_text_and_excludes_ignored_and_binary() {
        let (tmp, mut app) = sample_app(72);
        assert!(git_cmd(tmp.path()).args(["init", "-q"]).status().unwrap().success());
        fs::write(tmp.path().join(".gitignore"), "ignored.txt").unwrap();
        fs::write(tmp.path().join("ignored.txt"), "needle").unwrap();
        fs::write(tmp.path().join("binary"), "needle\0").unwrap();
        fs::write(tmp.path().join("example.txt"), "header\nlong_leading_text_before_the_NEEDLE here").unwrap();
        app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        for c in "needle".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !app.poll_repo_search() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let screen = render_to_string(&app, 72, 20);
        assert!(screen.contains("example.txt:2") && !screen.contains("ignored.txt") && !screen.contains("binary"), "{screen}");
        app.on_resize(40);
        let compact = render_to_string(&app, 40, 10);
        let hit = find_hit_rect(&app, |t| matches!(t, ClickTarget::OverlayItem(0)));
        assert!(compact.lines().nth(hit.y as usize).unwrap().contains("NEEDLE"), "{compact}");
        app.handle_mouse(click_left(hit.x, hit.y));
        let file = app.active_file().unwrap();
        assert_eq!(file.path, "example.txt");
        assert_eq!(app.current_cursor_line_and_text(file).unwrap().0, 2);
    }

    #[test]
    fn preview_comments_follow_wrapped_source_across_resize() {
        let (tmp, mut app) = sample_app(60);
        let paragraph = "This is **a long paragraph**. ".repeat(8);
        fs::write(tmp.path().join("example.md"), format!("# Title\n{paragraph}\nLast line")).unwrap();
        app.open_repo_file("example.md", Some(1));
        let press = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        app.handle_key(press('m'));
        let preview = render_to_string(&app, 60, 24);
        assert!(preview.contains("Markdown") && !preview.contains("**a long"), "{preview}");
        app.handle_key(press('j'));
        app.handle_key(press('j'));
        assert!(render_to_string(&app, 60, 24).contains("example.md:2"));
        app.on_resize(120);
        assert!(render_to_string(&app, 120, 24).contains("example.md:2"));
        app.handle_key(press('c'));
        let ComposerMode::NewThread { anchor, .. } = &app.composer.as_ref().unwrap().mode else {panic!()};
        assert_eq!(anchor.start_line, 2);
        assert_eq!(anchor.snippet, paragraph);
        assert!(render_to_string(&app, 120, 24).contains("Write a comment…"));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        app.handle_key(press('m'));
        assert_eq!(app.current_diff_cursor_line(), Some(2));
    }

    #[test]
    fn picker_sizes_follow_results_and_keep_filter_and_click_targets_stable() {
        for (w, h) in [(40, 10), (80, 24), (160, 48)] {
            let (_tmp, mut app) = sample_app(w);
            let branches = (0..40).map(|i| BranchInfo {
                name: format!("release-{i:02}"),
                subject: "current work".into(),
                is_remote: false,
                is_current: i == 0,
            }).collect();
            app.overlay = Overlay::BranchPicker { selected: 39, filter: TextInput::default(), branches };
            let screen = render_to_string(&app, w, h);
            let full = app.hit_map.borrow().overlay_modal_area.unwrap();
            let hit = find_hit_rect(&app, |t| matches!(t, ClickTarget::OverlayItem(39)));
            assert!(screen.lines().nth(hit.y as usize).unwrap().contains("release-39"));
            for ch in "39".chars() {
                app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            }
            let screen = render_to_string(&app, w, h);
            let one = app.hit_map.borrow().overlay_modal_area.unwrap();
            assert_eq!(one.y, full.y);
            assert!(one.height < full.height && one.height <= 7 && one.width <= 84);
            let first = find_hit_rect(&app, |t| matches!(t, ClickTarget::OverlayItem(0)));
            assert!(screen.lines().nth(first.y as usize).unwrap().contains("release-39"));
            app.handle_mouse(click_left(0, 0));
            assert_eq!(app.overlay, Overlay::None);

            app.overlay = Overlay::CommitPicker {
                selected: 0, endpoint: None, filter: ("界".repeat(120) + "tail").into(), commits: Vec::new()
            };
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal.draw(|f| draw(f, &app)).unwrap();
            let screen = buffer_to_string(terminal.backend().buffer());
            assert!(
                screen.contains("tail") && !screen.contains('▏') && screen.contains("No matching commits."),
                "{screen}"
            );
            let modal = app.hit_map.borrow().overlay_modal_area.unwrap();
            let pos = terminal.get_cursor_position().unwrap();
            assert!(crate::tui::rect_contains(modal, pos.x, pos.y));
        }
    }

    #[test]
    fn hover_docs_page_without_moving_references_and_keep_location_suffixes() {
        let (_tmp, mut app) = sample_app(40);
        let location = LspLocation { file: "very/long/path/".repeat(6) + "lib.rs", line: 192, col: 7 };
        app.overlay = Overlay::LspHover {
            info: HoverInfo {
                server_name: "local".into(),
                signature_and_docs: "first line\n".repeat(8) + "last line",
                references: vec![location.clone()],
            },
            selected_ref: 0, scroll: 0,
        };
        let first = render_to_string(&app, 40, 10);
        assert!(first.contains("first line") && first.contains("lib.rs:192:7"), "{first}");
        let hit = find_hit_rect(&app, |t| matches!(t, ClickTarget::OverlayItem(0)));
        for _ in 0..3 {
            app.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
        }
        let end = render_to_string(&app, 40, 10);
        assert!(end.contains("last line") && !first.contains("last line"), "{end}");
        assert_eq!(hit, find_hit_rect(&app, |t| matches!(t, ClickTarget::OverlayItem(0))));
        app.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        assert!(!render_to_string(&app, 40, 10).contains("last line"));

        app.overlay = Overlay::LspDefinitions {
            server_name: "local".into(), symbol_hint: "verify".into(), locations: vec![location], selected: 0,
        };
        assert!(render_to_string(&app, 40, 10).contains("lib.rs:192:7"));
        assert!(app.hit_map.borrow().overlay_modal_area.unwrap().height <= 5);
    }

    #[test]
    fn compact_popups_keep_controls_and_content_reachable() {
        let (_tmp, mut app) = sample_app(40);
        app.overlay = Overlay::AgentPicker { selected: 0, panes: vec![] };
        let empty = render_to_string(&app, 40, 10);
        assert!(empty.contains("No Rex agent panes detected.") && empty.contains("Esc close"), "{empty}");
        app.overlay = Overlay::Help { all: true, scroll: usize::MAX, filter: None };
        let help = render_to_string(&app, 40, 10);
        assert!(help.contains("Option+drag"), "{help}");
        app.overlay = Overlay::QuickSearch(QuickSearchState {
            query: "secret".into(), selected: 0, mode: SearchMode::Content,
            changed_only: false, case_sensitive: false,
        });
        let screen = render_to_string(&app, 40, 10);
        let changed = find_hit_rect(&app, |t| matches!(t, ClickTarget::QuickSearchToggleChangedOnly));
        let result = find_hit_rect(&app, |t| matches!(t, ClickTarget::OverlayItem(0)));
        assert!(screen.lines().nth(result.y as usize).unwrap().contains("secret"), "{screen}");
        app.handle_mouse(click_left(changed.x, changed.y));
        assert!(matches!(app.overlay, Overlay::QuickSearch(QuickSearchState {changed_only: true, ..})));
    }

    #[test]
    fn threads_drawer_fits_short_lists_and_keeps_mouse_targets_on_rows() {
        let (_tmp, mut app) = sample_app(150);
        let mut second = app.state.threads[0].clone();
        second.id = ThreadId::from_index(2);
        second.body = "Why skip whitespace?".into();
        second.intent = ThreadIntent::Question;
        second.status = ThreadStatus::Resolved;
        app.state.threads.push(second);
        app.overlay = Overlay::Threads { selected: 0, scroll: 0 };
        let screen = render_to_string(&app, 150, 45);
        let modal = app.hit_map.borrow().overlay_modal_area.unwrap();
        assert!(modal.height <= 13 && modal.width <= 96, "{screen}");
        assert!(screen.contains("T1  ") && screen.contains("a resolve"));
        let row = find_hit_rect(&app, |t| matches!(t, ClickTarget::OverlayItem(1)));
        app.handle_mouse(MouseEvent { kind: MouseEventKind::ScrollDown, ..click_left(row.x, row.y) });
        let next = render_to_string(&app, 150, 45);
        assert!(next.contains("T2  question") && next.contains("R reopen"), "{next}");
        assert!(!next.contains("a resolve"));
        app.handle_mouse(click_left(row.x, row.y));
        assert_eq!(app.overlay, Overlay::None);
        assert_eq!(app.diff_rows()[app.diff_cursor].thread_id(), Some("T2"));

        app.state.threads.clear();
        app.overlay = Overlay::Threads { selected: 0, scroll: 0 };
        assert!(render_to_string(&app, 40, 10).contains("No threads yet"));
        assert!(app.hit_map.borrow().overlay_modal_area.unwrap().height <= 5);
    }

    #[test]
    fn threads_drawer_pages_full_conversations_independently_of_selection() {
        for (width, height) in [(40, 10), (80, 24), (144, 42)] {
            let (_tmp, mut app) = sample_app(width);
            let mut thread = app.state.threads[0].clone();
            thread.body = "First message".into();
            thread.suggestion = Some("new_value()".into());
            thread.replies[0].body = "長い返信と確認事項\n".repeat(60) + "last-marker";
            app.state.threads = (1..=25).map(|i| {
                let mut item = thread.clone();
                item.id = ThreadId::from_index(i);
                item
            }).collect();
            app.overlay = Overlay::Threads { selected: 0, scroll: 0 };
            let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
            let first = render_to_string(&app, width, height);
            assert!(first.contains("First message") && first.contains("PgUp/Dn"), "{first}");
            assert!(!first.contains("last-marker"));
            app.handle_key(key(KeyCode::PageDown));
            let middle = render_to_string(&app, width, height);
            assert!(middle.replace(' ', "").contains("長い返信"), "{middle}");
            app.handle_key(key(KeyCode::End));
            assert!(render_to_string(&app, width, height).contains("last-marker"));
            app.handle_key(key(KeyCode::PageUp));
            assert!(!render_to_string(&app, width, height).contains("last-marker"));
            for _ in 0..24 {
                app.handle_key(key(KeyCode::Char('j')));
            }
            let last = render_to_string(&app, width, height);
            assert!(last.contains("First message") && last.contains("25 of 25"), "{last}");
            let row = find_hit_rect(&app, |t| matches!(t, ClickTarget::OverlayItem(24)));
            assert!(last.lines().nth(row.y as usize).unwrap().contains("T25"));
            app.handle_mouse(click_left(0, 0));
            assert_eq!(app.overlay, Overlay::None);
        }
    }

    #[test]
    fn split_sides_stay_aligned_when_a_wrapped_row_ends_in_a_space() {
        let (_tmp, mut app) = sample_app(160);
        app.view_mode = ViewMode::FullFileDiff;
        app.diff_layout = DiffLayout::Split;
        app.display.wrap_override = Some(true);
        let code = "word ".repeat(60);
        for line in app.diffs[0].hunks.iter_mut().flat_map(|h| &mut h.lines) {
            line.text = code.clone();
        }
        // Some of these widths put the space right after the last cell.
        for width in 150..160 {
            app.on_resize(width);
            let screen = render_to_string(&app, width, 30);
            let columns: std::collections::HashSet<_> = screen
                .lines()
                .filter(|row| row.matches("word").count() > 4)
                .map(|row| row.chars().position(|c| c == '│').map(|rail| {
                    rail + row.chars().skip(rail + 1).position(|c| c == '│').unwrap()
                }))
                .collect();
            assert_eq!(columns.len(), 1, "{columns:?}\n{screen}");
        }
    }

    #[test]
    fn review_spacing_preserves_compact_rows_and_drawer_targets() {
        let (_tmp, mut app) = sample_app(128);
        let wide = render_to_string(&app, 128, 36);
        let rows: Vec<_> = wide.lines().collect();
        assert!(rows[3].split('│').next().unwrap().trim().is_empty());
        assert!(rows[4].contains("Start here"), "{wide}");
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        for (width, height) in [(128, 36), (80, 24), (40, 10)] {
            app.on_resize(width);
            let screen = render_to_string(&app, width, height);
            let modal = app.hit_map.borrow().overlay_modal_area.unwrap();
            let first = find_hit_rect(&app, |t| matches!(t, ClickTarget::OverlayItem(0)));
            assert_eq!(first.y - modal.y, if height == 10 { 1 } else { 3 }, "{screen}");
            assert!(screen.lines().nth(first.y as usize).unwrap().contains("T1"), "{screen}");
        }
    }

    #[test]
    fn renders_wide_layout_with_file_rail_brief_and_symbol_tree() {
        let (_tmp, app) = sample_app(120);
        let screen = render_to_string(&app, 120, 35);
        let header_line = screen.lines().next().unwrap_or("");
        assert!(
            !header_line.contains("rex-scope"),
            "static rex-scope badge must not appear in header:\n{header_line}"
        );
        assert!(
            screen.contains("Symbols   Symbol diff   File diff"),
            "the header should have view tabs:\n{header_line}"
        );

        assert!(screen.contains("  Start here "), "expected file rail:\n{screen}");
        assert!(screen.contains("src/auth.rs"), "expected file in viewport:\n{screen}");
        assert!(screen.contains("1 generated file hidden"), "expected collapsible muted group:\n{screen}");
        assert!(
            screen.contains("Agent’s brief"),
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
        assert!(
            screen.lines().any(|line| line.contains("verify_token") && line.contains("+1 −1")),
            "expected change counts next to the symbol:\n{screen}"
        );
        assert!(screen.contains("🤖 +1"), "expected a reply mark:\n{screen}");
    }

    #[test]
    fn renders_narrow_mobile_layout_hiding_file_rail_and_defaulting_to_symbol_tree() {
        let (_tmp, app) = sample_app(60);
        assert_eq!(app.view_mode, ViewMode::SymbolTree);
        assert!(!app.is_rail_visible(60));

        let screen = render_to_string(&app, 60, 28);
        let header_line = screen.lines().next().unwrap_or("");
        assert!(
            !header_line.contains("rex-scope"),
            "static rex-scope badge must not appear in narrow header:\n{header_line}"
        );
        assert!(
            !screen.contains("Files (2)"),
            "file rail must be hidden on <72 cols:\n{screen}"
        );
        assert!(
            screen.contains("Files 1/2"),
            "expected a files tab:\n{screen}"
        );
        assert!(
            screen.contains("verify_token"),
            "expected symbol tree on narrow screen:\n{screen}"
        );
    }

    #[test]
    fn inline_thread_toggle_preserves_notes_selection_and_drawer_access() {
        for layout in [DiffLayout::Unified, DiffLayout::Split] {
            let (_tmp, mut app) = sample_app(130);
            app.focus = Focus::Main;
            app.view_mode = ViewMode::FullFileDiff;
            app.diff_layout = layout;
            app.state.agent_notes.push(crate::model::AgentNote {
                id: "N1".into(),
                anchor: app.state.threads[0].anchor.clone(),
                kind: crate::model::NoteKind::Risk,
                evidence: None,
                body: "Independent guidance".into(),
                dismissed: false,
            });
            let state = app.state.clone();
            let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
            app.handle_key(key('g'));
            app.handle_key(key('a'));
            app.position_diff_cursor_at_line(12);
            let original = app.diff_cursor;
            app.selection_anchor = Some(original);
            app.handle_key(key('t'));
            assert_eq!(app.current_diff_cursor_line(), Some(12));
            assert_eq!(app.selection_anchor, Some(app.diff_cursor));
            app.clear_selection();
            let hidden = render_to_string(&app, 130, 35);
            assert!(hidden.contains("Independent guidance"), "{hidden}");
            assert!(!hidden.contains("[T1]") && !hidden.contains("Reject empty"));
            assert!(app.diff_rows().iter().all(|r| r.thread_id().is_none()));
            app.handle_key(key('d'));
            assert!(render_to_string(&app, 130, 35).contains("Reject empty"));
            app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            app.handle_key(key('g'));
            app.handle_key(key('a'));
            app.handle_key(key('t'));
            let restored = render_to_string(&app, 130, 35);
            assert!(restored.contains("Reject empty") && !restored.contains("Independent guidance"));
            assert_eq!(app.diff_cursor, original);
            assert_eq!(app.state, state);
        }
    }

    #[test]
    fn resolve_folds_to_header_and_enter_only_changes_visibility() {
        for (view, layout) in [
            (ViewMode::SymbolTree, DiffLayout::Unified),
            (ViewMode::SymbolDiff, DiffLayout::Unified),
            (ViewMode::FullFileDiff, DiffLayout::Split),
        ] {
            let (_tmp, mut app) = sample_app(130);
            app.store = None;
            app.focus = Focus::Main;
            app.view_mode = view;
            app.diff_layout = layout;
            if view == ViewMode::SymbolTree {
                app.toggle_symbol_expanded(0);
            }
            let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
            let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
            app.handle_key(key('n'));
            app.handle_key(key('j'));
            app.handle_key(key('a'));
            let resolved = app.state.clone();
            assert_eq!(resolved.threads[0].status, ThreadStatus::Resolved);
            let folded = render_to_string(&app, 130, 35);
            assert!(folded.contains("✓  Reject empty") && !folded.contains("Added empty check"), "{folded}");
            app.handle_key(enter);
            assert!(render_to_string(&app, 130, 35).contains("Added empty check"));
            app.handle_key(enter);
            app.handle_key(key('t'));
            assert!(!render_to_string(&app, 130, 35).contains("resolved  fix"));
            app.handle_key(key('t'));
            let restored = render_to_string(&app, 130, 35);
            assert!(restored.contains("resolved  fix") && !restored.contains("Added empty check"));
            assert_eq!(app.state, resolved);
        }
    }

    #[test]
    fn resolving_in_drawer_while_hidden_restores_only_the_header() {
        let (_tmp, mut app) = sample_app(80);
        app.store = None;
        app.view_mode = ViewMode::FullFileDiff;
        let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
        for ch in ['t', 'd', 'a'] {
            app.handle_key(key(ch));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.current_diff_cursor_line(), Some(11));
        let hidden = render_to_string(&app, 80, 24);
        assert!(!hidden.contains("resolved"), "{hidden}");
        app.handle_key(key('t'));
        let restored = render_to_string(&app, 80, 24);
        assert!(restored.contains("resolved  fix") && !restored.contains("Added empty"));
        app.handle_key(key('n'));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(render_to_string(&app, 80, 24).contains("Added empty"));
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
        let rows: Vec<_> = composer_screen.lines().collect();
        let code = rows.iter().position(|row| row.contains("constant_time_eq")).unwrap();
        assert_eq!(composer_screen.matches("constant_time_eq").count(), 1);
        assert!(rows[code + 1].contains("● Question") && rows[code + 1].contains("line 11"), "{composer_screen}");
        assert!(rows[code + 3].contains("Why this secret?"));
        assert!(rows[code + 7].contains("Enter  Save draft") && rows[code + 7].contains("review and send"));
        assert!(rows[code + 9].contains("T1"));

        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.composer.is_none());
        assert_eq!(app.state.threads.len(), 2);
        assert_eq!(app.state.threads[1].intent, ThreadIntent::Question);
        assert_eq!(app.state.threads[1].status, ThreadStatus::Draft);
        assert_eq!(app.state.threads[1].body, "Why this secret?");
        assert_eq!(app.state.threads[1].anchor.start_line, 11);

        // Header should now show the draft.
        let after_draft = render_to_string(&app, 120, 35);
        assert!(
            after_draft.contains("You, 1 draft ready"),
            "expected the draft in the header:\n{after_draft}"
        );
    }

    #[test]
    fn progress_tracks_file_and_symbol_marks_after_rendering() {
        let (_tmp, mut app) = sample_app(120);
        let space = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE);
        assert_eq!(app.build_osc7501_report().progress, Some(0));
        app.handle_key(space);
        assert_eq!(app.review_progress(), (1, 1, 100));
        assert_eq!(app.overlay, Overlay::Finish);
        // Other keys go on with the review.
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.overlay, Overlay::None);
        assert_eq!(app.focus, Focus::Main);
        app.handle_key(space);
        assert_eq!(app.review_progress(), (0, 1, 0));
        assert_eq!(app.build_osc7501_report().progress, Some(0));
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
        let reloaded = app
            .store
            .as_ref()
            .unwrap()
            .load_by_id(app.state.id.as_str())
            .unwrap();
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

        // Open Threads overlay again — reopened thread triggers clickable Send All banner!
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        let drawer_pending = render_to_string(&app, 120, 35);
        assert!(
            drawer_pending.contains("p  Send 1 draft"),
            "expected batch Send All banner in threads drawer:\n{drawer_pending}"
        );
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        // Help overlay (`?`) renders platform-aware Rex toggle and closes with Esc.
        app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
        let help_screen = render_to_string(&app, 120, 35);
        assert!(help_screen.contains("Keys for this") && help_screen.contains("? all keys"));
        for ch in "/toggle rex".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let help_screen = render_to_string(&app, 120, 35);
        let expected_toggle = if cfg!(target_os = "macos") {
            "Shift+Cmd+R"
        } else {
            "Ctrl+Shift+R"
        };
        assert!(
            help_screen.contains(expected_toggle),
            "expected platform Rex toggle shortcut `{expected_toggle}`:\n{help_screen}"
        );
        assert!(!help_screen.contains("Go to line"), "{help_screen}");
        // Esc first returns to the full list.
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(render_to_string(&app, 120, 35).contains("Here · "));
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
    fn notebook_viewport_preserves_global_rows_selection_and_pan() {
        let (_tmp, mut app) = sample_app(140);
        app.display.wrap_override = Some(false);
        app.state.threads.clear();
        app.state.brief = None;
        app.view_mode = ViewMode::FullFileDiff;
        app.focus = Focus::Main;
        let mut patch = String::from("diff --git a/demo.ipynb b/demo.ipynb\nnew file mode 100644\n--- /dev/null\n+++ b/demo.ipynb\n@@ -0,0 +1,501 @@\n");
        for i in 1..=500 {
            patch.push_str(&format!("+cell-{i}\n"));
        }
        patch.push_str(&format!("+{}TAIL\n", "x".repeat(50_000)));
        app.diffs = vcs::parse_unified_diff(&patch);
        for layout in [DiffLayout::Unified, DiffLayout::Split] {
            app.diff_layout = layout;
            app.code_offset = 0;
            app.diff_cursor = 325;
            app.selection_anchor = Some(323);
            let screen = render_to_string(&app, 140, 28);
            assert!(
                screen.contains("cell-325") && screen.contains("lines 323–325"),
                "{screen}"
            );
            assert_eq!(app.active_diff_row_count(), 502);
            find_hit_rect(&app, |t| matches!(t, ClickTarget::DiffLineSelect { row_idx: 325 }));
            app.selection_anchor = None;
            app.diff_cursor = 501;
            app.code_offset = 49_995;
            let end = render_to_string(&app, 140, 28);
            assert!(end.contains("TAIL"), "{end}");
        }
    }

    #[test]
    fn removed_symbols_use_old_lines_for_display_threads_and_navigation() {
        let (tmp, mut app) = sample_app(100);
        app.state.threads.clear();
        app.state.brief = None;
        // `gone` was on old lines 5 to 9. `kept` is on the same lines of the new file.
        let content = "fn kept_a() {}\n\n\n\nfn kept() {\n    k1();\n    k2();\n    k3();\n}\n";
        let patch = "diff --git a/demo.rs b/demo.rs
--- a/demo.rs
+++ b/demo.rs
@@ -2,12 +2,6 @@
 
 
 
-fn gone() {
-    g1();
-    g2();
-    g3();
-}
-
 fn kept() {
     k1();
     k2();
";
        fs::write(tmp.path().join("demo.rs"), content).unwrap();
        app.diffs = crate::vcs::parse_unified_diff(patch);
        app.diffs[0].symbols = crate::symbols::extract_symbols("demo.rs", content, &app.diffs[0].hunks);
        app.active_file_idx = 0;
        let names: Vec<_> = app.diffs[0].symbols.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["kept_a", "gone", "kept"]);
        app.view_mode = ViewMode::SymbolTree;
        app.symbol_index = 1;
        app.symbol_row_cursor = 0;
        app.expanded_symbols.insert("demo.rs::gone".into());
        app.ensure_active_file_cached();

        let rows = app.symbol_tree_rows();
        let code: Vec<_> = rows
            .iter()
            .filter_map(|r| match r {
                SymbolTreeRow::CodeLine { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(code, ["fn gone() {", "    g1();", "    g2();", "    g3();", "}"]);

        let gone = app.diffs[0].symbols[1].clone();
        let kept = app.diffs[0].symbols[2].clone();
        let anchor = ThreadAnchor {
            symbol_path: Some(gone.id.clone()),
            start_line: 6,
            end_line: 6,
            kind: crate::model::AnchorKind::Lines,
            ..ThreadAnchor::file(&app.diffs[0])
        };
        crate::store::add_thread(&mut app.state, anchor, ThreadIntent::Question, "Why?".into(), None);
        let file = &app.diffs[0];
        assert_eq!(app.threads_for_symbol(file, &gone).len(), 1);
        assert!(app.threads_for_symbol(file, &kept).is_empty());

        app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
        assert_eq!(app.view_mode, ViewMode::FullFileDiff);
        assert!(matches!(&app.diff_rows()[app.diff_cursor],
            DiffRow::Line { text, .. } if text == "fn gone() {"));
    }

    #[test]
    fn a_suggestion_on_a_deleted_symbol_never_overwrites_its_surviving_namesake() {
        let (tmp, mut app) = sample_app(100);
        app.state.threads.clear();
        // The first `d` is deleted. The second moves up to the line where the first one started.
        let content = "fn d() {\n    two();\n}\n";
        let patch = "diff --git a/demo.rs b/demo.rs
--- a/demo.rs
+++ b/demo.rs
@@ -1,6 +1,3 @@
-fn d() {
-    one();
-}
 fn d() {
     two();
 }
";
        fs::write(tmp.path().join("demo.rs"), content).unwrap();
        app.diffs = crate::vcs::parse_unified_diff(patch);
        app.diffs[0].file_sha = hex::encode(Sha256::digest(content.as_bytes()));
        app.diffs[0].symbols = crate::symbols::extract_symbols("demo.rs", content, &app.diffs[0].hunks);
        app.active_file_idx = 0;
        let gone = app.diffs[0].symbols.iter().find(|s| s.is_removed()).unwrap().clone();
        let anchor = ThreadAnchor {
            kind: crate::model::AnchorKind::Lines,
            symbol_path: Some(gone.id.clone()),
            start_line: gone.start_line,
            end_line: gone.end_line,
            snippet: gone.signature.clone(),
            ..ThreadAnchor::file(&app.diffs[0])
        };
        crate::store::add_thread(
            &mut app.state,
            anchor,
            ThreadIntent::Suggestion,
            "Restore it".into(),
            Some("fn restored() {}".into()),
        );
        app.view_mode = ViewMode::SymbolDiff;
        app.symbol_index = app.diffs[0].symbols.iter().position(|s| s.is_removed()).unwrap();
        app.diff_cursor = 0;
        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT));
        assert_eq!(fs::read_to_string(tmp.path().join("demo.rs")).unwrap(), content);
    }

    fn app_with_long_files(width: u16) -> (TempDir, App) {
        let (tmp, mut app) = sample_app(width);
        app.state.threads.clear();
        app.state.brief = None;
        let patch: String = ["a.txt", "b.txt"]
            .iter()
            .map(|name| {
                let lines: String = (1..=200).map(|i| format!("+row-{i}-\n")).collect();
                format!("diff --git a/{name} b/{name}\nnew file mode 100644\n--- /dev/null\n+++ b/{name}\n@@ -0,0 +1,200 @@\n{lines}")
            })
            .collect();
        app.diffs = vcs::parse_unified_diff(&patch);
        app.active_file_idx = 0;
        app.view_mode = ViewMode::FullFileDiff;
        app.focus = Focus::Main;
        (tmp, app)
    }

    fn screen_row(app: &App, text: &str) -> Option<usize> {
        render_to_string(app, app.last_width, 30).lines().position(|l| l.contains(text))
    }

    #[test]
    fn counts_and_line_numbers_follow_file_symbol_and_hunk_titles() {
        let (_tmp, mut app) = sample_app(140);
        app.state.threads.clear();
        app.diffs = vcs::parse_unified_diff(
            "diff --git a/demo.rs b/demo.rs\n--- a/demo.rs\n+++ b/demo.rs\n\
             @@ -1,2 +1,3 @@\n fn a() {}\n+fn b() {}\n fn c() {}\n\
             @@ -20,3 +21,2 @@ mod late\n fn x() {}\n-fn y() {}\n fn z() {}\n\
             @@ -40,1 +40,1 @@\n-fn old() {}\n+fn new() {}\n",
        );
        app.active_file_idx = 0;
        app.focus = Focus::Main;
        app.view_mode = ViewMode::FullFileDiff;
        for layout in [DiffLayout::Unified, DiffLayout::Split] {
            app.diff_layout = layout;
            let screen = render_to_string(&app, 140, 36);
            assert!(screen.contains("demo.rs  +2 −2"), "{screen}");
            assert!(screen.contains("─ +1  line 1 "), "{screen}");
            assert!(screen.contains("mod late ─") && screen.contains("─ −1  line 21 "), "{screen}");
            assert!(screen.contains("─ +1 −1  line 40 "), "{screen}");
        }
        app.diffs[0].status = crate::model::FileStatus::Untracked;
        assert!(render_to_string(&app, 140, 36).contains("new file"));

        let content = "fn b() {}\n";
        app.diffs[0].symbols = crate::symbols::extract_symbols("demo.rs", content, &[]);
        app.view_mode = ViewMode::SymbolTree;
        app.diffs[0].symbols[0].added = 7;
        for (change, marker) in [
            (SymbolChange::Added, "A fn b"),
            (SymbolChange::Changed, "· fn b"),
            (SymbolChange::Removed, "D fn b"),
        ] {
            app.diffs[0].symbols[0].change = change;
            let screen = render_to_string(&app, 140, 36);
            let row = screen.lines().find(|r| r.contains(marker)).unwrap_or_else(|| panic!("{screen}"));
            assert!(row.contains("+7"), "{row}");
        }
    }

    #[test]
    fn symbol_rail_and_gutter_columns_right_align_across_rows() {
        let (_tmp, mut app) = sample_app(120);
        app.state.threads.clear();
        let template = app.diffs[0].clone();
        let mut f1 = template.clone();
        f1.path = "src/alpha.rs".into();
        f1.added = 33;
        f1.deleted = 9;
        let mut f2 = template.clone();
        f2.path = "Cargo.toml".into();
        f2.added = 1;
        f2.deleted = 0;
        app.diffs = vec![f1, f2];

        let make_sym = |id: &str, name: &str, change: SymbolChange, added: usize, deleted: usize, start: u32, end: u32| {
            crate::model::SymbolNode {
                id: id.into(),
                name: name.into(),
                kind: "fn".into(),
                signature: format!("fn {name}()"),
                start_line: start,
                end_line: end,
                depth: 0,
                change,
                added,
                deleted,
                span_hash: id.into(),
                declaration_changed: false,
                is_test: false,
                body_range: None,
            }
        };
        app.diffs[0].symbols = vec![
            make_sym("s1", "short_fn", SymbolChange::Changed, 12, 2, 189, 200),
            make_sym("s2", "mid_fn", SymbolChange::Changed, 6, 5, 960, 1242),
            make_sym("s3", "added_fn", SymbolChange::Added, 1, 0, 1110, 1146),
            make_sym("s4", "removed_fn", SymbolChange::Removed, 0, 14, 1200, 1215),
        ];
        app.active_file_idx = 0;
        app.view_mode = ViewMode::SymbolTree;
        app.focus = Focus::Main;

        let screen = render_to_string(&app, 120, 36);
        let sym_lines: Vec<&str> = ["short_fn", "mid_fn", "added_fn", "removed_fn"]
            .into_iter()
            .map(|name| screen.lines().find(|l| l.contains(name)).expect(name))
            .collect();
        // Every symbol row's right-side column starts at the same display column and ends flush right.
        let marker_cols: Vec<usize> = [
            (sym_lines[0], "+12  −2    189–200"),
            (sym_lines[1], " +6  −5   960–1242"),
            (sym_lines[2], " +1      1110–1146"),
            (sym_lines[3], "    −14  1200–1215"),
        ]
        .into_iter()
        .map(|(line, needle)| {
            let idx = line
                .find(needle)
                .unwrap_or_else(|| panic!("missing `{needle}` in `{line}`\n{screen}"));
            line[..idx].chars().count()
        })
        .collect();
        assert!(
            marker_cols.windows(2).all(|w| w[0] == w[1]),
            "symbol stat columns misaligned: {marker_cols:?}\n{screen}"
        );

        // Files rail aligns +added across rows even when deleted == 0 on Cargo.toml.
        let alpha_row = screen.lines().find(|l| l.contains("alpha.rs")).unwrap();
        let cargo_row = screen.lines().find(|l| l.contains("Cargo.toml")).unwrap();
        let rail_w = app.hit_map.borrow().rail_area.unwrap().width as usize;
        let alpha_rail: String = alpha_row.chars().take(rail_w).collect();
        let cargo_rail: String = cargo_row.chars().take(rail_w).collect();
        let alpha_plus_end = alpha_rail.find("+33").unwrap() + 3;
        let cargo_plus_end = cargo_rail.find("+1").unwrap() + 2;
        assert_eq!(
            alpha_rail[..alpha_plus_end].chars().count(),
            cargo_rail[..cargo_plus_end].chars().count(),
            "rail +added columns misaligned:\n{alpha_rail}\n{cargo_rail}"
        );

        // Code diff keeps its column when crossing 9999 -> 10000 lines.
        app.diffs[0].hunks = vcs::parse_unified_diff(
            "diff --git a/src/alpha.rs b/src/alpha.rs\n--- a/src/alpha.rs\n+++ a/src/alpha.rs\n\
             @@ -9999,2 +9999,2 @@\n keep();\n-old_ten_k();\n+new_ten_k();\n",
        )
        .remove(0)
        .hunks;
        app.view_mode = ViewMode::FullFileDiff;
        app.diff_layout = DiffLayout::Unified;
        let diff_screen = render_to_string(&app, 120, 36);
        let code_cols: Vec<usize> = ["keep();", "old_ten_k();", "new_ten_k();"]
            .into_iter()
            .map(|code| {
                let line = diff_screen.lines().find(|l| l.contains(code)).expect(code);
                let after_rail: String = line.chars().skip(rail_w).collect();
                after_rail
                    .chars()
                    .position(|c| c.is_alphabetic())
                    .unwrap()
            })
            .collect();
        assert!(
            code_cols.windows(2).all(|w| w[0] == w[1]),
            "code shifted at 10k lines: {code_cols:?}\n{diff_screen}"
        );
    }

    #[test]
    fn help_uses_the_screen_height_and_fits_results_while_finding() {
        let (_tmp, mut app) = sample_app(140);
        let press = |app: &mut App, code| app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        press(&mut app, KeyCode::Char('?'));
        press(&mut app, KeyCode::Char('?'));
        let frame = |app: &App, width, height| {
            let screen = render_to_string(app, width, height);
            (app.hit_map.borrow().overlay_modal_area.unwrap(), screen)
        };
        // A tall screen shows every section at once, so nothing scrolls.
        let (modal, screen) = frame(&app, 140, 90);
        assert!(modal.height < 88 && app.hit_map.borrow().help_max_scroll == 0);
        assert!(screen.contains("Here · ") && screen.contains("Shift+drag"), "{screen}");

        for (width, height) in [(140, 36), (80, 24), (40, 10)] {
            for _ in 0..3 {
                press(&mut app, KeyCode::Char('?'));
            }
            let (modal, _) = frame(&app, width, height);
            assert_eq!(modal.height, height - 2);
            // A page overlaps by one row, so no shortcut is skipped.
            let page = app.hit_map.borrow().help_page;
            press(&mut app, KeyCode::PageDown);
            assert!(matches!(app.overlay, Overlay::Help { scroll, .. } if scroll == page));
            press(&mut app, KeyCode::Char('/'));
            assert_eq!(frame(&app, width, height).0, modal);
            // The query row stays in place, and the frame shrinks to the results.
            app.handle_paste("reload".into());
            let (found, screen) = frame(&app, width, height);
            assert_eq!((found.x, found.y, found.width), (modal.x, modal.y, modal.width));
            assert!(found.height < 10 && screen.contains("Reload"), "{screen}");
            press(&mut app, KeyCode::Esc);
        }
    }

    #[test]
    fn viewport_moves_only_when_the_cursor_reaches_an_edge() {
        let (_tmp, mut app) = app_with_long_files(120);
        let press = |app: &mut App, code| app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        app.diff_cursor = 100;
        let top = screen_row(&app, "row-100-").unwrap();

        // Clicking a row near the bottom leaves every row in place.
        let target = screen_row(&app, "row-108-").unwrap();
        app.handle_mouse(click_left(60, target as u16));
        app.handle_mouse(release_left(60, target as u16));
        assert_eq!(app.diff_cursor, 108);
        assert_eq!(screen_row(&app, "row-100-"), Some(top));

        press(&mut app, KeyCode::Up);
        assert_eq!(screen_row(&app, "row-100-"), Some(top));
        for _ in 0..42 {
            press(&mut app, KeyCode::Down);
            screen_row(&app, "");
        }
        // The cursor stays clear of the last row, and the view scrolled just enough for that.
        let last = (1..=200).rev().find(|i| screen_row(&app, &format!("row-{i}-")).is_some());
        assert_eq!((app.diff_cursor, last), (149, Some(152)));

        // A jump far away centers its target.
        app.diff_cursor = 20;
        let centered = screen_row(&app, "row-20-").unwrap();
        assert!((10..=20).contains(&centered), "{centered}");
    }

    #[test]
    fn paging_keeps_the_cursor_row_and_reaches_both_ends() {
        let (_tmp, mut app) = app_with_long_files(120);
        let press = |app: &mut App, code, modifiers| {
            app.handle_key(KeyEvent::new(code, modifiers));
            screen_row(app, "");
        };
        const NONE: KeyModifiers = KeyModifiers::NONE;
        const CTRL: KeyModifiers = KeyModifiers::CONTROL;
        app.diff_cursor = 100;
        let row = screen_row(&app, "row-100-");
        let page = app.display.viewport.height.get() - 2;
        press(&mut app, KeyCode::PageDown, NONE);
        assert_eq!(app.diff_cursor, 100 + page);
        assert_eq!(screen_row(&app, &format!("row-{}-", app.diff_cursor)), row);
        press(&mut app, KeyCode::PageUp, NONE);
        press(&mut app, KeyCode::Char('d'), CTRL);
        assert_eq!(app.diff_cursor, 100 + page / 2);
        assert_eq!(app.overlay, Overlay::None, "Ctrl+D must not open Threads");
        press(&mut app, KeyCode::Char('u'), CTRL);
        assert_eq!(app.diff_cursor, 100);
        press(&mut app, KeyCode::End, NONE);
        assert_eq!(app.diff_cursor, 200);
        press(&mut app, KeyCode::Home, NONE);
        assert_eq!(app.diff_cursor, 0);
    }

    #[test]
    fn returning_to_a_file_restores_the_cursor_and_the_viewport() {
        let (_tmp, mut app) = app_with_long_files(120);
        app.diff_cursor = 100;
        screen_row(&app, "");
        app.handle_mouse(click_left(60, 24));
        app.handle_mouse(release_left(60, 24));
        let cursor = app.diff_cursor;
        let text = format!("row-{cursor}-");
        let row = screen_row(&app, &text);
        assert!(cursor > 100 && row == Some(24));
        for key in [']', '['] {
            app.handle_key(KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE));
            if key == ']' {
                assert_eq!((app.active_file_idx, app.diff_cursor), (1, 0));
                screen_row(&app, "");
            }
        }
        assert_eq!((app.active_file_idx, app.diff_cursor), (0, cursor));
        assert_eq!(screen_row(&app, &text), row);
    }

    #[test]
    fn unbound_ctrl_and_alt_keys_never_act_as_the_plain_letter() {
        let (_tmp, mut app) = sample_app(120);
        app.focus = Focus::Main;
        let threads = app.state.threads.clone();
        for c in ('a'..='z').chain('A'..='Z').filter(|c| !"cdfgjkoptu".contains(c.to_ascii_lowercase())) {
            for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
                if modifiers == KeyModifiers::ALT && c.eq_ignore_ascii_case(&'b') {
                    continue;
                }
                app.handle_key(KeyEvent::new(KeyCode::Char(c), modifiers));
                assert!(app.overlay == Overlay::None && app.composer.is_none(), "{c:?}");
            }
        }
        assert!(app.state.threads == threads && !app.should_quit && app.status_message.is_none());
    }

    #[test]
    fn narrowing_the_header_keeps_drafts_and_the_agent() {
        let (_tmp, mut app) = sample_app(160);
        app.linked_agent_label = Some("codex".into());
        for thread in &mut app.state.threads {
            thread.status = ThreadStatus::Draft;
        }
        app.push_jump_origin();
        for width in [160, 130, 110, 100, 96] {
            app.on_resize(width);
            let screen = render_to_string(&app, width, 24);
            let header = screen.lines().next().unwrap();
            assert!(header.contains("You, 1 draft ready"), "{width}: {header}");
            assert!(screen.contains("Uncommitted ▾"), "{width}: {header}");
        }
    }

    #[test]
    fn quick_open_keeps_stable_ties_and_late_exact_matches() {
        let (_tmp, mut app) = sample_app(130);
        let original = app.diffs.remove(0);
        app.diffs = (0..200)
            .map(|i| FileDiff {
                path: format!("unit{i:03}.rs"),
                ..original.clone()
            })
            .collect();
        for query in ["", "UNIT"] {
            let hits = app.quick_file_hits(query);
            assert_eq!(hits.len(), 120);
            assert!(matches!(
                hits[119],
                FileSearchHit::ChangedFile { file_idx: 119, .. }
            ));
        }
        assert!(matches!(
            app.quick_file_hits("unit199.rs")[0],
            FileSearchHit::ChangedFile { file_idx: 199, .. }
        ));
    }

    #[test]
    fn source_links_follow_display_columns_after_panning_and_wrapping() {
        let (_tmp, mut app) = sample_app(60);
        app.view_mode = ViewMode::FullFileDiff;
        app.state.brief = None;
        app.state.threads.clear();
        let url = "https://example.org/path/to/a/long/document?query=123";
        app.diffs[0].hunks[0].lines[2].text = format!("界\tlet u = \"{url}\";");
        for wrap in [false, true] {
            app.display.wrap_override = Some(wrap);
            app.code_offset = if wrap { 0 } else { 23 };
            render_to_string(&app, 60, 32);
            let map = app.hit_map.borrow();
            let row = map.code_rows.iter().find(|r| r.text.contains("document")).unwrap();
            let prefix = row.text.split_once("document").unwrap().0;
            assert_eq!(row.url_at(row.area.x + prefix.width() as u16), Some(url));
        }
    }

    #[test]
    fn drag_copies_visible_code_without_chrome_or_wrap_breaks() {
        use crate::tui::display::select;
        let (_tmp, mut app) = sample_app(120);
        app.display.wrap_override = Some(false);
        app.view_mode = ViewMode::FullFileDiff;
        app.diff_layout = DiffLayout::Split;
        app.state.brief = None;
        app.state.threads.clear();
        let text = format!("a界{}z", "λ".repeat(96));
        app.diffs[0].hunks[0].lines[2].text = text.clone();
        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));
        render_to_string(&app, 120, 32);
        let rows = app.hit_map.borrow().code_rows.clone();
        let first = rows.iter().find(|r| !r.left && r.text.starts_with("a界")).unwrap();
        let last = rows.iter().find(|r| !r.left && r.text.ends_with('z')).unwrap();
        let start = (first.area.y, first.area.x + 2);
        let end = (last.area.y, last.area.right() - 1);
        assert_eq!(select(&rows, end, start, false, None), &text[1..]);
        let cursor = app.diff_cursor;
        app.handle_mouse(click_left(start.1, start.0));
        app.handle_mouse(release_left(start.1 + 1, start.0));
        assert!(crate::rex::TEST_CLIPBOARD.take().is_empty());
        app.diff_cursor = cursor;
        app.handle_mouse(click_left(start.1, start.0));
        app.handle_mouse(drag_left(end.1, end.0));
        render_to_string(&app, 120, 32);
        assert_eq!(app.diff_cursor, cursor);
        assert!(app.selection_anchor.is_none());
        assert!(!app.gutter_dragging);
        app.handle_mouse(release_left(end.1, end.0));
        assert_eq!(crate::rex::TEST_CLIPBOARD.take(), &text[1..]);
        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));
        assert!(app.display.drag.is_none());
        render_to_string(&app, 120, 32);
        let map = app.hit_map.borrow();
        let clipped = map.code_rows.iter().find(|r| r.text.starts_with("a界")).unwrap();
        assert!(!clipped.text.contains('…'));
    }

    #[test]
    fn wrapped_rows_taller_than_the_screen_scroll_in_place() {
        for (width, layout) in [(60, DiffLayout::Unified), (120, DiffLayout::Split)] {
            let (_tmp, mut app) = sample_app(width);
            app.display.wrap_override = Some(false);
            app.view_mode = ViewMode::FullFileDiff;
            app.diff_layout = layout;
            app.focus = Focus::Main;
            app.state.brief = None;
            app.state.threads.clear();
            app.diffs[0].hunks[0].lines[2].text = format!("BEGIN{}Z", "x".repeat(17_000));
            app.diff_cursor = if layout == DiffLayout::Unified {
                app.diff_rows().iter().position(|r| matches!(r,
                    DiffRow::Line { text, .. } if text.starts_with("BEGIN"))).unwrap()
            } else {
                app.split_diff_rows().iter().position(|r| matches!(r,
                    SplitRow::Pair { right: Some(s), .. } if s.text.starts_with("BEGIN"))).unwrap()
            };
            let cursor = app.diff_cursor;
            app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));
            let first = render_to_string(&app, width, 22);
            assert!(first.contains("BEGIN") && first.contains("H/L scroll line"), "{first}");
            while app.hit_map.borrow().wrap_extra > 0 {
                app.handle_key(KeyEvent::new(KeyCode::Char('L'), KeyModifiers::NONE));
                render_to_string(&app, width, 22);
                assert!(app.display.wrap_offset < 1_000);
            }
            assert_eq!(app.diff_cursor, cursor);
            assert!(app.hit_map.borrow().code_rows.iter().any(|row| row.text.ends_with('Z')));
            app.handle_key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE));
            assert_eq!(render_to_string(&app, width, 22), first);
        }
    }

    #[test]
    fn soft_wrap_keeps_logical_rows_and_gutter_targets() {
        for (width, mode, layout) in [
            (60, ViewMode::FullFileDiff, DiffLayout::Unified),
            (80, ViewMode::SymbolTree, DiffLayout::Unified),
            (120, ViewMode::FullFileDiff, DiffLayout::Split),
        ] {
            let (_tmp, mut app) = sample_app(width);
            app.display.wrap_override = Some(false);
            app.view_mode = mode;
            app.diff_layout = layout;
            app.focus = Focus::Main;
            app.state.brief = None;
            app.state.threads.clear();
            app.diffs[0].hunks[0].lines[2].text = format!("{}END", "λ".repeat(140));
            if mode == ViewMode::SymbolTree {
                app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
            }
            let original = render_to_string(&app, width, 32);
            let cursor = (app.diff_cursor, app.symbol_row_cursor);
            let toggle = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE);
            app.handle_key(toggle);
            let wrapped = render_to_string(&app, width, 32);
            assert_eq!(wrapped.matches('λ').count(), 140, "{wrapped}");
            assert_eq!((app.diff_cursor, app.symbol_row_cursor), cursor);
            assert!(wrapped.contains("END"), "{wrapped}");
            assert!(app.hit_map.borrow().regions.iter().any(|(r, hit)|
                r.height > 1 && matches!(hit, ClickTarget::DiffLineGutter { .. }
                | ClickTarget::SymbolCodeLineGutter { .. })));
            app.handle_key(toggle);
            assert_eq!(render_to_string(&app, width, 32), original);
        }
    }

    #[test]
    fn pans_long_diff_lines_by_keyboard_without_moving_the_gutters() {
        for (width, mode, layout) in [
            (60, ViewMode::FullFileDiff, DiffLayout::Unified),
            (80, ViewMode::SymbolTree, DiffLayout::Unified),
            (120, ViewMode::FullFileDiff, DiffLayout::Split),
        ] {
            let (_tmp, mut app) = sample_app(width);
            app.display.wrap_override = Some(false);
            app.view_mode = mode;
            app.diff_layout = layout;
            app.focus = Focus::Main;
            app.state.brief = None;
            app.state.threads.clear();
            let prefix = "x".repeat(140);
            app.diffs[0].hunks[0].lines[1].text = format!("{prefix}OLD_END");
            app.diffs[0].hunks[0].lines[2].text = format!("{prefix}NEW_END");

            let height = 32;
            let before = render_to_string(&app, width, height);
            assert!(!before.contains("NEW_END") && before.contains("H/L pan"), "{before}");
            let gutter = if layout == DiffLayout::Split { "11  − " } else { "11  + " };
            assert!(before.contains(gutter), "{before}");
            let original_cursor = (app.diff_cursor, app.symbol_row_cursor);
            let hits = app.hit_map.borrow().regions.clone();

            let mut after = before.clone();
            for _ in 0..24 {
                app.handle_key(KeyEvent::new(KeyCode::Char('L'), KeyModifiers::SHIFT));
                after = render_to_string(&app, width, height);
            }
            assert!(after.contains("OLD_END") && after.contains("NEW_END"), "{after}");
            assert!(after.contains(gutter), "{after}");
            assert_eq!((app.diff_cursor, app.symbol_row_cursor), original_cursor);
            assert_eq!(app.hit_map.borrow().regions, hits);
            assert_eq!(app.code_offset, app.hit_map.borrow().max_code_offset);

            let end_offset = app.code_offset;
            app.handle_key(KeyEvent::new(KeyCode::Char('H'), KeyModifiers::SHIFT));
            assert_eq!(app.code_offset, end_offset - 8);
            app.handle_key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE));
            assert_eq!(render_to_string(&app, width, height), before);
        }
    }

    #[test]
    fn code_window_keeps_graphemes_and_display_cell_width() {
        let (_tmp, mut app) = sample_app(60);
        let sample = vec![
            Span::styled("界e\u{301}", Style::default().fg(Color::Red)),
            Span::styled("👩‍💻尾", Style::default().fg(Color::Green)),
        ];
        let (head, _) = code_window(&app, sample.clone(), 5, None);
        assert_eq!(head.iter().map(Span::width).sum::<usize>(), 5);
        assert_eq!(head.iter().map(|s| s.content.as_ref()).collect::<String>(), "界e\u{301} …");

        app.code_offset = 1;
        let (middle, _) = code_window(&app, sample.clone(), 5, None);
        assert_eq!(middle.iter().map(Span::width).sum::<usize>(), 5);
        assert_eq!(middle.iter().map(|s| s.content.as_ref()).collect::<String>(), "‹ e\u{301} …");
        assert_eq!(middle[1].style.fg, Some(Color::Red));

        app.code_offset = 3;
        let (tail, _) = code_window(&app, sample, 5, None);
        assert_eq!(tail.iter().map(Span::width).sum::<usize>(), 5);
        assert_eq!(tail.iter().map(|s| s.content.as_ref()).collect::<String>(), "‹👩‍💻尾");
        assert_eq!(tail[1].style.fg, Some(Color::Green));
    }

    #[test]
    fn in_place_symbol_expansion_syntax_highlighting_and_open_in_file() {
        let (_tmp, mut app) = sample_app_with_source_file(130);
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)); // Focus Main
        assert_eq!(app.view_mode, ViewMode::SymbolTree);

        // Before expanding, bottom preview is shown.
        let before = render_to_string(&app, 130, 36);
        assert!(
            before.contains("fn verify_token ─"),
            "expected preview before expand:\n{before}"
        );

        // Press `l` to expand verify_token in place.
        app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        assert!(app.is_active_symbol_expanded());
        let expanded_screen = render_to_string(&app, 130, 36);
        assert!(
            !expanded_screen.contains("fn verify_token ─"),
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
            &[],
            "src/auth.rs",
        );
        assert!(spans.iter().any(|s| s.kind == TokenKind::Keyword && s.text == "fn"));
        assert!(spans
            .iter()
            .any(|s| s.kind == TokenKind::Function && s.text == "verify_token"));

        // Move down onto the added CodeLine (L11) and press `Q` for Question composer, then `x` for instant Explain!
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)); // L10
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)); // L11 del
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)); // L11 add
        app.handle_key(KeyEvent::new(KeyCode::Char('Q'), KeyModifiers::SHIFT));
        let comp = app.composer.as_ref().expect("Q should open Question composer on CodeLine");
        assert!(matches!(
            &comp.mode,
            ComposerMode::NewThread {
                anchor,
                intent: ThreadIntent::Question,
                line_kind: Some(DiffLineKind::Add),
            } if anchor.start_line == 11 && anchor.symbol_path.as_deref() == Some("verify_token")
        ));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        // Without a live destination Explain remains a draft.
        let before_threads = app.state.threads.len();
        app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert!(app.composer.is_none());
        assert_eq!(app.state.threads.len(), before_threads + 1);
        let explain_thread = app.state.threads.last().unwrap();
        assert_eq!(explain_thread.intent, ThreadIntent::Explain);
        assert_eq!(explain_thread.anchor.start_line, 11);
        assert_eq!(explain_thread.status, ThreadStatus::Draft);
        assert!(matches!(app.overlay, Overlay::Preview { .. }));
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
            screen_gap.contains("⋯  9 unchanged lines"),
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
        assert!(app.folds.expand_all_context);
        let all_rows = app.diff_rows();
        assert!(all_rows.iter().any(|r| matches!(
            r,
            DiffRow::Line { new_line: Some(21), text, .. } if text.contains("let answer = 42;")
        )));

        // Toggle Split diff with `|` at wide 140x36.
        app.handle_key(KeyEvent::new(KeyCode::Char('|'), KeyModifiers::NONE));
        assert_eq!(app.diff_layout, DiffLayout::Split);
        assert_eq!(app.effective_diff_layout(140), DiffLayout::Split);
        let wide_split = render_to_string(&app, 140, 36);
        assert!(
            wide_split.lines().nth(1).unwrap().contains(" split "),
            "expected Split header:\n{wide_split}"
        );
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
            narrow_screen.contains("too narrow to split"),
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
    fn rail_keys_skip_the_blank_rows_between_brief_groups() {
        let (_tmp, mut app) = sample_app(130);
        let template = app.diffs[0].clone();
        for path in ["src/types.rs", "CHANGELOG.md"] {
            app.diffs.push(FileDiff { path: path.into(), ..template.clone() });
        }
        app.state.brief.as_mut().unwrap().annotations = vec![crate::model::BriefAnnotation {
            file: "CHANGELOG.md".into(),
            symbol: None,
            priority: ReviewSalience::Low,
            reason: "Release notes".into(),
        }];
        app.focus = Focus::FileRail;

        // A brief that arrives later regroups the files under the same cursor.
        let mut brief = app.state.brief.take();
        brief.as_mut().unwrap().updated_at += 1;
        app.rail_index = app
            .rail_entries()
            .iter()
            .position(|e| matches!(e, RailEntry::File { file_idx: 2, .. }))
            .unwrap();
        let publish = |state: &mut crate::model::ReviewState| {
            state.brief = brief;
            Ok(())
        };
        app.store.as_ref().unwrap().mutate(app.state.id.as_str(), publish).unwrap();
        app.reload_state_only();
        assert!(matches!(app.rail_entries()[app.rail_index], RailEntry::File { file_idx: 2, .. }));

        let screen = render_to_string(&app, 130, 30);
        let at = |text: &str| screen.find(text).unwrap_or_else(|| panic!("{text}:\n{screen}"));
        assert!(at("  Start here ") < at("· src/auth.rs") && at("· src/auth.rs") < at("  Then "));
        assert!(at("· src/types.rs") < at("  Skim ") && at("  Skim ") < at("· CHANGELOG.md"));

        for key in [KeyCode::Char('j'), KeyCode::Char('k')] {
            for _ in 0..app.rail_entries().len() {
                app.handle_key(KeyEvent::new(key, KeyModifiers::NONE));
                assert!(!matches!(app.rail_entries()[app.rail_index], RailEntry::Gap));
            }
        }
    }

    #[test]
    fn finishing_a_review_says_what_is_open_and_enter_closes_it() {
        let (_tmp, mut app) = sample_app(120);
        let press = |app: &mut App, code| app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        press(&mut app, KeyCode::Char(' '));
        let screen = render_to_string(&app, 120, 35);
        assert!(screen.contains("1 change in 1 file"), "{screen}");
        assert!(screen.contains("1 thread still open"), "{screen}");
        assert!(screen.contains("Not checked here: cargo test"), "{screen}");

        press(&mut app, KeyCode::Char('y'));
        let copied = crate::rex::TEST_CLIPBOARD.take();
        assert!(copied.contains("Reject empty token explicitly."), "{copied}");
        assert!(!app.should_quit);

        // Taking the mark back returns to the review.
        press(&mut app, KeyCode::Char(' '));
        assert_eq!((app.overlay.clone(), app.review_progress().0), (Overlay::None, 0));
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Enter);
        assert!(app.should_quit && app.explicit_quit);
    }

    #[test]
    fn wrapped_finish_summary_stops_above_the_buttons() {
        let (_tmp, mut app) = sample_app(40);
        app.linked_agent_label = Some("Antigravity · session".into());
        app.state.threads[0].status = ThreadStatus::Resolved;
        let mut second = app.state.threads[0].clone();
        second.id = ThreadId::from_index(2);
        app.state.threads.push(second);
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));

        for height in [16, 22] {
            let screen = render_to_string(&app, 40, height);
            let buttons = screen.lines().find(|row| row.contains("Enter  Close review")).unwrap();
            assert_eq!(buttons.trim(), "Enter  Close review    y copy summary", "{screen}");
            if height == 22 {
                assert!(screen.lines().take_while(|row| *row != buttons).any(|row| row.contains("yourself to be sure.")), "{screen}");
            }
        }
    }

    #[test]
    fn hunks_are_named_after_the_symbol_they_change() {
        let (_tmp, mut app) = sample_app(120);
        app.state.brief = None;
        app.view_mode = ViewMode::FullFileDiff;
        // Git names the function above the hunk.
        app.diffs[0].hunks[0].header = "@@ -10,3 +10,3 @@ fn earlier() {".into();
        let screen = render_to_string(&app, 120, 30);
        assert!(screen.contains("fn verify_token ─") && !screen.contains("fn earlier"), "{screen}");
        // Outside every symbol, its name is the best there is.
        app.diffs[0].symbols.clear();
        let screen = render_to_string(&app, 120, 30);
        assert!(screen.contains("fn earlier ─"), "{screen}");
    }

    #[test]
    fn file_shortcuts_follow_the_rail_across_folders_and_filters() {
        for width in [80, 130] {
            let (_tmp, mut app) = sample_app(width);
            let source = app.diffs.remove(0);
            for path in ["src/editor.rs", "src/lib.rs", "src/tui/mod.rs", "src/tui/render.rs"] {
                app.diffs.push(FileDiff {
                    path: path.into(),
                    ..source.clone()
                });
            }
            // The backing list is sorted by importance and path, with the muted
            // fixture from sample_app outside the normal file tree.
            app.diffs.rotate_left(1);
            app.active_file_idx = 0;
            app.focus = Focus::Main;
            let mut brief = app.state.brief.take().unwrap();
            brief.annotations = ["src/tui/mod.rs", "src/lib.rs"]
                .into_iter()
                .map(|file| crate::model::BriefAnnotation {
                    file: file.into(),
                    symbol: None,
                    priority: ReviewSalience::Focus,
                    reason: "Review this file".into(),
                })
                .collect();

            let drive = |app: &mut App, key, path, listed| {
                app.handle_key(KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE));
                assert_eq!(app.active_file().unwrap().path, path, "{width} cols, key {key}");
                if listed {
                    assert!(matches!(
                        app.rail_entries().get(app.rail_index),
                        Some(RailEntry::File { file_idx, .. }) if *file_idx == app.active_file_idx
                    ));
                }
            };

            drive(&mut app, '[', "src/tui/render.rs", true);
            drive(&mut app, '[', "src/tui/mod.rs", true);
            drive(&mut app, '[', "src/tui/mod.rs", true);
            drive(&mut app, ']', "src/tui/render.rs", true);
            drive(&mut app, ']', "src/editor.rs", true);
            drive(&mut app, ']', "src/lib.rs", true);
            drive(&mut app, ']', "src/lib.rs", true);
            assert!(!app.show_muted);
            drive(&mut app, 'M', "src/lib.rs", true);
            drive(&mut app, ']', "Cargo.lock", true);
            drive(&mut app, 'M', "Cargo.lock", false);
            drive(&mut app, '[', "src/lib.rs", true);

            drive(&mut app, '[', "src/editor.rs", true);
            drive(&mut app, '[', "src/tui/render.rs", true);
            app.collapsed_folders.insert("src/tui".into());
            drive(&mut app, ']', "src/editor.rs", true);
            drive(&mut app, '[', "src/editor.rs", true);
            assert!(app.collapsed_folders.contains("src/tui"));
            app.collapsed_folders.insert("src".into());
            drive(&mut app, ']', "src/editor.rs", false);
            app.collapsed_folders.clear();

            // With a brief the rail lists its files first, so the keys visit them first.
            app.state.brief = Some(brief);
            drive(&mut app, 'I', "src/editor.rs", false);
            drive(&mut app, '[', "src/tui/mod.rs", true);
            drive(&mut app, '[', "src/lib.rs", true);
            drive(&mut app, ']', "src/tui/mod.rs", true);
        }
    }

    #[test]
    fn collapsible_folder_tree_and_real_git_scope_branch_commit_pickers() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        let git = |args: &[&str]| {
            let status = git_cmd(root)
                .args(args)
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
            .load_or_create(
                &root.to_string_lossy(),
                repo.vcs,
                None,
                Some(DiffScope::Uncommitted),
            )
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

        let commits = vcs::list_recent_commits(&app.repo, 3).unwrap();
        let expected = format!("{}..{}", commits[2].sha, commits[0].sha);
        for reverse in [false, true] {
            app.handle_key(KeyEvent::new(KeyCode::Char('C'), KeyModifiers::NONE));
            if reverse {
                app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
                app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
            }
            app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
            let picker = render_to_string(&app, 130, 36);
            assert!(picker.contains("Range "), "{picker}");
            for ch in if reverse { "render v2" } else { "initial" }.chars() {
                app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            }
            app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            assert_eq!(app.state.active_ref().as_deref(), Some(expected.as_str()));
            assert_eq!(app.diffs.len(), 2);
            assert!(app.scope_pill_label().contains(".."));
        }
    }

    #[test]
    fn resize_rail_by_drag_and_keys() {
        let (_tmp, mut app) = sample_app_with_source_file(130);
        render_to_string(&app, 130, 36);
        let rail = app.hit_map.borrow().rail_area.unwrap();
        app.handle_mouse(click_left(rail.right() - 1, rail.y));
        app.handle_mouse(drag_left(44, rail.y));
        app.handle_mouse(release_left(44, rail.y));
        render_to_string(&app, 130, 36);
        assert_eq!(app.hit_map.borrow().rail_area.unwrap().width, 45);
        app.handle_key(KeyEvent::new(KeyCode::Char('<'), KeyModifiers::NONE));
        render_to_string(&app, 130, 36);
        assert_eq!(app.hit_map.borrow().rail_area.unwrap().width, 41);
        assert_eq!(app.display.rail_width(75), 27);
    }

    #[test]
    fn mouse_clicks_drive_header_tabs_rail_folders_and_gutter_comment() {
        let (_tmp, mut app) = sample_app_with_source_file(130);
        app.state.brief = None;

        // 1. Render initial view and click `3 ≡` in the header.
        let _ = render_to_string(&app, 130, 36);
        let full_tab = find_hit_rect(&app, |t| matches!(t, ClickTarget::SetView(ViewMode::FullFileDiff)));
        app.handle_mouse(click_left(full_tab.x, full_tab.y));
        assert_eq!(app.view_mode, ViewMode::FullFileDiff);

        // 2. Render FullFileDiff and click the layout control in the header.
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

        // 4. Click a specific code line (row with `+ constant_time_eq`) to select it, then click its gutter (down+up) to open Composer!
        let _ = render_to_string(&app, 130, 36);
        let rows = app.diff_rows();
        let add_row_idx = rows
            .iter()
            .position(|r| {
                matches!(
                    r,
                    DiffRow::Line {
                        kind: DiffLineKind::Add,
                        new_line: Some(11),
                        ..
                    }
                )
            })
            .expect("expected added line 11");
        let line_rect = find_hit_rect(&app, |t| {
            matches!(t, ClickTarget::DiffLineSelect { row_idx } if *row_idx == add_row_idx)
        });
        // Click code body area (past gutter) -> selects that line without opening composer yet.
        app.handle_mouse(click_left(line_rect.x + 20, line_rect.y));
        app.handle_mouse(release_left(line_rect.x + 20, line_rect.y));
        assert_eq!(app.focus, Focus::Main);
        assert_eq!(app.diff_cursor, add_row_idx);
        assert!(app.composer.is_none());

        // Click the line-number gutter to comment.
        let _ = render_to_string(&app, 130, 36);
        let gutter_rect = find_hit_rect(&app, |t| {
            matches!(t, ClickTarget::DiffLineGutter { row_idx, .. } if *row_idx == add_row_idx)
        });
        app.handle_mouse(click_left(gutter_rect.x + 2, gutter_rect.y));
        app.handle_mouse(release_left(gutter_rect.x + 2, gutter_rect.y));
        let comp = app
            .composer
            .as_ref()
            .expect("clicking gutter must open comment composer");
        assert!(matches!(
            &comp.mode,
            ComposerMode::NewThread {
                anchor,
                intent: ThreadIntent::Fix,
                line_kind: Some(DiffLineKind::Add),
            } if anchor.start_line == 11
        ));

        // Click outside the inline editor to dismiss it, then right-click to explain.
        let _ = render_to_string(&app, 130, 36);
        app.handle_mouse(click_left(0, 0));
        assert!(app.composer.is_none());
        let _ = render_to_string(&app, 130, 36);
        let before_explain = app.state.threads.len();
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            ..click_left(line_rect.x + 20, line_rect.y)
        });
        assert!(app.composer.is_none());
        assert_eq!(app.state.threads.len(), before_explain + 1);
        assert_eq!(app.state.threads.last().unwrap().intent, ThreadIntent::Explain);

        assert!(matches!(app.overlay, Overlay::Preview { .. }));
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
        let _ = render_to_string(&app, 130, 36);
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
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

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
        assert!(
            empty_screen.contains("No changed files here."),
            "\n{empty_screen}"
        );
        assert!(empty_screen.contains("Open scope menu"), "\n{empty_screen}");
        assert!(
            empty_screen.contains("Compare against another branch"),
            "\n{empty_screen}"
        );
        assert!(
            empty_screen.contains("Pick a specific commit"),
            "\n{empty_screen}"
        );
    }

    #[test]
    fn rex_dark_and_light_vt_themes_render_cleanly_without_static_badge() {
        let (_tmp, mut app) = sample_app_with_source_file(130);

        let dark_vt = concat!(
            "\x1b]4;0;rgb:1f1f/2525/2727\x1b\\",
            "\x1b]4;1;rgb:dddd/7a7a/7272\x1b\\",
            "\x1b]4;2;rgb:7c7c/bfbf/a0a0\x1b\\",
            "\x1b]4;3;rgb:d2d2/b0b0/7171\x1b\\",
            "\x1b]4;4;rgb:7272/9f9f/c0c0\x1b\\",
            "\x1b]4;5;rgb:a6a6/8f8f/c0c0\x1b\\",
            "\x1b]4;6;rgb:6666/c2c2/b5b5\x1b\\",
            "\x1b]4;7;rgb:a9a9/b7b7/b7b7\x1b\\",
            "\x1b]4;8;rgb:5757/6464/6666\x1b\\",
            "\x1b]4;15;rgb:e5e5/eded/eded\x1b\\"
        );
        app.theme = Theme::from_rex_vt_palette(dark_vt, Some(false)).unwrap();
        assert!(!app.theme.is_light);
        let dark_screen = render_to_string(&app, 130, 36);
        assert!(!dark_screen.lines().next().unwrap().contains("rex-scope"));
        assert!(dark_screen.contains("Symbols   Symbol diff"));

        let light_vt = concat!(
            "\x1b]4;0;rgb:2e2e/3434/4040\x1b\\",
            "\x1b]4;1;rgb:bf/61/6a\x1b\\",
            "\x1b]4;2;rgb:2e/7d/32\x1b\\",
            "\x1b]4;3;rgb:9a/67/00\x1b\\",
            "\x1b]4;4;rgb:03/66/d6\x1b\\",
            "\x1b]4;5;rgb:7b/42/9a\x1b\\",
            "\x1b]4;6;rgb:00/79/6b\x1b\\",
            "\x1b]4;15;rgb:ec/ef/f4\x1b\\"
        );
        app.theme = Theme::from_rex_vt_palette(light_vt, Some(true)).unwrap();
        assert!(app.theme.is_light);

        let backend = TestBackend::new(130, 36);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let buf = terminal.backend().buffer();
        assert_eq!(buf[(1, 0)].bg, Color::Reset);
        let header_row: String = (0..130).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(!header_row.contains("rex-scope"));
    }

    #[test]
    fn outer_panel_and_tab_titles_format_repo_scope_and_active_file() {
        let (_tmp, mut app) = sample_app(120);
        app.state.repo_root = "/Users/dev/Projects/rex-scope".into();
        app.state.scope = DiffScope::Uncommitted;
        assert_eq!(
            app.build_outer_tab_title(),
            "Review: rex-scope (uncommitted)"
        );
        assert_eq!(
            app.build_outer_panel_title(),
            "Review: rex-scope (uncommitted) · auth.rs"
        );

        app.state.scope = DiffScope::Branch;
        app.state.base_ref = Some("main".into());
        assert_eq!(
            app.build_outer_tab_title(),
            "Review: rex-scope (branch vs main)"
        );
        assert_eq!(
            app.build_outer_panel_title(),
            "Review: rex-scope (branch vs main) · auth.rs"
        );
    }

    #[test]
    fn multiline_range_selection_keyboard_and_gutter_drag_and_dual_submit_and_explain_dismiss() {
        let (_tmp, mut app) = sample_app_with_source_file(130);
        app.handle_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE)); // FullFileDiff
        app.handle_key(KeyEvent::new(KeyCode::Char('E'), KeyModifiers::SHIFT)); // Expand all lines

        // Locate L10 and L12 in FullFileDiff.
        let rows = app.diff_rows();
        let row_l10 = rows
            .iter()
            .position(|r| matches!(r, DiffRow::Line { new_line: Some(10), .. }))
            .unwrap();
        let row_l12 = rows
            .iter()
            .position(|r| matches!(r, DiffRow::Line { new_line: Some(12), .. }))
            .unwrap();

        app.focus = Focus::Main;
        app.diff_cursor = row_l10;
        app.selection_anchor = Some(row_l12);
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        assert_eq!(app.diff_cursor, row_l12);
        assert_eq!(app.selected_line_span(), Some((10, 12)));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        app.clear_selection();

        // 1. Keyboard Shift+Down range selection across L10..L12.
        app.focus = Focus::Main;
        app.diff_cursor = row_l10;
        for _ in row_l10..row_l12 {
            app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
        }
        assert_eq!(app.selected_line_span(), Some((10, 12)));

        let range_screen = render_to_string(&app, 130, 36);
        assert!(
            range_screen.contains("lines 10–12"),
            "expected inline range action strip:\n{range_screen}"
        );
        assert!(
            range_screen.contains("c comment") && range_screen.contains("x explain"),
            "expected clickable range action buttons:\n{range_screen}"
        );

        // The editor replaces the action strip below the selected range.
        let range_comment = find_hit_rect(&app, |t| matches!(t, ClickTarget::RangeComment));
        app.handle_mouse(click_left(range_comment.x + 1, range_comment.y));
        assert!(app.composer.is_some());
        for ch in "Check whole verify_token body.".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let comp_screen = render_to_string(&app, 130, 36);
        let rows: Vec<_> = comp_screen.lines().collect();
        let field = rows.iter().position(|row| row.contains("lines 10–12")).unwrap();
        assert!(rows[field - 1].contains("12"), "{comp_screen}");
        assert!(rows[field + 2].contains("Check whole verify_token body."));
        assert!(!comp_screen.contains("Esc clear"));

        // Submit with Enter -> saved as Draft (NOT sent yet).
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let draft = app.state.threads.last().unwrap();
        assert_eq!(draft.status, ThreadStatus::Draft);
        assert_eq!(draft.anchor.start_line, 10);
        assert_eq!(draft.anchor.end_line, 12);

        // 2. Mouse gutter drag across L20..L22 -> open composer -> Ctrl+Enter sends immediately!
        let rows2 = app.diff_rows();
        let row_l20 = rows2
            .iter()
            .position(|r| matches!(r, DiffRow::Line { new_line: Some(20), .. }))
            .unwrap();
        let row_l22 = rows2
            .iter()
            .position(|r| matches!(r, DiffRow::Line { new_line: Some(22), .. }))
            .unwrap();
        app.diff_cursor = row_l20;
        let _ = render_to_string(&app, 130, 36);
        let g20 = find_hit_rect(&app, |t| {
            matches!(t, ClickTarget::DiffLineGutter { row_idx, .. } if *row_idx == row_l20)
        });
        let g22 = find_hit_rect(&app, |t| {
            matches!(t, ClickTarget::DiffLineGutter { row_idx, .. } if *row_idx == row_l22)
        });
        app.handle_mouse(click_left(g20.x + 1, g20.y));
        app.handle_mouse(drag_left(g22.x + 1, g22.y));
        app.handle_mouse(release_left(g22.x + 1, g22.y));
        assert!(app.composer.is_none(), "drag should keep selection open instead of opening composer on mouseup");
        assert_eq!(app.selected_line_span(), Some((20, 22)));

        // Ctrl+Enter without a linked agent must not silently copy or mark sent.
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        for ch in "Inline helper cleanup.".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL));
        let sent_thread = app.state.threads.last().unwrap();
        assert_eq!(sent_thread.status, ThreadStatus::Draft);
        assert!(crate::rex::TEST_CLIPBOARD.take().is_empty());
        assert_eq!(sent_thread.anchor.start_line, 20);
        assert_eq!(sent_thread.anchor.end_line, 22);
        assert!(matches!(app.overlay, Overlay::Preview { .. }));
        app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert!(crate::rex::TEST_CLIPBOARD.take().contains("Inline helper cleanup."));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        // 3. Explained instant Explain thread shows reply + clickable `[✕ Dismiss (a)]`.
        app.state.threads.push(ReviewThread {
            review_note: None,
            id: ThreadId::from_index(99),
            anchor: ThreadAnchor {
                kind: crate::model::AnchorKind::Lines,
                file: "src/auth.rs".into(),
                symbol_path: Some("verify_token".into()),
                start_line: 10,
                end_line: 12,
                hunk_hash: "hunk-verify".into(),
                snippet: "verify_token".into(),
                context_before: Vec::new(),
                context_after: Vec::new(),
                file_sha: Some("sha-auth".into()),
            },
            intent: ThreadIntent::Explain,
            status: ThreadStatus::Explained,
            body: "Explain this code concisely without editing files.".into(),
            suggestion: None,
            drift: None,
            auto_submit: false,
            visibility: crate::model::ThreadVisibility::Private,
            host_ref: None,
            round: 2,
            created_at: 1_700_000_100,
            replies: vec![ThreadReply {
                author: ReplyAuthor::Agent,
                body: "Compares token bytes in constant time to prevent timing leaks.".into(),
                round: 2,
                created_at: 1_700_000_105,
                file_sha: Some("sha-auth".into()),
            }],
        });
        app.diff_cursor = row_l12;
        let explained_screen = render_to_string(&app, 130, 36);
        assert!(
            explained_screen.contains("Compares token bytes in constant time"),
            "expected agent explanation:\n{explained_screen}"
        );
        assert!(
            explained_screen.contains("a dismiss"),
            "expected dismiss action on explained card:\n{explained_screen}"
        );
        let dismiss_rect = find_hit_rect(&app, |t| {
            matches!(t, ClickTarget::DismissThread(tid) if tid == "T99")
        });
        app.handle_mouse(click_left(dismiss_rect.x + 1, dismiss_rect.y));
        let t99 = app.state.threads.iter().find(|t| t.id.as_str() == "T99").unwrap();
        assert_eq!(t99.status, ThreadStatus::Resolved);
    }

    #[test]
    fn brief_salience_focus_and_low_are_separate_from_reviewed_and_steps_are_clickable() {
        let (_tmp, mut app) = sample_app_with_source_file(130);
        // Add a second non-muted file marked Low salience.
        app.diffs.insert(
            1,
            FileDiff {
                path: "src/types.rs".into(),
                old_path: None,
                status: FileStatus::Modified,
                importance: FileImportance::Source,
                muted: false,
                binary: false,
                added: 2,
                deleted: 2,
                file_sha: "sha-types".into(),
                hunks: vec![],
                symbols: vec![],
            },
        );
        app.state.brief = Some(ReviewBrief {
            summary: "Hardened auth checks.".into(),
            steps: vec![
                BriefStep {
                    group: None,
                    file: "src/auth.rs".into(),
                    symbol: Some("verify_token".into()),
                    note: "Inspect timing-safe comparison".into(),
                },
                BriefStep {
                    group: None,
                    file: "src/types.rs".into(),
                    symbol: None,
                    note: "Check renamed type aliases".into(),
                },
            ],
            annotations: vec![
                BriefAnnotation {
                    file: "src/auth.rs".into(),
                    symbol: Some("verify_token".into()),
                    priority: ReviewSalience::Focus,
                    reason: "Security critical verification path".into(),
                },
                BriefAnnotation {
                    file: "src/types.rs".into(),
                    symbol: None,
                    priority: ReviewSalience::Low,
                    reason: "Mechanical type rename ripple".into(),
                },
            ],
            risks: vec![],
            checks_run: vec![],
            updated_at: 1_700_000_000,
        });

        // Low-salience file must NEVER be marked reviewed automatically.
        assert!(!app.is_file_reviewed(&app.diffs[1]));

        let screen = render_to_string(&app, 130, 36);
        let rows: Vec<&str> = screen.lines().collect();
        let row = |text: &str| rows.iter().position(|r| r.contains(text)).expect(text);
        assert!(row("  Start here") < row("· src/auth.rs"), "{screen}");
        assert!(row("· src/auth.rs") < row("  Skim"), "{screen}");
        assert!(row("  Skim") < row("· src/types.rs"), "low priority is not reviewed:\n{screen}");
        assert!(screen.contains("Start here  Security critical verification path"), "{screen}");

        // Press `I` to filter rail to Focus-only files (`types.rs` hidden), then `I` again to restore.
        app.handle_key(KeyEvent::new(KeyCode::Char('I'), KeyModifiers::SHIFT));
        assert!(app.focus_only);
        let focus_screen = render_to_string(&app, 130, 36);
        assert!(focus_screen.contains("auth.rs"));
        assert!(!focus_screen.contains("types.rs"));
        app.handle_key(KeyEvent::new(KeyCode::Char('I'), KeyModifiers::SHIFT));
        assert!(!app.focus_only);

        // Expand Brief and click Step 1 (`src/auth.rs:verify_token`) to jump & expand it!
        app.brief_expanded = true;
        app.active_file_idx = 1; // start on types.rs
        let _ = render_to_string(&app, 130, 36);
        let step0_rect = find_hit_rect(&app, |t| matches!(t, ClickTarget::JumpBriefStep(0)));
        app.handle_mouse(click_left(step0_rect.x + 2, step0_rect.y));
        assert_eq!(app.active_file().unwrap().path, "src/auth.rs");
        assert!(app.is_active_symbol_expanded());
    }

    #[test]
    fn quick_search_two_modes_case_changed_only_and_jump_to_line() {
        let (tmp, mut app) = sample_app_with_source_file(130);
        fs::write(tmp.path().join("README.md"), "# Rex Scope\n").unwrap();
        app.repo_files_cache = Some(vec!["README.md".into(), "src/auth.rs".into()]);

        // 1. Ctrl+P opens Files mode and finds both changed symbols and untracked/other repo files.
        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        assert!(matches!(
            app.overlay,
            Overlay::QuickSearch(QuickSearchState {
                mode: SearchMode::Files,
                ..
            })
        ));
        for ch in "README".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let files_screen = render_to_string(&app, 130, 36);
        assert!(files_screen.contains("Files   Content"), "\n{files_screen}");
        assert!(files_screen.contains("README.md"), "\n{files_screen}");

        // 2. Press Tab to switch to Content mode, clear query, type `CONSTANT_TIME`.
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        for _ in 0..6 {
            app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        }
        for ch in "CONSTANT_TIME".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let content_ci = render_to_string(&app, 130, 36);
        assert!(
            content_ci.contains("1 match in 1 file"),
            "expected case-insensitive content match count:\n{content_ci}"
        );
        assert!(content_ci.contains("src/auth.rs (1)"), "\n{content_ci}");
        assert!(content_ci.contains("Aa") && content_ci.contains("Changed only"));

        // Click the `Aa` toggle -> case-sensitive search should now yield 0 matches for uppercase `CONSTANT_TIME`.
        let aa_rect = find_hit_rect(&app, |t| matches!(t, ClickTarget::QuickSearchToggleCase));
        app.handle_mouse(click_left(aa_rect.x + 1, aa_rect.y));
        let content_cs = render_to_string(&app, 130, 36);
        assert!(
            content_cs.contains("No matching lines."),
            "case-sensitive search should reject mismatched case:\n{content_cs}"
        );

        // Toggle `[Aa]` back off, click `[Changed only]`, then press Enter to jump to L11!
        app.handle_mouse(click_left(aa_rect.x + 1, aa_rect.y));
        let _ = render_to_string(&app, 130, 36);
        let chg_rect = find_hit_rect(&app, |t| matches!(t, ClickTarget::QuickSearchToggleChangedOnly));
        app.handle_mouse(click_left(chg_rect.x + 1, chg_rect.y));
        let content_chg = render_to_string(&app, 130, 36);
        assert!(content_chg.contains("1 match in 1 file"), "\n{content_chg}");

        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.overlay, Overlay::None);
        assert_eq!(app.view_mode, ViewMode::FullFileDiff);
        let cur_row = &app.diff_rows()[app.diff_cursor];
        assert!(matches!(cur_row, DiffRow::Line { new_line: Some(11), .. }));
    }

    #[test]
    fn agent_picker_human_readable_display_and_lsp_hover_overlay_render_and_jump() {
        let (_tmp, mut app) = sample_app_with_source_file(130);
        app.linked_agent_label = Some("antigravity · Create Rex code review plugin".into());

        // Header shows human-readable agent name (no raw hex block id!), cleanly truncated with ellipsis.
        let header = render_to_string(&app, 150, 36);
        let header_row = header.lines().next().unwrap_or("");
        assert!(
            header_row.contains("Antigravity replied"),
            "expected human-readable agent label in header:\n{header_row}"
        );
        assert!(
            !header_row.contains("3058c816"),
            "header should not show raw block id when human-readable label is known:\n{header_row}"
        );

        // Open AgentPicker with mock panes and a queued thread.
        app.state.threads[0].status = ThreadStatus::Queued;
        let panes = vec![
            AgentPane {
                block_id: "blk-agent-3058c816".into(),
                label: "shell".into(),
                program: "agy".into(),
                app: Some("antigravity".into()),
                title: Some("Create Rex code review plugin".into()),
                cwd: Some("/Users/dev/Projects/rex-scope".into()),
                status: AgentActivity::Idle,
            },
            AgentPane {
                block_id: "blk-other-abcdef12".into(),
                label: "shell".into(),
                program: "claude".into(),
                app: None,
                title: None,
                cwd: Some("/Users/dev/Projects/maturin".into()),
                status: AgentActivity::Working,
            },
        ];
        app.overlay = Overlay::AgentPicker {
            selected: 1,
            panes,
        };
        let picker_screen = render_to_string(&app, 130, 36);
        assert!(
            picker_screen.contains("antigravity · Create Rex code review plugin"),
            "\n{picker_screen}"
        );
        assert!(picker_screen.contains("claude (maturin)"), "\n{picker_screen}");
        assert!(picker_screen.contains("#3058c816"), "\n{picker_screen}");
        assert!(
            picker_screen.contains("f  Send 1 queued thread now"),
            "\n{picker_screen}"
        );

        // Press Enter to select the second agent (`claude (maturin)`).
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.overlay, Overlay::None);
        assert_eq!(
            app.state.rex.agent_block_id.as_deref(),
            Some("blk-other-abcdef12")
        );
        assert_eq!(app.linked_agent_label.as_deref(), Some("claude (maturin)"));

        // LspHover overlay renders docs + references and Enter jumps to reference line!
        app.overlay = Overlay::LspHover {
            info: HoverInfo {
                server_name: "rust-analyzer".into(),
                signature_and_docs: "pub fn verify_token(tok: &str) -> bool\nConstant-time compare."
                    .into(),
                references: vec![LspLocation {
                    file: "src/auth.rs".into(),
                    line: 21,
                    col: 8,
                }],
            },
            selected_ref: 0,
            scroll: 0,
        };
        let hover_screen = render_to_string(&app, 130, 36);
        assert!(hover_screen.contains("LSP Hover · rust-analyzer"), "\n{hover_screen}");
        assert!(hover_screen.contains("Constant-time compare."), "\n{hover_screen}");
        assert!(hover_screen.contains("References (1)"), "\n{hover_screen}");
        assert!(hover_screen.contains("src/auth.rs:21:8"), "\n{hover_screen}");

        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.overlay, Overlay::None);
        assert_eq!(app.view_mode, ViewMode::FullFileDiff);
        let cur_row = &app.diff_rows()[app.diff_cursor];
        assert!(matches!(cur_row, DiffRow::Line { new_line: Some(21), .. }));
    }

    #[test]
    fn quick_open_repo_files_survive_refresh_in_last_commit_and_empty_uncommitted() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let run_git = |args: &[&str]| {
            let status = git_cmd(root)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };

        run_git(&["init", "-b", "main"]);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {\n    println!(\"v1\");\n}\n").unwrap();
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "initial"]);

        std::fs::write(
            root.join("src/main.rs"),
            "fn main() {\n    println!(\"v2\");\n    println!(\"v3\");\n}\n",
        )
        .unwrap();
        run_git(&["add", "src/main.rs"]);
        run_git(&["commit", "-m", "update main"]);

        let repo = RepoContext {
            root: root.to_path_buf(),
            vcs: VcsKind::Git,
            default_branch: Some("main".into()),
        };
        let state_tmp = tempfile::tempdir().unwrap();
        let store = Store::with_root(state_tmp.path().to_path_buf());
        let mut state = store
            .load_or_create(
                &root.to_string_lossy(),
                VcsKind::Git,
                None,
                Some(DiffScope::LastCommit),
            )
            .unwrap();
        state.scope = DiffScope::LastCommit;
        store.save(&state).unwrap();
        let diffs = crate::vcs::load_diffs(&repo, DiffScope::LastCommit, None, None).unwrap();
        let mut app = App::new(repo, store, state, diffs, None, 130, &LaunchOptions::default());

        // Bug 1a: in last-commit, Ctrl+P searching Cargo.toml must find the unchanged repo file,
        // even after a background reload_all(false).
        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        app.reload_all(false);
        for ch in "Cargo.toml".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let hits = app.quick_file_hits("Cargo.toml");
        assert!(
            hits.iter()
                .any(|h| matches!(h, FileSearchHit::RepoFile { path } if path == "Cargo.toml")),
            "expected Cargo.toml in quick_file_hits after reload_all, got {hits:?}"
        );

        // Opening Cargo.toml displays its full contents read-only and survives reload_all(false).
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.active_file().map(|f| f.path.as_str()), Some("Cargo.toml"));
        assert_eq!(app.view_mode, ViewMode::FullFileDiff);
        let screen = render_to_string(&app, 130, 30);
        assert!(screen.contains("not in this review"), "\n{screen}");
        assert!(screen.contains("name = \"demo\""), "\n{screen}");

        app.reload_all(false);
        assert_eq!(
            app.active_file().map(|f| f.path.as_str()),
            Some("Cargo.toml"),
            "background reload must not evict an open unchanged repo file"
        );
        // Searching Cargo.toml again while it is open must still find it.
        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        assert!(
            app.quick_file_hits("Cargo.toml")
                .iter()
                .any(|h| matches!(h, FileSearchHit::RepoFile { path } if path == "Cargo.toml")),
            "already-open transient repo file must remain searchable in Quick Open"
        );
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        // Bug 1b: in empty uncommitted scope, opening Ctrl+P and running reload_all(false)
        // must keep [repo] files visible (never dropping to 0 hits).
        app.state.scope = DiffScope::Uncommitted;
        app.transient_paths.clear();
        app.reload_all(false);
        assert!(app.diffs.is_empty());

        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        assert!(
            !app.quick_file_hits("").is_empty(),
            "empty uncommitted Ctrl+P must list repo files"
        );
        app.reload_all(false);
        app.reload_all(false);
        let hits_after_refresh = app.quick_file_hits("");
        assert!(
            hits_after_refresh
                .iter()
                .any(|h| matches!(h, FileSearchHit::RepoFile { path } if path == "Cargo.toml")),
            "repo files must not vanish after background refresh in empty uncommitted scope"
        );
    }

    #[test]
    fn multiline_selection_survives_refresh_in_unified_and_split_and_idle_reload_does_not_rewrite_state() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let run_git = |args: &[&str]| {
            let status = git_cmd(root)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };

        run_git(&["init", "-b", "main"]);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/main.rs"),
            "fn main() {\n    let a = 1;\n    let b = 2;\n    let c = 3;\n}\n",
        )
        .unwrap();
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "initial"]);

        std::fs::write(
            root.join("src/main.rs"),
            "fn main() {\n    let a = 10;\n    let b = 20;\n    let c = 30;\n}\n",
        )
        .unwrap();
        run_git(&["add", "src/main.rs"]);
        run_git(&["commit", "-m", "update"]);

        let repo = RepoContext {
            root: root.to_path_buf(),
            vcs: VcsKind::Git,
            default_branch: Some("main".into()),
        };
        let state_tmp = tempfile::tempdir().unwrap();
        let state_dir = state_tmp.path().to_path_buf();
        let store = Store::with_root(state_dir.clone());
        let state = store
            .load_or_create(
                &root.to_string_lossy(),
                VcsKind::Git,
                None,
                Some(DiffScope::LastCommit),
            )
            .unwrap();
        let review_id = state.id.as_str().to_string();
        let diffs = crate::vcs::load_diffs(&repo, DiffScope::LastCommit, None, None).unwrap();
        let mut app = App::new(repo, store, state, diffs, None, 130, &LaunchOptions::default());

        // Idle reload_all(false) must NOT rewrite the state file (prevents infinite watcher loop).
        let state_path = std::fs::read_dir(&state_dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path().join(format!("{review_id}.json")))
            .find(|p| p.is_file())
            .expect("review state file exists on disk");
        let mtime_before = std::fs::metadata(&state_path).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        app.reload_all(false);
        let mtime_after = std::fs::metadata(&state_path).unwrap().modified().unwrap();
        assert_eq!(
            mtime_before, mtime_after,
            "idle reload_all(false) must not rewrite ReviewState to disk"
        );
        assert!(!app.disk_shared_state_differs());

        // A mark from another viewer must invalidate the displayed progress.
        assert_eq!(app.review_progress(), (0, 1, 0));
        let mut external = app.store.as_ref().unwrap().load_by_id(&review_id).unwrap();
        let file = app.active_file().unwrap();
        let sym = &file.symbols[0];
        external.mark_reviewed(
            crate::model::review_key(&file.path, Some(&sym.id)),
            sym.span_hash.clone(),
        );
        app.store.as_ref().unwrap().save(&external).unwrap();
        app.reload_all(false);
        assert_eq!(app.review_progress(), (1, 1, 100));

        // Unified FullDiff: position on line 4 (`let c = 30;`), Shift+Up twice -> lines 2..=4.
        app.open_in_full_file_at(4);
        assert_eq!(app.diff_layout, DiffLayout::Unified);
        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
        let range_before = app.active_selection_range();
        assert!(range_before.is_some());

        // Background refresh must preserve the multi-line range!
        app.reload_all(false);
        assert_eq!(app.active_selection_range(), range_before);
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        let composer = app.composer.as_ref().expect("composer open in Unified");
        match &composer.mode {
            ComposerMode::NewThread { anchor, .. } => {
                assert!(
                    anchor.end_line > anchor.start_line,
                    "Unified range collapsed after refresh: {anchor:?}"
                );
            }
            other => panic!("unexpected composer mode: {other:?}"),
        }
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        // Split FullDiff: switch to Split, position on line 4, Shift+Up twice, reload_all(false), press c.
        app.handle_key(KeyEvent::new(KeyCode::Char('|'), KeyModifiers::NONE));
        assert_eq!(app.diff_layout, DiffLayout::Split);
        app.open_in_full_file_at(4);
        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
        let split_range_before = app.active_selection_range();
        assert!(split_range_before.is_some());

        app.reload_all(false);
        assert_eq!(app.active_selection_range(), split_range_before);
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        let composer = app.composer.as_ref().expect("composer open in Split");
        match &composer.mode {
            ComposerMode::NewThread { anchor, .. } => {
                assert!(
                    anchor.end_line > anchor.start_line,
                    "Split range collapsed after refresh: {anchor:?}"
                );
            }
            other => panic!("unexpected composer mode: {other:?}"),
        }
    }

    #[test]
    fn outer_titles_track_empty_scope_file_switch_and_isolate_review_block_id() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let run_git = |args: &[&str]| {
            let status = git_cmd(root)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };

        run_git(&["init", "-b", "main"]);
        std::fs::create_dir_all(root.join("src/tui")).unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(root.join("src/tui/render.rs"), "pub fn draw() {}\n").unwrap();
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "initial"]);

        std::fs::write(root.join("src/main.rs"), "fn main() { let _ = 1; }\n").unwrap();
        std::fs::write(root.join("src/tui/render.rs"), "pub fn draw() { let _ = 2; }\n").unwrap();
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "touch both"]);

        let repo = RepoContext {
            root: root.to_path_buf(),
            vcs: VcsKind::Git,
            default_branch: Some("main".into()),
        };
        let state_tmp = tempfile::tempdir().unwrap();
        let store = Store::with_root(state_tmp.path().to_path_buf());
        let mut state = store
            .load_or_create(
                &root.to_string_lossy(),
                VcsKind::Git,
                None,
                Some(DiffScope::LastCommit),
            )
            .unwrap();
        state.scope = DiffScope::LastCommit;
        state.rex.review_block_id = Some("block:pane-A".into());
        store.save(&state).unwrap();

        let rex_a = crate::rex::RexClient {
            rex_bin: std::path::PathBuf::from("rex"),
            current_block: Some("block:pane-A".into()),
        };
        let diffs = crate::vcs::load_diffs(&repo, DiffScope::LastCommit, None, None).unwrap();
        let mut app = App::new(
            repo,
            store,
            state,
            diffs,
            Some(rex_a),
            130,
            &LaunchOptions::default(),
        );
        let repo_name = root.file_name().unwrap().to_string_lossy().to_string();

        // Simulate a second temporary rex-scope instance overwriting review_block_id & scope on disk.
        let mut disk = app
            .store
            .as_ref()
            .unwrap()
            .load_by_id(app.state.id.as_str())
            .unwrap();
        disk.rex.review_block_id = Some("block:dead-temp-B".into());
        disk.scope = DiffScope::Branch;
        app.store.as_ref().unwrap().save(&disk).unwrap();

        app.reload_all(false);
        assert_eq!(
            app.review_block_id(),
            Some("block:pane-A"),
            "live process must always target its own REX_BLOCK, never a stale disk block_id"
        );
        let prev_rex = app.rex.take();
        app.rex = Some(crate::rex::RexClient {
            rex_bin: std::path::PathBuf::from("rex"),
            current_block: None,
        });
        assert_eq!(
            app.review_block_id(),
            None,
            "unset REX_BLOCK must not fall back to persisted review_block_id"
        );
        app.rex = prev_rex;
        assert_eq!(
            app.state.scope,
            DiffScope::LastCommit,
            "background reload must not let another instance clobber this pane's active scope"
        );

        // Switch to empty uncommitted scope -> title must drop file name and show uncommitted.
        app.state.scope = DiffScope::Uncommitted;
        app.reload_all(false);
        assert!(app.diffs.is_empty());
        assert_eq!(
            app.build_outer_panel_title(),
            format!("Review: {repo_name} (uncommitted)")
        );
        assert_eq!(
            app.build_outer_tab_title(),
            format!("Review: {repo_name} (uncommitted)")
        );

        // Switch back to last-commit and click src/tui/render.rs -> title must update to render.rs.
        app.state.scope = DiffScope::LastCommit;
        app.reload_all(false);
        let render_idx = app
            .diffs
            .iter()
            .position(|d| d.path == "src/tui/render.rs")
            .unwrap();
        let _ = render_to_string(&app, 130, 30);
        let rect = find_hit_rect(&app, |t| {
            matches!(t, ClickTarget::RailFileSelect { file_idx, .. } if *file_idx == render_idx)
        });
        app.handle_mouse(click_left(rect.x + 2, rect.y));
        assert_eq!(
            app.active_file().map(|f| f.path.as_str()),
            Some("src/tui/render.rs")
        );
        assert_eq!(
            app.build_outer_panel_title(),
            format!("Review: {repo_name} (last commit) · render.rs")
        );
    }

    #[test]
    fn lsp_go_to_definition_identifier_extraction_cross_file_unchanged_jump_and_jump_back() {
        // 1. Identifier extraction skips keywords/comments/strings and ranks reference targets first.
        let cands = crate::tui::extract_line_identifier_candidates(
            "    let theme = Theme::from_rex_vt_palette(&vt, \"ignored\"); // comment_ident",
        );
        let names: Vec<&str> = cands.iter().map(|(n, _)| n.as_str()).collect();
        assert!(!names.contains(&"let"));
        assert!(!names.contains(&"ignored"));
        assert!(!names.contains(&"comment_ident"));
        assert_eq!(names[0], "from_rex_vt_palette");
        assert!(names.contains(&"Theme"));

        let use_cands = crate::tui::extract_line_identifier_candidates("use crate::lsp::HoverInfo;");
        assert_eq!(use_cands[0].0, "HoverInfo");

        // 2. End-to-end `gd` jump from a changed file reference into an UNCHANGED repo file + Ctrl+T back.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let run_git = |args: &[&str]| {
            let status = git_cmd(root)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };

        run_git(&["init", "-b", "main"]);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/defs.rs"),
            "// definitions\npub struct Target;\n\npub fn compute_answer() -> u32 {\n    42\n}\n",
        )
        .unwrap();
        std::fs::write(root.join("src/main.rs"), "mod defs;\nfn main() {}\n").unwrap();
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "initial"]);

        std::fs::write(
            root.join("src/main.rs"),
            "mod defs;\nfn main() {\n    let ans = defs::compute_answer();\n    println!(\"{ans}\");\n}\n",
        )
        .unwrap();
        run_git(&["add", "src/main.rs"]);
        run_git(&["commit", "-m", "call compute_answer"]);

        let repo = RepoContext {
            root: root.to_path_buf(),
            vcs: VcsKind::Git,
            default_branch: Some("main".into()),
        };
        let state_tmp = tempfile::tempdir().unwrap();
        let store = Store::with_root(state_tmp.path().to_path_buf());
        let state = store
            .load_or_create(
                &root.to_string_lossy(),
                VcsKind::Git,
                None,
                Some(DiffScope::LastCommit),
            )
            .unwrap();
        let diffs = crate::vcs::load_diffs(&repo, DiffScope::LastCommit, None, None).unwrap();
        let mut app = App::new(repo, store, state, diffs, None, 130, &LaunchOptions::default());

        let mock_py = r#"
import json, sys

def read_msg():
    cl = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        s = line.decode('utf-8', errors='replace').strip()
        if not s:
            if cl is not None:
                break
            continue
        if s.lower().startswith('content-length:'):
            cl = int(s.split(':', 1)[1].strip())
    return json.loads(sys.stdin.buffer.read(cl).decode('utf-8'))

def send_msg(obj):
    data = json.dumps(obj).encode('utf-8')
    sys.stdout.buffer.write(f"Content-Length: {len(data)}\r\n\r\n".encode('ascii') + data)
    sys.stdout.buffer.flush()

root_uri = ""
while True:
    msg = read_msg()
    if msg is None:
        break
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        root_uri = msg["params"]["rootUri"]
        send_msg({"jsonrpc": "2.0", "id": rid, "result": {"capabilities": {"definitionProvider": True}}})
    elif m == "textDocument/definition":
        pos = msg["params"]["position"]
        if pos["line"] == 2:
            send_msg({
                "jsonrpc": "2.0",
                "id": rid,
                "result": [{
                    "targetUri": root_uri + "/src/defs.rs",
                    "targetSelectionRange": {"start": {"line": 3, "character": 7}, "end": {"line": 3, "character": 21}}
                }]
            })
        else:
            send_msg({
                "jsonrpc": "2.0",
                "id": rid,
                "result": [
                    {"uri": root_uri + "/src/defs.rs", "range": {"start": {"line": 1, "character": 11}, "end": {"line": 1, "character": 17}}},
                    {"uri": root_uri + "/src/defs.rs", "range": {"start": {"line": 3, "character": 7}, "end": {"line": 3, "character": 21}}}
                ]
            })
    elif m == "shutdown":
        send_msg({"jsonrpc": "2.0", "id": rid, "result": None})
    elif m == "exit":
        break
"#;
        let client = crate::lsp::LspClient::from_command(
            "mock-rust-analyzer",
            "python3",
            &["-u", "-c", mock_py],
            root,
        )
        .expect("spawn mock lsp");
        app.lsp.servers().insert_client_for_test("rust", root, client);
        let wait_for_answer = |app: &mut App| {
            assert!(app.status_message.as_ref().unwrap().starts_with("Waiting for rust-analyzer"));
            while !app.poll_lsp() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };

        // Open src/main.rs line 3 (`let ans = defs::compute_answer();`) and press `g` then `d`.
        app.open_in_full_file_at(3);
        app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
        assert!(app.pending_g);
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        assert!(!app.pending_g);
        wait_for_answer(&mut app);

        assert_eq!(app.active_file().map(|f| f.path.as_str()), Some("src/defs.rs"));
        assert!(app.transient_paths.contains("src/defs.rs"));
        assert_eq!(app.view_mode, ViewMode::FullFileDiff);
        let cur_row = &app.diff_rows()[app.diff_cursor];
        assert!(
            matches!(cur_row, DiffRow::Line { new_line: Some(4), .. }),
            "expected cursor on src/defs.rs:4, got {cur_row:?}"
        );
        let header = render_to_string(&app, 130, 30);
        assert!(header.contains("← back"), "\n{header}");

        // Press Ctrl+T to jump back to src/main.rs:3!
        app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));
        assert_eq!(app.active_file().map(|f| f.path.as_str()), Some("src/main.rs"));
        let back_row = &app.diff_rows()[app.diff_cursor];
        assert!(
            matches!(back_row, DiffRow::Line { new_line: Some(3), .. }),
            "expected jump back to src/main.rs:3, got {back_row:?}"
        );

        // Multi-definition picker (F12 on line 2 returns 2 definitions -> overlay renders & Enter jumps).
        app.open_in_full_file_at(2);
        // An answer is dropped after the reviewer moves on, and Esc cancels the request.
        app.handle_key(KeyEvent::new(KeyCode::F(12), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        wait_for_answer(&mut app);
        assert!(app.overlay == Overlay::None && app.status_message.is_none());
        app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::F(12), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.lsp.waiting() && app.status_message.is_none());
        assert_eq!(app.view_mode, ViewMode::FullFileDiff);

        app.handle_key(KeyEvent::new(KeyCode::F(12), KeyModifiers::NONE));
        wait_for_answer(&mut app);
        assert!(matches!(app.overlay, Overlay::LspDefinitions { .. }));
        let def_screen = render_to_string(&app, 130, 30);
        assert!(def_screen.contains("Go to Definition"), "\n{def_screen}");
        assert!(def_screen.contains("src/defs.rs:2:11"), "\n{def_screen}");
        assert!(def_screen.contains("src/defs.rs:4:7"), "\n{def_screen}");
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.overlay, Overlay::None);
        assert_eq!(app.active_file().map(|f| f.path.as_str()), Some("src/defs.rs"));
        let jumped_row = &app.diff_rows()[app.diff_cursor];
        assert!(matches!(jumped_row, DiffRow::Line { new_line: Some(4), .. }));
    }

    #[test]
    fn footer_status_bar_dims_normal_messages_while_preserving_warning_and_error_visibility() {
        let (_tmp, mut app) = sample_app(120);
        let rex_dark = "\x1b]4;0;rgb:1f1f/2525/2727\x1b\\\x1b]4;1;rgb:dddd/7a7a/7272\x1b\\\x1b]4;2;rgb:7c7c/bfbf/a0a0\x1b\\\x1b]4;3;rgb:d2d2/b0b0/7171\x1b\\\x1b]4;4;rgb:7272/9f9f/c0c0\x1b\\\x1b]4;5;rgb:a6a6/8f8f/c0c0\x1b\\\x1b]4;6;rgb:6666/c2c2/b5b5\x1b\\\x1b]4;7;rgb:c8c8/d3d3/d3d3\x1b\\";
        app.theme = crate::theme::Theme::from_rex_vt_palette(rex_dark, Some(false)).unwrap();

        let render_footer_buf = |app: &App| -> ratatui::buffer::Buffer {
            let backend = TestBackend::new(110, 24);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|f| draw(f, app)).unwrap();
            terminal.backend().buffer().clone()
        };

        let footer_y = 23u16;
        let row_right = 110u16 - 2;

        // Baseline hints on the left stay anchored when a status message appears on the right.
        app.clear_status();
        let baseline_footer = render_to_string(&app, 110, 24)
            .lines()
            .last()
            .unwrap()
            .to_owned();
        let baseline_hints = baseline_footer.trim_end();

        // Routine status text renders on the right in secondary foreground without a severity marker.
        let info = "No agent brief attached yet.";
        app.show_status(info.into());
        let with_info_footer = render_to_string(&app, 110, 24)
            .lines()
            .last()
            .unwrap()
            .to_owned();
        assert!(
            with_info_footer.starts_with(baseline_hints),
            "action hints shifted when status appeared:\n{baseline_footer}\n{with_info_footer}"
        );
        let buf_info = render_footer_buf(&app);
        let info_x = row_right - info.len() as u16;
        assert_eq!(buf_info[(info_x, footer_y)].symbol(), "N");
        assert_eq!(buf_info[(info_x, footer_y)].fg, app.theme.text_dim);

        // Warning message uses changed_fg on the right.
        let warn = "Agent busy; queued thread.";
        app.show_warning(warn.into());
        let buf_warn = render_footer_buf(&app);
        let warn_x = row_right - (3 + warn.len() as u16);
        assert_eq!(buf_warn[(warn_x, footer_y)].symbol(), "!");
        assert_eq!(buf_warn[(warn_x, footer_y)].fg, app.theme.changed_fg);
        assert_eq!(buf_warn[(warn_x + 3, footer_y)].fg, app.theme.changed_fg);

        // Error message uses deleted_fg on the right.
        let err = "Diff reload error: failed";
        app.show_error(err.into());
        let buf_err = render_footer_buf(&app);
        let err_x = row_right - (3 + err.len() as u16);
        assert_eq!(buf_err[(err_x, footer_y)].symbol(), "✕");
        assert_eq!(buf_err[(err_x, footer_y)].fg, app.theme.deleted_fg);
        assert_eq!(buf_err[(err_x + 3, footer_y)].fg, app.theme.deleted_fg);
    }

    #[test]
    fn live_actions_respect_review_modes_and_share_keyboard_state() {
        use crate::tui::actions::Action;
        let (_tmp, mut app) = sample_app(88);
        app.focus = Focus::Main;
        app.view_mode = ViewMode::FullFileDiff;
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let press = |ch| key(KeyCode::Char(ch));
        let blocked = |app: &mut App| {
            for action in [Action::Threads, Action::ToggleThreads, Action::ToggleNotes] {
                assert!(app.apply_action(action).is_err());
            }
            assert!(!app.inline_threads.hidden && !app.guidance.visible);
        };
        assert!(app.apply_action(Action::ToggleNotes).is_err());
        app.state.agent_notes.push(crate::model::AgentNote {
            id: "N1".into(),
            anchor: app.state.threads[0].anchor.clone(),
            kind: crate::model::NoteKind::Risk,
            evidence: None,
            body: "Check boundary".into(),
            dismissed: false,
        });
        app.apply_action(Action::ToggleNotes).unwrap();
        app.apply_action(Action::ToggleThreads).unwrap();
        assert!(app.inline_threads.hidden && app.guidance.visible);
        for ch in ['t', 'g', 'a'] {
            app.handle_key(press(ch));
        }
        assert!(!app.inline_threads.hidden && !app.guidance.visible);
        app.apply_action(Action::Threads).unwrap();
        blocked(&mut app);
        assert!(matches!(app.overlay, Overlay::Threads { .. }));
        app.handle_key(key(KeyCode::Esc));
        app.handle_key(press('g'));
        blocked(&mut app);
        app.handle_key(press('/'));
        app.handle_paste("src".into());
        blocked(&mut app);
        assert_eq!(app.nav.draft.as_deref(), Some("src"));
        app.handle_key(key(KeyCode::Esc));
        app.handle_key(press(':'));
        app.handle_key(press('2'));
        blocked(&mut app);
        assert_eq!(app.goto_line.as_deref(), Some("2"));
        app.handle_key(key(KeyCode::Esc));
        app.handle_key(press('c'));
        app.handle_paste("Keep my draft".into());
        let before = render_to_string(&app, 88, 24);
        assert!(before.contains("Keep my draft"));
        blocked(&mut app);
        assert_eq!(render_to_string(&app, 88, 24), before);
    }

    #[test]
    fn footer_expiry_restores_file_without_changing_toggles_or_viewport() {
        use std::time::{Duration, Instant};
        let (_tmp, mut app) = sample_app(80);
        app.state.brief = None;
        app.focus = Focus::Main;
        app.view_mode = ViewMode::FullFileDiff;
        app.guidance.visible = true;
        app.inline_threads.hidden = true;
        let start = Instant::now();
        app.show_status_at(StatusSeverity::Info, "Agent notes visible".into(), start);
        assert!(!app.expire_status(start + Duration::from_millis(4999)));
        let before = render_to_string(&app, 80, 24);
        assert!(before.lines().last().unwrap().contains("Agent notes visible"));
        let viewport = app.hit_map.borrow().main_area;
        assert!(app.expire_status(start + Duration::from_secs(5)));
        assert!(!app.expire_status(start + Duration::from_secs(6)));
        let after = render_to_string(&app, 80, 24);
        let footer = after.lines().last().unwrap();
        assert!(!footer.contains("Agent notes visible") && !footer.contains("Inline threads hidden"));
        assert!(footer.contains("gn next") && footer.contains("t show") && footer.contains("? more"));
        assert!(app.guidance.visible && app.inline_threads.hidden);
        assert_eq!(app.hit_map.borrow().main_area, viewport);
        assert!(before.lines().take(23).eq(after.lines().take(23)));
    }

    #[test]
    fn file_names_never_change_the_severity_of_feedback() {
        let (_tmp, mut app) = sample_app(120);
        app.diffs[0].path = "src/failed_error.rs".into();
        app.handle_key(KeyEvent::new(KeyCode::Char('V'), KeyModifiers::NONE));
        let message = app.status_message.clone().unwrap();
        assert!(message.contains("src/failed_error.rs"), "{message}");
        let screen = render_to_string(&app, 120, 24);
        assert!(!screen.lines().last().unwrap().contains('✕'), "{screen}");
        assert!(app.expire_status(std::time::Instant::now() + std::time::Duration::from_secs(6)));
    }

    #[test]
    fn composer_keeps_text_when_saving_is_refused_or_interrupted() {
        let (_tmp, mut app) = sample_app(120);
        let press = |app: &mut App, code| app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        let before = app.state.threads.len();
        press(&mut app, KeyCode::Char('c'));

        press(&mut app, KeyCode::Enter);
        assert!(app.composer.is_some());
        assert!(render_to_string(&app, 120, 24).contains("Write something first"));

        while !app.composer.as_ref().unwrap().is_suggestion() {
            press(&mut app, KeyCode::Tab);
        }
        press(&mut app, KeyCode::Down);
        app.handle_paste("let fixed = 1;".into());
        let interrupt = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        app.handle_key(interrupt);
        assert!(app.composer.is_none() && !app.should_quit);
        press(&mut app, KeyCode::Char('U'));
        assert_eq!(&*app.composer.as_ref().unwrap().suggestion, "let fixed = 1;");

        press(&mut app, KeyCode::Enter);
        let saved = app.state.threads.last().unwrap();
        assert_eq!(app.state.threads.len(), before + 1);
        assert_eq!(saved.suggestion.as_deref(), Some("let fixed = 1;"));
        assert!(!saved.body.is_empty());

        app.handle_key(interrupt);
        assert!(app.should_quit);
    }

    fn press_key(app: &mut App, code: KeyCode) {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn write_comment(app: &mut App, text: &str) {
        for ch in ":11".chars() {
            press_key(app, KeyCode::Char(ch));
        }
        press_key(app, KeyCode::Enter);
        press_key(app, KeyCode::Char('c'));
        app.handle_paste(text.into());
    }

    fn reopen(app: &App, launch: LaunchOptions) -> App {
        let store = app.store.clone().unwrap();
        let state = store.load_by_id(app.state.id.as_str()).unwrap();
        App::new(app.repo.clone(), store, state, app.diffs.clone(), None, 120, &launch)
    }

    #[test]
    fn reopening_returns_to_the_line_and_the_unfinished_comment() {
        let (_tmp, mut app) = sample_app(120);
        write_comment(&mut app, "Check the empty token");
        app.save_resume();

        let back = reopen(&app, LaunchOptions { resume: true, ..Default::default() });
        assert_eq!(back.current_diff_cursor_line(), Some(11));
        assert_eq!(&*back.composer.as_ref().unwrap().body, "Check the empty token");

        // A review opened somewhere else says where the comment went instead of moving there.
        let mut other = reopen(&app, LaunchOptions::default());
        assert!(other.composer.is_none());
        assert!(render_to_string(&other, 120, 24).contains("U to recover"));
        other.save_resume();
        press_key(&mut other, KeyCode::Char('U'));
        assert_eq!(&*other.composer.as_ref().unwrap().body, "Check the empty token");

        // A cancelled comment stays recoverable, and does not open by itself.
        press_key(&mut other, KeyCode::Esc);
        other.save_resume();
        let mut third = reopen(&app, LaunchOptions { resume: true, ..Default::default() });
        assert!(third.composer.is_none() && third.status_message.is_none());
        press_key(&mut third, KeyCode::Char('U'));
        assert!(third.composer.is_some());

        // Nothing comes back once the comment is saved.
        press_key(&mut third, KeyCode::Enter);
        third.save_resume();
        let mut last = reopen(&app, LaunchOptions { resume: true, ..Default::default() });
        press_key(&mut last, KeyCode::Char('U'));
        assert!(last.composer.is_none());
    }

    #[test]
    fn opening_a_file_from_rex_keeps_the_comment_being_written() {
        let (_tmp, mut app) = sample_app(120);
        write_comment(&mut app, "Check the empty token");
        let file = app.diffs.last().unwrap().path.clone();
        assert!(app.apply_action(crate::tui::actions::Action::Threads).is_err());
        app.apply_action(crate::tui::actions::Action::Open { file: file.clone(), symbol: None }).unwrap();
        assert_eq!(app.active_file().unwrap().path, file);
        assert!(app.composer.is_none());
        press_key(&mut app, KeyCode::Char('U'));
        assert_eq!(&*app.composer.as_ref().unwrap().body, "Check the empty token");
        assert_eq!(app.current_diff_cursor_line(), Some(11));
    }

    #[test]
    fn rex_hears_whose_turn_it_is() {
        let (_tmp, mut app) = sample_app(120);
        let mut report = |status| {
            app.state.threads[0].status = status;
            let report = app.build_osc7501_report();
            (report.state, report.msg.unwrap())
        };
        use crate::protocol::Osc7501State::{Blocked, Done, Idle, Working};
        for (status, state, message) in [
            (ThreadStatus::Sent, Working, "Agent has 1 comment to work on"),
            (ThreadStatus::NeedsHuman, Blocked, "Agent needs your decision on 1 comment"),
            (ThreadStatus::Addressed, Done, "Agent replied, 1 to check"),
            (ThreadStatus::Resolved, Idle, "0 of 1 reviewed"),
        ] {
            assert_eq!(report(status), (state, message.to_string()));
        }
    }

    #[test]
    fn newer_feedback_restarts_the_timeout_even_for_identical_text() {
        use std::time::{Duration, Instant};
        let (_tmp, mut app) = sample_app(80);
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        app.show_status_at(StatusSeverity::Info, "First".into(), start);
        app.show_status_at(StatusSeverity::Info, "Second".into(), at(4));
        assert!(!app.expire_status(at(5)));
        assert_eq!(app.status_message.as_deref(), Some("Second"));
        app.show_status_at(StatusSeverity::Info, "Second".into(), at(8));
        assert!(!app.expire_status(at(9)));
        assert!(app.expire_status(at(13)));
        app.show_status_at(StatusSeverity::Warning, "Agent busy".into(), at(14));
        assert!(app.expire_status(at(19)));
        app.show_status_at(StatusSeverity::Info, "Cleared early".into(), at(20));
        app.clear_status();
        assert!(!app.expire_status(at(25)));
    }

    #[test]
    fn footer_error_cancels_expiry_until_replaced() {
        use std::time::{Duration, Instant};
        let (_tmp, mut app) = sample_app(80);
        let start = Instant::now();
        app.show_status_at(StatusSeverity::Info, "First".into(), start);
        app.show_status_at(StatusSeverity::Error, "Could not save note".into(), start + Duration::from_secs(4));
        assert!(!app.expire_status(start + Duration::from_secs(60)));
        let screen = render_to_string(&app, 80, 24);
        assert!(screen.lines().last().unwrap().contains("✕  Could not save note"));
        app.show_status_at(StatusSeverity::Info, "Saved".into(), start + Duration::from_secs(61));
        assert!(app.expire_status(start + Duration::from_secs(66)));
        assert!(app.status_message.is_none());
    }

    #[test]
    fn footer_keeps_note_status_and_actions_on_one_row_without_resizing_code() {
        for (width, height) in [(40, 10), (80, 24), (130, 36)] {
            let (_tmp, mut app) = sample_app(width);
            app.focus = Focus::Main;
            app.view_mode = ViewMode::FullFileDiff;
            app.state.agent_notes.push(crate::model::AgentNote {
                id: "N1".into(),
                anchor: app.state.threads[0].anchor.clone(),
                kind: crate::model::NoteKind::Risk,
                evidence: None,
                body: "Check the boundary".into(),
                dismissed: false,
            });
            app.state.brief = None;
            app.clear_status();
            render_to_string(&app, width, height);
            let viewport = app.hit_map.borrow().main_area.unwrap();
            for visible in [true, false] {
                for ch in ['g', 'a'] {
                    app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
                }
                let screen = render_to_string(&app, width, height);
                let footer = screen.lines().last().unwrap();
                assert_eq!(app.hit_map.borrow().main_area, Some(viewport));
                assert_eq!(app.guidance.visible, visible);
                assert!(app.status_message.is_none());
                assert!(footer.trim_end().ends_with("? more"), "{screen}");
                assert_eq!(footer.contains("gn next"), visible, "{screen}");
                if visible && width >= 80 {
                    assert!(footer.contains("gn next note") && footer.contains("c comment"), "{screen}");
                }
            }
        }
    }

    #[test]
    fn minimum_footer_preserves_help_and_reserves_space_for_the_filter_cursor() {
        let (_tmp, mut app) = sample_app(40);
        app.show_error(format!("Cannot load {}", "路径".repeat(30)));
        let screen = render_to_string(&app, 40, 10);
        let footer = screen.lines().last().unwrap();
        assert!(footer.trim_start().starts_with("? more"), "{screen}");
        assert!(footer.contains("Cannot load") && footer.trim_end().ends_with('…'), "{screen}");

        for ch in ['g', '/'] {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.handle_paste(format!("{}end", "界".repeat(30)));
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let buf = terminal.backend().buffer();
        assert_eq!(buf[(26, 9)].symbol(), "d");
        assert_eq!(buf[(29, 9)].symbol(), "E");
        terminal.backend_mut().assert_cursor_position((27, 9));
    }

    #[test]
    fn keeps_keyboard_hints_visible_with_feedback_and_at_the_minimum() {
        let (_tmp, mut app) = sample_app(60);
        app.focus = Focus::Main;
        app.view_mode = ViewMode::FullFileDiff;
        app.show_status("Opened 文件.rs in the file diff.".into());
        let standard = render_to_string(&app, 60, 24);
        let rows: Vec<_> = standard.lines().collect();
        assert!(rows[23].contains("Opened 文件.rs in the file diff."), "{}", rows[23]);
        assert_eq!(truncate_ellipsis("文件.rs", 5), "文件…");
        assert!(rows[23].contains("c comment") && rows[23].contains("? more"));

        let minimum = render_to_string(&app, 40, 10);
        assert!(minimum.lines().last().unwrap().contains("? more"));
        assert!(render_to_string(&app, 39, 10).contains("Terminal too small"));
    }

    #[test]
    fn symbols_list_signatures_render_with_theme_syntax_colors_and_safe_fallbacks() {
        let (_tmp, mut app) = sample_app(130);
        let rex_dark = "\x1b]4;0;rgb:1f1f/2525/2727\x1b\\\x1b]4;1;rgb:dddd/7a7a/7272\x1b\\\x1b]4;2;rgb:7c7c/bfbf/a0a0\x1b\\\x1b]4;3;rgb:d2d2/b0b0/7171\x1b\\\x1b]4;4;rgb:7272/9f9f/c0c0\x1b\\\x1b]4;5;rgb:a6a6/8f8f/c0c0\x1b\\\x1b]4;6;rgb:6666/c2c2/b5b5\x1b\\\x1b]4;7;rgb:c8c8/d3d3/d3d3\x1b\\";
        app.theme = crate::theme::Theme::from_rex_vt_palette(rex_dark, Some(false)).unwrap();
        app.diffs[0].symbols[0].name = "review_block_id".into();
        app.diffs[0].symbols[0].signature =
            "pub fn review_block_id(&self) -> Option<&str>".into();
        app.view_mode = ViewMode::SymbolTree;
        app.focus = Focus::Main;

        let render_buf = |app: &App, w: u16, h: u16| -> ratatui::buffer::Buffer {
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|f| draw(f, app)).unwrap();
            terminal.backend().buffer().clone()
        };

        let find_substr_fg = |buf: &ratatui::buffer::Buffer, needle: &str| -> Option<Color> {
            let area = buf.area;
            for y in 0..area.height {
                let row: String = (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect();
                if let Some(byte_pos) = row.find(needle) {
                    let col = row[..byte_pos].chars().count() as u16;
                    return Some(buf[(col, y)].fg);
                }
            }
            None
        };

        // Focused selected row in Rex dark theme keeps distinct function / keyword / type colors.
        let expected_fn = app.theme.token_style(TokenKind::Function).fg.unwrap();
        let expected_kw = app.theme.token_style(TokenKind::Keyword).fg.unwrap();
        let expected_ty = app.theme.token_style(TokenKind::Type).fg.unwrap();
        let buf_sel = render_buf(&app, 130, 30);
        let fn_fg = find_substr_fg(&buf_sel, "review_block_id").expect("fn name rendered");
        let self_fg = find_substr_fg(&buf_sel, "self").expect("self keyword rendered");
        let opt_fg = find_substr_fg(&buf_sel, "Option").expect("Option type rendered");
        let str_fg = find_substr_fg(&buf_sel, "str>").expect("str primitive type rendered");
        assert_eq!(fn_fg, expected_fn);
        assert_eq!(self_fg, expected_kw);
        assert_eq!(opt_fg, expected_ty);
        assert_eq!(str_fg, expected_ty);
        assert_ne!(fn_fg, opt_fg, "function name and return type must use distinct syntax colors");

        // Unselected normal row (focus in rail) also preserves distinct syntax colors.
        app.focus = Focus::FileRail;
        let buf_norm = render_buf(&app, 130, 30);
        assert_eq!(find_substr_fg(&buf_norm, "review_block_id"), Some(expected_fn));
        assert_eq!(find_substr_fg(&buf_norm, "Option"), Some(expected_ty));

        // ANSI fallback contrast guard: selected row (Blue bg) never renders Blue-on-Blue fn name.
        app.theme = crate::theme::Theme::ansi_fallback();
        app.focus = Focus::Main;
        let buf_ansi = render_buf(&app, 130, 30);
        let ansi_fn_fg = find_substr_fg(&buf_ansi, "review_block_id").unwrap();
        assert_ne!(
            ansi_fn_fg, app.theme.selected_bg,
            "selected row must guard against fg==selected_bg collision on ANSI fallback"
        );

        // Narrow width truncates cleanly while keeping function name highlighted.
        app.theme = crate::theme::Theme::from_rex_vt_palette(rex_dark, Some(false)).unwrap();
        let buf_narrow = render_buf(&app, 58, 22);
        let narrow_fn_fg = find_substr_fg(&buf_narrow, "review_block").expect("narrow fn rendered");
        assert_eq!(narrow_fn_fg, expected_fn);

        // Unknown file extension falls back cleanly without false-positive syntax coloring.
        let spans = render_symbol_signature_spans(
            &app.theme,
            "README.unknownlang",
            "fn",
            "review_block_id(&self) -> Option<&str>",
            false,
            false,
        );
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].style.fg, Some(app.theme.text));
    }

    #[test]
    fn desktop_responsive_narrow_medium_wide_rail_gutter_and_scrollable_help() {
        let (_tmp, mut app) = sample_app(80);
        // 1. ~560pt (~80 cols) auto-hides rail by default so Unified Diff gets full width.
        assert!(!app.is_rail_visible(80));
        assert!(app.is_rail_visible(104));
        assert!(app.is_rail_visible(140));

        // Add a long code line to verify Unified Diff shows plenty of code at 80 cols.
        app.diffs[0].hunks[0].lines.push(DiffLine {
            kind: DiffLineKind::Add,
            old_line: None,
            new_line: Some(25),
            text: "    let verified = check_desktop_viewport_width_without_truncation(token);".into(),
        });
        app.view_mode = ViewMode::FullFileDiff;
        app.focus = Focus::Main;
        app.state.threads.clear();

        let narrow_80 = render_to_string(&app, 80, 24);
        assert!(narrow_80.contains("Files 1/2"), "\n{narrow_80}");
        assert!(
            narrow_80.contains("check_desktop_viewport_width_without_tr"),
            "at 80 cols with auto-hidden rail, Unified Diff should show ~60 chars of code:\n{narrow_80}"
        );

        // Clicking Files opens the rail.
        let toggle_rect = find_hit_rect(&app, |t| matches!(t, ClickTarget::ToggleRail));
        app.handle_mouse(click_left(toggle_rect.x + 1, toggle_rect.y));
        assert!(app.is_rail_visible(80));
        let pinned_80 = render_to_string(&app, 80, 24);
        assert!(pinned_80.contains("Start here"), "\n{pinned_80}");
        // Toggle rail back off with z.
        app.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));
        assert!(!app.is_rail_visible(80));

        // Resizing from wide (130) to narrow (80) keeps FullFileDiff active (no forced view switch).
        app.rail_override = None;
        app.on_resize(130);
        app.view_mode = ViewMode::FullFileDiff;
        app.on_resize(80);
        assert_eq!(app.view_mode, ViewMode::FullFileDiff);
        assert_eq!(app.focus, Focus::Main);

        // 2. Medium desktop split (104 cols) & wide desktop (140 cols) keep rail + readable diff.
        app.on_resize(104);
        let med_104 = render_to_string(&app, 104, 36);
        assert!(med_104.contains("Start here"), "\n{med_104}");
        assert!(med_104.contains("check_desktop_viewport_width"), "\n{med_104}");

        app.on_resize(140);
        let wide_140 = render_to_string(&app, 140, 32);
        assert!(wide_140.contains("Start here"), "\n{wide_140}");
        assert!(
            wide_140.contains("check_desktop_viewport_width_without_truncation"),
            "\n{wide_140}"
        );

        // 3. Symbols list omits verbose `changed`/`added` words on smaller desktop widths
        //    to give long signatures room while keeping +/- stats.
        app.diffs[0].symbols[0].signature =
            "pub fn verify_desktop_token_signature_with_context(tok: &str, scope: &Scope) -> Result<bool>"
                .into();
        app.view_mode = ViewMode::SymbolTree;
        app.on_resize(80);
        let sym_80 = render_to_string(&app, 80, 24);
        assert!(
            !sym_80.contains("~ changed") && !sym_80.contains("+ added"),
            "smaller desktop width (80 cols) should omit verbose status words to give signature space:\n{sym_80}"
        );
        assert!(sym_80.contains("+1") && sym_80.contains("−1"), "\n{sym_80}");
        assert!(
            sym_80.contains("verify_desktop_token_signature_with_context"),
            "longer signature should fit at 80 cols once status word is omitted:\n{sym_80}"
        );

        app.on_resize(104);
        let sym_104 = render_to_string(&app, 104, 28);
        assert!(
            !sym_104.contains("~ changed"),
            "medium desktop half-split (104 cols, main inner <90) should omit verbose status words:\n{sym_104}"
        );
        assert!(sym_104.contains("+1") && sym_104.contains("−1"), "\n{sym_104}");

        app.on_resize(140);
        let sym_140 = render_to_string(&app, 140, 32);
        assert!(
            !sym_140.contains("~ changed") && sym_140.contains("+1") && sym_140.contains("−1"),
            "wide desktop keeps change counts without repeating the change label:\n{sym_140}"
        );

        // 4. `?` Help overlay on tight 76x18 pane scrolls cleanly so bottom Mouse section is reachable.
        app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
        assert!(matches!(app.overlay, Overlay::Help { scroll: 0, .. }));
        let help_top = render_to_string(&app, 76, 18);
        assert!(help_top.contains("Here · Symbols"), "\n{help_top}");
        assert!(help_top.contains("j/k scroll"), "\n{help_top}");

        // Scroll to bottom with `G` -> Mouse section becomes fully visible!
        app.handle_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE));
        let help_bot = render_to_string(&app, 76, 18);
        assert!(
            help_bot.contains("Mouse") && help_bot.contains("Shift+drag"),
            "scrolling Help modal must reveal Mouse section without permanent clipping:\n{help_bot}"
        );
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.overlay, Overlay::None);
    }

    #[test]
    fn long_multiline_and_unicode_replies_wrap_fully_with_accurate_scroll_and_hit_testing() {
        // 1. Unicode display width wrapping (CJK wide chars = 2 cols each + explicit newlines).
        let wrapped = wrap_display_text(
            "第一行优先读取本进程的REX_BLOCK，防止多实例互相覆盖。\nSecond paragraph explains fallback behavior cleanly end_marker_99.",
            24,
            24,
        );
        assert!(wrapped.len() >= 4, "expected multi-line wrapped output: {wrapped:?}");
        for line in &wrapped {
            assert!(
                UnicodeWidthStr::width(line.as_str()) <= 24,
                "wrapped line exceeded 24 display cols: {line:?}"
            );
        }
        assert!(wrapped.iter().any(|l| l.contains("end_marker_99.")));

        // 2. Long multi-line Explain reply renders completely in Unified (wide & narrow),
        //    Split, expanded SymbolTree, and Threads drawer, and keeps hit rects aligned below it.
        let (_tmp, mut app) = sample_app(130);
        let long_reply = "Resolves the Rex block ID for this review pane by preferring the live process REX_BLOCK (self.rex.current_block) before falling back to persisted review_block_id.\n中文补充：多实例并发时隔离各自标题，末尾标记 tail_sentinel_ok。";
        app.state.threads[0].intent = ThreadIntent::Explain;
        app.state.threads[0].status = ThreadStatus::Explained;
        app.state.threads[0].replies.push(crate::model::ThreadReply {
            author: ReplyAuthor::Agent,
            body: long_reply.into(),
            round: 2,
            created_at: 100,
            file_sha: None,
        });

        // Unified FullDiff at wide (130 cols) AND narrow (78 cols) both show the entire reply!
        app.view_mode = ViewMode::FullFileDiff;
        app.focus = Focus::Main;
        let wide_unified = render_to_string(&app, 130, 34);
        assert!(wide_unified.contains("Resolves the Rex block ID"), "\n{wide_unified}");
        assert!(
            wide_unified.replace(' ', "").contains("中文补充"),
            "CJK paragraph must render cleanly:\n{wide_unified}"
        );
        assert!(
            wide_unified.contains("tail_sentinel_ok"),
            "end of long reply must not be truncated in wide Unified diff:\n{wide_unified}"
        );

        app.on_resize(78);
        let narrow_unified = render_to_string(&app, 78, 34);
        assert!(narrow_unified.contains("Resolves the Rex block ID"), "\n{narrow_unified}");
        assert!(
            narrow_unified.contains("tail_sentinel_ok"),
            "end of long reply must not be truncated in narrow 78-col Unified diff:\n{narrow_unified}"
        );

        // Split FullDiff at wide (140 cols) also shows the full wrapped reply!
        app.on_resize(140);
        app.diff_layout = DiffLayout::Split;
        let wide_split = render_to_string(&app, 140, 34);
        assert!(
            wide_split.contains("tail_sentinel_ok"),
            "end of long reply must not be truncated in Split diff:\n{wide_split}"
        );

        // Expanded SymbolTree shows full wrapped reply AND click on code line below hits accurately!
        app.diff_layout = DiffLayout::Unified;
        app.view_mode = ViewMode::SymbolTree;
        let key = format!("{}::{}", app.diffs[0].path, app.diffs[0].symbols[0].id);
        app.expanded_symbols.insert(key);
        let sym_screen = render_to_string(&app, 120, 36);
        assert!(sym_screen.contains("tail_sentinel_ok"), "\n{sym_screen}");

        let rows = app.symbol_tree_rows();
        let reply_idx = rows
            .iter()
            .rposition(|r| matches!(r, SymbolTreeRow::ThreadReply { .. }))
            .unwrap();
        let reply_rect = find_hit_rect(&app, |t| {
            matches!(t, ClickTarget::SymbolThreadRow { row_idx } if *row_idx == reply_idx)
        });
        assert!(
            reply_rect.height >= 2,
            "wrapped ThreadReply hit rect must cover all visual rows, got {reply_rect:?}"
        );

        // Threads drawer (`d`) shows full reply in detail preview!
        app.overlay = Overlay::Threads { selected: 0, scroll: 0 };
        let drawer = render_to_string(&app, 110, 26);
        assert!(drawer.contains("T1  "), "\n{drawer}");
        assert!(drawer.contains("tail_sentinel_ok"), "\n{drawer}");
    }

    #[test]
    fn brief_markdown_renders_headings_emphasis_code_lists_links_fences_and_scrolls_preserving_step_jumps() {
        let (_tmp, mut app) = sample_app(130);
        app.state.brief = Some(ReviewBrief {
            summary: concat!(
                "# Auth Refresh Summary\n",
                "Checks **session token** trimming in `verify_token()` with *fast* path.\n",
                "- Keep existing state intact\n",
                "- Reference [Rex Docs](https://rex.superlogical.com)\n",
                "```rust\n",
                "let ok = verify_token(tok);\n",
                "```"
            )
            .into(),
            steps: vec![BriefStep {
                group: None,
                file: "src/auth.rs".into(),
                symbol: Some("verify_token".into()),
                note: "Check **trim()** and [Rex Docs](https://rex.superlogical.com)".into(),
            }],
            risks: vec!["If input has spaces, **verify_token()** changes behavior".into()],
            checks_run: vec!["Verified `verify_token(\"  12345678  \")` returns `true`".into()],
            annotations: vec![BriefAnnotation {
                file: "src/auth.rs".into(),
                symbol: Some("verify_token".into()),
                priority: ReviewSalience::Focus,
                reason: "Core logic with `tok.trim()` boundary".into(),
            }],
            updated_at: 100,
        });

        // Collapsed banner shows clean first heading line without raw `#` or `**` and never smashes lines.
        let collapsed = render_to_string(&app, 130, 32);
        assert!(collapsed.contains("Auth Refresh Summary"), "\n{collapsed}");
        assert!(!collapsed.contains("# Auth"), "\n{collapsed}");
        assert!(!collapsed.contains("SummaryChecks"), "\n{collapsed}");

        // Expanded banner renders headings, bold, inline code, bullet lists, links, and fenced code!
        app.brief_expanded = true;
        let expanded_wide = render_to_string(&app, 130, 36);
        assert!(expanded_wide.contains("Auth Refresh Summary"), "\n{expanded_wide}");
        assert!(expanded_wide.contains("session token"), "\n{expanded_wide}");
        assert!(expanded_wide.contains("verify_token()"), "\n{expanded_wide}");
        assert!(expanded_wide.contains("• Keep existing state intact"), "\n{expanded_wide}");
        assert!(
            expanded_wide.contains("Rex Docs (https://rex.superlogical.com)"),
            "\n{expanded_wide}"
        );
        assert!(expanded_wide.contains("┌ rust"), "\n{expanded_wide}");
        assert!(expanded_wide.contains("let ok = verify_token(tok);"), "\n{expanded_wide}");
        assert!(!expanded_wide.contains("**session token**"), "\n{expanded_wide}");
        assert!(!expanded_wide.contains("`verify_token()`"), "\n{expanded_wide}");
        assert!(!expanded_wide.contains("```rust"), "\n{expanded_wide}");
        assert!(!expanded_wide.contains("[Rex Docs]("), "\n{expanded_wide}");

        // On shorter/narrower pane (78x24), expanded Brief scrolls cleanly via Alt+Down and wheel!
        app.on_resize(78);
        let narrow_top = render_to_string(&app, 78, 24);
        assert!(narrow_top.contains("scroll "), "\n{narrow_top}");
        assert!(app.hit_map.borrow().brief_max_scroll > 0);
        for _ in 0..8 {
            app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT));
        }
        let narrow_bot = render_to_string(&app, 78, 24);
        assert!(
            narrow_bot.contains("Checks") && narrow_bot.contains("returns true"),
            "scrolling expanded Brief must reveal Checks without raw backticks:\n{narrow_bot}"
        );

        // Pressing `1` while Brief is expanded still jumps directly to step 1 (`verify_token`).
        app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE));
        assert_eq!(app.active_file().map(|f| f.path.as_str()), Some("src/auth.rs"));
        assert_eq!(app.active_symbol().map(|s| s.name.as_str()), Some("verify_token"));
    }

    #[test]
    fn long_user_draft_260_chars_renders_completely_inline_and_in_threads_drawer_across_widths() {
        let (_tmp, mut app) = sample_app(130);
        app.state.threads.clear();
        app.view_mode = ViewMode::FullFileDiff;
        app.focus = Focus::Main;

        // Reproduce ~260-char user draft saved locally with Enter ending in `END`.
        let draft_260 = "Section-01 checking whitespace trimming and constant-time equality in verify_token; Section-02 checking boundary lengths for empty and padded strings; Section-03 verifying audit logging and error propagation without allocating extra buffers; final check END";
        assert!(draft_260.len() >= 250);

        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        for ch in draft_260.chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.composer.is_none());
        assert_eq!(app.state.threads.len(), 1);
        assert_eq!(app.state.threads[0].status, ThreadStatus::Draft);

        // A line break can land inside the final phrase. Check every wrapped word.
        for width in [130, 78] {
            app.on_resize(width);
            let screen = render_to_string(&app, width, 34);
            let body = screen.lines()
                .filter_map(|line| line.rsplit_once('▎').map(|(_, text)| text.trim()))
                .skip_while(|text| !text.starts_with("Section-01"))
                .take_while(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(body.starts_with(draft_260), "{screen}");
        }

        // Threads drawer (`d`) shows full draft in detail pane, and Enter jumps back with `END` visible!
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        let drawer = render_to_string(&app, 90, 26);
        let detail = drawer.lines()
            .skip_while(|line| !line.contains("T1  fix"))
            .skip(1)
            .filter_map(|line| line.split('│').nth(1))
            .flat_map(str::split_whitespace)
            .collect::<Vec<_>>()
            .join(" ");
        assert!(detail.contains(draft_260), "{drawer}");
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let after_jump = render_to_string(&app, 78, 34);
        assert!(after_jump.contains("final check END"), "\n{after_jump}");
    }

    #[test]
    fn composer_long_1000_char_draft_auto_scrolls_tail_and_supports_keyboard_and_wheel_scroll() {
        let (_tmp, mut app) = sample_app(130);
        app.view_mode = ViewMode::FullFileDiff;
        app.focus = Focus::Main;
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));

        // Build ~1000-char draft with numbered segments ending in `END-10`.
        let mut long_text = String::new();
        for idx in 1..=10 {
            long_text.push_str(&format!(
                "SEG-{idx:02} detailed review commentary verifying multi-line composer scrolling across desktop widths and ensuring tail visibility. "
            ));
        }
        long_text.push_str("END-10");
        assert!(long_text.len() >= 1000);

        for ch in long_text.chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }

        // Across wide (130x28), medium (100x20), and narrow (76x18), auto-scroll MUST show `END-10`!
        for (w, h) in [(130u16, 28u16), (100, 20), (76, 18)] {
            let screen = render_to_string(&app, w, h);
            assert!(
                screen.contains("END-10"),
                "composer at {w}x{h} must auto-scroll to keep tail `END-10` visible:\n{screen}"
            );
        }

        // At 100x20, 1000-char draft overflows and supports Home / mouse wheel / End scrolling!
        let _ = render_to_string(&app, 100, 20);
        assert!(
            app.hit_map.borrow().composer_max_scroll > 0,
            "1000-char draft at 100x20 should overflow and enable scroll"
        );
        app.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        let top_screen = render_to_string(&app, 100, 20);
        assert!(top_screen.contains("SEG-01"), "Home must scroll to top:\n{top_screen}");
        assert!(!top_screen.contains("END-10"), "\n{top_screen}");

        // Scroll down via mouse wheel and End -> returns to `END-10`!
        let modal = app.hit_map.borrow().overlay_modal_area.unwrap();
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: modal.x + 2,
            row: modal.y + 2,
            modifiers: KeyModifiers::NONE,
        });
        assert!(app.composer.as_ref().unwrap().scroll != Some(0));

        app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        let bot_screen = render_to_string(&app, 100, 20);
        assert!(bot_screen.contains("END-10"), "End must snap back to tail:\n{bot_screen}");

        // Esc cancels without saving or mutating review threads.
        let threads_before = app.state.threads.len();
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.composer.is_none());
        assert_eq!(app.state.threads.len(), threads_before);
    }

    #[cfg(unix)]
    #[test]
    fn curated_delivery_limits_round_and_paste_and_fails_closed() {
        use std::os::unix::fs::PermissionsExt;
        let (tmp, mut app) = sample_app(100);
        let root = tmp.path().join("work");
        fs::create_dir(&root).unwrap();
        assert!(git_cmd(&root).args(["init","-q"]).status().unwrap().success());
        app.repo.root = root;
        let mock = tmp.path().join("local-mock");
        let log = tmp.path().join("delivery");
        let mode = tmp.path().join("mode");
        fs::write(&mock, format!(r#"#!/bin/sh
case "$1" in
  block) printf '{{"records":[{{"state":"%s","app":"agy"}}]}}' "$(cat '{}')" ;;
  capture) exit 0 ;;
  send) cat > '{}'; exit 1 ;;
esac
"#,mode.display(),log.display())).unwrap();
        fs::set_permissions(&mock,fs::Permissions::from_mode(0o700)).unwrap();
        app.rex = Some(crate::rex::RexClient { rex_bin:mock, current_block:None });
        app.state.rex.agent_block_id = Some("block:local-12345678".into());
        app.state.threads[0].status = ThreadStatus::Draft;
        app.state.threads[0].intent = ThreadIntent::Explain;
        let mut excluded = app.state.threads[0].clone();
        excluded.id = ThreadId::from_index(2);
        excluded.status = ThreadStatus::Reopened;
        excluded.body = "not selected".into();
        app.state.threads.push(excluded.clone());
        let store = app.store.clone().unwrap();
        store.save(&app.state).unwrap();
        let before = app.state.clone();
        let key = |ch| KeyEvent::new(KeyCode::Char(ch),KeyModifiers::NONE);
        fs::write(&mode,"idle").unwrap();
        for ch in ['s','j',' '] { app.handle_key(key(ch)); }
        let screen = render_to_string(&app,100,24);
        assert!(screen.contains("#12345678") && screen.contains("1 of 2 selected"),"{screen}");
        assert!(!log.exists());
        app.handle_key(key('s'));
        let sent = fs::read_to_string(&log).unwrap();
        assert!(sent.contains("T1") && !sent.contains("not selected"));
        let disk = store.load_by_id(before.id.as_str()).unwrap();
        assert_eq!(disk.threads,before.threads);
        assert_eq!(disk.snapshots,before.snapshots);
        assert_eq!(app.state.round,before.round);
        fs::write(&mode,"working").unwrap();
        app.handle_key(key('s'));
        assert!(app.batch.offer.is_some());
        assert_eq!(app.state.round,before.round);
        app.handle_key(key('Q'));
        let disk = store.load_by_id(before.id.as_str()).unwrap();
        assert_eq!(disk.threads[0].status,ThreadStatus::Queued);
        assert!(!disk.threads[0].wants_auto_submit());
        assert_eq!(disk.threads[1],excluded);
        assert_eq!(disk.latest_snapshot().unwrap().baseline.as_ref().unwrap().thread_ids,vec![ThreadId::from_index(1)]);
    }

    #[cfg(unix)]
    #[test]
    fn paste_then_shift_s_submits_once_and_preserves_draft_and_already_submitted_guards() {
        use std::os::unix::fs::PermissionsExt;

        let (tmp, mut app) = sample_app(130);
        let mock_dir = tmp.path().join("mock_rex");
        fs::create_dir_all(&mock_dir).unwrap();
        let composer_file = mock_dir.join("composer.txt");
        let log_file = mock_dir.join("calls.log");
        let status_file = mock_dir.join("status.txt");
        fs::write(
            &composer_file,
            "────────────────────────────────────────────────────────────────────────────────\n\
             > Auto mode: edits & safe commands auto-approved (shift+tab to cycle)\n\
             ────────────────────────────────────────────────────────────────────────────────\n",
        )
        .unwrap();
        fs::write(&status_file, "idle").unwrap();
        fs::write(&log_file, "").unwrap();

        let rex_script = mock_dir.join("rex");
        let script_body = format!(
            "#!/bin/sh\n\
             echo \"$*\" >> \"{}\"\n\
             case \"$1\" in\n\
               block)\n\
                 st=$(cat \"{}\")\n\
                 printf '{{\"records\":[{{\"state\":\"%s\",\"app\":\"agy\"}}]}}\\n' \"$st\"\n\
                 ;;\n\
               capture)\n\
                 cat \"{}\"\n\
                 ;;\n\
               send)\n\
                 body=$(cat)\n\
                 printf '────────────────────────────────────────────────────────────────────────────────\\n> %s\\n────────────────────────────────────────────────────────────────────────────────\\n' \"$body\" > \"{}\"\n\
                 ;;\n\
               send-key)\n\
                 printf '────────────────────────────────────────────────────────────────────────────────\\n> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)\\n────────────────────────────────────────────────────────────────────────────────\\n' > \"{}\"\n\
                 ;;\n\
               do)\n\
                 ;;\n\
             esac\n",
            log_file.display(),
            status_file.display(),
            composer_file.display(),
            composer_file.display(),
            composer_file.display(),
        );
        fs::write(&rex_script, script_body).unwrap();
        let mut perms = fs::metadata(&rex_script).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&rex_script, perms).unwrap();

        app.rex = Some(crate::rex::RexClient {
            rex_bin: rex_script,
            current_block: Some("block:review-1".into()),
        });
        app.state.threads.clear();
        app.state.rex.agent_block_id = Some("block:agent-1".into());
        app.store.as_ref().unwrap().save(&app.state).unwrap();

        let add_draft = |app: &mut App, line: u32, body: &str| {
            let anchor = ThreadAnchor {
                kind: crate::model::AnchorKind::Lines,
                file: "src/auth.rs".into(),
                file_sha: Some("sha1".into()),
                symbol_path: Some("verify_token".into()),
                start_line: line,
                end_line: line,
                hunk_hash: "h1".into(),
                snippet: "let x = 1;".into(),
                context_before: Vec::new(),
                context_after: Vec::new(),
            };
            crate::store::add_thread(
                &mut app.state,
                anchor,
                ThreadIntent::Question,
                body.into(),
                None,
            );
            app.store.as_ref().unwrap().save(&app.state).unwrap();
        };

        // 1. Two drafts -> press `s` pastes WITHOUT --submit, shows actionable hint & header pill.
        add_draft(&mut app, 9, "Why 12 chars minimum?");
        add_draft(&mut app, 11, "Should cost == 0 return true?");
        app.open_preview();
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));

        assert!(app.pending_paste_submit.is_some());
        assert_eq!(app.state.threads.len(), 2);
        assert!(app.state.threads.iter().all(|t| t.status == ThreadStatus::Sent));
        let msg_after_s = app.status_message.clone().unwrap_or_default();
        assert!(
            msg_after_s.contains("Pasted 2 comments") && msg_after_s.contains("Shift+S to submit"),
            "unexpected status after `s`: {msg_after_s}"
        );
        let screen_after_s = render_to_string(&app, 130, 30);
        assert!(
            screen_after_s.contains("press S to submit"),
            "expected the next step in the header after paste:\n{screen_after_s}"
        );

        // Pressing `s` again must NOT duplicate-paste.
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        let calls_after_second_s = fs::read_to_string(&log_file).unwrap();
        assert_eq!(
            calls_after_second_s.lines().filter(|l| l.starts_with("send -b")).count(),
            1,
            "second `s` must not re-paste:\n{calls_after_second_s}"
        );
        assert!(
            app.status_message
                .as_deref()
                .unwrap_or_default()
                .contains("Already pasted 2 comments"),
            "unexpected status after second `s`: {:?}",
            app.status_message
        );

        // Pressing `Shift+S` sends ONLY `send-key -b block:agent-1 enter` (no re-paste!).
        app.handle_key(KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT));
        assert!(app.pending_paste_submit.is_none());
        let calls_after_shift_s = fs::read_to_string(&log_file).unwrap();
        assert_eq!(
            calls_after_shift_s.lines().filter(|l| l.starts_with("send -b")).count(),
            1,
            "Shift+S must NOT re-paste prompt:\n{calls_after_shift_s}"
        );
        assert_eq!(
            calls_after_shift_s
                .lines()
                .filter(|l| *l == "send-key -b block:agent-1 enter")
                .count(),
            1,
            "Shift+S must send Enter once:\n{calls_after_shift_s}"
        );
        assert!(
            app.status_message
                .as_deref()
                .unwrap_or_default()
                .contains("Submitted 2 pasted comments"),
            "unexpected status after Shift+S: {:?}",
            app.status_message
        );

        // Pressing `Shift+S` again must NOT send a duplicate Enter.
        app.handle_key(KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT));
        let calls_after_repeat = fs::read_to_string(&log_file).unwrap();
        assert_eq!(
            calls_after_repeat
                .lines()
                .filter(|l| *l == "send-key -b block:agent-1 enter")
                .count(),
            1,
            "repeat Shift+S must not double-submit:\n{calls_after_repeat}"
        );

        // 2. Draft guard: user replaces pasted prompt with unrelated draft -> Shift+S refuses Enter.
        add_draft(&mut app, 12, "Check timeout constant");
        app.open_preview();
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        assert!(app.pending_paste_submit.is_some());
        fs::write(
            &composer_file,
            "────────────────────────────────────────────────────────────────────────────────\n\
             > my own unrelated message to the agent\n\
             ────────────────────────────────────────────────────────────────────────────────\n",
        )
        .unwrap();
        app.handle_key(KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT));
        assert!(app.pending_paste_submit.is_none());
        let calls_after_unrelated = fs::read_to_string(&log_file).unwrap();
        assert_eq!(
            calls_after_unrelated
                .lines()
                .filter(|l| *l == "send-key -b block:agent-1 enter")
                .count(),
            1,
            "Shift+S must NEVER submit an unrelated user draft:\n{calls_after_unrelated}"
        );
        assert!(
            app.status_message
                .as_deref()
                .unwrap_or_default()
                .contains("input box changed"),
            "unexpected status when draft changed: {:?}",
            app.status_message
        );

        // 3. Already-submitted guard: user hits Enter manually in agent pane -> Shift+S sends no stray Enter.
        fs::write(
            &composer_file,
            "────────────────────────────────────────────────────────────────────────────────\n\
             > Auto mode: edits & safe commands auto-approved (shift+tab to cycle)\n\
             ────────────────────────────────────────────────────────────────────────────────\n",
        )
        .unwrap();
        add_draft(&mut app, 13, "Check logging level");
        app.open_preview();
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        assert!(app.pending_paste_submit.is_some());
        // Simulate manual Enter clearing the agent composer back to idle placeholder.
        fs::write(
            &composer_file,
            "────────────────────────────────────────────────────────────────────────────────\n\
             > Auto mode: edits & safe commands auto-approved (shift+tab to cycle)\n\
             ────────────────────────────────────────────────────────────────────────────────\n",
        )
        .unwrap();
        app.handle_key(KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT));
        assert!(app.pending_paste_submit.is_none());
        let calls_after_manual = fs::read_to_string(&log_file).unwrap();
        assert_eq!(
            calls_after_manual
                .lines()
                .filter(|l| *l == "send-key -b block:agent-1 enter")
                .count(),
            1,
            "Shift+S must not send stray Enter after manual submit:\n{calls_after_manual}"
        );
        assert!(
            app.status_message
                .as_deref()
                .unwrap_or_default()
                .contains("already submitted or cleared"),
            "unexpected status when already submitted: {:?}",
            app.status_message
        );

        // 4. Adding a new draft while a pasted prompt sits unsubmitted in composer -> queued safely!
        add_draft(&mut app, 14, "First pasted draft");
        app.open_preview();
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        assert!(app.pending_paste_submit.is_some());
        add_draft(&mut app, 15, "New draft while pasted prompt is still in composer");
        app.open_preview();
        app.handle_key(KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT));
        assert_eq!(app.state.threads.last().unwrap().status, ThreadStatus::Draft);
        assert!(app.batch.offer.is_some());
        app.handle_key(KeyEvent::new(KeyCode::Char('Q'), KeyModifiers::SHIFT));
        let last_thread = app.state.threads.last().unwrap();
        assert_eq!(
            last_thread.status,
            ThreadStatus::Queued,
            "new draft must be queued instead of concatenating onto unsubmitted pasted prompt"
        );
        assert!(
            app.status_message
                .as_deref()
                .unwrap_or_default()
                .contains("Queued 1"),
            "unexpected status when queueing behind pasted prompt: {:?}",
            app.status_message
        );

        // 5. Stable Rex rejects `send --submit`, so the prompt is pasted and then submitted.
        let current_rex = fs::read_to_string(&app.rex.as_ref().unwrap().rex_bin).unwrap();
        let stable_rex = current_rex.replacen(
            "case \"$1\" in\n",
            "if [ \"$1 $2\" = 'send --submit' ]; then echo 'Error: unknown flag: --submit' >&2; exit 2; fi\n\
             case \"$1\" in\n",
            1,
        );
        assert_ne!(stable_rex, current_rex);
        let empty_composer = "────────────────────\n> \n────────────────────\n";
        let send_now = |app: &mut App, body: &str| {
            fs::write(&composer_file, empty_composer).unwrap();
            fs::write(&log_file, "").unwrap();
            app.batch = Default::default();
            app.state.threads.clear();
            add_draft(app, 16, body);
            app.open_preview();
            app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            let calls = fs::read_to_string(&log_file).unwrap();
            let count = |call: &str| calls.lines().filter(|l| *l == call).count();
            assert_eq!(app.state.threads[0].status, ThreadStatus::Sent);
            assert_eq!(count("send -b block:agent-1"), 1, "{calls}");
            count("send-key -b block:agent-1 enter")
        };
        let rex_bin = app.rex.as_ref().unwrap().rex_bin.clone();
        fs::write(&rex_bin, &stable_rex).unwrap();
        // Longer than a pipe buffer, which Rex never reads before it exits.
        let long = "x".repeat(200_000);
        assert_eq!(send_now(&mut app, &long), 1);
        assert!(app.pending_paste_submit.is_none());
        assert!(app.status_message.as_ref().unwrap().contains("Sent 1 comment to "));

        // Enter is never pressed on an input box that does not show the prompt.
        let hidden = stable_rex.replacen("body=$(cat)", "cat > /dev/null; body='something else'", 1);
        assert_ne!(hidden, stable_rex);
        fs::write(&rex_bin, hidden).unwrap();
        assert_eq!(send_now(&mut app, "Check this"), 0);
        assert!(app.pending_paste_submit.is_some());
        assert!(app.status_message.as_ref().unwrap().contains("Shift+S to submit"));
    }

    #[cfg(unix)]
    #[test]
    fn shift_o_editor_entry_preserves_o_viewer_guards_deleted_historical_and_reanchors_after_edit() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        fs::create_dir_all(repo_dir.join("src")).unwrap();

        let git = |args: &[&str]| {
            let st = git_cmd(&repo_dir)
                .args(args)
                .status()
                .unwrap();
            assert!(st.success(), "git {:?} failed", args);
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.invalid"]);

        fs::write(
            repo_dir.join("src/app.rs"),
            "pub fn first() -> u32 {\n    1\n}\n\npub fn second(x: u32) -> u32 {\n    x + 1\n}\n",
        )
        .unwrap();
        fs::write(repo_dir.join("src/removed.rs"), "pub fn old() {}\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "initial"]);

        // Working tree edits: modify src/app.rs and delete src/removed.rs.
        fs::write(
            repo_dir.join("src/app.rs"),
            "pub fn first() -> u32 {\n    2\n}\n\npub fn second(x: u32) -> u32 {\n    x + 2\n}\n",
        )
        .unwrap();
        fs::remove_file(repo_dir.join("src/removed.rs")).unwrap();

        let repo = crate::vcs::detect_repo(&repo_dir).unwrap();
        let store = Store::with_root(tmp.path().join("state"));
        let diffs = crate::vcs::load_diffs(&repo, DiffScope::Uncommitted, None, None).unwrap();
        let mut state = store
            .load_or_create(
                &repo.root.to_string_lossy(),
                repo.vcs,
                None,
                Some(DiffScope::Uncommitted),
            )
            .unwrap();
        // Attach a thread anchored on `second` (line 6: `    x + 2`).
        let app_diff = diffs.iter().find(|d| d.path == "src/app.rs").unwrap();
        let second_sym = app_diff.symbols.iter().find(|s| s.name == "second").unwrap();
        crate::store::add_thread(
            &mut state,
            ThreadAnchor {
                kind: crate::model::AnchorKind::Lines,
                file: "src/app.rs".into(),
                file_sha: Some(app_diff.file_sha.clone()),
                symbol_path: Some(second_sym.id.clone()),
                start_line: 6,
                end_line: 6,
                hunk_hash: app_diff.hunks.first().map(|h| h.hash.clone()).unwrap_or_default(),
                snippet: "    x + 2".into(),
                context_before: Vec::new(),
                context_after: Vec::new(),
            },
            ThreadIntent::Question,
            "Check overflow here?".into(),
            None,
        );
        store.save(&state).unwrap();

        let mut app = App::new(repo, store, state, diffs, None, 130, &LaunchOptions::default());

        // 1. Deleted file must be refused cleanly without creating a ghost file.
        let removed_idx = app
            .diffs
            .iter()
            .position(|d| d.path == "src/removed.rs")
            .unwrap();
        app.active_file_idx = removed_idx;
        app.focus = Focus::Main;
        app.request_open_in_editor_with_env(Some("vim"));
        assert!(app.pending_editor_launch.is_none());
        assert!(!repo_dir.join("src/removed.rs").exists());
        assert!(
            app.status_message
                .as_deref()
                .unwrap_or_default()
                .contains("does not exist in working tree"),
            "{:?}",
            app.status_message
        );

        // 2. Folder row in FileRail must refuse cleanly.
        app.focus = Focus::FileRail;
        app.rail_index = 0; // `src/` folder row
        app.request_open_in_editor_with_env(Some("vim"));
        assert!(app.pending_editor_launch.is_none());
        assert!(
            app.status_message
                .as_deref()
                .unwrap_or_default()
                .contains("Folder selected"),
            "{:?}",
            app.status_message
        );

        // 3. On `src/app.rs` in FullFileDiff positioned on a deleted `-    1` line,
        //    editor_cursor_line must resolve to a surviving new-file line, not None.
        let app_idx = app
            .diffs
            .iter()
            .position(|d| d.path == "src/app.rs")
            .unwrap();
        app.active_file_idx = app_idx;
        app.focus = Focus::Main;
        app.view_mode = ViewMode::FullFileDiff;
        let del_row = app
            .diff_rows()
            .iter()
            .position(|r| matches!(r, DiffRow::Line { new_line: None, .. }))
            .expect("expected a deleted diff row");
        app.diff_cursor = del_row;

        // Prepare a fake editor script that inserts 4 lines above `second`.
        let fake_ed = tmp.path().join("fake-vim");
        fs::write(
            &fake_ed,
            "#!/bin/sh\n\
             target=\"$1\"\n\
             cat > \"$target\" <<'EOF'\n\
pub fn first() -> u32 {\n\
    // added line 1\n\
    // added line 2\n\
    // added line 3\n\
    // added line 4\n\
    2\n\
}\n\
\n\
pub fn second(x: u32) -> u32 {\n\
    x + 2\n\
}\n\
EOF\n",
        )
        .unwrap();
        let mut perms = fs::metadata(&fake_ed).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&fake_ed, perms).unwrap();

        // Position symbol_index on `second` to verify symbol preservation across reload.
        let second_idx = app.diffs[app_idx]
            .symbols
            .iter()
            .position(|s| s.name == "second")
            .unwrap();
        app.symbol_index = second_idx;

        let ed_cmd = format!("\"{}\"", fake_ed.display());
        app.request_open_in_editor_with_env(Some(&ed_cmd));
        let req = app
            .pending_editor_launch
            .take()
            .expect("expected pending editor launch request");
        assert!(req.line.is_some_and(|ln| ln >= 1), "expected surviving line: {:?}", req.line);
        assert!(req.historical_scope_note.is_none());

        let outcome = crate::editor::execute_editor_launch(&req);
        assert!(matches!(
            outcome,
            crate::editor::EditorExecOutcome::Completed { modified: true, .. }
        ));
        app.reload_all(false);

        // Thread on `second` (originally line 6) must re-anchor to line 10 (`x + 2`)!
        assert_eq!(app.state.threads.len(), 1);
        assert_eq!(
            app.state.threads[0].anchor.start_line, 10,
            "thread anchor should track moved `x + 2` line after edit: {:?}",
            app.state.threads[0].anchor
        );
        assert_eq!(
            app.active_symbol().map(|s| s.name.as_str()),
            Some("second"),
            "active symbol should remain anchored on `second` after reload"
        );

        // 4. Historical scope attaches explicit working-tree note.
        app.state.scope = DiffScope::LastCommit;
        app.reload_all(false);
        let hist_idx = app
            .diffs
            .iter()
            .position(|d| d.path == "src/app.rs")
            .unwrap();
        app.active_file_idx = hist_idx;
        app.request_open_in_editor_with_env(Some("vim"));
        let hist_req = app
            .pending_editor_launch
            .take()
            .expect("historical scope should still allow opening existing working-tree file");
        assert_eq!(hist_req.historical_scope_note.as_deref(), Some("Last commit"));

        // 5. Lowercase `o` still routes to Rex viewer (NOT $EDITOR), and `?` Help shows both `o` and `O`.
        app.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE));
        assert!(app.pending_editor_launch.is_none());
        assert!(
            app.status_message
                .as_deref()
                .unwrap_or_default()
                .contains("Rex file viewer"),
            "lowercase `o` must keep pointing to Rex viewer: {:?}",
            app.status_message
        );
        app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
        for ch in "/open in".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let help_screen = render_to_string(&app, 120, 34);
        assert!(
            help_screen.contains("Open in the Rex viewer") && help_screen.contains("Open in $EDITOR"),
            "Help must clearly document both `o` (Rex viewer) and `O` ($EDITOR):\n{help_screen}"
        );

        // 6. Editor swap/backup temp files are ignored by fs watcher while real source files are watched.
        assert!(crate::tui::should_ignore_watch_path(Path::new("/repo/src/.app.rs.swp")));
        assert!(crate::tui::should_ignore_watch_path(Path::new("/repo/src/app.rs~")));
        assert!(crate::tui::should_ignore_watch_path(Path::new("/repo/src/.#app.rs")));
        assert!(crate::tui::should_ignore_watch_path(Path::new("/repo/src/#app.rs#")));
        assert!(crate::tui::should_ignore_watch_path(Path::new("/repo/src/4913")));
        assert!(!crate::tui::should_ignore_watch_path(Path::new("/repo/src/app.rs")));
    }

    #[test]
    fn ipad_files_rail_keeps_filenames_and_folders_untruncated_and_persists_manual_width() {
        let (tmp, mut app) = sample_app(103);
        let template = app.diffs[0].clone();
        let make_file = |path: &str, added: usize, deleted: usize| {
            let mut f = template.clone();
            f.path = path.into();
            f.added = added;
            f.deleted = deleted;
            f
        };
        app.diffs = vec![
            make_file("src/tui/actions.rs", 120, 14),
            make_file("src/tui/browse.rs", 85, 19),
            make_file("src/tui/inline_threads.rs", 210, 44),
            make_file("src/tui/render/composer.rs", 412, 9),
            make_file("src/tui/render/footer.rs", 517, 8),
        ];
        app.state.threads[0].anchor.file = "src/tui/actions.rs".into();
        app.refresh_natural_rail_width();

        app.on_resize(103);
        let wide_ipad = render_to_string(&app, 103, 57);
        for name in [
            "actions.rs",
            "browse.rs",
            "inline_threads.rs",
            "composer.rs",
            "footer.rs",
            "render/",
        ] {
            assert!(
                wide_ipad.contains(name),
                "expected untruncated `{name}` at 103x57:\n{wide_ipad}"
            );
        }
        assert!(!wide_ipad.contains("rend…"), "folder must drop stats before truncating:\n{wide_ipad}");
        let rail_103 = app.hit_map.borrow().rail_area.unwrap();
        assert!((25..=37).contains(&rail_103.width), "unexpected 103 rail width: {}", rail_103.width);

        app.on_resize(83);
        assert!(!app.is_rail_visible(83));
        app.toggle_rail();
        assert!(app.is_rail_visible(83));
        let narrow_ipad = render_to_string(&app, 83, 57);
        let rail_83 = app.hit_map.borrow().rail_area.unwrap();
        assert!((24..=32).contains(&rail_83.width), "unexpected 83 rail width: {}", rail_83.width);
        assert!(83 - rail_83.width >= 51, "main pane must keep >= 51 cols on 83x57");
        for name in [
            "actions.rs",
            "browse.rs",
            "inline_threads.rs",
            "composer.rs",
            "footer.rs",
            "render/",
        ] {
            assert!(
                narrow_ipad.contains(name),
                "expected untruncated `{name}` at 83x57:\n{narrow_ipad}"
            );
        }

        let close_rect = find_hit_rect(&app, |t| matches!(t, ClickTarget::ToggleRail));
        assert_eq!(close_rect.y, rail_83.y);
        assert!(narrow_ipad.contains(" × │"), "expected a close button on narrow rail:\n{narrow_ipad}");
        app.handle_mouse(click_left(close_rect.x, close_rect.y));
        assert!(!app.is_rail_visible(83));

        fs::create_dir_all(tmp.path().join("very/deep")).unwrap();
        fs::write(
            tmp.path().join("very/deep/extremely_long_filename_that_exceeds_narrow_rail.rs"),
            "fn f() {}\n",
        )
        .unwrap();
        assert!(git_cmd(tmp.path()).args(["init", "-q"]).status().unwrap().success());
        app.handle_key(KeyEvent::new(KeyCode::Char('4'), KeyModifiers::NONE));
        let tree_screen = render_to_string(&app, 83, 30);
        let tree_rail = app.hit_map.borrow().rail_area.unwrap();
        let long_row = tree_screen
            .lines()
            .find(|line| line.contains("extremely_long"))
            .expect("expected truncated long file row in All Files");
        let rail_prefix: String = long_row.chars().take(usize::from(tree_rail.width)).collect();
        assert!(
            rail_prefix.ends_with("… │"),
            "All Files row must truncate with ellipsis and 1-col margin before border: {rail_prefix:?}"
        );
        app.handle_key(KeyEvent::new(KeyCode::Char('4'), KeyModifiers::NONE));

        app.on_resize(130);
        app.rail_override = None;
        let store = app.store.clone().unwrap();
        app.handle_key(KeyEvent::new(KeyCode::Char('>'), KeyModifiers::NONE));
        let saved_width = store.display_prefs(&app.state.repo_root).rail_width;
        assert!(saved_width.is_some());
        assert_eq!(store.display_prefs("other-repo").rail_width, None);
        let restored = App::new(
            app.repo.clone(),
            store.clone(),
            app.state.clone(),
            app.diffs.clone(),
            None,
            130,
            &LaunchOptions::default(),
        );
        assert_eq!(restored.display.rail_width(130), saved_width.unwrap());
        for ch in ['g', '~'] {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(store.display_prefs(&app.state.repo_root).rail_width, None);

        app.store = None;
        app.handle_key(KeyEvent::new(KeyCode::Char('>'), KeyModifiers::NONE));
        assert_eq!(store.display_prefs(&app.state.repo_root).rail_width, None);
    }

    #[test]
    fn rail_divider_three_column_drag_vs_tap_and_single_tap_focus_main() {
        let (_tmp, mut app) = sample_app_with_source_file(130);
        let mut second = app.diffs[0].clone();
        second.path = "src/other.rs".into();
        let second_idx = app.diffs.len();
        app.diffs.push(second);
        app.focus = Focus::FileRail;
        render_to_string(&app, 130, 36);

        let other_rect = find_hit_rect(&app, |t| {
            matches!(t, ClickTarget::RailFileSelect { file_idx, .. } if *file_idx == second_idx)
        });
        app.handle_mouse(click_left(other_rect.x + 6, other_rect.y));
        assert_eq!(app.active_file_idx, second_idx);
        assert_eq!(app.focus, Focus::Main);

        render_to_string(&app, 130, 36);
        let rail = app.hit_map.borrow().rail_area.unwrap();
        let first_rect = find_hit_rect(&app, |t| {
            matches!(t, ClickTarget::RailFileSelect { file_idx: 0, .. })
        });
        app.handle_mouse(click_left(rail.right() - 2, first_rect.y));
        app.handle_mouse(release_left(rail.right() - 2, first_rect.y));
        assert_eq!(app.active_file_idx, 0);
        assert_eq!(app.focus, Focus::Main);
        assert_eq!(app.display.rail_width(130), rail.width);

        for (start_col, target_col, expected_w) in [
            (rail.right() - 2, 39, 40),
            (40, 34, 35),
        ] {
            render_to_string(&app, 130, 36);
            app.handle_mouse(click_left(start_col, rail.y + 1));
            app.handle_mouse(drag_left(target_col, rail.y + 1));
            app.handle_mouse(release_left(target_col, rail.y + 1));
            assert_eq!(app.display.rail_width(130), expected_w);
        }
    }

    #[test]
    fn preview_symbol_stays_synced_after_reload_with_hidden_unchanged_first_symbol_and_empty_notice_wraps() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let run_git = |args: &[&str]| {
            let status = git_cmd(root)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };

        run_git(&["init", "-b", "main"]);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/main.rs"),
            "mod notes;\n\nenum Commands {\n    Init,\n}\n\nfn main() {}\n",
        )
        .unwrap();
        fs::write(root.join("src/other.rs"), "fn alpha() {}\n").unwrap();
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "initial"]);

        fs::write(root.join("src/other.rs"), "fn alpha() { let _ = 1; }\n").unwrap();
        run_git(&["add", "src/other.rs"]);
        run_git(&["commit", "-m", "touch other"]);

        fs::write(
            root.join("src/main.rs"),
            "mod notes;\n\nenum Commands {\n    Init,\n    Review,\n}\n\nfn main() {}\n",
        )
        .unwrap();
        run_git(&["add", "src/main.rs"]);
        run_git(&["commit", "-m", "touch Commands only"]);

        let repo = crate::vcs::detect_repo(root).unwrap();
        let store = Store::with_root(tmp.path().join("state"));
        let commits = crate::vcs::list_recent_commits(&repo, 5).unwrap();
        let mut state = store
            .load_or_create(
                &repo.root.to_string_lossy(),
                repo.vcs,
                Some("main".into()),
                Some(DiffScope::Commit),
            )
            .unwrap();
        state.commit_ref = Some(commits[1].sha.clone());
        let active_ref = state.active_ref();
        let diffs = crate::vcs::load_diffs(&repo, state.scope, active_ref.as_deref(), None).unwrap();
        let mut app = App::new(repo, store, state, diffs, None, 103, &LaunchOptions::default());
        assert_eq!(app.active_symbol().map(|s| s.name.as_str()), Some("alpha"));

        app.state.commit_ref = Some(commits[0].sha.clone());
        app.reload_all(false);
        assert_eq!(
            app.active_symbol().map(|s| s.name.as_str()),
            Some("Commands"),
            "active_symbol must align with first changed symbol after reload"
        );
        let screen = render_to_string(&app, 103, 36);
        assert!(
            screen.contains("enum Commands ─"),
            "Preview title must match highlighted symbol `Commands`:\n{screen}"
        );
        assert!(
            !screen.contains("mod notes; ─"),
            "Preview must never point at hidden unchanged `mod notes;`:\n{screen}"
        );

        app.symbol_index = 0;
        assert_eq!(app.active_symbol().map(|s| s.name.as_str()), Some("Commands"));

        app.diffs[0].hunks.clear();
        app.view_mode = ViewMode::SymbolDiff;
        let narrow = render_to_string(&app, 48, 24);
        assert!(
            narrow.contains("No changes inside") && narrow.contains("3 opens the file"),
            "expected wrapped EmptyNotice text:\n{narrow}"
        );
        assert!(
            !narrow.contains("3 for F\n"),
            "EmptyNotice must not clip mid-word:\n{narrow}"
        );
    }

    #[test]
    fn split_pure_added_cursor_reflow_selection_clear_narrow_full_diff_and_quiet_toggles() {
        let (_tmp, mut app) = sample_app_with_source_file(140);
        app.diffs[0].hunks[0].lines = vec![
            DiffLine {
                kind: DiffLineKind::Add,
                old_line: None,
                new_line: Some(1),
                text: "let first = 1;".into(),
            },
            DiffLine {
                kind: DiffLineKind::Add,
                old_line: None,
                new_line: Some(2),
                text: "let second = 2;".into(),
            },
        ];
        app.view_mode = ViewMode::FullFileDiff;
        app.diff_layout = DiffLayout::Split;
        app.focus = Focus::Main;
        let first_add_row = app
            .split_diff_rows()
            .iter()
            .position(|r| matches!(r, SplitRow::Pair { left: None, right: Some(s) } if s.text == "let first = 1;"))
            .expect("expected pure-added Split row");
        app.diff_cursor = first_add_row;

        app.selection_anchor = Some(first_add_row);
        app.diff_cursor = first_add_row + 1;
        let split_range = render_to_string(&app, 140, 28);
        assert!(
            split_range.lines().any(|l| l.contains("┃") && l.contains("let first = 1;"))
                && split_range.lines().any(|l| l.contains("┃") && l.contains("let second = 2;")),
            "pure-added Split range must render ┃ on right half:\n{split_range}"
        );

        app.on_resize(80);
        assert_eq!(app.effective_diff_layout(80), DiffLayout::Unified);
        assert!(app.selection_anchor.is_none());

        app.on_resize(140);
        assert_eq!(app.effective_diff_layout(140), DiffLayout::Split);
        app.selection_anchor = Some(first_add_row);
        app.resize_rail(60);
        assert_eq!(app.effective_diff_layout(140), DiffLayout::Unified);
        assert!(app.selection_anchor.is_none());

        let mut second = app.diffs[0].clone();
        second.path = "src/second.rs".into();
        let second_idx = app.diffs.len();
        app.diffs.push(second);
        app.on_resize(78);
        app.view_mode = ViewMode::FullFileDiff;
        app.focus = Focus::Main;
        app.handle_key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE));
        assert_eq!(app.active_file_idx, second_idx);
        assert_eq!(app.view_mode, ViewMode::FullFileDiff);
        app.handle_key(KeyEvent::new(KeyCode::Char('['), KeyModifiers::NONE));
        assert_eq!(app.active_file_idx, 0);
        assert_eq!(app.view_mode, ViewMode::FullFileDiff);

        app.state.agent_notes.push(crate::model::AgentNote {
            id: "N1".into(),
            anchor: app.state.threads[0].anchor.clone(),
            kind: crate::model::NoteKind::Risk,
            evidence: None,
            body: "Check boundary".into(),
            dismissed: false,
        });
        app.clear_status();
        app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        assert!(app.inline_threads.hidden && app.status_message.is_none());
        app.handle_key(KeyEvent::new(KeyCode::Char('I'), KeyModifiers::NONE));
        assert!(app.focus_only && app.status_message.is_none());
        app.handle_key(KeyEvent::new(KeyCode::Char('|'), KeyModifiers::NONE));
        assert!(app.status_message.is_none());
        app.handle_key(KeyEvent::new(KeyCode::Char('E'), KeyModifiers::NONE));
        assert!(app.folds.expand_all_context && app.status_message.is_none());
        for ch in ['g', 'a'] {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert!(app.guidance.visible && app.status_message.is_none());
        for ch in ['g', 'A'] {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert!(app.nav.advance && app.status_message.is_none());
    }

    #[test]
    fn all_ten_text_inputs_position_hardware_cursor_without_fake_bar_glyphs() {
        let (_tmp, mut app) = sample_app_with_source_file(110);
        let key = |code, mods| KeyEvent::new(code, mods);
        let assert_cursor_clean = |app: &App, label: &str| -> (String, ratatui::layout::Position) {
            let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
            terminal.draw(|f| draw(f, app)).unwrap();
            let screen = buffer_to_string(terminal.backend().buffer());
            assert!(
                !screen.contains('▏'),
                "{label} must never draw static ▏ cursor glyph:\n{screen}"
            );
            let pos = terminal.get_cursor_position().unwrap();
            assert!(
                pos.x < 100 && pos.y < 30,
                "{label} cursor out of bounds: {pos:?}"
            );
            (screen, pos)
        };

        assert!(!app.has_active_text_input());

        app.handle_key(key(KeyCode::Char('c'), KeyModifiers::NONE));
        assert!(app.has_active_text_input());
        app.handle_paste("界\t端".into());
        assert_eq!(app.composer.as_ref().unwrap().body, "界    端");
        app.handle_key(key(KeyCode::Char('x'), KeyModifiers::ALT));
        app.handle_key(key(KeyCode::Char('v'), KeyModifiers::SUPER));
        assert_eq!(app.composer.as_ref().unwrap().body, "界    端");
        let (screen, pos) = assert_cursor_clean(&app, "InlineComposer");
        assert!(screen.contains("界    端") && !screen.contains("Cmd/Ctrl"));
        assert!(pos.x > 0 && pos.y > 0);
        app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.has_active_text_input());

        app.handle_key(key(KeyCode::Char('g'), KeyModifiers::NONE));
        app.handle_key(key(KeyCode::Char('/'), KeyModifiers::NONE));
        assert!(app.has_active_text_input());
        app.handle_paste("cafe\u{0301}\t".into());
        let (_, pos) = assert_cursor_clean(&app, "nav.draft");
        assert_eq!(pos.y, 29);
        app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE));

        app.handle_key(key(KeyCode::Char(':'), KeyModifiers::NONE));
        assert!(app.has_active_text_input());
        app.handle_key(key(KeyCode::Char('4'), KeyModifiers::NONE));
        app.handle_key(key(KeyCode::Char('2'), KeyModifiers::ALT));
        app.handle_key(key(KeyCode::Char('9'), KeyModifiers::SUPER));
        let (screen, pos) = assert_cursor_clean(&app, "goto_line");
        assert!(screen.contains("Go to line  :4") && !screen.contains(":42") && !screen.contains(":49"));
        assert_eq!(pos.y, 29);
        app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE));

        app.handle_key(key(KeyCode::Char('p'), KeyModifiers::CONTROL));
        assert!(app.has_active_text_input());
        app.handle_paste("e\u{0301}abc".into());
        let (_, pos_files) = assert_cursor_clean(&app, "QuickSearch::Files");
        let modal = app.hit_map.borrow().overlay_modal_area.unwrap();
        assert!(crate::tui::rect_contains(modal, pos_files.x, pos_files.y));
        app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE));
        app.handle_key(key(KeyCode::Char('r'), KeyModifiers::CONTROL));
        app.handle_key(key(KeyCode::Char('d'), KeyModifiers::CONTROL));
        let Overlay::QuickSearch(ref qs) = app.overlay else {
            panic!("expected QuickSearch");
        };
        assert!(qs.case_sensitive && qs.changed_only);
        let (screen, pos_content) = assert_cursor_clean(&app, "QuickSearch::Content");
        assert!(screen.contains("Ctrl+R case") && screen.contains("Ctrl+D changed"));
        assert!(crate::tui::rect_contains(modal, pos_content.x, pos_content.y));
        app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE));

        app.handle_key(key(KeyCode::Char('f'), KeyModifiers::CONTROL));
        assert!(app.has_active_text_input());
        let (_, pos_find) = assert_cursor_clean(&app, "QuickSearch::Find");
        let modal = app.hit_map.borrow().overlay_modal_area.unwrap();
        assert!(crate::tui::rect_contains(modal, pos_find.x, pos_find.y));
        app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE));

        app.overlay = Overlay::BranchPicker {
            selected: 0,
            filter: "main\u{0301}".into(),
            branches: Vec::new(),
        };
        assert!(app.has_active_text_input());
        let (_, pos) = assert_cursor_clean(&app, "BranchPicker");
        let modal = app.hit_map.borrow().overlay_modal_area.unwrap();
        assert!(crate::tui::rect_contains(modal, pos.x, pos.y));
        app.overlay = Overlay::None;

        app.overlay = Overlay::CommitPicker {
            selected: 0,
            filter: "abc".into(),
            commits: Vec::new(),
            endpoint: None,
        };
        assert!(app.has_active_text_input());
        let (_, pos) = assert_cursor_clean(&app, "CommitPicker");
        let modal = app.hit_map.borrow().overlay_modal_area.unwrap();
        assert!(crate::tui::rect_contains(modal, pos.x, pos.y));
        app.overlay = Overlay::None;

        app.handle_key(key(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert!(app.has_active_text_input());
        app.handle_key(key(KeyCode::Char('r'), KeyModifiers::CONTROL));
        app.handle_key(key(KeyCode::Char('z'), KeyModifiers::SUPER));
        let (screen, pos) = assert_cursor_clean(&app, "RepoSearch");
        assert!(screen.contains("Ctrl+R Aa"));
        let modal = app.hit_map.borrow().overlay_modal_area.unwrap();
        assert!(crate::tui::rect_contains(modal, pos.x, pos.y));
        app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE));

        app.overlay = Overlay::Preview {
            scroll: 0,
            edit: Some("hello   ".into()),
        };
        assert!(app.has_active_text_input());
        app.handle_key(key(KeyCode::Char('x'), KeyModifiers::ALT));
        app.handle_key(key(KeyCode::Char('y'), KeyModifiers::SUPER));
        let Overlay::Preview { edit: Some(ref note), .. } = app.overlay else {
            panic!("expected Preview edit");
        };
        assert_eq!(note, "hello   ");
        let (screen, pos) = assert_cursor_clean(&app, "Preview::edit");
        let modal = app.hit_map.borrow().overlay_modal_area.unwrap();
        assert!(screen.contains("hello   "));
        assert!(crate::tui::rect_contains(modal, pos.x, pos.y));
        assert_eq!(modal.y, 30 / 6);
        let inner_w = popup::Popup::picker(Rect::new(0, 0, 100, 30), 96).capacity().width as usize;
        app.overlay = Overlay::Preview {
            scroll: 0,
            edit: Some("a".repeat(inner_w).into()),
        };
        let (_, wrapped_pos) = assert_cursor_clean(&app, "Preview::edit right edge");
        assert!(wrapped_pos.y > pos.y && wrapped_pos.x < modal.right());
        app.overlay = Overlay::None;

        app.overlay = Overlay::PullRequest;
        assert!(!app.has_active_text_input());
        let _ = render_to_string(&app, 100, 30);
        let pr_y_before = app.hit_map.borrow().overlay_modal_area.unwrap().y;
        assert_eq!(pr_y_before, 30 / 6);
        app.handle_key(key(KeyCode::Char('/'), KeyModifiers::NONE));
        assert!(app.has_active_text_input());
        app.handle_paste(" 123 ".into());
        app.handle_key(key(KeyCode::Char('x'), KeyModifiers::ALT));
        app.handle_key(key(KeyCode::Char('v'), KeyModifiers::SUPER));
        let (screen, pos) = assert_cursor_clean(&app, "PR lookup");
        let pr_modal = app.hit_map.borrow().overlay_modal_area.unwrap();
        assert_eq!(pr_modal.y, pr_y_before);
        assert!(screen.contains("[ PR ]  123 "), "{screen}");
        assert!(crate::tui::rect_contains(pr_modal, pos.x, pos.y));
        app.overlay = Overlay::None;

        let discovered = [crate::vcs::DiscoveredRepo {
            name: "alpha".into(),
            rel_path: "alpha".into(),
            path: "/tmp/alpha".into(),
            vcs: VcsKind::Git,
            dirty_count: 2,
        }];
        let refs: Vec<&_> = discovered.iter().collect();
        let mut small = Terminal::new(TestBackend::new(39, 9)).unwrap();
        small
            .draw(|f| {
                crate::tui::draw_repo_picker_frame(
                    f,
                    std::path::Path::new("/tmp"),
                    &refs,
                    &"".into(),
                    0,
                    &Theme::no_color(),
                );
            })
            .unwrap();
        assert!(buffer_to_string(small.backend().buffer()).contains("Resize to 40×10"));

        let mut picker_term = Terminal::new(TestBackend::new(90, 24)).unwrap();
        picker_term
            .draw(|f| {
                crate::tui::draw_repo_picker_frame(
                    f,
                    std::path::Path::new("/tmp"),
                    &refs,
                    &"alp".into(),
                    0,
                    &Theme::no_color(),
                );
            })
            .unwrap();
        let picker_screen = buffer_to_string(picker_term.backend().buffer());
        assert!(picker_screen.contains("alpha") && !picker_screen.contains('▏'));
        let picker_pos = picker_term.get_cursor_position().unwrap();
        assert!(picker_pos.x < 90 && picker_pos.y < 24);
    }

    #[test]
    fn no_color_theme_emits_zero_rgb_and_uses_reversed_selection_everywhere() {
        let (_tmp, mut app) = sample_app_with_source_file(120);
        app.theme = Theme::no_color();
        app.state.brief = Some(ReviewBrief {
            summary: "Overview".into(),
            steps: vec![crate::model::BriefStep {
                file: "src/main.rs".into(),
                symbol: None,
                note: "Inspect entry".into(),
                group: None,
            }],
            annotations: Vec::new(),
            risks: Vec::new(),
            checks_run: Vec::new(),
            updated_at: 0,
        });
        app.brief_expanded = true;
        app.guidance.step = Some(0);

        let assert_no_color_and_reversed = |buf: &ratatui::buffer::Buffer, label: &str| {
            let mut saw_reversed = false;
            for y in 0..buf.area.height {
                for x in 0..buf.area.width {
                    let cell = &buf[(x, y)];
                    assert_eq!(
                        cell.fg,
                        Color::Reset,
                        "{label}: non-Reset fg {:?} at ({x},{y})",
                        cell.fg
                    );
                    assert_eq!(
                        cell.bg,
                        Color::Reset,
                        "{label}: non-Reset bg {:?} at ({x},{y})",
                        cell.bg
                    );
                    if cell.modifier.contains(Modifier::REVERSED) {
                        saw_reversed = true;
                    }
                }
            }
            assert!(saw_reversed, "{label}: expected Modifier::REVERSED selection");
        };

        let mut term = Terminal::new(TestBackend::new(120, 32)).unwrap();
        term.draw(|f| draw(f, &app)).unwrap();
        assert_no_color_and_reversed(term.backend().buffer(), "Main + Brief");

        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        term.draw(|f| draw(f, &app)).unwrap();
        assert_no_color_and_reversed(term.backend().buffer(), "QuickSearch");
        app.overlay = Overlay::None;

        app.open_preview();
        term.draw(|f| draw(f, &app)).unwrap();
        assert_no_color_and_reversed(term.backend().buffer(), "Preview");
        app.overlay = Overlay::None;

        app.diffs[0].path = "README.md".into();
        app.file_lines_cache.insert(
            "README.md".into(),
            vec!["# Title".into(), "Body line".into()],
        );
        app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        assert!(app.preview.is_some());
        term.draw(|f| draw(f, &app)).unwrap();
        assert_no_color_and_reversed(term.backend().buffer(), "Markdown preview");
    }

    #[test]
    fn modals_block_click_through_and_markdown_title_click_keeps_preview_open() {
        let (_tmp, mut app) = sample_app_with_source_file(120);
        let mut second = app.diffs[0].clone();
        second.path = "src/other.rs".into();
        let second_idx = app.diffs.len();
        app.diffs.push(second);

        let _ = render_to_string(&app, 120, 30);
        let rail_file1 = find_hit_rect(&app, |t| {
            matches!(t, ClickTarget::RailFileSelect { file_idx, .. } if *file_idx == second_idx)
        });
        let scope_pill = find_hit_rect(&app, |t| matches!(t, ClickTarget::OpenScopeMenu));

        app.handle_key(KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE));
        let _ = render_to_string(&app, 120, 30);
        app.handle_mouse(click_left(rail_file1.x + 1, rail_file1.y));
        app.handle_mouse(click_left(scope_pill.x + 1, scope_pill.y));
        assert_eq!(app.active_file_idx, 0);
        assert_eq!(app.overlay, Overlay::None);
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        let _ = render_to_string(&app, 120, 30);
        {
            let map = app.hit_map.borrow();
            assert!(map.rail_area.is_none());
            assert!(map.main_area.is_none());
            assert!(map.brief_area.is_none());
            assert!(map.code_rows.is_empty());
        }
        app.handle_mouse(click_left(0, 0));
        assert!(app.repo_search.is_none());
        assert_eq!(app.active_file_idx, 0);

        let wt_tmp = tempfile::tempdir().unwrap();
        let wt_root = wt_tmp.path().join("primary");
        std::fs::create_dir_all(&wt_root).unwrap();
        let run = |args: &[&str]| {
            assert!(
                git_cmd(&wt_root)
                    .args([
                        "-c",
                        "user.name=Test",
                        "-c",
                        "user.email=test@example.com",
                    ])
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        run(&["init", "-b", "main"]);
        std::fs::write(wt_root.join("a.rs"), "fn a() {}\n").unwrap();
        run(&["add", "a.rs"]);
        run(&["commit", "-m", "init"]);
        run(&["worktree", "add", "-b", "feat", "../wt2"]);
        let wt_repo = crate::vcs::detect_repo(&wt_root).unwrap();
        let wt_state = Store::fresh(
            wt_repo.root.to_str().unwrap(),
            wt_repo.vcs,
            DiffScope::LastCommit,
            None,
        );
        let mut wt_app = crate::tui::prepare_app(wt_repo, None, wt_state, LaunchOptions::default()).unwrap();
        wt_app.handle_key(KeyEvent::new(KeyCode::Char('W'), KeyModifiers::SHIFT));
        assert!(wt_app.has_active_text_input() && wt_app.has_blocking_modal());
        wt_app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT));
        wt_app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::SUPER));
        let _ = render_to_string(&wt_app, 100, 28);
        assert!(wt_app.hit_map.borrow().rail_area.is_none());
        assert!(wt_app.hit_map.borrow().main_area.is_none());
        wt_app.handle_mouse(click_left(0, 0));
        assert!(wt_app.checkout.is_none());

        app.overlay = Overlay::Help { all: true, scroll: 0, filter: None };
        let _ = render_to_string(&app, 120, 30);
        let modal = app.hit_map.borrow().overlay_modal_area.unwrap();
        app.hit_map.borrow_mut().push(
            Rect::new(modal.x + 1, modal.y + 1, 5, 1),
            ClickTarget::QuickSearchToggleCase,
        );
        app.handle_mouse(click_left(modal.x + 2, modal.y + 1));
        assert!(matches!(app.overlay, Overlay::Help { .. }));
        app.overlay = Overlay::None;

        app.diffs[0].path = "README.md".into();
        app.file_lines_cache.insert(
            "README.md".into(),
            vec!["# Heading".into(), "Line 2".into()],
        );
        app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        let _ = render_to_string(&app, 120, 30);
        let main_area = app.hit_map.borrow().main_area.unwrap();
        app.handle_mouse(click_left(main_area.x + 4, main_area.y));
        assert!(
            app.preview.is_some(),
            "clicking Markdown preview title row must not close preview"
        );
    }

    #[test]
    fn preview_is_top_anchored_ctrl_shortcuts_work_and_state_only_reload_preserves_markdown() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let run = |args: &[&str]| {
            assert!(
                git_cmd(root)
                    .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        run(&["init", "-b", "main"]);
        std::fs::write(root.join("README.md"), "# Hello\n\nInitial body.\n").unwrap();
        run(&["add", "README.md"]);
        run(&["commit", "-m", "initial"]);
        std::fs::write(root.join("README.md"), "# Hello\n\nUpdated body.\n").unwrap();

        let repo = crate::vcs::detect_repo(root).unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let store = Store::with_root(state_dir.path().to_path_buf());
        let state = store
            .load_or_create(
                repo.root.to_str().unwrap(),
                repo.vcs,
                Some("main".into()),
                Some(DiffScope::Uncommitted),
            )
            .unwrap();
        let mut app = crate::tui::prepare_app(repo, Some(store), state, LaunchOptions::default()).unwrap();

        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        app.handle_paste("Check this".into());
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(app.composer.is_none());
        assert_eq!(app.state.threads.len(), 1);
        assert!(matches!(app.overlay, Overlay::Preview { .. }));

        let _ = render_to_string(&app, 100, 30);
        let y_collapsed = app.hit_map.borrow().overlay_modal_area.unwrap().y;
        assert_eq!(y_collapsed, 30 / 6);
        app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        assert!(!app.batch.expanded.is_empty());
        let _ = render_to_string(&app, 100, 30);
        let y_expanded = app.hit_map.borrow().overlay_modal_area.unwrap().y;
        assert_eq!(y_expanded, y_collapsed);
        app.overlay = Overlay::None;

        app.state.brief = Some(ReviewBrief {
            summary: (1..=30).map(|i| format!("Line {i} of brief")).collect::<Vec<_>>().join("\n"),
            steps: Vec::new(),
            annotations: Vec::new(),
            risks: Vec::new(),
            checks_run: Vec::new(),
            updated_at: 0,
        });
        app.brief_expanded = true;
        let _ = render_to_string(&app, 80, 24);
        assert!(app.hit_map.borrow().brief_max_scroll > 0);
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL));
        assert!(app.brief_scroll > 0);
        let after_down = app.brief_scroll;
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
        assert!(app.brief_scroll > after_down);
        app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
        assert_eq!(app.brief_scroll, after_down);
        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL));
        assert_eq!(app.brief_scroll, 0);
        app.brief_expanded = false;

        app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        assert!(app.preview.is_some());
        app.store
            .as_ref()
            .unwrap()
            .mutate(app.state.id.as_str(), |disk| {
                disk.name = Some("Updated externally".into());
                Ok(())
            })
            .unwrap();
        app.reload_state_only();
        assert!(
            app.preview.is_some(),
            "state-only reload must preserve Markdown preview when file is unchanged"
        );
        assert_eq!(app.state.name.as_deref(), Some("Updated externally"));

        std::fs::write(root.join("README.md"), "# Hello\n\nChanged on disk!\n").unwrap();
        app.reload_state_only();
        assert!(
            app.preview.is_none(),
            "state-only reload must close Markdown preview if file content changed"
        );
    }

    fn init_isolated_git_repo(dir: &std::path::Path) {
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(dir)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.com",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-q", "-b", "main"]);
    }

    fn git_commit_all(dir: &std::path::Path, msg: &str) {
        for args in [vec!["add", "."], vec!["commit", "-qm", msg]] {
            let out = Command::new("git")
                .current_dir(dir)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.com",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(&args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    fn stub_png_header(w: u32, h: u32, extra_bytes: usize) -> Vec<u8> {
        let mut data = Vec::with_capacity(24 + extra_bytes);
        data.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        data.extend_from_slice(&13u32.to_be_bytes());
        data.extend_from_slice(b"IHDR");
        data.extend_from_slice(&w.to_be_bytes());
        data.extend_from_slice(&h.to_be_bytes());
        data.resize(24 + extra_bytes, 0x42);
        data
    }

    #[cfg(feature = "kitty-images")]
    fn encode_test_png(w: u32, h: u32, base: [u8; 4], patch: Option<(u32, u32, [u8; 4])>) -> Vec<u8> {
        let mut img = image::RgbaImage::from_pixel(w, h, image::Rgba(base));
        if let Some((pw, ph, color)) = patch {
            for y in 0..ph.min(h) {
                for x in 0..pw.min(w) {
                    img.put_pixel(x, y, image::Rgba(color));
                }
            }
        }
        let mut cur = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut cur, image::ImageFormat::Png)
            .unwrap();
        cur.into_inner()
    }

    #[cfg(feature = "kitty-images")]
    #[test]
    fn binary_png_diff_kitty_modes_wide_narrow_and_cached_redraw() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        init_isolated_git_repo(root);
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::write(root.join("src_keep.rs"), "pub fn keep() {}\n").unwrap();

        let old_png = encode_test_png(160, 80, [20, 40, 180, 255], None);
        let new_png = encode_test_png(160, 80, [20, 40, 180, 255], Some((40, 20, [240, 60, 60, 255])));
        fs::write(root.join("assets/banner.png"), &old_png).unwrap();
        git_commit_all(root, "initial");

        fs::write(root.join("assets/banner.png"), &new_png).unwrap();
        fs::write(root.join("src_keep.rs"), "pub fn keep() -> usize { 1 }\n").unwrap();

        let repo = vcs::detect_repo(root).unwrap();
        let store = Store::with_root(root.join(".state"));
        let state = Store::fresh(root.to_str().unwrap(), repo.vcs, DiffScope::Uncommitted, None);
        let diffs = vcs::load_diffs(&repo, state.scope, None, None).unwrap();
        let mut app = App::new(repo, store, state, diffs, None, 120, &LaunchOptions::default());
        app.kitty = crate::kitty::KittySession::new(
            true,
            crate::kitty::CellPixelSize::new(8, 16).unwrap(),
        );

        let png_idx = app
            .diffs
            .iter()
            .position(|d| d.path == "assets/banner.png")
            .expect("banner.png in diffs");
        app.select_file_by_idx(png_idx);
        app.focus = Focus::Main;

        let wide = render_to_string(&app, 120, 32);
        let wire = String::from_utf8(app.kitty.take_pending_writes()).unwrap();
        let uploads = wire.matches("\x1b_Ga=T,U=1,t=d,f=100,").count();
        assert_eq!(uploads, 2, "expected Before and After uploads, got:\n{wire}");
        assert!(wide.contains(crate::kitty::PLACEHOLDER_CHAR), "missing U+10EEEE:\n{wide}");
        let side_by_side_cap = wide
            .lines()
            .any(|l| l.contains("Before (160×80)") && l.contains("│") && l.contains("After (160×80)"));
        assert!(
            side_by_side_cap,
            "expected side-by-side Before │ After caption at 120x32:\n{wide}"
        );
        let side_by_side_img = wide.lines().any(|l| {
            let Some((left, right)) = l.rsplit_once(" │ ") else {
                return false;
            };
            left.contains(crate::kitty::PLACEHOLDER_CHAR)
                && right.contains(crate::kitty::PLACEHOLDER_CHAR)
        });
        assert!(
            side_by_side_img,
            "expected U+10EEEE placeholders on both sides of divider at 120x32:\n{wide}"
        );

        let _ = render_to_string(&app, 120, 32);
        assert!(
            app.kitty.take_pending_writes().is_empty(),
            "cached redraw must transmit 0 new bytes"
        );

        app.kitty
            .set_cell_pixel_size(crate::kitty::CellPixelSize::new(16, 30).unwrap());
        let _ = app.kitty.take_pending_writes();
        app.on_resize(83);
        let narrow = render_to_string(&app, 83, 57);
        let before_line = narrow
            .lines()
            .position(|l| l.contains("Before (160×80)"))
            .expect("stacked Before caption");
        let after_line = narrow
            .lines()
            .position(|l| l.contains("After (160×80)"))
            .expect("stacked After caption");
        assert!(
            before_line < after_line,
            "expected Before stacked above After at 83x57:\n{narrow}"
        );
        assert!(narrow.contains(crate::kitty::PLACEHOLDER_CHAR));
        let _ = app.kitty.take_pending_writes();

        app.on_resize(120);
        app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        assert_eq!(app.image_diff_mode, crate::tui::ImageDiffViewMode::PixelDiff);
        let pdiff = render_to_string(&app, 120, 32);
        assert!(
            pdiff.contains("800 / 12,800 px changed (6.25%)"),
            "expected exact changed-pixel percentage:\n{pdiff}"
        );
        assert!(pdiff.contains(crate::kitty::PLACEHOLDER_CHAR));
        let pdiff_wire = String::from_utf8(app.kitty.take_pending_writes()).unwrap();
        assert!(pdiff_wire.contains("\x1b_Ga=T,U=1,t=d,f=100,"));
        let _ = render_to_string(&app, 120, 32);
        assert!(
            app.kitty.take_pending_writes().is_empty(),
            "cached PixelDiff redraw must transmit 0 new bytes"
        );

        app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        assert_eq!(app.image_diff_mode, crate::tui::ImageDiffViewMode::After);
        let after_view = render_to_string(&app, 120, 32);
        assert!(after_view.contains("After (160×80)"));
        assert!(after_view.contains(crate::kitty::PLACEHOLDER_CHAR));
        let _ = app.kitty.take_pending_writes();

        app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        assert_eq!(app.image_diff_mode, crate::tui::ImageDiffViewMode::Before);
        let before_view = render_to_string(&app, 120, 32);
        assert!(before_view.contains("Before (160×80)"));
        assert!(before_view.contains(crate::kitty::PLACEHOLDER_CHAR));
        let _ = app.kitty.take_pending_writes();

        let pill_rect = find_hit_rect(&app, |t| {
            matches!(
                t,
                ClickTarget::SetImageDiffMode(crate::tui::ImageDiffViewMode::PixelDiff)
            )
        });
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: pill_rect.x,
            row: pill_rect.y,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.image_diff_mode, crate::tui::ImageDiffViewMode::PixelDiff);
    }

    #[test]
    fn binary_png_diff_non_kitty_no_color_and_corrupted_fallback_cards() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        init_isolated_git_repo(root);
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::write(root.join("assets/icon.png"), stub_png_header(320, 200, 100)).unwrap();
        git_commit_all(root, "initial");

        fs::write(root.join("assets/icon.png"), stub_png_header(640, 400, 3000)).unwrap();

        let repo = vcs::detect_repo(root).unwrap();
        let store = Store::with_root(root.join(".state"));
        let state = Store::fresh(root.to_str().unwrap(), repo.vcs, DiffScope::Uncommitted, None);
        let diffs = vcs::load_diffs(&repo, state.scope, None, None).unwrap();
        let mut app = App::new(repo, store, state, diffs, None, 100, &LaunchOptions::default());
        assert!(!app.kitty.is_supported());

        let plain = render_to_string(&app, 100, 28);
        assert!(app.kitty.take_pending_writes().is_empty());
        assert!(!plain.contains(crate::kitty::PLACEHOLDER_CHAR));
        assert!(plain.contains("PNG · Modified"), "{plain}");
        assert!(plain.contains("320×200"), "{plain}");
        assert!(plain.contains("640×400"), "{plain}");
        assert!(plain.contains("+2.8 KiB"), "{plain}");
        assert!(!plain.contains("Press o to open in Rex viewer"), "{plain}");
        assert!(plain.contains("c/gf to comment · Space to mark reviewed"), "{plain}");

        app.rex = Some(crate::rex::RexClient {
            rex_bin: std::path::PathBuf::from("rex"),
            current_block: Some("blk-review".into()),
        });
        let with_rex = render_to_string(&app, 100, 28);
        assert!(with_rex.contains("Press o to open in Rex viewer"), "{with_rex}");
        app.rex = None;

        app.on_resize(40);
        let tiny = render_to_string(&app, 40, 10);
        assert!(tiny.contains("PNG"), "{tiny}");
        assert!(app.kitty.take_pending_writes().is_empty());

        app.on_resize(100);
        app.theme = crate::theme::Theme::no_color();
        app.kitty.set_supported(false);
        let mut term = Terminal::new(TestBackend::new(100, 28)).unwrap();
        term.draw(|f| draw(f, &app)).unwrap();
        assert!(app.kitty.take_pending_writes().is_empty());
        let buf = term.backend().buffer();
        let mut saw_reversed = false;
        for y in 0..28u16 {
            for x in 0..100u16 {
                let cell = &buf[(x, y)];
                assert!(
                    !matches!(cell.fg, Color::Rgb(..)) && !matches!(cell.bg, Color::Rgb(..)),
                    "unexpected RGB color in NO_COLOR mode at ({x},{y}): {cell:?}"
                );
                if cell.modifier.contains(Modifier::REVERSED) {
                    saw_reversed = true;
                }
            }
        }
        assert!(saw_reversed, "expected REVERSED modifier in NO_COLOR mode");

        fs::write(root.join("assets/icon.png"), b"\x89PNG\r\n\x1a\ncorrupt-payload").unwrap();
        app.kitty = crate::kitty::KittySession::new(
            true,
            crate::kitty::CellPixelSize::new(8, 16).unwrap(),
        );
        app.reload_all(false);
        let corrupt = render_to_string(&app, 100, 28);
        assert!(corrupt.contains("PNG · Modified"), "{corrupt}");
        assert!(!corrupt.contains("Press o to open in Rex viewer"), "{corrupt}");
        assert!(corrupt.contains("c/gf to comment"), "{corrupt}");

        app.rex = Some(crate::rex::RexClient {
            rex_bin: std::path::PathBuf::from("rex"),
            current_block: Some("blk-review".into()),
        });
        let corrupt_with_rex = render_to_string(&app, 100, 28);
        assert!(corrupt_with_rex.contains("Press o to open in Rex viewer"), "{corrupt_with_rex}");
    }

    #[test]
    fn open_repo_png_asset_and_binary_image_threads_hit_rects() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        init_isolated_git_repo(root);
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::write(root.join("src_main.rs"), "fn main() {}\n").unwrap();
        #[cfg(feature = "kitty-images")]
        let logo_bytes = encode_test_png(120, 60, [10, 140, 90, 255], None);
        #[cfg(not(feature = "kitty-images"))]
        let logo_bytes = stub_png_header(120, 60, 64);
        fs::write(root.join("assets/logo.png"), &logo_bytes).unwrap();
        git_commit_all(root, "initial");

        fs::write(root.join("src_main.rs"), "fn main() { println!(\"hi\"); }\n").unwrap();

        let repo = vcs::detect_repo(root).unwrap();
        let store = Store::with_root(root.join(".state"));
        let state = Store::fresh(root.to_str().unwrap(), repo.vcs, DiffScope::Uncommitted, None);
        let diffs = vcs::load_diffs(&repo, state.scope, None, None).unwrap();
        assert!(!diffs.iter().any(|d| d.path == "assets/logo.png"));

        let mut app = App::new(repo, store, state, diffs, None, 100, &LaunchOptions::default());
        app.kitty = crate::kitty::KittySession::new(
            true,
            crate::kitty::CellPixelSize::new(8, 16).unwrap(),
        );

        app.open_repo_file("assets/logo.png", Some(1));
        assert_eq!(app.active_file().unwrap().path, "assets/logo.png");
        assert!(app.active_file().unwrap().binary);
        assert!(
            app.status_message
                .as_deref()
                .is_some_and(|m| m.contains("Opened repo image")),
            "status: {:?}",
            app.status_message
        );

        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert!(app.is_file_reviewed(app.active_file().unwrap()));

        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        assert!(app.composer.is_some());
        for ch in "Check logo padding".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.composer.is_none());
        assert_eq!(app.state.threads.len(), 1);
        assert_eq!(app.state.threads[0].anchor.kind, crate::model::AnchorKind::File);
        assert_eq!(app.state.threads[0].anchor.file, "assets/logo.png");

        let mut term = Terminal::new(TestBackend::new(100, 28)).unwrap();
        term.draw(|f| draw(f, &app)).unwrap();
        let thread_rect = find_hit_rect(&app, |t| {
            matches!(t, ClickTarget::DiffThreadRow { row_idx: 1 })
        });
        let buf = term.backend().buffer();
        let mut row_text = String::new();
        for x in 0..100u16 {
            row_text.push_str(buf[(x, thread_rect.y)].symbol());
        }
        assert!(
            row_text.contains("T1"),
            "hit rect y={} did not match rendered T1 row; got: {row_text:?}",
            thread_rect.y
        );
    }

    #[test]
    fn binary_image_evicts_slots_on_file_switch_and_suspend_teardown() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        init_isolated_git_repo(root);
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::write(root.join("src_a.rs"), "fn a() {}\n").unwrap();
        #[cfg(feature = "kitty-images")]
        let img_bytes = encode_test_png(64, 64, [80, 120, 200, 255], None);
        #[cfg(not(feature = "kitty-images"))]
        let img_bytes = stub_png_header(64, 64, 32);
        fs::write(root.join("assets/pic.png"), &img_bytes).unwrap();
        git_commit_all(root, "initial");

        fs::write(root.join("src_a.rs"), "fn a() -> i32 { 2 }\n").unwrap();
        #[cfg(feature = "kitty-images")]
        let img_bytes_v2 = encode_test_png(64, 64, [200, 80, 80, 255], None);
        #[cfg(not(feature = "kitty-images"))]
        let img_bytes_v2 = stub_png_header(64, 64, 48);
        fs::write(root.join("assets/pic.png"), &img_bytes_v2).unwrap();

        let repo = vcs::detect_repo(root).unwrap();
        let store = Store::with_root(root.join(".state"));
        let state = Store::fresh(root.to_str().unwrap(), repo.vcs, DiffScope::Uncommitted, None);
        let diffs = vcs::load_diffs(&repo, state.scope, None, None).unwrap();
        let mut app = App::new(repo, store, state, diffs, None, 120, &LaunchOptions::default());
        app.kitty = crate::kitty::KittySession::new(
            true,
            crate::kitty::CellPixelSize::new(8, 16).unwrap(),
        );

        let png_idx = app
            .diffs
            .iter()
            .position(|d| d.path == "assets/pic.png")
            .unwrap();
        let rs_idx = app
            .diffs
            .iter()
            .position(|d| d.path == "src_a.rs")
            .unwrap();
        app.select_file_by_idx(png_idx);

        let _ = render_to_string(&app, 120, 32);
        #[cfg(not(feature = "kitty-images"))]
        {
            app.kitty
                .prepare_image(&stub_png_header(16, 16, 0), 10, 10)
                .unwrap();
        }
        assert!(app.kitty.cached_slot_count() > 0);
        let _ = app.kitty.take_pending_writes();

        app.select_file_by_idx(rs_idx);
        assert_eq!(app.kitty.cached_slot_count(), 0);
        let switch_wire = String::from_utf8(app.kitty.take_pending_writes()).unwrap();
        assert!(
            switch_wire.contains("\x1b_Ga=d,d=A,q=2;\x1b\\"),
            "expected Kitty delete-all on file switch, got: {switch_wire:?}"
        );

        app.select_file_by_idx(png_idx);
        let _ = render_to_string(&app, 120, 32);
        #[cfg(not(feature = "kitty-images"))]
        {
            app.kitty
                .prepare_image(&stub_png_header(16, 16, 0), 10, 10)
                .unwrap();
        }
        let _ = app.kitty.take_pending_writes();

        let mut teardown_wire = Vec::new();
        crate::tui::leave_alt_terminal_with_kitty(&mut teardown_wire, Some(&app.kitty)).unwrap();
        let teardown_str = String::from_utf8_lossy(&teardown_wire);
        let kitty_pos = teardown_str
            .find("\x1b_Ga=d,d=A,q=2;\x1b\\")
            .expect("missing Kitty clear in teardown");
        let alt_pos = teardown_str
            .find("\x1b[?1049l")
            .expect("missing LeaveAlternateScreen in teardown");
        assert!(
            kitty_pos < alt_pos,
            "Kitty delete must precede LeaveAlternateScreen: {teardown_str:?}"
        );
    }

    #[test]
    fn parse_inline_markdown_handles_remote_local_and_pr_images_without_bang() {
        let theme = Theme::ansi_fallback();
        let base = Style::default().fg(theme.text);

        let remote_spans = parse_inline_markdown(
            r#"Before ![demo shot](https://example.com/demo.png "Caption") and ![](https://example.com/empty.png)"#,
            base,
            &theme,
        );
        let remote_text: String = remote_spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(
            remote_text,
            "Before [Image: demo shot] (https://example.com/demo.png) and [Image] (https://example.com/empty.png)"
        );
        assert!(!remote_text.contains("!demo"), "{remote_text}");

        let local_spans = parse_inline_markdown(
            "Inline ![icon](assets/icon.png) and ![](assets/logo.png) end",
            base,
            &theme,
        );
        let local_text: String = local_spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(
            local_text,
            "Inline [Image: icon (assets/icon.png)] and [Image: assets/logo.png] end"
        );
        assert!(!local_text.contains("!icon"), "{local_text}");

        use crate::forge::{Comment, PullRequest};
        use crate::tui::pr::Panel;
        let (_tmp, mut app) = sample_app_with_source_file(100);
        let (tx, rx) = std::sync::mpsc::channel();
        app.pr = Panel::receiving(Default::default(), rx);
        app.overlay = Overlay::PullRequest;
        tx.send(Ok(PullRequest {
            allow_local_jumps: true,
            number: 99,
            title: "Visual update".into(),
            url: "https://github.com/example/repo/pull/99".into(),
            author: "alice".into(),
            source: "ui".into(),
            target: "main".into(),
            head_sha: Some("sha99".into()),
            state: "OPEN".into(),
            body: "![screenshot](https://user-images.example/shot.png)".into(),
            checks: vec![],
            discussion: vec![Comment {
                author: "bob".into(),
                body: "![](https://user-images.example/comment.png)".into(),
                review_state: None,
                location: None,
                comment_id: None,
                thread_node_id: None,
                resolved: None,
            }],
            warnings: vec![],
        }))
        .unwrap();
        assert!(app.poll_pr());
        let rendered = render_to_string(&app, 100, 24);
        assert!(rendered.contains("[Image: screenshot]"), "{rendered}");
        assert!(rendered.contains("[Image]"), "{rendered}");
        assert!(!rendered.contains("!screenshot"), "{rendered}");
    }

    #[test]
    fn markdown_preview_and_brief_render_local_images_preserve_line_numbers_and_reject_traversal() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        init_isolated_git_repo(root);
        fs::create_dir_all(root.join("assets")).unwrap();

        #[cfg(feature = "kitty-images")]
        let png_v1 = encode_test_png(120, 80, [40, 140, 220, 255], None);
        #[cfg(not(feature = "kitty-images"))]
        let png_v1 = stub_png_header(120, 80, 32);
        fs::write(root.join("assets/review-demo.png"), &png_v1).unwrap();

        let md_v1 = [
            "# Intro",
            "![demo](assets/review-demo.png)",
            "![escape](../../outside.png)",
            "## Heading Below Image",
            "Body line five",
            "",
        ]
        .join("\n");
        fs::write(root.join("README.md"), &md_v1).unwrap();
        git_commit_all(root, "commit v1");
        let commit_v1 = String::from_utf8(
            std::process::Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(root)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string();

        #[cfg(feature = "kitty-images")]
        let png_v2 = encode_test_png(240, 120, [220, 80, 40, 255], None);
        #[cfg(not(feature = "kitty-images"))]
        let png_v2 = stub_png_header(240, 120, 64);
        fs::write(root.join("assets/review-demo.png"), &png_v2).unwrap();

        let outside_tmp = TempDir::new().unwrap();
        let outside_file = outside_tmp.path().join("secret.png");
        fs::write(&outside_file, &png_v2).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside_file, root.join("assets/symlink-escape.png")).unwrap();

        let md_v2 = [
            "# Intro",
            "![demo](assets/review-demo.png)",
            "![escape](../../outside.png)",
            #[cfg(unix)]
            "![sym](assets/symlink-escape.png)",
            #[cfg(not(unix))]
            "![escape2](/etc/passwd)",
            "## Heading Below Image",
            "Body line six",
            "",
        ]
        .join("\n");
        fs::write(root.join("README.md"), &md_v2).unwrap();

        let repo = vcs::detect_repo(root).unwrap();
        let store = Store::with_root(root.join(".state"));
        let mut state =
            Store::fresh(root.to_str().unwrap(), repo.vcs, DiffScope::Uncommitted, None);
        state.brief = Some(ReviewBrief {
            summary: "Walkthrough summary\n\n![brief demo](assets/review-demo.png)".into(),
            steps: vec![],
            risks: vec![],
            checks_run: vec![],
            annotations: vec![],
            updated_at: 0,
        });
        let diffs = vcs::load_diffs(&repo, state.scope, None, None).unwrap();
        let mut app = App::new(repo, store, state, diffs, None, 110, &LaunchOptions::default());

        let md_idx = app
            .diffs
            .iter()
            .position(|d| d.path == "README.md")
            .unwrap();
        app.select_file_by_idx(md_idx);

        app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        let non_kitty = render_to_string(&app, 110, 32);
        assert!(
            non_kitty.contains("▪ [Image: demo (assets/review-demo.png · 240×120"),
            "expected metadata fallback:\n{non_kitty}"
        );
        assert!(
            non_kitty.contains("path outside repository"),
            "expected path traversal / symlink rejection:\n{non_kitty}"
        );
        assert!(!non_kitty.contains(crate::kitty::PLACEHOLDER_CHAR));

        app.theme = Theme::no_color();
        app.kitty.set_supported(false);
        let no_color = render_to_string(&app, 110, 32);
        assert!(no_color.contains("▪ [Image: demo (assets/review-demo.png · 240×120"));
        assert!(!no_color.contains(crate::kitty::PLACEHOLDER_CHAR));

        app.theme = Theme::ansi_fallback();
        app.kitty = crate::kitty::KittySession::new(
            true,
            crate::kitty::CellPixelSize::new(8, 16).unwrap(),
        );
        let kitty_md = render_to_string(&app, 110, 36);
        #[cfg(feature = "kitty-images")]
        {
            assert!(
                kitty_md.contains(crate::kitty::PLACEHOLDER_CHAR),
                "expected U+10EEEE in Markdown preview:\n{kitty_md}"
            );
            assert!(
                kitty_md.contains("▪ Image: demo (240×120)"),
                "expected caption in Markdown preview:\n{kitty_md}"
            );
            let _ = app.kitty.take_pending_writes();
            let _ = render_to_string(&app, 110, 36);
            assert!(app.kitty.take_pending_writes().is_empty());
        }
        #[cfg(not(feature = "kitty-images"))]
        {
            assert!(
                kitty_md.contains("▪ [Image: demo (assets/review-demo.png · 240×120"),
                "expected metadata fallback without kitty-images:\n{kitty_md}"
            );
        }

        for _ in 0..40 {
            let screen = render_to_string(&app, 110, 36);
            if screen.contains("Markdown · README.md:5 ·") {
                break;
            }
            app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        }
        let at_heading = render_to_string(&app, 110, 36);
        assert!(
            at_heading.contains("Markdown · README.md:5 ·"),
            "failed to reach line 5 below image:\n{at_heading}"
        );
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        let composer = app
            .composer
            .as_ref()
            .expect("composer opened on heading below image");
        match &composer.mode {
            ComposerMode::NewThread { anchor, .. } => {
                assert_eq!(anchor.start_line, 5);
                assert_eq!(anchor.snippet, "## Heading Below Image");
            }
            other => panic!("expected NewThread anchor, got {other:?}"),
        }
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        let _ = app.kitty.take_pending_writes();
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.kitty.cached_slot_count(), 0);
        let close_wire = String::from_utf8(app.kitty.take_pending_writes()).unwrap();
        assert!(
            close_wire.contains("\x1b_Ga=d,d=A,q=2;\x1b\\"),
            "closing preview must evict Kitty slots: {close_wire:?}"
        );

        app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert!(app.brief_expanded);
        let brief_screen = render_to_string(&app, 110, 36);
        #[cfg(feature = "kitty-images")]
        {
            assert!(
                brief_screen.contains(crate::kitty::PLACEHOLDER_CHAR),
                "expected inline Kitty image in expanded Brief:\n{brief_screen}"
            );
            assert!(
                brief_screen.contains("▪ Image: brief demo (240×120)"),
                "expected Brief image caption:\n{brief_screen}"
            );
        }
        #[cfg(not(feature = "kitty-images"))]
        {
            assert!(
                brief_screen.contains("▪ [Image: brief demo (assets/review-demo.png · 240×120"),
                "expected Brief metadata fallback:\n{brief_screen}"
            );
        }
        let _ = app.kitty.take_pending_writes();
        app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert!(!app.brief_expanded);
        assert_eq!(app.kitty.cached_slot_count(), 0);
        let collapse_wire = String::from_utf8(app.kitty.take_pending_writes()).unwrap();
        assert!(
            collapse_wire.contains("\x1b_Ga=d,d=A,q=2;\x1b\\"),
            "collapsing Brief must evict Kitty slots: {collapse_wire:?}"
        );

        let repo_hist = vcs::detect_repo(root).unwrap();
        let store_hist = Store::with_root(root.join(".state-hist"));
        let state_hist = Store::fresh(
            root.to_str().unwrap(),
            repo_hist.vcs,
            DiffScope::Commit,
            Some(commit_v1.clone()),
        );
        let diffs_hist =
            vcs::load_diffs(&repo_hist, state_hist.scope, None, Some(&commit_v1)).unwrap();
        let mut hist_app = App::new(
            repo_hist,
            store_hist,
            state_hist,
            diffs_hist,
            None,
            110,
            &LaunchOptions::default(),
        );
        let hist_md_idx = hist_app
            .diffs
            .iter()
            .position(|d| d.path == "README.md")
            .unwrap();
        hist_app.select_file_by_idx(hist_md_idx);
        hist_app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        let hist_screen = render_to_string(&hist_app, 110, 32);
        assert!(
            hist_screen.contains("120×80"),
            "historical commit scope must load commit v1 120×80 blob, got:\n{hist_screen}"
        );
        assert!(
            !hist_screen.contains("240×120"),
            "historical commit scope leaked worktree 240×120 blob:\n{hist_screen}"
        );
    }

    #[test]
    fn svg_diff_visual_preview_toggle_and_markdown_svg_fence() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        init_isolated_git_repo(root);
        let svg_v1 = r##"<svg xmlns="http://www.w3.org/2000/svg" width="160" height="80"><rect width="160" height="80" fill="#224488"/></svg>
"##;
        let svg_v2 = r##"<svg xmlns="http://www.w3.org/2000/svg" width="160" height="80"><rect width="160" height="80" fill="#228844"/><circle cx="80" cy="40" r="24" fill="#ffffff"/></svg>
"##;
        fs::write(root.join("icon.svg"), svg_v1).unwrap();
        fs::write(root.join("guide.md"), "# Guide\n").unwrap();
        git_commit_all(root, "initial svg");

        fs::write(root.join("icon.svg"), svg_v2).unwrap();
        let md_with_svg = [
            "# Guide",
            "```svg",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="60">"##,
            r##"  <rect width="120" height="60" fill="#cc5500"/>"##,
            "</svg>",
            "```",
            "## After SVG Fence",
            "",
        ]
        .join("\n");
        fs::write(root.join("guide.md"), &md_with_svg).unwrap();

        let repo = vcs::detect_repo(root).unwrap();
        let store = Store::with_root(root.join(".state"));
        let state = Store::fresh(root.to_str().unwrap(), repo.vcs, DiffScope::Uncommitted, None);
        let diffs = vcs::load_diffs(&repo, state.scope, None, None).unwrap();
        let mut app = App::new(repo, store, state, diffs, None, 120, &LaunchOptions::default());
        app.kitty = crate::kitty::KittySession::new(
            true,
            crate::kitty::CellPixelSize::new(8, 16).unwrap(),
        );

        let svg_idx = app
            .diffs
            .iter()
            .position(|d| d.path == "icon.svg")
            .unwrap();
        app.select_file_by_idx(svg_idx);

        let xml_view = render_to_string(&app, 120, 32);
        assert!(xml_view.contains("<svg"), "default .svg should show XML diff:\n{xml_view}");
        assert!(!app.svg_preview_active);

        app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));

        #[cfg(not(feature = "svg-preview"))]
        {
            assert!(!app.svg_preview_active);
            assert!(
                app.status_message
                    .as_deref()
                    .is_some_and(|s| s.contains("--features svg-preview")),
                "expected helpful feature hint, got: {:?}",
                app.status_message
            );
        }

        #[cfg(feature = "svg-preview")]
        {
            assert!(app.svg_preview_active);
            let compare_view = render_to_string(&app, 120, 32);
            assert!(
                compare_view.contains("m/Esc XML diff · Tab mode"),
                "missing SVG preview header hint:\n{compare_view}"
            );
            assert!(
                compare_view.contains(crate::kitty::PLACEHOLDER_CHAR),
                "expected U+10EEEE SVG Compare cards:\n{compare_view}"
            );
            let _ = app.kitty.take_pending_writes();

            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
            assert_eq!(
                app.image_diff_mode,
                crate::tui::ImageDiffViewMode::PixelDiff
            );
            let pdiff_view = render_to_string(&app, 120, 32);
            assert!(
                pdiff_view.contains("Pixel diff:"),
                "expected SVG pixel diff summary:\n{pdiff_view}"
            );
            assert!(
                pdiff_view.contains(crate::kitty::PLACEHOLDER_CHAR),
                "expected U+10EEEE SVG pixel diff:\n{pdiff_view}"
            );
            let _ = app.kitty.take_pending_writes();

            app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            assert!(!app.svg_preview_active);
            assert_eq!(app.kitty.cached_slot_count(), 0);
            let back_to_xml = render_to_string(&app, 120, 32);
            assert!(back_to_xml.contains("<svg"), "expected XML diff after Esc:\n{back_to_xml}");

            app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
            assert!(app.svg_preview_active);
            app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
            assert!(!app.svg_preview_active);

            let md_idx = app
                .diffs
                .iter()
                .position(|d| d.path == "guide.md")
                .unwrap();
            app.select_file_by_idx(md_idx);
            app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
            let fence_view = render_to_string(&app, 120, 36);
            assert!(
                fence_view.contains("▪ SVG preview (120×60)"),
                "expected SVG fence preview caption:\n{fence_view}"
            );
            assert!(
                fence_view.contains(crate::kitty::PLACEHOLDER_CHAR),
                "expected U+10EEEE for ```svg fence:\n{fence_view}"
            );

            for _ in 0..40 {
                let s = render_to_string(&app, 120, 36);
                if s.contains("Markdown · guide.md:7 ·") {
                    break;
                }
                app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
            }
            let at_after = render_to_string(&app, 120, 36);
            assert!(
                at_after.contains("Markdown · guide.md:7 ·"),
                "failed to land on line 7 after ```svg fence:\n{at_after}"
            );
            app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
            let composer = app.composer.as_ref().expect("composer below svg fence");
            match &composer.mode {
                ComposerMode::NewThread { anchor, .. } => {
                    assert_eq!(anchor.start_line, 7);
                    assert_eq!(anchor.snippet, "## After SVG Fence");
                }
                other => panic!("expected NewThread anchor, got {other:?}"),
            }
        }
    }

    #[test]
    fn footer_shows_e_context_only_when_cursor_is_on_context_gap() {
        for layout in [DiffLayout::Unified, DiffLayout::Split] {
            let (_tmp, mut app) = sample_app_with_source_file(130);
            app.view_mode = ViewMode::FullFileDiff;
            app.diff_layout = layout;
            app.focus = Focus::Main;

            let (gap_idx, code_idx, hunk_idx) = match layout {
                DiffLayout::Unified => {
                    let rows = app.diff_rows();
                    let gap = rows
                        .iter()
                        .position(|r| matches!(r, DiffRow::ContextGap { .. }))
                        .expect("unified context gap");
                    let hunk = rows
                        .iter()
                        .position(|r| matches!(r, DiffRow::HunkHeader { .. }))
                        .expect("unified hunk header");
                    let code = rows
                        .iter()
                        .position(|r| matches!(r, DiffRow::Line { .. }))
                        .expect("unified code line");
                    (gap, code, hunk)
                }
                DiffLayout::Split => {
                    let rows = app.split_diff_rows();
                    let gap = rows
                        .iter()
                        .position(|r| matches!(r, SplitRow::Full(DiffRow::ContextGap { .. })))
                        .expect("split context gap");
                    let hunk = rows
                        .iter()
                        .position(|r| matches!(r, SplitRow::Full(DiffRow::HunkHeader { .. })))
                        .expect("split hunk header");
                    let code = rows
                        .iter()
                        .position(|r| matches!(r, SplitRow::Pair { .. }))
                        .expect("split code line");
                    (gap, code, hunk)
                }
            };

            app.diff_cursor = gap_idx;
            let on_gap = render_to_string(&app, 140, 28);
            let gap_footer = on_gap.lines().last().unwrap_or("");
            assert!(
                gap_footer.contains("e context"),
                "expected `e context` on ContextGap in {layout:?}, got: {gap_footer}"
            );

            app.diff_cursor = code_idx;
            let on_code = render_to_string(&app, 140, 28);
            let code_footer = on_code.lines().last().unwrap_or("");
            assert!(
                !code_footer.contains("e context"),
                "unexpected `e context` on regular code row in {layout:?}, got: {code_footer}"
            );

            app.diff_cursor = hunk_idx;
            let on_hunk = render_to_string(&app, 140, 28);
            let hunk_footer = on_hunk.lines().last().unwrap_or("");
            assert!(
                !hunk_footer.contains("e context"),
                "unexpected `e context` on hunk header in {layout:?}, got: {hunk_footer}"
            );
        }
    }

    #[test]
    fn symbolless_file_hides_esc_symbols_and_symbol_header_tabs() {
        let (_tmp, mut app) = sample_app(130);
        app.diffs[0].symbols.clear();
        app.view_mode = ViewMode::FullFileDiff;
        app.focus = Focus::Main;
        app.diff_cursor = 1;

        let wide = render_to_string(&app, 130, 28);
        let header = wide.lines().nth(1).unwrap_or("");
        let footer = wide.lines().last().unwrap_or("");
        assert!(header.contains("File diff"), "{header}");
        assert!(!header.contains("Symbol"), "{header}");
        assert!(
            !app.hit_map
                .borrow()
                .regions
                .iter()
                .any(|(_, t)| matches!(t, ClickTarget::SetView(_))),
            "symbol-less wide header should not register SetView hit targets"
        );
        assert!(footer.contains("Esc files") && !footer.contains("Esc symbols"), "{footer}");

        app.on_resize(80);
        let narrow = render_to_string(&app, 80, 24);
        let narrow_header = narrow.lines().nth(1).unwrap_or("");
        let narrow_footer = narrow.lines().last().unwrap_or("");
        assert!(narrow_header.contains("Diff"), "{narrow_header}");
        assert!(
            !app.hit_map
                .borrow()
                .regions
                .iter()
                .any(|(_, t)| matches!(t, ClickTarget::SetView(_))),
            "symbol-less narrow header should not register SetView hit targets"
        );
        assert!(
            !narrow_footer.contains("Esc files") && !narrow_footer.contains("Esc symbols"),
            "{narrow_footer}"
        );
    }

    #[test]
    fn hunk_fold_and_file_navigation_hints_require_multiple_targets() {
        let (_tmp, mut app) = sample_app_with_source_file(130);
        app.view_mode = ViewMode::FullFileDiff;
        app.focus = Focus::Main;
        app.diff_cursor = 2;

        let single_file = render_to_string(&app, 130, 28);
        let footer = single_file.lines().last().unwrap_or("");
        assert!(!footer.contains("[ / ] file"), "single file should hide [ / ] file: {footer}");
        assert!(!footer.contains("( / ) hunk"), "single hunk should hide ( / ) hunk: {footer}");

        let second_hunk = DiffHunk {
            header: "@@ -20,2 +20,2 @@".into(),
            old_start: 20,
            old_count: 2,
            new_start: 20,
            new_count: 2,
            hash: "hunk2".into(),
            lines: vec![DiffLine {
                kind: DiffLineKind::Add,
                old_line: None,
                new_line: Some(20),
                text: "let b = 2;".into(),
            }],
        };
        app.diffs[0].hunks.push(second_hunk);
        let mut second_file = app.diffs[0].clone();
        second_file.path = "src/other.rs".into();
        app.diffs.push(second_file);

        let multi = render_to_string(&app, 130, 28);
        let multi_footer = multi.lines().last().unwrap_or("");
        assert!(multi_footer.contains("( / ) hunk"), "{multi_footer}");
        assert!(multi_footer.contains("[ / ] file"), "{multi_footer}");

        app.diffs[0].hunks.clear();
        app.diffs[0].symbols.clear();
        app.view_mode = ViewMode::SymbolTree;
        let zero_hunk = render_to_string(&app, 130, 28);
        let zero_footer = zero_hunk.lines().last().unwrap_or("");
        assert!(!zero_footer.contains("Z fold file"), "{zero_footer}");
    }

    #[test]
    fn markdown_preview_shows_enter_link_only_on_linked_rows() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        init_isolated_git_repo(root);
        fs::write(
            root.join("README.md"),
            "Plain intro paragraph\n\nSee [docs](https://example.com/docs)\n",
        )
        .unwrap();
        git_commit_all(root, "initial");
        fs::write(
            root.join("README.md"),
            "Plain intro paragraph updated\n\nSee [docs](https://example.com/docs)\n",
        )
        .unwrap();

        let repo = vcs::detect_repo(root).unwrap();
        let store = Store::with_root(root.join(".state"));
        let state = Store::fresh(root.to_str().unwrap(), repo.vcs, DiffScope::Uncommitted, None);
        let diffs = vcs::load_diffs(&repo, state.scope, None, None).unwrap();
        let mut app = App::new(repo, store, state, diffs, None, 130, &LaunchOptions::default());
        app.focus = Focus::Main;

        app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        assert!(app.preview.is_some());
        app.clear_status();

        let first_row = render_to_string(&app, 130, 28);
        let first_footer = first_row.lines().last().unwrap_or("");
        assert!(!first_footer.contains("Enter link"), "plain row should hide Enter link: {first_footer}");
        assert!(first_footer.contains("m source") && first_footer.contains("c comment"), "{first_footer}");

        let mut saw_link_row = false;
        for _ in 0..8 {
            app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
            let view = render_to_string(&app, 130, 28);
            let footer = view.lines().last().unwrap_or("");
            if app.markdown_selected_has_link() {
                assert!(footer.contains("Enter link"), "linked row should show Enter link: {footer}");
                saw_link_row = true;
                break;
            }
        }
        assert!(saw_link_row, "expected cursor to reach the markdown link row");
    }

    #[test]
    fn image_hints_gate_mode_rex_viewer_and_reviewed_on_version_and_session() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        init_isolated_git_repo(root);
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::write(root.join("assets/deleted.png"), stub_png_header(64, 64, 64)).unwrap();
        fs::write(root.join("assets/static.png"), stub_png_header(64, 64, 64)).unwrap();
        git_commit_all(root, "initial");

        fs::write(root.join("assets/added.png"), stub_png_header(64, 64, 64)).unwrap();
        fs::remove_file(root.join("assets/deleted.png")).unwrap();

        let repo = vcs::detect_repo(root).unwrap();
        let store = Store::with_root(root.join(".state"));
        let state = Store::fresh(root.to_str().unwrap(), repo.vcs, DiffScope::Uncommitted, None);
        let diffs = vcs::load_diffs(&repo, state.scope, None, None).unwrap();
        let mut app = App::new(repo, store, state, diffs, None, 130, &LaunchOptions::default());
        app.focus = Focus::Main;

        let added_idx = app
            .diffs
            .iter()
            .position(|d| d.path == "assets/added.png")
            .unwrap();
        app.active_file_idx = added_idx;
        let added_no_rex = render_to_string(&app, 130, 28);
        let added_footer = added_no_rex.lines().last().unwrap_or("");
        assert!(!added_footer.contains("m mode"), "{added_footer}");
        assert!(!added_footer.contains("o Rex viewer"), "{added_footer}");
        assert!(added_footer.contains("Space reviewed"), "{added_footer}");
        let added_header = added_no_rex.lines().next().unwrap_or("");
        assert!(!added_header.contains("Unified |") && !added_header.contains("Split |"), "{added_header}");

        app.rex = Some(crate::rex::RexClient {
            rex_bin: std::path::PathBuf::from("rex"),
            current_block: Some("blk-1".into()),
        });
        let added_with_rex = render_to_string(&app, 130, 28);
        assert!(
            added_with_rex.lines().last().unwrap_or("").contains("o Rex viewer"),
            "{added_with_rex}"
        );

        let deleted_idx = app
            .diffs
            .iter()
            .position(|d| d.path == "assets/deleted.png")
            .unwrap();
        app.active_file_idx = deleted_idx;
        let deleted_view = render_to_string(&app, 130, 28);
        assert!(!deleted_view.contains("o Rex viewer"), "{deleted_view}");
        assert!(!deleted_view.contains("Press o to open in Rex viewer"), "{deleted_view}");

        app.open_repo_file("assets/static.png", Some(1));
        app.clear_status();
        let transient_view = render_to_string(&app, 130, 28);
        let transient_footer = transient_view.lines().last().unwrap_or("");
        assert!(!transient_footer.contains("m mode"), "{transient_footer}");
        assert!(!transient_footer.contains("Space reviewed"), "{transient_footer}");
        assert!(!transient_view.contains("Space to mark reviewed"), "{transient_view}");
    }

    #[test]
    fn rail_and_symbol_tree_footer_match_active_row() {
        let (_tmp, mut app) = sample_app_with_source_file(130);
        let mut muted = app.diffs[0].clone();
        muted.path = "Cargo.lock".into();
        muted.muted = true;
        app.diffs.push(muted);

        app.focus = Focus::FileRail;
        let muted_row = app
            .rail_entries()
            .iter()
            .position(|e| matches!(e, RailEntry::MutedHeader(_)))
            .expect("muted header");
        app.rail_index = muted_row;
        let on_muted = render_to_string(&app, 130, 28);
        let muted_footer = on_muted.lines().last().unwrap_or("");
        assert!(muted_footer.contains("Enter show"), "{muted_footer}");
        assert!(!muted_footer.contains("Space reviewed"), "{muted_footer}");

        app.focus = Focus::Main;
        app.view_mode = ViewMode::SymbolTree;
        let sym = &app.diffs[0].symbols[0];
        let thread_id = crate::store::add_thread(
            &mut app.state,
            ThreadAnchor {
                kind: crate::model::AnchorKind::Lines,
                file: app.diffs[0].path.clone(),
                start_line: sym.start_line,
                end_line: sym.end_line,
                symbol_path: Some(sym.id.clone()),
                ..ThreadAnchor::file(&app.diffs[0])
            },
            ThreadIntent::Fix,
            "Open symbol thread".into(),
            None,
        );
        app.expanded_symbols
            .insert(format!("{}::{}", app.diffs[0].path, sym.id));

        let rows = app.symbol_tree_rows();
        let code_row = rows
            .iter()
            .position(|r| matches!(r, SymbolTreeRow::CodeLine { .. }))
            .expect("code line in expanded symbol");
        let thread_row = rows
            .iter()
            .position(|r| matches!(r, SymbolTreeRow::ThreadHeader { thread_id: tid, .. } if tid == thread_id.as_str()))
            .expect("thread header in expanded symbol");

        app.symbol_row_cursor = code_row;
        let on_code = render_to_string(&app, 130, 28);
        let code_footer = on_code.lines().last().unwrap_or("");
        assert!(
            code_footer.contains("Enter open diff") && code_footer.contains("h collapse"),
            "{code_footer}"
        );

        app.symbol_row_cursor = thread_row;
        let on_open_thread = render_to_string(&app, 130, 28);
        let thread_footer = on_open_thread.lines().last().unwrap_or("");
        assert!(thread_footer.contains("p send"), "{thread_footer}");
        assert!(!thread_footer.contains("Enter expand"), "{thread_footer}");

        app.state
            .threads
            .iter_mut()
            .find(|t| t.id == thread_id)
            .unwrap()
            .status = ThreadStatus::Resolved;
        let on_resolved = render_to_string(&app, 130, 28);
        let resolved_footer = on_resolved.lines().last().unwrap_or("");
        assert!(
            resolved_footer.contains("Enter open or fold") && resolved_footer.contains("R reopen"),
            "{resolved_footer}"
        );
    }

    #[test]
    fn pull_request_modal_gates_inline_and_enter_hints_on_row() {
        use crate::forge::{Comment, Location, PullRequest};
        use crate::tui::pr::Panel;

        let (_tmp, mut app) = sample_app_with_source_file(120);
        let (tx, rx) = std::sync::mpsc::channel();
        app.pr = Panel::receiving(Default::default(), rx);
        app.overlay = Overlay::PullRequest;
        tx.send(Ok(PullRequest {
            number: 42,
            title: "Plain PR".into(),
            state: "OPEN".into(),
            author: "dev".into(),
            source: "feat".into(),
            target: "main".into(),
            head_sha: Some("sha42".into()),
            url: "https://github.com/org/repo/pull/42".into(),
            body: "Plain description line".into(),
            checks: Vec::new(),
            discussion: Vec::new(),
            warnings: Vec::new(),
            allow_local_jumps: true,
        }))
        .unwrap();
        assert!(app.poll_pr());

        let plain_row = render_to_string(&app, 120, 28);
        let plain_hint = plain_row
            .lines()
            .find(|l| l.contains("/ find PR"))
            .expect("PR modal hint line");
        assert!(!plain_hint.contains("n/N"), "{plain_hint}");
        assert!(!plain_hint.contains("Enter jump") && !plain_hint.contains("Enter open"), "{plain_hint}");

        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        let url_row = render_to_string(&app, 120, 28);
        let url_hint = url_row
            .lines()
            .find(|l| l.contains("/ find PR"))
            .expect("PR modal hint line on URL row");
        assert!(url_hint.contains("Enter open"), "{url_hint}");

        let (tx2, rx2) = std::sync::mpsc::channel();
        app.pr = Panel::receiving(Default::default(), rx2);
        tx2.send(Ok(PullRequest {
            number: 43,
            title: "Inline PR".into(),
            state: "OPEN".into(),
            author: "dev".into(),
            source: "feat".into(),
            target: "main".into(),
            head_sha: Some("sha43".into()),
            url: "https://github.com/org/repo/pull/43".into(),
            body: "Summary".into(),
            checks: Vec::new(),
            discussion: vec![Comment {
                author: "reviewer".into(),
                body: "Check this".into(),
                review_state: None,
                location: Some(Location {
                    path: "src/lib.rs".into(),
                    line: Some(1),
                    old_side: false,
                    outdated: false,
                }),
                comment_id: None,
                thread_node_id: None,
                resolved: None,
            }],
            warnings: Vec::new(),
            allow_local_jumps: true,
        }))
        .unwrap();
        assert!(app.poll_pr());
        let top_with_inline = render_to_string(&app, 120, 28);
        let top_hint = top_with_inline
            .lines()
            .find(|l| l.contains("/ find PR"))
            .expect("PR modal hint line with inline comments");
        assert!(top_hint.contains("n/N inline"), "{top_hint}");
        assert!(!top_hint.contains("Enter jump"), "{top_hint}");

        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        let on_inline = render_to_string(&app, 120, 28);
        let inline_hint = on_inline
            .lines()
            .find(|l| l.contains("/ find PR"))
            .expect("PR modal hint line on inline comment");
        assert!(inline_hint.contains("Enter jump"), "{inline_hint}");
    }

    #[test]
    fn g_prefix_hides_empty_targets_and_surfaces_when_populated() {
        let (_tmp, mut app) = sample_app_with_source_file(130);
        app.state.agent_notes.clear();
        app.state.brief = None;
        app.state.snapshots.clear();
        app.pending_g = true;

        let empty_g = render_to_string(&app, 130, 28);
        let empty_footer = empty_g.lines().last().unwrap_or("");
        assert!(!empty_footer.contains("n notes"), "{empty_footer}");
        assert!(!empty_footer.contains("w walk"), "{empty_footer}");
        assert!(!empty_footer.contains("R re-review"), "{empty_footer}");
        assert!(empty_footer.contains("/ paths"), "{empty_footer}");
        assert!(empty_footer.contains("f file comment"), "{empty_footer}");

        app.state.agent_notes.push(crate::model::AgentNote {
            id: "N1".into(),
            anchor: ThreadAnchor::file(&app.diffs[0]),
            kind: crate::model::NoteKind::Rationale,
            evidence: None,
            body: "Important note".into(),
            dismissed: false,
        });
        app.state.brief = Some(crate::model::ReviewBrief {
            summary: "Summary".into(),
            steps: vec![crate::model::BriefStep {
                group: None,
                file: app.diffs[0].path.clone(),
                symbol: None,
                note: "Look here".into(),
            }],
            annotations: Vec::new(),
            risks: Vec::new(),
            checks_run: Vec::new(),
            updated_at: 0,
        });
        app.state.snapshots.push(crate::model::RoundSnapshot {
            ref_id: "snap-1".into(),
            round: 1,
            created_at: 0,
            baseline: None,
        });

        let full_g = render_to_string(&app, 130, 28);
        let full_footer = full_g.lines().last().unwrap_or("");
        assert!(full_footer.contains("n notes"), "{full_footer}");
        assert!(full_footer.contains("w walk"), "{full_footer}");
        assert!(full_footer.contains("R re-review"), "{full_footer}");
    }

    #[cfg(feature = "svg-preview")]
    #[test]
    fn lazy_markdown_preview_uploads_only_visible_graphics_and_async_worker_renders_svg() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        init_isolated_git_repo(root);

        let svg_v1 = r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="60"><rect width="120" height="60" fill="#224488"/></svg>"##;
        let svg_v2 = r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="60"><rect width="120" height="60" fill="#228844"/></svg>"##;
        fs::write(root.join("chart.svg"), svg_v1).unwrap();
        fs::write(root.join("gallery.md"), "# Gallery\n").unwrap();
        git_commit_all(root, "initial");

        fs::write(root.join("chart.svg"), svg_v2).unwrap();
        let mut md = String::from("# Gallery\n\n");
        for i in 0..20 {
            md.push_str(&format!("## Diagram {i}\n\n```svg\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"120\" height=\"60\"><rect width=\"120\" height=\"60\" fill=\"#{:02x}4488\"/></svg>\n```\n\n", (i * 11) % 255));
        }
        fs::write(root.join("gallery.md"), &md).unwrap();

        let repo = vcs::detect_repo(root).unwrap();
        let store = Store::with_root(root.join(".state"));
        let state = Store::fresh(root.to_str().unwrap(), repo.vcs, DiffScope::Uncommitted, None);
        let diffs = vcs::load_diffs(&repo, state.scope, None, None).unwrap();
        let mut app = App::new(repo, store, state, diffs, None, 120, &LaunchOptions::default());
        app.kitty = crate::kitty::KittySession::new(
            true,
            crate::kitty::CellPixelSize::new(8, 16).unwrap(),
        );

        // 1. Opening a 20-SVG Markdown preview only uploads the graphics visible on screen.
        let md_idx = app.diffs.iter().position(|d| d.path == "gallery.md").unwrap();
        app.select_file_by_idx(md_idx);
        app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        let _ = render_to_string(&app, 120, 28);
        let initial_slots = app.kitty.cached_slot_count();
        assert!(
            (1..=4).contains(&initial_slots),
            "expected lazy viewport upload (1..=4 slots for 20-SVG doc), got {initial_slots}"
        );
        let wire = String::from_utf8(app.kitty.take_pending_writes()).unwrap();
        assert!(
            !wire.contains("a=d,d=I"),
            "lazy upload must not thrash or evict slots on initial layout"
        );

        // 2. Async graphics worker renders a non-blocking loading card first, then finishes via poll_graphics.
        app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        let svg_idx = app.diffs.iter().position(|d| d.path == "chart.svg").unwrap();
        app.select_file_by_idx(svg_idx);
        app.enable_async_graphics();
        app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        let frame1 = render_to_string(&app, 120, 32);
        assert!(
            frame1.contains("Rendering image…"),
            "first async frame should show loading placeholder without blocking:\n{frame1}"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.graphics_loading() && std::time::Instant::now() < deadline {
            app.poll_graphics();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!app.graphics_loading(), "async graphics worker timed out");
        let frame2 = render_to_string(&app, 120, 32);
        assert!(
            frame2.contains("Before (120×60)") && frame2.contains("After (120×60)"),
            "second frame after poll_graphics should show rasterized SVG comparison:\n{frame2}"
        );
    }

    #[test]
    fn rust_attribute_diff_tracks_symbol_and_zero_changed_symbol_files_open_in_full_diff() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        init_isolated_git_repo(root);

        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/imports.rs"),
            "use std::fmt;\n\npub struct ReviewId(pub String);\n",
        )
        .unwrap();
        fs::write(
            root.join("src/model.rs"),
            "pub struct ReviewId(pub String);\n\n#[derive(Debug, Clone, Copy)]\npub enum FileStatus {\n    Modified,\n}\n",
        )
        .unwrap();
        git_commit_all(root, "initial");

        fs::write(
            root.join("src/imports.rs"),
            "use std::fmt;\nuse std::path::PathBuf;\n\npub struct ReviewId(pub String);\n",
        )
        .unwrap();
        fs::write(
            root.join("src/model.rs"),
            "pub struct ReviewId(pub String);\n\n#[derive(Debug, Clone, Copy, Hash)]\npub enum FileStatus {\n    Modified,\n}\n",
        )
        .unwrap();

        let repo = vcs::detect_repo(root).unwrap();
        let store = Store::with_root(root.join(".state"));
        let state = Store::fresh(root.to_str().unwrap(), repo.vcs, DiffScope::Uncommitted, None);
        let diffs = vcs::load_diffs(&repo, state.scope, None, None).unwrap();

        let imports_idx = diffs.iter().position(|d| d.path == "src/imports.rs").unwrap();
        let model_idx = diffs.iter().position(|d| d.path == "src/model.rs").unwrap();
        assert!(diffs[imports_idx]
            .symbols
            .iter()
            .all(|s| s.change == SymbolChange::Unchanged || s.kind == LOOSE_KIND));

        // 1. Launching directly on a file with hunks outside any symbol opens FullFileDiff.
        let mut app = App::new(
            repo,
            store,
            state,
            diffs,
            None,
            120,
            &LaunchOptions {
                file: Some("src/imports.rs".into()),
                ..LaunchOptions::default()
            },
        );
        assert_eq!(app.view_mode, ViewMode::FullFileDiff);
        assert!(app.active_file_has_symbols());
        let imports_screen = render_to_string(&app, 120, 28);
        assert!(
            imports_screen.contains("use std::path::PathBuf;"),
            "expected import hunk in FullFileDiff:\n{imports_screen}"
        );
        assert!(
            !imports_screen.contains("No changes inside"),
            "must not land on an empty symbol preview:\n{imports_screen}"
        );

        // 2. Switching to src/model.rs where only #[derive] changed marks FileStatus as changed.
        app.select_file_by_idx(model_idx);
        app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE));
        assert_eq!(app.view_mode, ViewMode::SymbolTree);
        assert_eq!(
            app.active_symbol().map(|s| s.id.as_str()),
            Some("FileStatus")
        );
        let model_screen = render_to_string(&app, 120, 28);
        assert!(
            model_screen.contains("FileStatus ─")
                && model_screen.contains("#[derive(Debug, Clone, Copy, Hash)]"),
            "expected FileStatus preview to include edited attribute:\n{model_screen}"
        );

        // 3. Switching back from SymbolTree to src/imports.rs falls back to FullFileDiff.
        app.select_file_by_idx(imports_idx);
        assert_eq!(app.view_mode, ViewMode::FullFileDiff);
    }

    #[test]
    fn delete_matches_backspace_in_navigation_and_left_right_switch_between_files_and_diff() {
        let (_tmp, mut app) = sample_app_with_source_file(130);
        app.state.brief = None; // A brief groups files by order, without folders.
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

        // 1. Right from FileRail enters Main; Left on collapsed symbol returns to FileRail.
        assert_eq!(app.focus, Focus::FileRail);
        app.handle_key(key(KeyCode::Right));
        assert_eq!(app.focus, Focus::Main);
        assert_eq!(app.view_mode, ViewMode::SymbolTree);

        // Expand symbol with Right, collapse with Delete, then return to FileRail with Delete.
        app.handle_key(key(KeyCode::Right));
        assert!(app.is_active_symbol_expanded());
        app.handle_key(key(KeyCode::Delete));
        assert!(!app.is_active_symbol_expanded());
        assert_eq!(app.focus, Focus::Main);
        app.handle_key(key(KeyCode::Delete));
        assert_eq!(app.focus, Focus::FileRail);

        // 2. Folder navigation in FileRail: Delete jumps to folder and collapses it; Right expands, second Right enters Main.
        app.handle_key(key(KeyCode::Delete)); // src/auth.rs -> src/
        app.handle_key(key(KeyCode::Delete)); // collapse src/
        assert!(app.collapsed_folders.contains("src"));
        app.handle_key(key(KeyCode::Right)); // expand src/
        assert!(!app.collapsed_folders.contains("src"));
        assert_eq!(app.focus, Focus::FileRail);
        app.handle_key(key(KeyCode::Right)); // already expanded -> enter Main
        assert_eq!(app.focus, Focus::Main);

        // 3. FullFileDiff: first Delete/Left folds an unfolded hunk; second returns to FileRail.
        app.handle_key(key(KeyCode::Char('3')));
        assert_eq!(app.view_mode, ViewMode::FullFileDiff);
        app.position_diff_cursor_at_line(11);
        app.handle_key(key(KeyCode::Delete));
        assert!(app.hunk_folded(0));
        assert_eq!(app.focus, Focus::Main);
        app.handle_key(key(KeyCode::Left));
        assert_eq!(app.focus, Focus::FileRail);

        // Unfold hunk with Right from Main, then test unchanged context moves straight to FileRail without folding.
        app.handle_key(key(KeyCode::Right));
        assert_eq!(app.focus, Focus::Main);
        app.handle_key(key(KeyCode::Right));
        assert!(!app.hunk_folded(0));
        app.open_in_full_file_at(21);
        assert_eq!(app.focus, Focus::Main);
        app.handle_key(key(KeyCode::Left));
        assert!(!app.hunk_folded(0));
        assert_eq!(app.focus, Focus::FileRail);

        // 4. Narrow mode (rail hidden) keeps focus in Main on Left.
        app.on_resize(60);
        assert!(!app.is_rail_visible(app.last_width));
        assert_eq!(app.focus, Focus::Main);
        app.handle_key(key(KeyCode::Left));
        assert_eq!(app.focus, Focus::Main);
    }

    #[test]
    fn finish_modifiers_fall_through_and_empty_progress_does_not_open_finish() {
        let (_tmp, mut app) = sample_app_with_source_file(120);
        app.overlay = Overlay::Finish;
        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        assert!(matches!(app.overlay, Overlay::QuickSearch(_)));

        app.overlay = Overlay::Finish;
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
        assert!(!app.should_quit);
        assert_eq!(app.overlay, Overlay::None);

        // Marking a muted-only review (total == 0) must not open Finish.
        for file in &mut app.diffs {
            file.muted = true;
        }
        app.progress.take();
        assert_eq!(app.review_progress(), (0, 0, 100));
        app.after_mark(true);
        assert_eq!(app.overlay, Overlay::None);
    }

    #[test]
    fn action_open_closes_markdown_preview_and_preserves_missing_file_error() {
        let (tmp, mut app) = sample_app_with_source_file(120);
        std::fs::write(tmp.path().join("README.md"), "# Hello\n").unwrap();
        app.open_repo_file("README.md", None);
        app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        assert!(app.preview.is_some());
        app.batch.picking = true;

        app.apply_action(crate::tui::actions::Action::Open {
            file: "src/auth.rs".into(),
            symbol: Some("verify_token".into()),
        })
        .unwrap();
        assert!(app.preview.is_none());
        assert!(!app.batch.picking);
        assert_eq!(app.active_file().map(|f| f.path.as_str()), Some("src/auth.rs"));
        assert_eq!(app.view_mode, ViewMode::SymbolDiff);
        assert_eq!(app.active_symbol().map(|s| s.id.as_str()), Some("verify_token"));

        // Missing file must not jump to a symbol in the previous file or overwrite the error.
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        app.handle_paste("unfinished".into());
        app.apply_action(crate::tui::actions::Action::Open {
            file: "does/not/exist.rs".into(),
            symbol: Some("verify_token".into()),
        })
        .unwrap();
        assert!(
            app.status_message.as_deref().is_some_and(|m| !m.contains("Kept your unfinished")),
            "expected open error to remain visible, got: {:?}",
            app.status_message
        );
        assert!(app.recoverable.is_some());
    }

    #[test]
    fn header_layout_pill_and_progress_bar_stay_consistent_at_breakpoints() {
        let (_tmp, mut app) = sample_app_with_source_file(100);
        app.toggle_rail();
        app.view_mode = ViewMode::FullFileDiff;
        app.diff_layout = DiffLayout::Split;
        assert_eq!(app.effective_diff_layout(100), DiffLayout::Split);
        let screen = render_to_string(&app, 100, 26);
        let tab_line = screen.lines().nth(1).unwrap();
        assert!(tab_line.contains("split"), "expected split pill at width 100:\n{tab_line}");
        assert!(tab_line.contains("Symbol diff"), "expected wide tabs at width 100:\n{tab_line}");

        // Tight header must drop the whole progress bar instead of leaving only unfilled dashes.
        let sym = app.diffs[0].symbols[0].clone();
        let mut second = sym.clone();
        second.id = "second_sym".into();
        second.name = "second_sym".into();
        app.diffs[0].symbols.push(second);
        let key = crate::tui::review_key(&app.diffs[0].path, Some(&sym.id));
        app.state.reviewed_hashes.insert(key, sym.span_hash);
        app.progress.take();
        assert_eq!(app.review_progress(), (1, 2, 50));

        app.linked_agent_label = Some("Claude Code · session".into());
        app.state.threads.push(ReviewThread {
            id: ThreadId::from_index(1),
            created_at: 1,
            round: 1,
            status: ThreadStatus::NeedsHuman,
            intent: ThreadIntent::Fix,
            anchor: ThreadAnchor {
                file: "src/auth.rs".into(),
                kind: crate::model::AnchorKind::Lines,
                start_line: 10,
                end_line: 10,
                symbol_path: None,
                hunk_hash: String::new(),
                snippet: String::new(),
                context_before: Vec::new(),
                context_after: Vec::new(),
                file_sha: None,
            },
            body: "check".into(),
            suggestion: None,
            review_note: None,
            replies: Vec::new(),
            auto_submit: false,
            visibility: crate::model::ThreadVisibility::Private,
            host_ref: None,
            drift: None,
        });
        let tight = render_to_string(&app, 42, 26);
        let state_line = tight.lines().next().unwrap();
        assert!(state_line.contains("1 of 2"), "expected numeric progress:\n{state_line}");
        assert!(
            !(state_line.contains('─') && !state_line.contains('━')),
            "progress bar left partial dashes:\n{state_line}"
        );
    }

    #[test]
    fn pure_deletion_hunk_names_removed_symbol_and_reconcile_clears_gone_flag() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let run = |args: &[&str]| {
            assert!(
                git_cmd(root)
                    .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        run(&["init", "-b", "main"]);
        let keep = "fn keep() {\n    0;\n}\n\n";
        let next = "fn next_fn() {\n    2;\n}\n";
        std::fs::write(root.join("lib.rs"), format!("{keep}/// Docs.\nfn gone() {{\n    1;\n}}\n\n{next}")).unwrap();
        run(&["add", "lib.rs"]);
        run(&["commit", "-m", "init"]);
        std::fs::write(root.join("lib.rs"), format!("{keep}{next}")).unwrap();

        let repo = crate::vcs::detect_repo(root).unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let store = Store::with_root(state_dir.path().to_path_buf());
        let state = store
            .load_or_create(
                repo.root.to_str().unwrap(),
                repo.vcs,
                Some("main".into()),
                Some(DiffScope::Uncommitted),
            )
            .unwrap();
        let mut app = crate::tui::prepare_app(repo, Some(store), state, LaunchOptions::default()).unwrap();
        app.view_mode = ViewMode::FullFileDiff;
        let screen = render_to_string(&app, 120, 26);
        assert!(
            screen.contains("fn gone ─") && !screen.contains("fn next_fn ─"),
            "expected deletion hunk named after removed fn gone:\n{screen}"
        );

        app.state.rex.agent_block_id = Some("block:old".into());
        app.linked_agent_gone = true;
        let mut disk = app.state.clone();
        disk.rex.agent_block_id = Some("block:new".into());
        app.reconcile_batch(&disk);
        assert!(!app.linked_agent_gone);
    }

    #[test]
    fn symbol_diff_does_not_leak_shifted_next_hunk_and_deduplicates_consecutive_hunk_names() {
        let (_tmp, mut app) = sample_app(120);
        app.state.threads.clear();
        app.state.brief = None;
        let patch = "\
diff --git a/src/demo.rs b/src/demo.rs
--- a/src/demo.rs
+++ b/src/demo.rs
@@ -6639,5 +6639,7 @@ impl App {
     }
-    old_one();
+    new_one();
+    new_two();
+    new_three();
     tail_one();
@@ -6661,4 +6663,8 @@ impl App {
     mid_ctx();
-    old_two();
+    new_four();
+    new_five();
+    new_six();
+    new_seven();
+    new_eight();
     end_left();
@@ -6672,5 +6678,7 @@ impl App {
     start_right();
     right_ctx();
-    leaked_from_right();
+    updated_right_a();
+    updated_right_b();
+    updated_right_c();
     after_right();
@@ -6691,4 +6699,6 @@ impl App {
     late_right();
-    old_late();
+    new_late_a();
+    new_late_b();
+    new_late_c();
     done_right();
";
        app.diffs = vcs::parse_unified_diff(patch);
        let make_sym = |id: &str, kind: &str, name: &str, sig: &str, start: u32, end: u32, depth: usize, added: usize, deleted: usize| {
            crate::model::SymbolNode {
                id: id.into(),
                kind: kind.into(),
                name: name.into(),
                signature: sig.into(),
                start_line: start,
                end_line: end,
                depth,
                change: SymbolChange::Changed,
                added,
                deleted,
                span_hash: id.into(),
                declaration_changed: false,
                is_test: false,
                body_range: None,
            }
        };
        app.diffs[0].symbols = vec![
            make_sym("App", "impl", "App", "impl App", 1454, 8751, 0, 27, 5),
            make_sym("App::handle_left", "fn", "handle_left", "fn handle_left(&mut self)", 6600, 6674, 1, 8, 2),
            make_sym("App::handle_right", "fn", "handle_right", "fn handle_right(&mut self)", 6676, 6727, 1, 19, 3),
        ];
        app.active_file_idx = 0;
        app.focus = Focus::Main;

        // Symbol tree: nested `fn` is indented under `impl` and stat counts use a single-space gap.
        app.view_mode = ViewMode::SymbolTree;
        app.symbol_index = 1;
        app.sync_symbol_row_cursor_to_symbol();
        let tree_screen = render_to_string(&app, 120, 42);
        assert!(tree_screen.contains("· impl App"), "missing impl row:\n{tree_screen}");
        assert!(tree_screen.contains("·   fn handle_left(&mut self)"), "expected indented fn:\n{tree_screen}");
        assert!(tree_screen.contains("·   fn handle_right(&mut self)"), "expected indented fn:\n{tree_screen}");
        assert!(tree_screen.contains("+27 −5") && tree_screen.contains(" +8 −2") && tree_screen.contains("+19 −3"),
            "expected tight single-space stat columns:\n{tree_screen}");
        assert!(!tree_screen.contains("leaked_from_right") && !tree_screen.contains("line 6678"),
            "adjacent handle_right hunk leaked into handle_left preview:\n{tree_screen}");
        assert_eq!(
            tree_screen.matches("fn handle_left ─").count(),
            1,
            "second hunk in handle_left should not repeat symbol name:\n{tree_screen}"
        );
        assert!(tree_screen.contains("── +5 −1  line 6663"), "expected unnamed rule on second hunk:\n{tree_screen}");

        // SymbolDiff: same guarantee without leaking handle_right.
        app.view_mode = ViewMode::SymbolDiff;
        app.diff_cursor = 0;
        let sym_diff = render_to_string(&app, 120, 36);
        assert!(!sym_diff.contains("leaked_from_right") && !sym_diff.contains("line 6678"),
            "adjacent handle_right hunk leaked into handle_left SymbolDiff:\n{sym_diff}");
        assert_eq!(sym_diff.matches("fn handle_left ─").count(), 1, "{sym_diff}");
        assert!(sym_diff.contains("── +5 −1  line 6663"), "{sym_diff}");

        // FullFileDiff (unified and split): deduplicates consecutive hunks per symbol,
        // and re-shows the symbol name once the earlier hunk scrolls out of view.
        app.view_mode = ViewMode::FullFileDiff;
        for layout in [DiffLayout::Unified, DiffLayout::Split] {
            app.diff_layout = layout;
            app.diff_cursor = 0;
            let full = render_to_string(&app, 140, 50);
            assert_eq!(full.matches("fn handle_left ─").count(), 1, "{full}");
            assert!(full.contains("── +5 −1  line 6663"), "{full}");
            assert_eq!(full.matches("fn handle_right ─").count(), 1, "{full}");
            assert!(full.contains("── +3 −1  line 6699"), "{full}");

            // Scroll so hunk 1 (line 6639) is above the viewport and hunk 2 (line 6663) is first visible.
            let headers = app.hunk_headers();
            app.diff_cursor = headers[1].0 + 4;
            let scrolled = render_to_string(&app, 140, 14);
            assert!(
                scrolled.contains("fn handle_left ─") && scrolled.contains("line 6663"),
                "expected first visible hunk after scrolling past hunk 1 to display its symbol name:\n{scrolled}"
            );
        }
    }

    #[test]
    fn image_pan_zoom_and_resize_invalidation_work_in_tui() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        init_isolated_git_repo(root);
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::write(root.join("assets/logo.png"), stub_png_header(160, 160, 4096)).unwrap();
        git_commit_all(root, "initial");
        fs::write(root.join("assets/logo.png"), stub_png_header(160, 160, 8192)).unwrap();

        let repo = vcs::detect_repo(root).unwrap();
        let store = Store::with_root(root.join(".state"));
        let state = Store::fresh(root.to_str().unwrap(), repo.vcs, DiffScope::Uncommitted, None);
        let diffs = vcs::load_diffs(&repo, state.scope, None, None).unwrap();
        let mut app = App::new(repo, store, state, diffs, None, 130, &LaunchOptions::default());
        app.focus = Focus::Main;
        app.kitty = crate::kitty::KittySession::new(
            true,
            crate::kitty::CellPixelSize::new(8, 16).unwrap(),
        );

        let initial = render_to_string(&app, 130, 32);
        assert!(!initial.contains("200%"), "{initial}");
        let _ = app.kitty.take_pending_writes();

        // Zoom in to 200% (+, =, +): 100 -> 125 -> 150 -> 200.
        app.handle_key(KeyEvent::new(KeyCode::Char('+'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('='), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('+'), KeyModifiers::NONE));
        assert_eq!(app.image_viewport.zoom_percent(), 200);

        let zoomed = render_to_string(&app, 130, 32);
        assert!(zoomed.contains("200%"), "expected zoom badge in image header:\n{zoomed}");
        assert!(zoomed.lines().last().unwrap_or("").contains("0 reset"), "{zoomed}");
        #[cfg(feature = "kitty-images")]
        {
            let wire = app.kitty.take_pending_writes();
            assert!(wire.len() < 4096, "zoom should emit <4 KiB crop update, got {}", wire.len());
            let wire_str = String::from_utf8(wire).unwrap();
            assert!(wire_str.contains("a=p,U=1,"), "{wire_str}");
            assert!(!wire_str.contains("a=T"), "{wire_str}");
        }

        // Pan with Alt+b / Alt+f / Alt+Up / Alt+Down.
        let before_pan_x = app.image_viewport.pan_x;
        app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT));
        assert!(app.image_viewport.pan_x < before_pan_x);
        let after_left = app.image_viewport.pan_x;
        app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT));
        assert!(app.image_viewport.pan_x > after_left);
        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
        assert!(app.image_viewport.pan_y < 0.5);

        // Resize invalidates Kitty uploads without emitting stale deletes.
        let gen_before = app.kitty.generation();
        app.on_resize(120);
        assert_eq!(app.kitty.generation(), gen_before + 1);
        assert!(!app.kitty.has_pending_writes());

        // Reset with `0`.
        app.handle_key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE));
        assert!(!app.image_viewport.is_zoomed());
        let reset = render_to_string(&app, 120, 32);
        assert!(!reset.contains("200%"), "{reset}");
    }

    #[test]
    fn inline_mermaid_renders_async_in_markdown_and_brief_anchors_comments_and_falls_back() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        init_isolated_git_repo(root);
        let md = "# Flow\n\n```mermaid\nflowchart LR\n  A[Start] --> B[End]\n```\n\nTrailing note.\n";
        fs::write(root.join("ARCH.md"), md).unwrap();
        git_commit_all(root, "initial");
        let md2 = "# Flow\n\n```mermaid\nflowchart LR\n  A[Start] --> B[Done]\n```\n\nTrailing note.\n";
        fs::write(root.join("ARCH.md"), md2).unwrap();

        let repo = vcs::detect_repo(root).unwrap();
        let store = Store::with_root(root.join(".state"));
        let mut state = Store::fresh(root.to_str().unwrap(), repo.vcs, DiffScope::Uncommitted, None);
        state.brief = Some(ReviewBrief {
            summary: "Brief diagram:\n\n```mermaid\nflowchart LR\n  X --> Y\n```".into(),
            steps: Vec::new(),
            annotations: Vec::new(),
            risks: Vec::new(),
            checks_run: Vec::new(),
            updated_at: 1,
        });
        let diffs = vcs::load_diffs(&repo, state.scope, None, None).unwrap();
        let mut app = App::new(repo, store, state, diffs, None, 120, &LaunchOptions::default());
        app.focus = Focus::Main;
        app.kitty = crate::kitty::KittySession::new(
            true,
            crate::kitty::CellPixelSize::new(8, 16).unwrap(),
        );
        app.mermaid_command = Some(vec![
            "sh".into(),
            "-c".into(),
            r#"cat >/dev/null; printf '<svg xmlns="http://www.w3.org/2000/svg" width="160" height="80"><rect width="160" height="80" fill="var(--pele-surface,#eee)"/></svg>'"#.into(),
        ]);
        app.enable_async_graphics();

        // Open Markdown preview (`m`).
        app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        assert!(app.preview.is_some());

        let frame1 = render_to_string(&app, 120, 32);
        #[cfg(feature = "svg-preview")]
        {
            assert!(
                frame1.contains("Rendering Mermaid diagram…"),
                "expected non-blocking loading indicator on first frame:\n{frame1}"
            );

            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !app.poll_graphics() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }

            let frame2 = render_to_string(&app, 120, 32);
            assert!(
                frame2.contains("Mermaid diagram (160×80)"),
                "expected rendered Mermaid diagram after poll_graphics:\n{frame2}"
            );
            assert!(
                frame2.contains(crate::kitty::PLACEHOLDER_CHAR),
                "expected Kitty virtual placeholder cells:\n{frame2}"
            );

            // Move cursor onto the rendered diagram and press `c`: comment anchors to the
            // diagram's source lines (line 3..=6 of ARCH.md).
            app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
            app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
            app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
            app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
            app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
            let comp = app.composer.as_ref().expect("composer opened from diagram");
            if let ComposerMode::NewThread { anchor, .. } = &comp.mode {
                assert_eq!(anchor.file, "ARCH.md");
                assert!(
                    (3..=6).contains(&anchor.start_line),
                    "expected comment anchored to mermaid source lines 3..=6, got {}",
                    anchor.start_line
                );
            } else {
                panic!("expected NewThread composer");
            }
            app.composer = None;

            // NO_COLOR falls back to the fenced mermaid code block (preview stays open).
            app.theme = Theme::no_color();
            if app.preview.is_none() {
                app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
            }
            let no_color_frame = render_to_string(&app, 120, 32);
            assert!(no_color_frame.contains("┌ mermaid"), "{no_color_frame}");
            assert!(!no_color_frame.contains("Mermaid diagram ("), "{no_color_frame}");
            app.theme = Theme::ansi_fallback();
            app.close_markdown_preview();

            // Expanded Brief also renders inline Mermaid diagrams asynchronously.
            app.brief_expanded = true;
            let brief1 = render_to_string(&app, 120, 32);
            assert!(brief1.contains("Rendering Mermaid diagram…"), "{brief1}");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !app.poll_graphics() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let brief2 = render_to_string(&app, 120, 32);
            assert!(brief2.contains("Mermaid diagram (160×80)"), "{brief2}");
        }
        #[cfg(not(feature = "svg-preview"))]
        {
            assert!(frame1.contains("┌ mermaid"), "{frame1}");
            assert!(!frame1.contains("Rendering Mermaid diagram…"), "{frame1}");
        }
    }

    #[test]
    fn config_rebinds_keys_updates_footer_and_help_translates_layout_and_applies_scrolloff() {
        let (_tmp, mut app) = sample_app_with_source_file(120);
        let cfg = crate::config::Config::parse_toml(
            r#"
[diff]
scrolloff = 4

[keys]
comment = "ctrl+k"
toggle_wrap = []

[keys.layout]
"йцукенгшщзхъфывапролджэячсмитьбю" = "qwertyuiop[]asdfghjkl;'zxcvbnm,."
"#,
        )
        .unwrap();
        app.apply_config(cfg).unwrap();
        app.focus = Focus::Main;
        app.view_mode = ViewMode::FullFileDiff;
        app.diff_cursor = app
            .diff_rows()
            .iter()
            .position(|r| matches!(r, DiffRow::Line { .. }))
            .expect("diff line row");

        // Footer shows rebound `Ctrl+K comment` and omits unbound `toggle_wrap`.
        let screen = render_to_string(&app, 120, 28);
        let footer = screen.lines().last().unwrap_or("");
        assert!(footer.contains("Ctrl+K comment"), "expected rebound comment key in footer:\n{footer}");
        assert!(!footer.contains("w unwrap"), "unbound toggle_wrap should not appear in footer:\n{footer}");

        // Help reflects rebound `Ctrl+K` and unbound `—`.
        app.overlay = Overlay::Help {
            all: true,
            scroll: 0,
            filter: None,
        };
        let help = render_to_string(&app, 120, 40);
        assert!(help.contains("Ctrl+K"), "expected rebound key in Help:\n{help}");
        app.overlay = Overlay::None;

        // Rebound Ctrl+K opens composer, and typing Cyrillic inside composer preserves raw Cyrillic!
        app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
        assert!(app.composer.is_some());
        app.handle_key(KeyEvent::new(KeyCode::Char('п'), KeyModifiers::NONE));
        assert_eq!(app.composer.as_ref().unwrap().body, "п");
        app.composer = None;

        // Outside text inputs, Cyrillic `й` translates to `q` and quits.
        assert!(!app.should_quit);
        app.handle_key(KeyEvent::new(KeyCode::Char('й'), KeyModifiers::NONE));
        assert!(app.should_quit);

        // `keep_visible` keeps scrolloff rows clamped to visible / 2.
        let top = Cell::new(0);
        assert_eq!(keep_visible(&top, 8, 40, 10, 4), 3);
        // Excessive scrolloff clamps safely to visible / 2 = 5 without panicking.
        let top2 = Cell::new(0);
        let s = keep_visible(&top2, 20, 40, 10, 99);
        assert!((15..=16).contains(&s), "expected centered scrolloff, got {s}");
    }

    #[test]
    fn pull_request_interactive_job_log_and_confirmation_bars() {
        use crate::forge::{Check, PullRequest};
        use crate::tui::pr::Panel;

        let (_tmp, mut app) = sample_app_with_source_file(120);
        let (tx, rx) = std::sync::mpsc::channel();
        app.pr = Panel::receiving(Default::default(), rx);
        app.overlay = Overlay::PullRequest;
        tx.send(Ok(PullRequest {
            number: 88,
            title: "Actionable CI".into(),
            state: "OPEN".into(),
            author: "dev".into(),
            source: "feat".into(),
            target: "main".into(),
            head_sha: Some("abcdef123456".into()),
            url: "https://github.com/org/repo/pull/88".into(),
            body: "Details".into(),
            checks: vec![
                Check {
                    name: "unit-tests".into(),
                    status: "FAILURE".into(),
                    details_url: Some(
                        "https://github.com/org/repo/actions/runs/100/job/200".into(),
                    ),
                    workflow_name: Some("CI".into()),
                    run_id: Some(100),
                    job_id: Some(200),
                },
                Check {
                    name: "build".into(),
                    status: "IN_PROGRESS".into(),
                    details_url: Some(
                        "https://github.com/org/repo/actions/runs/101/job/201".into(),
                    ),
                    workflow_name: Some("CI".into()),
                    run_id: Some(101),
                    job_id: Some(201),
                },
            ],
            discussion: Vec::new(),
            warnings: Vec::new(),
            allow_local_jumps: true,
        }))
        .unwrap();
        assert!(app.poll_pr());

        let overview = render_to_string(&app, 120, 28);
        assert!(overview.contains("Pull request") && !overview.contains("read-only"), "{overview}");

        // Move cursor onto the first check row.
        let check_row = app.pr.first_check_row_for_test().expect("check row");
        while app.pr.cursor_for_test().unwrap() < check_row {
            app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        }
        let on_check = render_to_string(&app, 120, 28);
        assert!(on_check.contains("Enter log") && on_check.contains("R rerun"), "{on_check}");

        // R opens rerun confirmation bar, Esc cancels without executing.
        app.handle_key(KeyEvent::new(KeyCode::Char('R'), KeyModifiers::NONE));
        assert!(app.pr.has_action_bar_for_test());
        let rerun_bar = render_to_string(&app, 120, 28);
        assert!(rerun_bar.contains("Rerun check") && rerun_bar.contains("unit-tests"), "{rerun_bar}");
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.pr.has_action_bar_for_test());

        // Enter on check row opens inline CI Job Log sub-view.
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.pr.job_log_open_for_test());
        let (log_tx, log_rx) = std::sync::mpsc::channel();
        app.pr.set_job_log_rx_for_test(log_rx);
        let log_body = (1..=40).map(|i| format!("step line {i}")).collect::<Vec<_>>().join("\n");
        log_tx.send(Ok(log_body)).unwrap();
        assert!(app.poll_pr());
        let log_tail = render_to_string(&app, 120, 20);
        assert!(
            log_tail.contains("Pull request · Job log: unit-tests")
                && log_tail.contains("step line 40"),
            "{log_tail}"
        );
        app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
        let log_top = render_to_string(&app, 120, 20);
        assert!(log_top.contains("step line 1"), "{log_top}");
        app.handle_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE));
        let log_back_tail = render_to_string(&app, 120, 20);
        assert!(log_back_tail.contains("step line 40"), "{log_back_tail}");
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.pr.job_log_open_for_test());

        // Approve confirmation bar accepts optional note and places hardware cursor.
        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::NONE));
        assert!(app.has_active_text_input());
        app.handle_key(KeyEvent::new(KeyCode::Char('L'), KeyModifiers::NONE));
        let mut approve_term = Terminal::new(TestBackend::new(120, 28)).unwrap();
        approve_term.draw(|f| draw(f, &app)).unwrap();
        let approve_screen = buffer_to_string(approve_term.backend().buffer());
        let pos = approve_term.get_cursor_position().unwrap();
        assert!(approve_screen.contains("[ Approve ] L"), "{approve_screen}");
        let modal = app.hit_map.borrow().overlay_modal_area.unwrap();
        assert!(crate::tui::rect_contains(modal, pos.x, pos.y));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.pr.has_action_bar_for_test());

        // Review composer toggles Comment <-> Request changes and rejects empty body.
        app.handle_key(KeyEvent::new(KeyCode::Char('C'), KeyModifiers::NONE));
        let comment_screen = render_to_string(&app, 120, 28);
        assert!(comment_screen.contains("[ Comment ]"), "{comment_screen}");
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        let req_screen = render_to_string(&app, 120, 28);
        assert!(req_screen.contains("[ Request changes ]"), "{req_screen}");
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.pr.has_action_bar_for_test());
        let err_screen = render_to_string(&app, 120, 28);
        assert!(err_screen.contains("Enter a review comment"), "{err_screen}");
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.pr.has_action_bar_for_test());

        // Merge confirmation bar cycles Squash -> Merge -> Rebase and cancels on Esc.
        app.handle_key(KeyEvent::new(KeyCode::Char('M'), KeyModifiers::NONE));
        let m1 = render_to_string(&app, 120, 28);
        assert!(m1.contains("[Squash]"), "{m1}");
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        let m2 = render_to_string(&app, 120, 28);
        assert!(m2.contains("[Merge]"), "{m2}");
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        let m3 = render_to_string(&app, 120, 28);
        assert!(m3.contains("[Rebase]"), "{m3}");
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.pr.has_action_bar_for_test());
    }

    #[test]
    fn send_preview_ctrl_g_requires_explicit_confirmation_before_publishing() {
        let (_tmp, mut app) = sample_app(110);
        app.state.threads[0].status = ThreadStatus::Draft;
        app.store.as_ref().unwrap().save(&app.state).unwrap();
        app.open_preview();

        let default_screen = render_to_string(&app, 110, 28);
        assert!(!default_screen.contains("Post 1 GH draft to GitHub PR?"));
        assert!(!default_screen.contains("GH draft"));

        // Private drafts cannot be published directly; Ctrl+G refuses until promoted with G.
        app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert!(!app.batch.publish_confirm);
        assert!(!app.batch_publishing());
        assert!(
            app.status_message
                .as_deref()
                .unwrap_or_default()
                .contains("press G to promote drafts")
        );

        // Promote to GH draft with G, then Ctrl+G opens explicit confirmation.
        app.handle_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE));
        assert!(app.state.threads[0].is_host_draft());
        let promoted_screen = render_to_string(&app, 110, 28);
        assert!(promoted_screen.contains("GH draft"), "{promoted_screen}");

        app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert!(app.batch.publish_confirm);
        assert!(!app.batch_publishing());
        let confirm_screen = render_to_string(&app, 110, 28);
        assert!(
            confirm_screen.contains("Post 1 GH draft to GitHub PR?")
                && confirm_screen.contains("Post 1 to PR"),
            "{confirm_screen}"
        );

        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.batch.publish_confirm);
        assert!(!app.batch_publishing());
        assert!(matches!(app.overlay, Overlay::Preview { .. }));
    }

    #[test]
    fn render_query_with_chip_places_hardware_cursor_with_wide_chars_and_long_tail() {
        let theme = Theme::ansi_fallback();
        let area = Rect::new(2, 1, 30, 1);

        // Empty query shows chip + placeholder and places cursor immediately after "[ Quick Open ] ".
        let mut term = Terminal::new(TestBackend::new(40, 4)).unwrap();
        let empty = TextInput::default();
        term.draw(|f| {
            popup::render_query_with_chip(f, area, &theme, "Quick Open", &empty, "Type to filter");
        })
        .unwrap();
        let screen = buffer_to_string(term.backend().buffer());
        assert!(screen.contains("[ Quick Open ] Type to filter"), "{screen}");
        let pos = term.get_cursor_position().unwrap();
        // area.x (2) + "[ Quick Open ] ".width() (15) = 17
        assert_eq!(pos, (17, 1).into());

        // Wide CJK chars + long tail stay windowed and keep hardware cursor inside `area`.
        let wide_input: TextInput = ("界".repeat(25) + "end").into();
        term.draw(|f| {
            popup::render_query_with_chip(f, area, &theme, "Search", &wide_input, "Search");
        })
        .unwrap();
        let screen_wide = buffer_to_string(term.backend().buffer());
        assert!(
            screen_wide.contains("[ Search ] ") && screen_wide.contains("end"),
            "{screen_wide}"
        );
        let pos_wide = term.get_cursor_position().unwrap();
        assert!(pos_wide.y == 1 && pos_wide.x >= area.x + 11 && pos_wide.x < area.right());

        // NO_COLOR=1 emits zero colors on chip and row.
        let no_color = Theme::no_color();
        let mut nc_term = Terminal::new(TestBackend::new(40, 4)).unwrap();
        nc_term
            .draw(|f| {
                popup::render_query_with_chip(f, area, &no_color, "PR", &"42".into(), "PR");
            })
            .unwrap();
        for x in area.x..area.right() {
            let cell = &nc_term.backend().buffer()[(x, area.y)];
            assert_eq!(cell.fg, Color::Reset, "no fg color under NO_COLOR at x={x}");
            assert_eq!(cell.bg, Color::Reset, "no bg color under NO_COLOR at x={x}");
        }
    }

    #[test]
    fn picker_row_aligns_detail_checkmark_and_respects_no_color() {
        let width = 44u16;
        let area = Rect::new(0, 0, width, 3);

        // Normal theme: right-aligned detail + checkmark + full-width selected_bg fill.
        let theme = Theme::ansi_fallback();
        let items = vec![
            popup::section_header("Local", &theme),
            popup::picker_row("⎇", "main", "Initial commit", true, width, &theme, true),
            popup::picker_row("⎇", "feature", "WIP", false, width, &theme, false),
        ];
        let mut term = Terminal::new(TestBackend::new(width, 3)).unwrap();
        term.draw(|f| f.render_widget(List::new(items), area))
            .unwrap();
        let buf = term.backend().buffer();
        let screen = buffer_to_string(buf);
        let row1 = screen.lines().nth(1).unwrap();
        assert!(row1.contains("⎇ main"), "{row1}");
        assert!(row1.contains("Initial commit"), "{row1}");
        assert!(row1.trim_end().ends_with('✓'), "expected right-aligned checkmark: {row1}");
        for x in 0..width {
            assert_eq!(
                buf[(x, 1)].bg, theme.selected_bg,
                "expected full-width selection fill at x={x}"
            );
        }

        // NO_COLOR=1: zero colors and REVERSED modifier on selected row.
        let no_color = Theme::no_color();
        let nc_items = vec![
            popup::section_header("Local", &no_color),
            popup::picker_row("⎇", "main", "Initial commit", true, width, &no_color, true),
            popup::picker_row("⎇", "feature", "WIP", false, width, &no_color, false),
        ];
        let mut nc_term = Terminal::new(TestBackend::new(width, 3)).unwrap();
        nc_term
            .draw(|f| f.render_widget(List::new(nc_items), area))
            .unwrap();
        let nc_buf = nc_term.backend().buffer();
        for y in 0..3 {
            for x in 0..width {
                let cell = &nc_buf[(x, y)];
                assert_eq!(cell.fg, Color::Reset, "no fg color under NO_COLOR at ({x},{y})");
                assert_eq!(cell.bg, Color::Reset, "no bg color under NO_COLOR at ({x},{y})");
                if y == 1 {
                    assert!(
                        cell.modifier.contains(Modifier::REVERSED),
                        "expected REVERSED on selected row at x={x}"
                    );
                }
            }
        }
    }

    #[test]
    fn pull_request_scope_renders_pr_pill_and_guards_worktree_mutations() {
        let (_tmp, mut app) = sample_app_with_source_file(130);
        app.state.scope = DiffScope::PullRequest;
        assert_eq!(app.scope_pill_label(), "Pull request");
        app.state.pr_scope = Some(crate::model::PrScopeRef {
            number: 42,
            title: "Refactor parser".into(),
            url: "https://github.com/org/repo/pull/42".into(),
            base_ref: "main".into(),
            head_ref: "feat/parser".into(),
            base_sha: "1111111".into(),
            head_sha: "2222222".into(),
            local_base_ref: "refs/rex-scope/pull/42/base".into(),
            local_head_ref: "refs/rex-scope/pull/42/head".into(),
            last_reviewed_head_sha: None,
            last_reviewed_base_sha: None,
        });
        assert_eq!(app.scope_pill_label(), "PR #42");
        let screen = render_to_string(&app, 130, 36);
        assert!(screen.contains("PR #42 ▾"), "{screen}");

        // Shift+O ($EDITOR) is blocked with a clear worktree-free message.
        app.request_open_in_editor_with_env(Some("echo"));
        assert!(app.pending_editor_launch.is_none());
        assert_eq!(
            app.status_message.as_deref(),
            Some("PR scope is worktree-free — check out branch feat/parser to edit or apply locally")
        );

        // ApplySuggestion (A) is blocked.
        app.status_message = None;
        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT));
        assert_eq!(
            app.status_message.as_deref(),
            Some("PR scope is worktree-free — check out branch feat/parser to edit or apply locally")
        );

        // Propose staging (Space in Finish overlay) is blocked.
        app.state.commit_proposal = Some(crate::model::CommitProposal {
            groups: vec![crate::model::CommitGroup {
                id: "C1".into(),
                message: "feat: parser".into(),
                hunks: vec!["src/auth.rs#h1".into()],
                staged: false,
            }],
            updated_at: "1".into(),
        });
        app.overlay = Overlay::Finish;
        app.status_message = None;
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert_eq!(
            app.status_message.as_deref(),
            Some("PR scope is worktree-free — check out branch feat/parser to edit or apply locally")
        );
        assert!(!app.state.commit_proposal.as_ref().unwrap().groups[0].staged);
    }

    #[test]
    fn grouped_pr_picker_renders_sections_filters_and_opens_cached_pr_without_checkout() {
        let workspace = tempfile::tempdir().unwrap();
        let remote_dir = workspace.path().join("remote.git");
        let author_dir = workspace.path().join("author");
        let reviewer_dir = workspace.path().join("reviewer");
        std::fs::create_dir_all(&remote_dir).unwrap();
        std::fs::create_dir_all(&author_dir).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
                .args(args)
                .current_dir(dir)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        };
        git(&remote_dir, &["init", "--bare", "-b", "main"]);
        git(&author_dir, &["init", "-b", "main"]);
        git(&author_dir, &["remote", "add", "origin", remote_dir.to_str().unwrap()]);
        std::fs::write(author_dir.join("lib.rs"), "pub fn base() {}\n").unwrap();
        git(&author_dir, &["add", "."]);
        git(&author_dir, &["commit", "-m", "init"]);
        git(&author_dir, &["push", "origin", "main"]);
        git(&author_dir, &["checkout", "-b", "feat/cache"]);
        std::fs::write(
            author_dir.join("lib.rs"),
            "pub fn base() {}\npub fn pr_feature() -> u32 { 7 }\n",
        )
        .unwrap();
        git(&author_dir, &["commit", "-am", "add feature"]);
        git(&author_dir, &["push", "origin", "HEAD:refs/pull/77/head"]);

        git(
            workspace.path(),
            &["clone", remote_dir.to_str().unwrap(), reviewer_dir.to_str().unwrap()],
        );
        std::fs::write(reviewer_dir.join("lib.rs"), "pub fn dirty_local() {}\n").unwrap();

        let repo = crate::vcs::detect_repo(&reviewer_dir).unwrap();
        // Pre-populate cached ref so pressing Enter opens immediately from cache.
        crate::vcs::fetch_pr_refs(&repo, 77, "main", "origin").unwrap();
        let store = Store::with_root(workspace.path().join("state"));
        let state = Store::fresh(
            &repo.root.to_string_lossy(),
            repo.vcs,
            DiffScope::Uncommitted,
            Some("main".into()),
        );
        let diffs = crate::vcs::load_diffs(&repo, state.scope, None, None).unwrap();
        let mut app = App::new(repo, store, state, diffs, None, 110, &LaunchOptions::default());

        // 1. Scope menu exposes "Pull request…".
        app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
        let scope_screen = render_to_string(&app, 110, 32);
        assert!(scope_screen.contains("Pull request…"), "{scope_screen}");
        app.overlay = Overlay::None;

        // 2. When current branch has no PR, poll_pr automatically transitions to the picker.
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Err(anyhow::anyhow!(
            "gh pr failed (exit status: 1): no pull requests found for branch \"main\""
        )))
        .unwrap();
        app.overlay = Overlay::PullRequest;
        app.pr = crate::tui::pr::Panel::receiving(crate::forge::PullRequestTarget::Current, rx);
        assert!(app.poll_pr());
        assert!(app.pr.has_picker_for_test());

        // 3. Populate grouped PR list and verify sections, right-aligned metadata, and filtering.
        let list = crate::forge::GroupedPrList {
            current_branch: Some(crate::forge::PrSummary {
                number: 12,
                title: "Current branch fix".into(),
                author: "me".into(),
                head_ref: "fix/local".into(),
                base_ref: "main".into(),
                is_draft: false,
                updated_at: String::new(),
                url: "https://github.com/org/repo/pull/12".into(),
            }),
            review_requested: vec![crate::forge::PrSummary {
                number: 77,
                title: "Add cache warming".into(),
                author: "alice".into(),
                head_ref: "feat/cache".into(),
                base_ref: "main".into(),
                is_draft: false,
                updated_at: String::new(),
                url: "https://github.com/org/repo/pull/77".into(),
            }],
            mine: vec![crate::forge::PrSummary {
                number: 88,
                title: "Draft cleanup".into(),
                author: "me".into(),
                head_ref: "chore/cleanup".into(),
                base_ref: "main".into(),
                is_draft: true,
                updated_at: String::new(),
                url: "https://github.com/org/repo/pull/88".into(),
            }],
            warnings: Vec::new(),
        };
        app.pr.set_picker_list_for_test(list);
        let picker_screen = render_to_string(&app, 110, 32);
        assert!(picker_screen.contains("[ Pull Requests ]"), "{picker_screen}");
        assert!(picker_screen.contains("This branch"), "{picker_screen}");
        assert!(picker_screen.contains("Review requested"), "{picker_screen}");
        assert!(picker_screen.contains("Mine"), "{picker_screen}");
        assert!(picker_screen.contains("#77 · @alice · feat/cache"), "{picker_screen}");

        // Filter to PR #77 and press Enter.
        for ch in "cache".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let filtered_screen = render_to_string(&app, 110, 32);
        assert!(filtered_screen.contains("Add cache warming"), "{filtered_screen}");
        assert!(!filtered_screen.contains("Current branch fix"), "{filtered_screen}");
        assert!(!filtered_screen.contains("Draft cleanup"), "{filtered_screen}");

        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.overlay, Overlay::None);
        assert_eq!(app.state.scope, DiffScope::PullRequest);
        assert_eq!(app.state.pr_scope.as_ref().map(|p| p.number), Some(77));
        assert!(app.diffs.iter().any(|f| {
            f.path == "lib.rs" && f.symbols.iter().any(|s| s.name == "pr_feature")
        }));
        // Dirty working tree file remains untouched.
        assert_eq!(
            std::fs::read_to_string(reviewer_dir.join("lib.rs")).unwrap(),
            "pub fn dirty_local() {}\n"
        );
    }
}
