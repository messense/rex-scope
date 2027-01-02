use super::*;

const TABS_WIDTH: u16 = 96;

/// Who has to act next, as one sentence that starts with a name.
struct Turn {
    icon: &'static str,
    color: Color,
    who: String,
    what: String,
    target: Option<ClickTarget>,
}

fn turn(app: &App, wide: bool) -> Turn {
    let t = &app.theme;
    let you = |who: &str, what: String, target| Turn {
        icon: cards::YOU,
        color: t.you_fg,
        who: who.into(),
        what,
        target,
    };
    let agent = |who: String, what: String, target| Turn {
        icon: cards::AGENT,
        color: t.accent,
        who,
        what,
        target: Some(target),
    };
    let name = app.agent_name();
    if let Some(comp) = &app.composer {
        let what = match &comp.mode {
            ComposerMode::ReopenThread { .. } => ", writing a reply",
            _ if comp.editing.is_some() => ", editing a draft",
            _ => ", writing a comment",
        };
        return you("You", what.into(), None);
    }
    let drafts = app.pending_send_count();
    if app.store.is_some() && drafts > 0 {
        let what = format!(", {} ready", plural(drafts, "draft"));
        return you("You", what, Some(ClickTarget::SendAllPending));
    }
    if app.pending_paste_submit.is_some() {
        let what = format!(", press S to submit what {name} got");
        return you("You", what, Some(ClickTarget::SendAllPending));
    }
    let count = |matches: fn(ThreadStatus) -> bool| {
        app.state.threads.iter().filter(|tr| matches(tr.status)).count()
    };
    let waiting = count(ThreadStatus::is_waiting_on_human);
    if waiting > 0 {
        let verb = if count(|s| s == ThreadStatus::NeedsHuman) > 0 { "needs you" } else { "replied" };
        let what = format!(", {waiting} {}", if wide { "to check" } else { "new" });
        return agent(format!("{name} {verb}"), what, ClickTarget::OpenThreadsOverlay);
    }
    let working = count(ThreadStatus::is_open_for_agent);
    if working > 0 {
        let what = format!(" has {} to work on", plural(working, "comment"));
        return agent(name, what, ClickTarget::OpenThreadsOverlay);
    }
    let (reviewed, total, _) = app.review_progress();
    if total > 0 && reviewed == total {
        return Turn {
            icon: "✓",
            color: t.added_fg,
            who: "All reviewed".into(),
            what: String::new(),
            target: Some(ClickTarget::OpenFinish),
        };
    }
    let linked = app.linked_agent_display().is_some();
    let what = match (linked, app.store.is_some()) {
        (true, _) => format!(", {name} is linked"),
        (false, true) => ", @ links an agent".into(),
        (false, false) => String::new(),
    };
    you("Your turn", what, app.store.is_some().then_some(ClickTarget::OpenAgentPicker))
}

/// A bar that is empty only before the first mark and full only after the last one.
/// Returned in drop order: optional round label, whole bar, then numeric count.
fn progress(app: &App, width: u16) -> Vec<Vec<Span<'static>>> {
    let t = &app.theme;
    let (reviewed, total, _) = app.review_progress();
    if total == 0 {
        return Vec::new();
    }
    let size = if width >= TABS_WIDTH { 12 } else { 6 };
    let filled = match (reviewed * size + total / 2) / total {
        0 if reviewed > 0 => 1,
        n if n == size && reviewed < total => size - 1,
        n => n,
    };
    let dim = Style::default().fg(t.text_dim);
    let mut parts = Vec::new();
    if app.state.round > 1 && width >= TABS_WIDTH {
        parts.push(vec![Span::styled(format!("round {}   ", app.state.round), dim)]);
    }
    parts.push(vec![
        Span::styled("━".repeat(filled), Style::default().fg(t.added_fg)),
        Span::styled("─".repeat(size - filled), Style::default().fg(t.border_inactive)),
    ]);
    parts.push(vec![Span::styled(format!("  {reviewed} of {total}"), Style::default().fg(t.text))]);
    parts
}

type Part = (String, Style, Option<ClickTarget>);

fn tabs(app: &App, frame_width: u16, rail: bool) -> Vec<Part> {
    let t = &app.theme;
    let style = |active: bool| {
        if active {
            Style::default().fg(t.text).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(t.text_dim)
        }
    };
    let mut parts = Vec::new();
    if !rail && !app.diffs.is_empty() {
        let label = format!("Files {}/{}", app.active_file_idx + 1, app.diffs.len());
        parts.push((label, style(false), Some(ClickTarget::ToggleRail)));
    }
    let symbols = app.active_file_has_symbols();
    let short = frame_width < TABS_WIDTH;
    for mode in [ViewMode::SymbolTree, ViewMode::SymbolDiff, ViewMode::FullFileDiff] {
        if (!symbols && mode != ViewMode::FullFileDiff) || (short && mode == ViewMode::SymbolDiff) {
            continue;
        }
        let diff = short && mode == ViewMode::FullFileDiff;
        let active = app.view_mode == mode || (diff && app.view_mode == ViewMode::SymbolDiff);
        let label = if diff { "Diff" } else { mode.label() };
        let target = symbols.then_some(ClickTarget::SetView(mode));
        parts.push((label.into(), style(active), target));
    }
    parts
}

