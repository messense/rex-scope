//! Compare a request snapshot to the checkout without changing the open review's scope,
//! or summarize multi-round PR re-review changes ("Since your last review").
use super::render::popup::Popup;
use super::*;
use crate::model::{PrScopeRef, RoundBaseline};
use crate::pr_rereview::{PrCommentDisposition, PrCommentReviewRow, PrDeltaReport};
use ratatui::{Frame, style::Style, text::Line, widgets::Paragraph};

enum Item {
    Thread(ThreadId),
    File(usize),
    Symbol {
        file: usize,
        name: String,
        new: bool,
    },
}

struct Report {
    revision: String,
    files: Vec<FileDiff>,
    items: Vec<Item>,
    reviewed: Option<usize>,
    new: usize,
}

impl Report {
    fn load(repo: &RepoContext, snap: &RoundSnapshot, threads: Vec<ThreadId>) -> Result<Self> {
        let files = vcs::load_diffs(repo, DiffScope::Interdiff, None, Some(&snap.ref_id))?;
        let revision = vcs::snapshot_revision(repo, &snap.ref_id);
        let mut items: Vec<_> = threads.into_iter().map(Item::Thread).collect();
        let mut reviewed = 0;
        let mut new = 0;
        for (idx, file) in files.iter().enumerate() {
            items.push(Item::File(idx));
            if file.binary || !crate::languages::supports_symbols(&file.path) {
                continue;
            }
            let path = file.old_path.as_deref().unwrap_or(&file.path);
            let before = if matches!(file.status, FileStatus::Added | FileStatus::Untracked) {
                Vec::new()
            } else {
                let bytes = vcs::read_revision(repo, &revision, path)?;
                extract_symbols(path, &String::from_utf8_lossy(&bytes), &[])
            };
            let after = || file.symbols.iter().filter(|s| !s.is_removed());
            let prior: HashSet<_> = before.iter().map(|s| &s.id).collect();
            let current: HashMap<_, _> = after().map(|s| (&s.id, &s.span_hash)).collect();
            if let Some(baseline) = &snap.baseline {
                for sym in &before {
                    if baseline
                        .reviewed_hashes
                        .get(&review_key(path, Some(&sym.id)))
                        == Some(&sym.span_hash)
                        && current.get(&sym.id).copied() != Some(&sym.span_hash)
                    {
                        items.push(Item::Symbol {
                            file: idx,
                            name: sym.id.clone(),
                            new: false,
                        });
                        reviewed += 1;
                    }
                }
            }
            for sym in after() {
                if !prior.contains(&sym.id) {
                    items.push(Item::Symbol {
                        file: idx,
                        name: sym.id.clone(),
                        new: true,
                    });
                    new += 1;
                }
            }
        }
        Ok(Self {
            revision,
            files,
            items,
            reviewed: snap.baseline.as_ref().map(|_| reviewed),
            new,
        })
    }

    fn can_jump(&self, selected: usize, app: &App) -> bool {
        match self.items.get(selected) {
            Some(Item::Thread(id)) => app.state.threads.iter().any(|t| t.id == *id),
            Some(Item::File(_) | Item::Symbol { .. }) => true,
            None => false,
        }
    }

    fn label(&self, item: &Item, app: &App) -> String {
        match item {
            Item::Thread(id) => app
                .state
                .threads
                .iter()
                .find(|t| &t.id == id)
                .map(|t| {
                    format!(
                        "{id}  {}  {}  {}",
                        t.status.label().replace('_', " "),
                        t.anchor.location(),
                        t.body.lines().next().unwrap_or("")
                    )
                })
                .unwrap_or_else(|| format!("{id}  unavailable")),
            Item::File(i) => {
                let file = &self.files[*i];
                format!("{}  {} +{} -{}", file.path, file.status.marker(), file.added, file.deleted)
            }
            Item::Symbol { name, new, .. } => {
                format!("  {}  {name}", if *new { "+ new" } else { "↻ recheck" })
            }
        }
    }

