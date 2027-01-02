use super::*;

type Part = (String, Style, Option<ClickTarget>);

/// What the header leaves out, least important first. Drafts and the agent are kept longest.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Compact {
    Full,
    TabIcons,
    NoPane,
    NoContext,
    NoRound,
    ShortDrafts,
    NoBack,
}

const LEVELS: [Compact; 7] = [
    Compact::Full,
    Compact::TabIcons,
    Compact::NoPane,
    Compact::NoContext,
    Compact::NoRound,
    Compact::ShortDrafts,
    Compact::NoBack,
];

/// Columns reserved for the agent name while choosing what to leave out.
const AGENT_WIDTH: usize = 16;
const AGENT_PREFIX: &str = " · agent:";

fn width(parts: &[Part]) -> usize {
    parts.iter().map(|(text, ..)| text.width()).sum()
}

fn view_tabs(app: &App, area: Rect, level: Compact, parts: &mut Vec<Part>) {
    let t = &app.theme;
    let active = Style::default().fg(t.accent).add_modifier(Modifier::BOLD);
    if !app.active_file_has_symbols() {
        let mode = ViewMode::FullFileDiff;
        let text = if area.width >= NARROW_WIDTH_THRESHOLD {
            format!("{} {}", view_tab_icon(mode), mode.label())
        } else {
            view_tab_icon(mode).into()
        };
        parts.push((text, active, None));
        return;
    }
    if area.width < NARROW_WIDTH_THRESHOLD {
        let next = match app.view_mode {
            ViewMode::SymbolTree => ViewMode::FullFileDiff,
            ViewMode::SymbolDiff | ViewMode::FullFileDiff => ViewMode::SymbolTree,
        };
        let icon = view_tab_icon(app.view_mode).into();
        parts.push((icon, active, Some(ClickTarget::SetView(next))));
        return;
    }
    let labelled = level == Compact::Full;
    for (i, mode) in [
        ViewMode::SymbolTree,
        ViewMode::SymbolDiff,
        ViewMode::FullFileDiff,
    ]
    .into_iter()
    .enumerate()
    {
        if i > 0 {
            let gap = if labelled { "  " } else { " " };
            parts.push((gap.into(), Style::default(), None));
        }
        let icon = view_tab_icon(mode);
        let text = if labelled || app.view_mode == mode {
            format!("{icon} {}", mode.label())
        } else {
            icon.into()
        };
        let style = if app.view_mode == mode {
            active
        } else {
            Style::default().fg(t.text_muted)
        };
        parts.push((text, style, Some(ClickTarget::SetView(mode))));
    }
}

fn context_label(app: &App, area: Rect) -> (&'static str, ClickTarget) {
    match app.view_mode {
        ViewMode::SymbolTree => (
            if app.show_unchanged_symbols {
                "All u"
            } else {
                "Changed u"
            },
            ClickTarget::ToggleUnchangedSymbols,
        ),
        ViewMode::SymbolDiff | ViewMode::FullFileDiff => (
            if app.is_split_degraded(area.width) {
                "Split→Unified"
            } else if app.diff_layout == DiffLayout::Split {
                "Split |"
            } else {
                "Unified |"
            },
            ClickTarget::ToggleDiffLayout,
        ),
    }
}