/// Least important first, because the row drops them in this order when it is narrow.
fn tools(app: &App, frame_width: u16) -> Vec<Part> {
    let t = &app.theme;
    let dim = Style::default().fg(t.text_dim);
    let mut parts = Vec::new();
    let open = app.state.threads.iter().filter(|tr| tr.status != ThreadStatus::Resolved).count();
    if open > 0 {
        parts.push((plural(open, "thread"), dim, Some(ClickTarget::OpenThreadsOverlay)));
    }
    if app.focus_only {
        let style = Style::default().fg(t.accent);
        parts.push(("Start here only".into(), style, Some(ClickTarget::ToggleFocusOnly)));
    }
    if app.folds.step_lens {
        parts.push(("step lens".into(), Style::default().fg(t.accent), None));
    }
    if app.folds.skim_level != crate::tui::SkimLevel::Everything {
        parts.push((
            app.folds.skim_level.short_label().into(),
            Style::default().fg(t.accent),
            None,
        ));
    }
    if app.history.has_back() {
        parts.push(("← back".into(), dim, Some(ClickTarget::JumpBack)));
    }
    if app.view_mode != ViewMode::SymbolTree && app.active_binary_image_meta().is_none() {
        let label = match app.effective_diff_layout(frame_width) {
            DiffLayout::Split => "split",
            DiffLayout::Unified => "unified",
        };
        parts.push((label.into(), dim, Some(ClickTarget::ToggleDiffLayout)));
    }
    let scope = format!("{} ▾", truncate_ellipsis(&app.scope_pill_label(), 24));
    parts.push((scope, Style::default().fg(t.text), Some(ClickTarget::OpenScopeMenu)));
    parts
}

fn width(parts: &[Part]) -> u16 {
    let gaps = 3 * parts.len().saturating_sub(1);
    (parts.iter().map(|(text, ..)| text.width()).sum::<usize>() + gaps) as u16
}

fn draw_parts(frame: &mut Frame<'_>, app: &App, mut row: Rect, parts: Vec<Part>) {
    for (text, style, target) in parts {
        let size = (text.width() as u16).min(row.width);
        let rect = Rect { width: size, ..row };
        if let Some(target) = target {
            app.hit_map.borrow_mut().push(rect, target);
        }
        frame.render_widget(Span::styled(text, style), rect);
        let next = (size + 3).min(row.width);
        row.x += next;
        row.width -= next;
    }
}

pub(super) fn height(area: Rect) -> u16 {
    match area.height {
        24.. => 3,
        14.. => 2,
        _ => 1,
    }
}

pub(super) fn draw(frame: &mut Frame<'_>, area: Rect, app: &App, frame_width: u16) {
    let t = &app.theme;
    let pad = if area.width >= 50 { 2 } else { 1 };
    let row = |y: u16| Rect::new(area.x + pad, area.y + y, area.width.saturating_sub(2 * pad), 1);
    let rail = app.is_rail_visible(frame_width);

    let state = row(0);
    let mut done = progress(app, frame_width);
    if area.height > 1 {
        let turn = turn(app, frame_width >= TABS_WIDTH);
        let style = Style::default().fg(turn.color);
        let left = Line::from(vec![
            Span::styled(format!("{} ", turn.icon), style),
            Span::styled(turn.who, style.add_modifier(Modifier::BOLD)),
            Span::styled(turn.what, Style::default().fg(t.text)),
        ]);
        let size = |parts: &[Vec<Span<'_>>]| {
            parts.iter().flatten().map(Span::width).sum::<usize>()
        };
        while !done.is_empty() && left.width() + 2 + size(&done) > usize::from(state.width) {
            done.remove(0);
        }
        if let Some(target) = turn.target {
            let rect = Rect { width: (left.width() as u16).min(state.width), ..state };
            app.hit_map.borrow_mut().push(rect, target);
        }
        frame.render_widget(left, state);
        let spans: Vec<Span<'static>> = done.into_iter().flatten().collect();
        frame.render_widget(Line::from(spans).right_aligned(), state);
    }

    let tab_row = row(u16::from(area.height > 1));
    let tabs = tabs(app, frame_width, rail);
    let mut tools = tools(app, frame_width);
    if area.height == 1 && app.pending_send_count() > 0 {
        let label = plural(app.pending_send_count(), "draft");
        let style = Style::default().fg(t.you_fg);
        tools.insert(tools.len() - 1, (label, style, Some(ClickTarget::SendAllPending)));
    }
    while tools.len() > 1 && width(&tabs) + 3 + width(&tools) > tab_row.width {
        tools.remove(0);
    }
    let size = width(&tools);
    if width(&tabs) + 3 + size <= tab_row.width {
        let right = Rect { x: tab_row.right() - size, width: size, ..tab_row };
        draw_parts(frame, app, right, tools);
    }

    if area.height == 3 {
        let rule = Rect { y: area.y + 2, height: 1, ..area };
        let line = "─".repeat(area.width.into());
        frame.render_widget(Span::styled(line, Style::default().fg(t.border_inactive)), rule);
        let mut x = tab_row.x;
        for (text, style, _) in &tabs {
            let size = text.width() as u16;
            if style.add_modifier.contains(Modifier::BOLD) {
                let under = Rect::new(x, rule.y, size, 1).intersection(rule);
                let line = Span::styled("━".repeat(under.width.into()), Style::default().fg(t.text));
                frame.render_widget(line, under);
            }
            x += size + 3;
        }
        let divider = app.display.rail_width(frame_width).saturating_sub(1);
        if rail && let Some(cell) = frame.buffer_mut().cell_mut((rule.x + divider, rule.y)) {
            cell.set_symbol(if cell.symbol() == "━" { "┯" } else { "┬" });
        }
    }
    draw_parts(frame, app, tab_row, tabs);
}