    fn detail(&self, item: &Item, app: &App, width: usize) -> Vec<Line<'static>> {
        let theme = &app.theme;
        let mut lines = Vec::new();
        let mut add = |text: &str, color| {
            lines.extend(
                render::wrap_display_text(text, width, width)
                    .into_iter()
                    .map(|s| Line::styled(s, Style::default().fg(color))),
            );
        };
        let (file, symbol, range) =
            match item {
                Item::Thread(id) => {
                    let Some(thread) = app.state.threads.iter().find(|t| &t.id == id) else {
                        return vec![Line::raw("Thread no longer available.")];
                    };
                    add(
                        &format!(
                            "{id}  {}  {}",
                            thread.status.label().replace('_', " "),
                            thread.anchor.location()
                        ),
                        theme.you_fg,
                    );
                    add(&thread.body, theme.text);
                    if let Some(reply) = thread
                        .replies
                        .iter()
                        .rev()
                        .find(|r| r.author == ReplyAuthor::Agent)
                    {
                        add(&format!("Agent  {}", reply.body), theme.accent);
                    }
                    let anchor = &thread.anchor;
                    let Some(file) = self.files.iter().find(|f| {
                        f.path == anchor.file || f.old_path.as_deref() == Some(&anchor.file)
                    }) else {
                        add("No changes in this file since the request.", theme.text_dim);
                        return lines;
                    };
                    (
                        file,
                        anchor.symbol_path.as_deref(),
                        (anchor.kind != AnchorKind::File)
                            .then_some((anchor.start_line, anchor.end_line)),
                    )
                }
                Item::Symbol { file, name, .. } => (&self.files[*file], Some(name.as_str()), None),
                Item::File(i) => (&self.files[*i], None, None),
            };
        if matches!(item, Item::Thread(_)) && width >= 60 {
            add("", theme.text);
        }
        let sym = symbol.and_then(|id| file.symbols.iter().find(|s| s.id == id));
        let mut hunks: Vec<_> = file
            .hunks
            .iter()
            .filter(|h| {
                if let Some(sym) = sym {
                    return hunk_overlaps_symbol(h, sym);
                }
                range.is_none_or(|(start, end)| {
                    h.old_start <= end
                        && h.old_start.saturating_add(h.old_count.max(1) - 1) >= start
                })
            })
            .collect();
        add(
            &format!("{}  {} +{} -{}", file.path, file.status.marker(), file.added, file.deleted),
            theme.text_dim,
        );
        if file.binary {
            self.append_binary_detail(file, app, width, &mut lines);
            return lines;
        } else if file.hunks.is_empty() {
            add("No text hunks.", theme.text_dim);
        } else if hunks.is_empty() || (symbol.is_some() && sym.is_none() && range.is_none()) {
            add(
                "No matching hunk · showing all file changes",
                theme.changed_fg,
            );
            hunks = file.hunks.iter().collect();
        }
        for hunk in hunks {
            add(&hunk.header, theme.accent);
            for line in &hunk.lines {
                let (mark, color) = match line.kind {
                    DiffLineKind::Add => ('+', theme.added_fg),
                    DiffLineKind::Delete => ('-', theme.deleted_fg),
                    DiffLineKind::Context => (' ', theme.text),
                };
                add(
                    &format!("{mark} {}", line.text.replace('\t', "    ")),
                    color,
                );
            }
        }
        lines
    }

    fn append_binary_detail(
        &self,
        file: &FileDiff,
        app: &App,
        width: usize,
        lines: &mut Vec<Line<'static>>,
    ) {
        let theme = &app.theme;
        let old_path = file.old_path.as_deref().unwrap_or(&file.path);
        let old_bytes = if matches!(file.status, FileStatus::Added | FileStatus::Untracked) {
            None
        } else {
            vcs::read_revision(&app.repo, &self.revision, old_path)
                .ok()
                .filter(|b| !b.is_empty())
        };
        let new_bytes = if file.status == FileStatus::Deleted {
            None
        } else {
            vcs::read_working_file_bytes(&app.repo, &file.path)
                .ok()
                .filter(|b| !b.is_empty())
        };

        let format = new_bytes
            .as_deref()
            .and_then(|b| crate::kitty::detect_image_format(&file.path, b))
            .or_else(|| {
                old_bytes
                    .as_deref()
                    .and_then(|b| crate::kitty::detect_image_format(&file.path, b))
            })
            .or_else(|| crate::kitty::ImageFormat::from_extension(&file.path));

        let Some(fmt) = format.filter(|f| f.is_raster()) else {
            lines.push(Line::styled(
                "Binary content changed.",
                Style::default().fg(theme.changed_fg),
            ));
            return;
        };

        let old_dims = old_bytes
            .as_deref()
            .and_then(crate::kitty::probe_image_dimensions);
        let new_dims = new_bytes
            .as_deref()
            .and_then(crate::kitty::probe_image_dimensions);
        let summary = match (old_bytes.as_ref(), new_bytes.as_ref()) {
            (Some(o), Some(n)) => format!(
                "{} image · Before {} ({}) → After {} ({}, {})",
                fmt.label(),
                crate::kitty::format_dimensions(old_dims),
                crate::kitty::format_byte_size(o.len()),
                crate::kitty::format_dimensions(new_dims),
                crate::kitty::format_byte_size(n.len()),
                crate::kitty::format_byte_delta(o.len(), n.len()),
            ),
            (None, Some(n)) => format!(
                "{} image · Added {} ({})",
                fmt.label(),
                crate::kitty::format_dimensions(new_dims),
                crate::kitty::format_byte_size(n.len()),
            ),
            (Some(o), None) => format!(
                "{} image · Deleted {} ({})",
                fmt.label(),
                crate::kitty::format_dimensions(old_dims),
                crate::kitty::format_byte_size(o.len()),
            ),
            (None, None) => format!("{} image changed.", fmt.label()),
        };
        for wrapped in render::wrap_display_text(&summary, width, width) {
            lines.push(Line::styled(wrapped, Style::default().fg(theme.changed_fg)));
        }

        if app.kitty.is_supported() && cfg!(feature = "kitty-images") && width >= 20 {
            let max_rows = 8u16;
            match (old_bytes.as_deref(), new_bytes.as_deref()) {
                (Some(o), Some(n)) if width >= 44 => {
                    let col_w = ((width.saturating_sub(3)) / 2).min(36) as u16;
                    if let (Ok(Some(bp)), Ok(Some(ap))) = (
                        app.kitty.prepare_image(o, col_w, max_rows),
                        app.kitty.prepare_image(n, col_w, max_rows),
                    ) {
                        let left_cap = render::truncate_ellipsis("Before", usize::from(col_w));
                        let pad = " ".repeat(usize::from(col_w).saturating_sub(left_cap.width()));
                        lines.push(Line::from(vec![
                            ratatui::text::Span::styled(
                                left_cap,
                                Style::default().fg(theme.deleted_fg),
                            ),
                            ratatui::text::Span::raw(pad),
                            ratatui::text::Span::styled(
                                " │ ",
                                Style::default().fg(theme.border_inactive),
                            ),
                            ratatui::text::Span::styled(
                                "After",
                                Style::default().fg(theme.added_fg),
                            ),
                        ]));
                        let b_rows = bp.placeholder_lines();
                        let a_rows = ap.placeholder_lines();
                        for r in 0..b_rows.len().max(a_rows.len()) {
                            let mut spans = Vec::new();
                            if let Some(bl) = b_rows.get(r) {
                                spans.extend(bl.spans.iter().cloned());
                                let p = usize::from(col_w).saturating_sub(usize::from(bp.cols));
                                if p > 0 {
                                    spans.push(ratatui::text::Span::raw(" ".repeat(p)));
                                }
                            } else {
                                spans.push(ratatui::text::Span::raw(" ".repeat(usize::from(col_w))));
                            }
                            spans.push(ratatui::text::Span::styled(
                                " │ ",
                                Style::default().fg(theme.border_inactive),
                            ));
                            if let Some(al) = a_rows.get(r) {
                                spans.extend(al.spans.iter().cloned());
                            }
                            lines.push(Line::from(spans));
                        }
                    }
                }
                (_, Some(n)) => {
                    let max_cols = width.saturating_sub(2).min(48) as u16;
                    if let Ok(Some(ap)) = app.kitty.prepare_image(n, max_cols, max_rows) {
                        lines.extend(ap.placeholder_lines());
                    }
                }
                (Some(o), None) => {
                    let max_cols = width.saturating_sub(2).min(48) as u16;
                    if let Ok(Some(bp)) = app.kitty.prepare_image(o, max_cols, max_rows) {
                        lines.extend(bp.placeholder_lines());
                    }
                }
                (None, None) => {}
            }
        }
    }
}