fn parts(app: &App, area: Rect, level: Compact) -> Vec<Part> {
    let t = &app.theme;
    let gap = if area.width >= 120 { "  " } else { " " };
    let plain = Style::default();
    let bold = plain.add_modifier(Modifier::BOLD);
    let muted = plain.fg(t.text_muted);
    let mut parts: Vec<Part> = vec![(" ".into(), plain, None)];
    view_tabs(app, area, level, &mut parts);

    if level < Compact::NoContext && app.active_binary_image_meta().is_none() {
        let (label, target) = context_label(app, area);
        parts.push((gap.into(), plain, None));
        parts.push((label.into(), plain.fg(t.text_dim), Some(target)));
    }
    parts.push(("   ".into(), plain, None));
    parts.push((
        format!("[{}]", app.scope_pill_label()),
        plain.fg(t.text_dim),
        Some(ClickTarget::OpenScopeMenu),
    ));

    if app.has_focus_items() || app.focus_only {
        let (all, focus) = if app.focus_only {
            (muted, bold.fg(t.focus_fg))
        } else {
            (bold.fg(t.text), muted)
        };
        parts.push((gap.into(), plain, None));
        for (text, style) in [
            ("[", muted),
            ("All", all),
            ("|", muted),
            ("Focus", focus),
            (" I]", muted),
        ] {
            parts.push((text.into(), style, Some(ClickTarget::ToggleFocusOnly)));
        }
    }
    if level < Compact::NoBack && app.history.has_back() {
        parts.push((gap.into(), plain, None));
        let back = "[← Back]".into();
        parts.push((back, plain.fg(t.accent), Some(ClickTarget::JumpBack)));
    }
    if level < Compact::NoPane {
        let pane = match app.focus {
            Focus::FileRail => "● Files",
            Focus::Main => "● Main",
        };
        parts.push((gap.into(), plain, None));
        parts.push((pane.into(), bold.fg(t.accent), Some(ClickTarget::ToggleFocus)));
    }

    let (reviewed, total, _) = app.review_progress();
    let progress = if level < Compact::NoRound {
        format!("  R{} {reviewed}/{total}", app.state.round)
    } else {
        format!(" {reviewed}/{total}")
    };
    parts.push((progress, plain.fg(t.text_dim), None));
    let open_threads = app
        .state
        .threads
        .iter()
        .filter(|thread| thread.status != ThreadStatus::Resolved)
        .count();
    if open_threads > 0 {
        parts.push((
            format!(" {open_threads}T"),
            bold.fg(t.thread_fg),
            Some(ClickTarget::OpenThreadsOverlay),
        ));
    }

    let drafts = app.pending_send_count();
    let send = if app.store.is_some() && drafts > 0 {
        let plural = if drafts == 1 { "" } else { "s" };
        let action = if level < Compact::ShortDrafts {
            "· Preview"
        } else {
            "p"
        };
        Some(format!("[{drafts} draft{plural} {action}]"))
    } else {
        app.pending_paste_submit
            .is_some()
            .then(|| "[Submit pasted (S)]".to_string())
    };
    if let Some(label) = send {
        parts.push((" ".into(), plain, None));
        parts.push((label, chip_thread_style(t), Some(ClickTarget::SendAllPending)));
    }
    parts
}

pub(super) fn draw_wide(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let t = &app.theme;
    let room = usize::from(area.width);
    let agent = app.linked_agent_display();
    let reserved = agent
        .as_ref()
        .map_or(0, |name| AGENT_PREFIX.width() + name.width().min(AGENT_WIDTH));
    let mut shown = LEVELS
        .into_iter()
        .map(|level| parts(app, area, level))
        .find(|parts| width(parts) + reserved <= room)
        .unwrap_or_else(|| parts(app, area, Compact::NoBack));

    let left = room.saturating_sub(width(&shown));
    let picker = Some(ClickTarget::OpenAgentPicker);
    let separator = (" · ".to_string(), Style::default().fg(t.text_muted), None);
    if let Some(name) = agent {
        if left > AGENT_PREFIX.width() + 2 {
            let name = truncate_ellipsis(&name, (left - AGENT_PREFIX.width()).min(34));
            shown.push(separator);
            shown.push((format!("agent:{name}"), Style::default().fg(t.added_fg), picker));
        }
    } else if app.store.is_some() && area.width >= NARROW_WIDTH_THRESHOLD && left >= 17 {
        shown.push(separator);
        let pick = "agent:pick [@]".into();
        shown.push((pick, Style::default().fg(t.text_muted), picker));
    }

    let mut spans = Vec::new();
    let mut x = area.x;
    for (text, style, target) in shown {
        push_header_span(&mut spans, &mut x, area, text, style, app, target);
    }
    let style = Style::default().fg(t.text);
    frame.render_widget(Paragraph::new(Line::from(spans)).style(style), area);
}