enum State {
    Loading(mpsc::Receiver<Result<Report>>),
    Failed(String),
    Ready(Report),
    PrLoading {
        pr_number: u64,
        has_checkpoint: bool,
        rx: mpsc::Receiver<Result<PrDeltaReport>>,
    },
    PrReady {
        has_checkpoint: bool,
        report: Box<PrDeltaReport>,
    },
}

enum PrDeltaItem<'a> {
    Invalidated {
        file: &'a str,
        symbol: Option<&'a str>,
    },
    Comment(&'a PrCommentReviewRow),
}

impl PrDeltaReport {
    fn items(&self) -> Vec<PrDeltaItem<'_>> {
        let mut out = Vec::with_capacity(self.invalidated_reviewed.len() + self.comments.len());
        for (file, sym) in &self.invalidated_reviewed {
            out.push(PrDeltaItem::Invalidated {
                file: file.as_str(),
                symbol: sym.as_deref(),
            });
        }
        for comment in &self.comments {
            out.push(PrDeltaItem::Comment(comment));
        }
        out
    }

    fn item_label(item: &PrDeltaItem<'_>) -> String {
        match item {
            PrDeltaItem::Invalidated { file, symbol: Some(sym) } => {
                format!("↻ recheck  {file}::{sym}")
            }
            PrDeltaItem::Invalidated { file, symbol: None } => {
                format!("↻ recheck  {file}")
            }
            PrDeltaItem::Comment(row) => {
                format!(
                    "{}  [{}]  {}  {}",
                    row.id,
                    row.disposition.label(),
                    row.location,
                    row.summary
                )
            }
        }
    }
}

pub(super) struct Panel {
    index: usize,
    number: u32,
    state: State,
    selected: usize,
    detail: Option<(Vec<Line<'static>>, usize)>,
}

impl Panel {
    pub(super) fn has_detail(&self) -> bool {
        self.detail.is_some()
    }
    pub(super) fn loading(&self) -> bool {
        matches!(self.state, State::Loading(_) | State::PrLoading { .. })
    }

    fn is_pr_mode(&self) -> bool {
        matches!(self.state, State::PrLoading { .. } | State::PrReady { .. })
    }

    pub(super) fn poll(&mut self) -> bool {
        match &self.state {
            State::Loading(rx) => {
                self.state = match rx.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => return false,
                    Err(_) => State::Failed("Comparison stopped.".into()),
                    Ok(Err(e)) => State::Failed(format!("Cannot compare this snapshot. {e:#}")),
                    Ok(Ok(report)) => State::Ready(report),
                };
                true
            }
            State::PrLoading { has_checkpoint, rx, .. } => {
                let has_checkpoint = *has_checkpoint;
                self.state = match rx.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => return false,
                    Err(_) => State::Failed("PR re-review comparison stopped.".into()),
                    Ok(Err(e)) => State::Failed(format!("Cannot compare PR rounds. {e:#}")),
                    Ok(Ok(report)) => State::PrReady {
                        has_checkpoint,
                        report: Box::new(report),
                    },
                };
                true
            }
            _ => false,
        }
    }

    fn scroll(&mut self, delta: isize, page: usize) {
        if let Some((rows, offset)) = &mut self.detail {
            *offset = apply_delta(*offset, delta, rows.len().saturating_sub(page) + 1);
        } else if let State::Ready(report) = &self.state {
            self.selected = apply_delta(self.selected, delta, report.items.len());
        } else if let State::PrReady { report, .. } = &self.state {
            let len = report.invalidated_reviewed.len() + report.comments.len();
            self.selected = apply_delta(self.selected, delta, len);
        }
    }

    pub(super) fn draw(&self, frame: &mut Frame<'_>, area: Rect, app: &App) {
        let theme = &app.theme;
        let popup = Popup::new(area, 108);
        let width = popup.capacity().width as usize;

        if let State::PrLoading { pr_number, .. } = &self.state {
            let title = format!("PR #{pr_number} · Since your last review");
            let inner = popup.draw(frame, app, &title, "Esc close", 1);
            frame.render_widget(Paragraph::new("Comparing PR changes…"), inner);
            return;
        }
        if let State::PrReady { has_checkpoint, report } = &self.state {
            self.draw_pr_delta(frame, popup, app, *has_checkpoint, report);
            return;
        }

        let title = format!("Round {} → checkout", self.number);
        let multi_rounds = app.state.snapshots.len() > 1;
        let compact = width < 60;
        let build_hint = |has_items: bool, can_jump: bool| {
            let mut parts = Vec::with_capacity(5);
            if has_items {
                parts.push("Enter view");
            }
            if can_jump {
                parts.push("t jump");
            }
            if multi_rounds {
                parts.push(if compact { "[ ]" } else { "[ ] round" });
            }
            parts.push(if compact { "r" } else { "r refresh" });
            parts.push(if compact { "Esc" } else { "Esc close" });
            parts.join("  ")
        };
        if let Some((rows, offset)) = &self.detail {
            let can_jump = matches!(&self.state, State::Ready(report) if report.can_jump(self.selected, app));
            let detail_hint = if can_jump {
                "j/k scroll  t jump  Esc back"
            } else {
                "j/k scroll  Esc back"
            };
            let inner = popup.draw(frame, app, &title, detail_hint, rows.len());
            let height = inner.height as usize;
            let start = (*offset).min(rows.len().saturating_sub(height));
            frame.render_widget(
                Paragraph::new(
                    rows.iter()
                        .skip(start)
                        .take(height)
                        .cloned()
                        .collect::<Vec<_>>(),
                ),
                inner,
            );
            return;
        }
        let report = match &self.state {
            State::Loading(_) => {
                let inner = popup.draw(frame, app, &title, "Esc close", 1);
                frame.render_widget(Paragraph::new("Comparing changes…"), inner);
                return;
            }
            State::Failed(error) => {
                let lines = render::wrap_display_text(error, width, width);
                let hint = build_hint(false, false);
                let inner = popup.draw(frame, app, &title, &hint, lines.len());
                frame.render_widget(Paragraph::new(lines.join("\n")), inner);
                return;
            }
            State::Ready(report) => report,
            State::PrLoading { .. } | State::PrReady { .. } => return,
        };
        let hint = build_hint(!report.items.is_empty(), report.can_jump(self.selected, app));
        let recheck = report.reviewed.map_or("—".into(), |n| n.to_string());
        let label = if width < 42 { "New" } else { "New symbols" };
        let summary = format!(
            "Files {} · Recheck {recheck} · {label} {}",
            report.files.len(),
            report.new
        );
        let mut rows: Vec<Line> = render::wrap_display_text(&summary, width, width)
            .into_iter()
            .map(|s| Line::styled(s, Style::default().fg(theme.accent)))
            .collect();
        let mut outcomes = BTreeMap::new();
        for item in &report.items {
            let Item::Thread(id) = item else { break };
            if let Some(thread) = app.state.threads.iter().find(|t| t.id == *id) {
                *outcomes.entry(thread.status.label()).or_insert(0) += 1;
            }
        }
        if !outcomes.is_empty() {
            let counts = outcomes
                .into_iter()
                .map(|(name, n)| format!("{n} {}", name.replace('_', " ")))
                .collect::<Vec<_>>()
                .join(" · ");
            rows.push(Line::styled(
                render::truncate_ellipsis(&counts, width),
                Style::default().fg(theme.text_dim),
            ));
        }
        if popup.capacity().height >= 12 {
            rows.push(Line::default());
        }
        if report.items.is_empty() {
            rows.push(Line::raw("No changes since this round."));
        }
        let inner = popup.draw(frame, app, &title, &hint, rows.len() + report.items.len());
        let mut map = app.hit_map.borrow_mut();
        let visible = (inner.height as usize).saturating_sub(rows.len());
        let start = render::compute_scroll(self.selected, report.items.len(), visible);
        for (idx, item) in report.items.iter().enumerate().skip(start).take(visible) {
            map.push(
                Rect::new(inner.x, inner.y + rows.len() as u16, inner.width, 1),
                ClickTarget::OverlayItem(idx),
            );
            let selected = idx == self.selected;
            let prefix = if selected { "▸ " } else { "  " };
            let label =
                render::truncate_ellipsis(&report.label(item, app), width.saturating_sub(2));
            rows.push(Line::styled(
                format!("{prefix}{label}"),
                render::list_selection_style(theme, selected, true),
            ));
        }
        frame.render_widget(Paragraph::new(rows), inner);
    }

    fn draw_pr_delta(
        &self,
        frame: &mut Frame<'_>,
        popup: Popup,
        app: &App,
        has_checkpoint: bool,
        report: &PrDeltaReport,
    ) {
        let theme = &app.theme;
        let width = popup.capacity().width as usize;
        let title = if has_checkpoint {
            format!("PR #{} · Since your last review", report.pr_number)
        } else {
            format!("PR #{} · Since base (no checkpoint yet)", report.pr_number)
        };
        let items = report.items();
        let compact = width < 64;
        let mut hint_parts = Vec::with_capacity(4);
        if !items.is_empty() {
            hint_parts.push("Enter jump");
        }
        hint_parts.push(if compact { "b mark" } else { "b checkpoint" });
        hint_parts.push(if compact { "r" } else { "r refresh" });
        hint_parts.push(if compact { "Esc" } else { "Esc close" });
        let hint = hint_parts.join("  ");

        let mut rows: Vec<Line<'static>> = Vec::new();
        let history_color = if report.history.is_rewritten() {
            theme.changed_fg
        } else {
            theme.added_fg
        };
        let history_prefix = if report.history.is_rewritten() {
            "⚠ "
        } else {
            "● "
        };
        for wrapped in render::wrap_display_text(
            &format!("{history_prefix}{}", report.history.badge()),
            width,
            width,
        ) {
            rows.push(Line::styled(wrapped, Style::default().fg(history_color)));
        }

        let mut exclusions = Vec::new();
        if report.excluded_muted_files > 0 {
            exclusions.push(format!("{} muted excluded", report.excluded_muted_files));
        }
        if report.formatting_only_files > 0 {
            exclusions.push(format!(
                "{} formatting-only excluded",
                report.formatting_only_files
            ));
        }
        let lines_summary = if exclusions.is_empty() {
            format!(
                "Substantive lines: {} of {}  ·  Comments: {} → {} open  ·  Recheck: {}",
                report.substantive_lines,
                report.total_changed_lines,
                report.open_before,
                report.open_after,
                report.invalidated_reviewed.len(),
            )
        } else {
            format!(
                "Substantive lines: {} of {} ({})  ·  Comments: {} → {} open  ·  Recheck: {}",
                report.substantive_lines,
                report.total_changed_lines,
                exclusions.join(", "),
                report.open_before,
                report.open_after,
                report.invalidated_reviewed.len(),
            )
        };
        for wrapped in render::wrap_display_text(&lines_summary, width, width) {
            rows.push(Line::styled(wrapped, Style::default().fg(theme.accent)));
        }

        if popup.capacity().height >= 12 {
            rows.push(Line::default());
        }
        if items.is_empty() {
            rows.push(Line::styled(
                "No invalidated marks or comments to review.",
                Style::default().fg(theme.text_dim),
            ));
        }

        let inner = popup.draw(frame, app, &title, &hint, rows.len() + items.len());
        let mut map = app.hit_map.borrow_mut();
        let visible = (inner.height as usize).saturating_sub(rows.len());
        let clamped = self.selected.min(items.len().saturating_sub(1));
        let start = render::compute_scroll(clamped, items.len(), visible);
        for (idx, item) in items.iter().enumerate().skip(start).take(visible) {
            map.push(
                Rect::new(inner.x, inner.y + rows.len() as u16, inner.width, 1),
                ClickTarget::OverlayItem(idx),
            );
            let selected = idx == clamped;
            let prefix = if selected { "▸ " } else { "  " };
            let label = render::truncate_ellipsis(
                &PrDeltaReport::item_label(item),
                width.saturating_sub(2),
            );
            let style = if selected {
                render::list_selection_style(theme, true, true)
            } else {
                let fg = match item {
                    PrDeltaItem::Invalidated { .. } => theme.changed_fg,
                    PrDeltaItem::Comment(row) => match row.disposition {
                        PrCommentDisposition::Resolved => theme.added_fg,
                        PrCommentDisposition::CodeChangedCheckIt
                        | PrCommentDisposition::NotFoundCheckIt => theme.changed_fg,
                        PrCommentDisposition::RepliedCodeUnchanged => theme.accent,
                        PrCommentDisposition::NoAnswer => theme.text,
                    },
                };
                Style::default().fg(fg)
            };
            rows.push(Line::styled(format!("{prefix}{label}"), style));
        }
        frame.render_widget(Paragraph::new(rows), inner);
    }
}

impl App {
    pub(super) fn record_round(&mut self, ref_id: String, ids: &[ThreadId]) {
        self.state.snapshots.push(RoundSnapshot {
            ref_id,
            round: self.state.round,
            created_at: unix_now(),
            baseline: Some(RoundBaseline {
                thread_ids: ids.to_vec(),
                reviewed_hashes: self.state.reviewed_hashes.clone(),
            }),
        });
    }

    pub(super) fn show_round(&mut self, index: usize) {
        if self.state.scope == DiffScope::PullRequest
            && let Some(pr) = self.state.pr_scope.clone()
        {
            self.show_pr_delta(pr);
            return;
        }
        let Some(snap) = self.state.snapshots.get(index).cloned() else {
            self.show_status("No round snapshot yet. Send a review to capture one.".into());
            return;
        };
        let ids = match &snap.baseline {
            Some(baseline) => baseline.thread_ids.clone(),
            None => self
                .state
                .threads
                .iter()
                .filter(|t| t.round == snap.round && t.status != ThreadStatus::Draft)
                .map(|t| t.id.clone())
                .collect(),
        };
        self.clear_status();
        let (tx, rx) = mpsc::channel();
        self.rounds = Some(Panel {
            index,
            number: snap.round,
            selected: 0,
            detail: None,
            state: State::Loading(rx),
        });
        let repo = self.repo.clone();
        if let Err(e) = std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let _ = tx.send(Report::load(&repo, &snap, ids));
            })
        {
            self.rounds = None;
            self.show_error(format!("Cannot start comparison: {e}"));
        }
    }

    fn show_pr_delta(&mut self, pr: PrScopeRef) {
        self.clear_status();
        let has_checkpoint = pr.last_reviewed_head_sha.is_some();
        let pr_number = pr.number;
        let pr_comments = self.pr.loaded_pr_comments(pr_number);
        let state = self.state.clone();
        let repo = self.repo.clone();
        let (tx, rx) = mpsc::channel();
        self.rounds = Some(Panel {
            index: 0,
            number: self.state.round,
            selected: 0,
            detail: None,
            state: State::PrLoading {
                pr_number,
                has_checkpoint,
                rx,
            },
        });
        if let Err(e) = std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let _ = tx.send(crate::pr_rereview::compute_pr_delta_report(
                    &repo,
                    &state,
                    &pr,
                    &pr_comments,
                ));
            })
        {
            self.rounds = None;
            self.show_error(format!("Cannot start PR comparison: {e}"));
        }
    }

    fn jump_to_pr_delta_selected(&mut self) {
        enum JumpTarget {
            Thread(Box<ReviewThread>),
            FileLine {
                file: String,
                symbol: Option<String>,
                line: Option<u32>,
            },
        }

        let target = {
            let Some(panel) = &self.rounds else { return };
            let State::PrReady { report, .. } = &panel.state else {
                return;
            };
            let items = report.items();
            let Some(item) = items.get(panel.selected) else {
                return;
            };
            match item {
                PrDeltaItem::Invalidated { file, symbol } => JumpTarget::FileLine {
                    file: (*file).to_owned(),
                    symbol: symbol.map(ToOwned::to_owned),
                    line: None,
                },
                PrDeltaItem::Comment(row) => {
                    if let Some(thread) = self
                        .state
                        .threads
                        .iter()
                        .find(|t| t.id.as_str() == row.id)
                        .cloned()
                    {
                        JumpTarget::Thread(Box::new(thread))
                    } else {
                        JumpTarget::FileLine {
                            file: row.file.clone(),
                            symbol: None,
                            line: row.line,
                        }
                    }
                }
            }
        };

        self.rounds = None;
        match target {
            JumpTarget::Thread(thread) => self.jump_to_thread(&thread),
            JumpTarget::FileLine { file, symbol, line } => {
                let resolved_line = line.or_else(|| {
                    symbol.as_deref().and_then(|sym_id| {
                        self.diffs
                            .iter()
                            .find(|d| d.path == file)
                            .and_then(|d| {
                                d.symbols
                                    .iter()
                                    .find(|s| s.id == sym_id)
                                    .map(|s| d.working_line(s))
                            })
                    })
                });
                self.push_jump_origin();
                self.open_repo_file(&file, resolved_line);
            }
        }
    }

    fn checkpoint_pr_review(&mut self) {
        let Some(pr_scope) = &mut self.state.pr_scope else {
            return;
        };
        pr_scope.last_reviewed_head_sha = Some(pr_scope.head_sha.clone());
        pr_scope.last_reviewed_base_sha = Some(pr_scope.base_sha.clone());
        let pr_num = pr_scope.number;
        let short = pr_scope
            .head_sha
            .get(..7)
            .unwrap_or(&pr_scope.head_sha)
            .to_owned();
        let pr_clone = pr_scope.clone();
        let _ = self.save_review();
        self.show_pr_delta(pr_clone);
        self.show_status(format!("Checkpointed PR #{pr_num} review at {short}."));
    }

    pub(super) fn layout_round_detail(&mut self, width: u16) {
        let Some(panel) = &self.rounds else { return };
        let State::Ready(report) = &panel.state else {
            return;
        };
        let Some(item) = report.items.get(panel.selected) else {
            return;
        };
        let inner_width = Popup::new(Rect::new(0, 0, width, 0), 108).capacity().width;
        let lines = report.detail(item, self, usize::from(inner_width));
        let offset = panel.detail.as_ref().map_or(0, |(_, s)| *s);
        self.rounds.as_mut().unwrap().detail = Some((lines, offset));
    }

    pub(super) fn round_key(&mut self, key: KeyCode) {
        let Some(panel) = &mut self.rounds else {
            return;
        };
        let page = self.hit_map.borrow().popup_height.max(1);
        if panel.is_pr_mode() {
            match key {
                KeyCode::Esc | KeyCode::Backspace | KeyCode::Delete | KeyCode::Left | KeyCode::Char('q') => {
                    self.rounds = None;
                }
                KeyCode::Char('r') if !panel.loading() => {
                    if let Some(pr) = self.state.pr_scope.clone() {
                        self.show_pr_delta(pr);
                    }
                }
                KeyCode::Char('b') if !panel.loading() => {
                    self.checkpoint_pr_review();
                }
                KeyCode::Down | KeyCode::Char('j') => panel.scroll(1, page),
                KeyCode::Up | KeyCode::Char('k') => panel.scroll(-1, page),
                KeyCode::PageDown | KeyCode::Char(' ') => panel.scroll(page as isize, page),
                KeyCode::PageUp => panel.scroll(-(page as isize), page),
                KeyCode::Enter | KeyCode::Right | KeyCode::Char('t') => {
                    self.jump_to_pr_delta_selected();
                }
                _ => {}
            }
            return;
        }
        match key {
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Delete | KeyCode::Left | KeyCode::Char('q') => {
                if panel.detail.take().is_none() {
                    self.rounds = None;
                }
            }
            KeyCode::Char('[' | ']' | 'r') if !panel.loading() => {
                let index = match key {
                    KeyCode::Char('[') => panel.index.saturating_sub(1),
                    KeyCode::Char(']') => {
                        (panel.index + 1).min(self.state.snapshots.len().saturating_sub(1))
                    }
                    _ => panel.index,
                };
                self.show_round(index);
            }
            KeyCode::Down | KeyCode::Char('j') => panel.scroll(1, page),
            KeyCode::Up | KeyCode::Char('k') => panel.scroll(-1, page),
            KeyCode::PageDown | KeyCode::Char(' ') => panel.scroll(page as isize, page),
            KeyCode::PageUp => panel.scroll(-(page as isize), page),
            KeyCode::Enter | KeyCode::Right if panel.detail.is_none() => {
                self.layout_round_detail(self.last_width)
            }
            KeyCode::Char('t') => {
                let State::Ready(report) = &panel.state else {
                    return;
                };
                let Some(item) = report.items.get(panel.selected) else {
                    return;
                };
                match item {
                    Item::Thread(id) => {
                        let Some(thread) = self.state.threads.iter().find(|t| t.id == *id).cloned()
                        else {
                            return;
                        };
                        self.rounds = None;
                        self.jump_to_thread(&thread);
                    }
                    Item::File(i) | Item::Symbol { file: i, .. } => {
                        let file = &report.files[*i];
                        let line = match item {
                            Item::Symbol { name, .. } => file
                                .symbols
                                .iter()
                                .find(|s| s.id == *name)
                                .map(|s| file.working_line(s)),
                            _ => file.hunks.first().map(|h| h.new_start.max(1)),
                        };
                        let path = file.path.clone();
                        self.rounds = None;
                        self.push_jump_origin();
                        self.open_repo_file(&path, line);
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn round_mouse(
        &mut self,
        mouse: MouseEvent,
        modal: Option<Rect>,
        hit: Option<ClickTarget>,
    ) {
        match mouse.kind {
            MouseEventKind::ScrollUp => self.round_key(KeyCode::Up),
            MouseEventKind::ScrollDown => self.round_key(KeyCode::Down),
            MouseEventKind::Down(MouseButton::Left) => {
                if modal.is_some_and(|r| !rect_contains(r, mouse.column, mouse.row)) {
                    self.round_key(KeyCode::Esc);
                } else if let Some(ClickTarget::OverlayItem(idx)) = hit
                    && let Some(panel) = self.rounds.as_mut()
                {
                    panel.selected = idx;
                    self.round_key(KeyCode::Enter);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use std::{fs, process::Command};

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        app.on_resize(width);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| render::draw(frame, app)).unwrap();
        let buf = terminal.backend().buffer();
        let mut output = String::new();
        for y in 0..height {
            let mut x = 0;
            while x < width {
                let symbol = buf[(x, y)].symbol();
                output.push_str(symbol);
                x = x.saturating_add(symbol.width().max(1) as u16);
            }
            output.push('\n');
        }
        output
    }

    fn wait_for_report(app: &mut App) {
        let panel = app.rounds.as_mut().expect("rounds open");
        let start = std::time::Instant::now();
        while !panel.poll() {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn snapshots_show_current_edits_and_rechecks_without_switching_scope() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let git = |args: &[&str]| {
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
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q", "-b", "main"]);
        let path = dir.join("demo.rs");
        fs::write(&path, "fn verify() {}\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "initial"]);
        let code = format!(
            "fn verify() {{ before(); }}\n{}fn unrelated() {{}}\n",
            "\n".repeat(12)
        );
        fs::write(&path, &code).unwrap();
        git(&["commit", "-qam", "review"]);
        let repo = vcs::detect_repo(dir).unwrap();
        let mut state = Store::fresh(dir.to_str().unwrap(), repo.vcs, DiffScope::Commit, None);
        state.commit_ref = Some(format!(
            "{}..{}",
            git(&["rev-parse", "HEAD^"]),
            git(&["rev-parse", "HEAD"])
        ));
        let active_ref = state.active_ref();
        let diffs = vcs::load_diffs(&repo, state.scope, active_ref.as_deref(), None).unwrap();
        let sym = &diffs[0].symbols[0];
        state.mark_reviewed(review_key("demo.rs", Some(&sym.id)), sym.span_hash.clone());
        let anchor = ThreadAnchor {
            kind: AnchorKind::Lines,
            start_line: 1,
            end_line: 1,
            symbol_path: Some(sym.id.clone()),
            ..ThreadAnchor::file(&diffs[0])
        };
        let id = store::add_thread(
            &mut state,
            anchor,
            ThreadIntent::Fix,
            "Check me".into(),
            None,
        );
        let mut app = App::new(
            repo,
            Store::with_root(dir.join("state")),
            state,
            diffs,
            None,
            80,
            &LaunchOptions::default(),
        );
        let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
        app.handle_key(key('g'));
        app.handle_key(key('R'));
        assert!(app.rounds.is_none());
        assert!(
            app.status_message
                .as_ref()
                .unwrap()
                .contains("No round snapshot")
        );

        let snapshot = vcs::capture_snapshot(&app.repo).unwrap();
        app.record_round(snapshot.clone(), std::slice::from_ref(&id));
        app.state.round += 1;
        app.state.reviewed_hashes.clear();
        store::apply_agent_reply(
            &mut app.state,
            id.as_str(),
            ThreadStatus::Addressed,
            "Fixed verify".into(),
            None,
        )
        .unwrap();
        fs::write(
            &path,
            format!("{}fn another() {{}}\n", code.replace("before", "after")),
        )
        .unwrap();
        let original = app.state.clone();
        app.handle_key(key('g'));
        app.handle_key(key('R'));
        wait_for_report(&mut app);
        for (w, h) in [(40, 10), (60, 18), (80, 24), (120, 30)] {
            let view = screen(&mut app, w, h);
            assert!(
                view.contains("addressed")
                    && view.contains("Recheck 1")
                    && view.contains("another"),
                "{view}"
            );
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let detail = screen(&mut app, 60, 18);
        assert!(
            detail.contains("Check me") && detail.contains("Fixed verify"),
            "{detail}"
        );
        assert!(
            detail.contains("- fn verify() { before(); }")
                && detail.contains("+ fn verify() { after(); }"),
            "{detail}"
        );
        assert!(!detail.contains("another"), "{detail}");
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.rounds.as_ref().is_some_and(|p| !p.has_detail()));
        app.handle_key(key('t'));
        assert!(app.rounds.is_none());
        assert_eq!(app.thread_at_cursor().unwrap().id, id);
        assert_eq!(app.state, original);
        assert!(git(&["diff", "--cached"]).is_empty());
        let legacy: RoundSnapshot =
            serde_json::from_value(serde_json::json!({"ref_id":snapshot,"round":1,"created_at":0}))
                .unwrap();
        assert_eq!(legacy.baseline, None);
        app.state.snapshots.insert(0, legacy);
        app.show_round(0);
        wait_for_report(&mut app);
        assert!(screen(&mut app, 80, 24).contains("Recheck —"));
        app.handle_key(key(']'));
        wait_for_report(&mut app);
        assert!(screen(&mut app, 80, 24).contains("Recheck 1"));
    }

    #[test]
    fn rounds_detail_shows_binary_image_metadata_and_preview() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let git = |args: &[&str]| {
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
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        let make_png = |w: u32, h: u32, pad: usize| {
            let mut data = Vec::with_capacity(24 + pad);
            data.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
            data.extend_from_slice(&13u32.to_be_bytes());
            data.extend_from_slice(b"IHDR");
            data.extend_from_slice(&w.to_be_bytes());
            data.extend_from_slice(&h.to_be_bytes());
            data.resize(24 + pad, 0x55);
            data
        };

        git(&["init", "-q", "-b", "main"]);
        fs::write(dir.join("shot.png"), make_png(320, 200, 100)).unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "initial"]);

        let repo = vcs::detect_repo(dir).unwrap();
        let mut state = Store::fresh(dir.to_str().unwrap(), repo.vcs, DiffScope::Uncommitted, None);
        let snap = vcs::capture_snapshot(&repo).unwrap();
        fs::write(dir.join("shot.png"), make_png(640, 400, 500)).unwrap();
        let diffs = vcs::load_diffs(&repo, state.scope, None, None).unwrap();
        let id = store::add_thread(
            &mut state,
            ThreadAnchor::file(&diffs[0]),
            ThreadIntent::Fix,
            "Update screenshot crop".into(),
            None,
        );
        let mut app = App::new(
            repo,
            Store::with_root(dir.join("state")),
            state,
            diffs,
            None,
            100,
            &LaunchOptions::default(),
        );
        app.record_round(snap, std::slice::from_ref(&id));
        app.show_round(0);
        wait_for_report(&mut app);
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let detail = screen(&mut app, 100, 24);
        assert!(detail.contains("PNG image"), "{detail}");
        assert!(detail.contains("320×200"), "{detail}");
        assert!(detail.contains("640×400"), "{detail}");
        assert!(detail.contains("+400 B"), "{detail}");
    }

    #[test]
    fn rounds_hints_gate_round_switch_view_and_jump_on_state() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let git = |args: &[&str]| {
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
            assert!(out.status.success());
        };
        git(&["init", "-q", "-b", "main"]);
        fs::write(dir.join("a.rs"), "fn a() {}\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "initial"]);

        let repo = vcs::detect_repo(dir).unwrap();
        let state = Store::fresh(dir.to_str().unwrap(), repo.vcs, DiffScope::Uncommitted, None);
        let diffs = vcs::load_diffs(&repo, state.scope, None, None).unwrap();
        let mut app = App::new(
            repo,
            Store::with_root(dir.join("state")),
            state,
            diffs,
            None,
            100,
            &LaunchOptions::default(),
        );
        app.record_round("snap-1".into(), &[]);

        app.rounds = Some(Panel {
            index: 0,
            number: 1,
            state: State::Failed("Snapshot missing".into()),
            selected: 0,
            detail: None,
        });
        let failed_one = screen(&mut app, 100, 24);
        assert!(!failed_one.contains("Enter view"), "{failed_one}");
        assert!(!failed_one.contains("t jump"), "{failed_one}");
        assert!(!failed_one.contains("[ ]"), "{failed_one}");
        assert!(failed_one.contains("r refresh") && failed_one.contains("Esc close"), "{failed_one}");

        app.rounds = Some(Panel {
            index: 0,
            number: 1,
            state: State::Ready(Report {
                revision: "HEAD".into(),
                files: Vec::new(),
                items: Vec::new(),
                reviewed: Some(0),
                new: 0,
            }),
            selected: 0,
            detail: None,
        });
        let empty_one = screen(&mut app, 100, 24);
        assert!(!empty_one.contains("Enter view"), "{empty_one}");
        assert!(!empty_one.contains("t jump"), "{empty_one}");
        assert!(!empty_one.contains("[ ]"), "{empty_one}");

        app.record_round("snap-2".into(), &[]);
        let empty_two = screen(&mut app, 100, 24);
        assert!(empty_two.contains("[ ] round"), "{empty_two}");
        assert!(!empty_two.contains("Enter view"), "{empty_two}");
        assert!(!empty_two.contains("t jump"), "{empty_two}");
    }

    #[test]
    fn gr_in_pr_scope_shows_since_your_last_review_delta_jumps_and_checkpoints() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let git = |args: &[&str]| {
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
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };

        git(&["init", "-q", "-b", "main"]);
        fs::write(dir.join("demo.rs"), "pub fn verify() -> i32 {\n    1\n}\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "base"]);
        let base_sha = git(&["rev-parse", "HEAD"]);

        git(&["checkout", "-qb", "feat/pr"]);
        fs::write(dir.join("demo.rs"), "pub fn verify() -> i32 {\n    2\n}\n").unwrap();
        git(&["commit", "-qam", "round 1"]);
        let r1_head = git(&["rev-parse", "HEAD"]);

        let repo = vcs::detect_repo(dir).unwrap();
        let r1_diffs = vcs::load_diffs(
            &repo,
            DiffScope::PullRequest,
            Some(&format!("{base_sha}..{r1_head}")),
            None,
        )
        .unwrap();
        let verify_sym = &r1_diffs[0].symbols[0];

        // Force-push round 2 (amend round 1 commit on same base).
        fs::write(dir.join("demo.rs"), "pub fn verify() -> i32 {\n    3\n}\n").unwrap();
        git(&["commit", "--amend", "-qam", "round 2 force-pushed"]);
        let r2_head = git(&["rev-parse", "HEAD"]);

        let mut state = Store::fresh(
            dir.to_str().unwrap(),
            repo.vcs,
            DiffScope::PullRequest,
            Some("feat/pr".into()),
        );
        state.pr_scope = Some(PrScopeRef {
            number: 42,
            title: "Verify PR".into(),
            url: "https://github.com/org/repo/pull/42".into(),
            base_ref: "main".into(),
            head_ref: "feat/pr".into(),
            base_sha: base_sha.clone(),
            head_sha: r2_head.clone(),
            local_base_ref: "refs/rex-scope/pull/42/base".into(),
            local_head_ref: "refs/rex-scope/pull/42/head".into(),
            last_reviewed_head_sha: Some(r1_head.clone()),
            last_reviewed_base_sha: Some(base_sha.clone()),
        });
        state.mark_reviewed(
            review_key("demo.rs", Some(&verify_sym.id)),
            verify_sym.span_hash.clone(),
        );
        let anchor = ThreadAnchor {
            kind: AnchorKind::Lines,
            start_line: 2,
            end_line: 2,
            symbol_path: Some(verify_sym.id.clone()),
            ..ThreadAnchor::file(&r1_diffs[0])
        };
        store::add_thread(
            &mut state,
            anchor,
            ThreadIntent::Fix,
            "Check return value".into(),
            None,
        );

        let active_ref = state.active_ref();
        let diffs = vcs::load_diffs(&repo, state.scope, active_ref.as_deref(), None).unwrap();
        let store = Store::with_root(dir.join("state"));
        store.create(&state).unwrap();
        let mut app = App::new(
            repo,
            store,
            state,
            diffs,
            None,
            110,
            &LaunchOptions::default(),
        );

        let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
        app.handle_key(key('g'));
        app.handle_key(key('R'));
        wait_for_report(&mut app);

        let out = screen(&mut app, 110, 28);
        assert!(out.contains("PR #42 · Since your last review"), "{out}");
        assert!(out.contains("Force-pushed"), "{out}");
        assert!(out.contains("Substantive lines:"), "{out}");
        assert!(out.contains("Comments: 1 → 1 open"), "{out}");
        assert!(out.contains("↻ recheck  demo.rs::"), "{out}");
        assert!(out.contains("code changed, check it"), "{out}");

        // Press 'b' to checkpoint at r2_head.
        app.handle_key(key('b'));
        wait_for_report(&mut app);
        assert_eq!(
            app.state
                .pr_scope
                .as_ref()
                .and_then(|p| p.last_reviewed_head_sha.as_deref()),
            Some(r2_head.as_str())
        );

        // Press Enter on first item to jump directly to demo.rs.
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.rounds.is_none());
        assert_eq!(app.active_file().map(|f| f.path.as_str()), Some("demo.rs"));
    }
}
