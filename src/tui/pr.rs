use super::input;
use super::render::popup::Popup;
use super::{
    App, ClickTarget, DiffLayout, DiffRow, Overlay, SplitRow, TextInput, apply_delta, render,
};
use crate::forge::{Check, Forge, GitHub, Location, PullRequest, PullRequestTarget};
use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use std::ops::Range;
use std::path::{Component, Path};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

const CI_POLL_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CiState {
    Pending { count: usize },
    Failed { count: usize },
    Passed { count: usize },
}

pub(super) fn classify_ci_state(checks: &[Check]) -> Option<CiState> {
    if checks.is_empty() {
        return None;
    }
    let mut pending = 0usize;
    let mut failed = 0usize;
    let mut passed = 0usize;
    for check in checks {
        match check.status.trim().to_ascii_uppercase().as_str() {
            "SUCCESS" | "NEUTRAL" | "SKIPPED" => passed += 1,
            "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED"
            | "STARTUP_FAILURE" => failed += 1,
            _ => pending += 1,
        }
    }
    if pending > 0 {
        Some(CiState::Pending { count: pending })
    } else if failed > 0 {
        Some(CiState::Failed { count: failed })
    } else {
        Some(CiState::Passed { count: passed })
    }
}

#[derive(Default)]
pub(super) struct Panel {
    target: PullRequestTarget,
    lookup: Option<Lookup>,
    response: Response,
    refreshing: Option<Receiver<Result<PullRequest>>>,
    next_poll: Option<Instant>,
}

#[derive(Default)]
struct Lookup {
    input: TextInput,
    error: Option<String>,
}

#[derive(Default)]
enum Response {
    #[default]
    Closed,
    Loading(Receiver<Result<PullRequest>>),
    Ready(Box<Page>),
}

struct Page {
    data: Result<PullRequest>,
    cursor: usize,
    lines: Vec<Line<'static>>,
    links: Vec<(Range<usize>, Location)>,
    urls: Vec<(usize, String)>,
    notice: Option<String>,
}

fn extract_first_http_url(line: &Line<'_>) -> Option<String> {
    let mut text = String::new();
    for span in &line.spans {
        text.push_str(span.content.as_ref());
    }
    for (pos, _) in text.match_indices("http") {
        let rest = &text[pos..];
        if !(rest.starts_with("https://") || rest.starts_with("http://")) {
            continue;
        }
        let url = rest
            .split(|ch: char| ch.is_whitespace() || matches!(ch, ')' | '>' | '"' | '\x60'))
            .next()
            .unwrap_or_default()
            .trim_end_matches(['.', ',', ';']);
        if !url.is_empty() {
            return Some(url.to_string());
        }
    }
    None
}

impl Page {
    fn layout(&mut self, width: u16, app: &App) {
        let theme = &app.theme;
        self.links.clear();
        self.urls.clear();
        self.lines.clear();
        let width = usize::from(Popup::new(Rect::new(0, 0, width, 0), 112).capacity().width);
        let label = Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD);
        let text = Style::default().fg(theme.text);
        let muted = Style::default().fg(theme.text_muted);
        let wrapped = |s: &str, style| {
            render::wrap_display_text(s, width, width)
                .into_iter()
                .map(move |s| Line::styled(s, style))
        };
        let md_ctx = render::MarkdownRenderContext {
            app,
            base_doc_path: None,
            max_image_rows: 10,
            allow_kitty_graphics: app.kitty.is_supported() && !theme.uses_no_color(),
            allow_svg_fences: true,
            allow_mermaid_fences: true,
            deferred: None,
        };
        let lines = &mut self.lines;
        let pr = match &self.data {
            Ok(pr) => pr,
            Err(e) => {
                lines.extend(wrapped(&format!("{e:#}"), text));
                return;
            }
        };
        lines.extend(wrapped(
            &format!("{}  #{}  {}", pr.state, pr.number, pr.title),
            label,
        ));
        lines.extend(wrapped(
            &format!("@{}  ·  {} → {}", pr.author, pr.source, pr.target),
            muted,
        ));
        lines.extend(wrapped(&pr.url, muted));
        for warning in &pr.warnings {
            lines.extend(wrapped(warning, Style::default().fg(theme.changed_fg)));
        }
        lines.push(Line::raw(""));
        lines.extend(render::markdown_rows_with_context(
            pr.body.lines(),
            width,
            theme,
            text,
            Some(&md_ctx),
            |_| {},
        ));
        lines.push(Line::raw(""));
        lines.push(Line::styled(format!("Checks  {}", pr.checks.len()), label));
        for check in &pr.checks {
            let color = match check.status.as_str() {
                "SUCCESS" => theme.added_fg,
                "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" => theme.deleted_fg,
                "NEUTRAL" | "SKIPPED" => theme.text_muted,
                _ => theme.changed_fg,
            };
            lines.extend(wrapped(
                &format!("  {}  {}", check.status, check.name),
                Style::default().fg(color),
            ));
        }
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            format!("Discussion  {}", pr.discussion.len()),
            label,
        ));
        for comment in &pr.discussion {
            let start = lines.len();
            let mut header = format!("@{}", comment.author);
            if let Some(state) = &comment.review_state {
                header.push_str(&format!("  {state}"));
            }
            if let Some(loc) = &comment.location {
                header.push_str(&format!("  ↗ {}", loc.path));
                if let Some(line) = loc.line {
                    header.push_str(&format!(":{line}"));
                }
                if loc.old_side {
                    header.push_str("  [old]");
                }
                if loc.outdated {
                    header.push_str("  [outdated]");
                }
            }
            lines.extend(wrapped(
                &header,
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ));
            lines.extend(render::markdown_rows_with_context(
                comment.body.lines(),
                width,
                theme,
                text,
                Some(&md_ctx),
                |_| {},
            ));
            if let Some(loc) = &comment.location {
                self.links.push((start..lines.len(), loc.clone()));
            }
            lines.push(Line::raw(""));
        }
        for (row, line) in self.lines.iter().enumerate() {
            if let Some(url) = extract_first_http_url(line) {
                self.urls.push((row, url));
            }
        }
        self.cursor = self.cursor.min(self.lines.len().saturating_sub(1));
    }

    fn location(&self, row: usize) -> Option<&Location> {
        self.links
            .iter()
            .find(|(rows, _)| rows.contains(&row))
            .map(|(_, loc)| loc)
    }

    fn url_at(&self, row: usize) -> Option<&str> {
        self.urls
            .iter()
            .find(|(r, _)| *r == row)
            .map(|(_, url)| url.as_str())
    }
}

impl Panel {
    pub(super) fn receiving(target: PullRequestTarget, rx: Receiver<Result<PullRequest>>) -> Self {
        Self {
            target,
            lookup: None,
            response: Response::Loading(rx),
            refreshing: None,
            next_poll: None,
        }
    }

    pub(super) fn paste(&mut self, text: &str) {
        if let Some(lookup) = &mut self.lookup {
            lookup.error = None;
            lookup.input.insert(&input::clean_paste(text, false));
        }
    }

    pub(super) fn has_lookup(&self) -> bool {
        self.lookup.is_some()
    }

    pub(super) fn resize(&mut self, width: u16, app: &App) {
        if width >= 40
            && let Response::Ready(page) = &mut self.response
        {
            let selected = page
                .links
                .iter()
                .position(|(rows, _)| rows.contains(&page.cursor));
            page.layout(width, app);
            if let Some(index) = selected
                && let Some((rows, _)) = page.links.get(index)
            {
                page.cursor = rows.start;
            }
        }
    }

    pub(super) fn scroll(&mut self, delta: isize) {
        if let Response::Ready(page) = &mut self.response {
            page.cursor = apply_delta(page.cursor, delta, page.lines.len());
            page.notice = None;
        }
    }

    pub(super) fn loading(&self) -> bool {
        matches!(self.response, Response::Loading(_))
    }

    pub(super) fn is_refreshing(&self) -> bool {
        self.refreshing.is_some()
    }

    pub(super) fn poll_deadline(&self) -> Option<Instant> {
        if self.refreshing.is_some() || self.loading() {
            return None;
        }
        self.next_poll
    }

    pub(super) fn ci_state(&self) -> Option<CiState> {
        let Response::Ready(page) = &self.response else {
            return None;
        };
        let Ok(pr) = &page.data else {
            return None;
        };
        classify_ci_state(&pr.checks)
    }

    pub(super) fn loaded_pr_ci(&self) -> Option<(u64, CiState)> {
        let Response::Ready(page) = &self.response else {
            return None;
        };
        let Ok(pr) = &page.data else {
            return None;
        };
        classify_ci_state(&pr.checks).map(|state| (pr.number, state))
    }

    pub(super) fn cancel_polling(&mut self) {
        self.refreshing = None;
        self.next_poll = None;
    }

    fn schedule_ci_poll(&mut self, now: Instant) {
        if matches!(self.ci_state(), Some(CiState::Pending { .. })) {
            self.next_poll = Some(now + CI_POLL_INTERVAL);
        } else {
            self.next_poll = None;
        }
    }

    #[cfg(test)]
    pub(super) fn set_silent_refresh_for_test(&mut self, rx: Receiver<Result<PullRequest>>) {
        self.refreshing = Some(rx);
        self.next_poll = None;
    }

    #[cfg(test)]
    pub(super) fn cursor_for_test(&self) -> Option<usize> {
        match &self.response {
            Response::Ready(page) => Some(page.cursor),
            _ => None,
        }
    }
}

impl App {
    pub(super) fn open_pr(&mut self) {
        self.overlay = Overlay::PullRequest;
        self.pr.lookup = None;
        if !self.pr.loading() || self.pr.target != PullRequestTarget::Current {
            self.fetch_pr(PullRequestTarget::Current);
        }
    }

    fn fetch_pr(&mut self, target: PullRequestTarget) {
        let (tx, rx) = mpsc::channel();
        let root = self.repo.root.clone();
        self.pr = Panel::receiving(target.clone(), rx);
        std::thread::spawn(move || {
            let _ = tx.send(GitHub::default().pull_request(&root, &target));
        });
    }

    fn start_silent_pr_refresh(&mut self) {
        let (tx, rx) = mpsc::channel();
        let root = self.repo.root.clone();
        let target = self.pr.target.clone();
        self.pr.refreshing = Some(rx);
        self.pr.next_poll = None;
        std::thread::spawn(move || {
            let _ = tx.send(GitHub::default().pull_request(&root, &target));
        });
    }

    pub(super) fn resize_pr(&mut self, width: u16) {
        let mut pr = std::mem::take(&mut self.pr);
        pr.resize(width, self);
        self.pr = pr;
    }

    pub(super) fn poll_pr(&mut self) -> bool {
        self.poll_pr_at(Instant::now())
    }

    fn poll_pr_at(&mut self, now: Instant) -> bool {
        if let Response::Loading(rx) = &self.pr.response {
            let data = match rx.try_recv() {
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => {
                    Err(anyhow::anyhow!("Pull request lookup stopped"))
                }
                Ok(pr) => pr,
            };
            if self.overlay != Overlay::PullRequest {
                self.pr = Panel::default();
                return false;
            }
            self.pr.response = Response::Ready(Box::new(Page {
                data,
                cursor: 0,
                lines: Vec::new(),
                links: Vec::new(),
                urls: Vec::new(),
                notice: None,
            }));
            self.resize_pr(self.last_width);
            self.pr.schedule_ci_poll(now);
            return true;
        }

        if self.overlay != Overlay::PullRequest {
            self.pr.cancel_polling();
            return false;
        }

        if let Some(rx) = &self.pr.refreshing {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => {
                    self.pr.refreshing = None;
                    self.pr.schedule_ci_poll(now);
                    return false;
                }
                Ok(Ok(pr)) => {
                    self.pr.refreshing = None;
                    let mut saved_cursor = None;
                    if let Response::Ready(page) = &mut self.pr.response
                        && page.data.as_ref().ok() != Some(&pr)
                    {
                        saved_cursor = Some(page.cursor);
                        page.data = Ok(pr);
                    }
                    let changed = if let Some(cursor) = saved_cursor {
                        self.resize_pr(self.last_width);
                        if let Response::Ready(page) = &mut self.pr.response {
                            page.cursor = cursor.min(page.lines.len().saturating_sub(1));
                        }
                        true
                    } else {
                        false
                    };
                    self.pr.schedule_ci_poll(now);
                    return changed;
                }
                Ok(Err(_)) => {
                    self.pr.refreshing = None;
                    self.pr.schedule_ci_poll(now);
                    return false;
                }
            }
        }

        if self
            .pr
            .next_poll
            .is_some_and(|deadline| now >= deadline)
        {
            self.pr.next_poll = None;
            if matches!(self.pr.ci_state(), Some(CiState::Pending { .. }))
                && self.pr.lookup.is_none()
            {
                self.start_silent_pr_refresh();
            }
        }

        false
    }

    pub(super) fn pr_key(&mut self, key: KeyEvent) {
        if let Some(lookup) = &mut self.pr.lookup {
            lookup.error = None;
            match key.code {
                KeyCode::Esc => self.pr.lookup = None,
                KeyCode::Enter => match lookup.input.parse() {
                    Ok(target) => self.fetch_pr(target),
                    Err(e) => lookup.error = Some(format!("{e}")),
                },
                _ => {
                    lookup.input.edit(key);
                }
            }
            return;
        }
        match key.code {
            KeyCode::Char('P' | 'q') | KeyCode::Esc => {
                self.pr.cancel_polling();
                self.overlay = Overlay::None;
            }
            KeyCode::Char('/') => self.pr.lookup = Some(Lookup::default()),
            KeyCode::Char('r') if !self.pr.loading() => self.fetch_pr(self.pr.target.clone()),
            KeyCode::Char('j') | KeyCode::Down => self.pr.scroll(1),
            KeyCode::Char('k') | KeyCode::Up => self.pr.scroll(-1),
            KeyCode::PageDown | KeyCode::PageUp | KeyCode::Char(' ') => {
                let height = self.hit_map.borrow().popup_height.saturating_sub(1).max(1) as isize;
                self.pr.scroll(if key.code == KeyCode::PageUp {
                    -height
                } else {
                    height
                });
            }
            _ => {
                let Response::Ready(page) = &mut self.pr.response else {
                    return;
                };
                page.notice = None;
                match key.code {
                    KeyCode::Char('g') | KeyCode::Home => page.cursor = 0,
                    KeyCode::Char('G') | KeyCode::End => {
                        page.cursor = page.lines.len().saturating_sub(1)
                    }
                    KeyCode::Char('o') => {
                        if let Ok(pr) = &page.data
                            && let Err(e) = crate::editor::open_url(&pr.url)
                        {
                            page.notice = Some(format!("Cannot open PR: {e}"));
                        }
                    }
                    KeyCode::Char('n' | 'N') => {
                        let starts: Vec<_> =
                            page.links.iter().map(|(rows, _)| rows.start).collect();
                        if !starts.is_empty() {
                            page.cursor = super::next_wrapping_pos(
                                &starts,
                                page.cursor,
                                key.code == KeyCode::Char('n'),
                            );
                        }
                    }
                    KeyCode::Enter => {
                        let row = page.cursor;
                        self.pr_jump(row);
                    }
                    _ => {}
                }
            }
        }
    }

    pub(super) fn pr_jump(&mut self, row: usize) {
        let Response::Ready(page) = &mut self.pr.response else {
            return;
        };
        let Some(loc) = page.location(row).cloned() else {
            if let Some(url) = page.url_at(row).map(str::to_owned)
                && let Err(e) = crate::editor::open_url(&url)
            {
                page.notice = Some(format!("Cannot open link: {e}"));
            }
            return;
        };
        if page.data.as_ref().is_ok_and(|pr| !pr.allow_local_jumps) {
            page.notice = Some(" Other repo · o open in browser ".into());
            return;
        }
        let file = Path::new(&loc.path);
        let path = self.repo.root.join(file);
        let outside = path.canonicalize().is_ok_and(|p| {
            !self
                .repo
                .root
                .canonicalize()
                .is_ok_and(|root| p.starts_with(root))
        });
        if outside
            || file.as_os_str().is_empty()
            || file
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
        {
            page.notice = Some("Path outside this checkout".into());
            return;
        }
        self.pr.cancel_polling();
        self.overlay = Overlay::None;
        self.push_jump_origin();
        self.open_repo_file(&loc.path, Some(loc.line.unwrap_or(1)));
        if self.active_file().is_none_or(|file| file.path != loc.path) {
            return;
        }
        if loc.old_side
            && let Some(line) = loc.line
        {
            let idx = if self.effective_diff_layout(self.last_width) == DiffLayout::Split {
                self.split_diff_rows().iter().position(
                    |r| matches!(r, SplitRow::Pair { left: Some(s), .. } if s.line_no == Some(line)),
                )
            } else {
                self.diff_rows().iter().position(
                    |r| matches!(r, DiffRow::Line { old_line: Some(ln), .. } if *ln == line),
                )
            };
            if let Some(idx) = idx {
                self.diff_cursor = idx;
            } else {
                self.show_status("Old side unavailable in this scope. Showing local file.".into());
                return;
            }
        }
        if !loc.old_side && loc.line.is_some() && self.current_diff_cursor_line() != loc.line {
            self.show_status("PR line unavailable in this scope. Showing local file.".into());
        } else if loc.outdated {
            self.show_status("Outdated PR comment. Original line may have moved.".into());
        }
    }
}

pub(super) fn draw(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let popup = Popup::picker(area, 112);
    let t = &app.theme;
    let mut title = " Pull request ".to_string();
    let mut hint = " / find PR · r refresh · Esc close ".to_string();
    if let Response::Ready(page) = &app.pr.response {
        if let Ok(pr) = &page.data {
            title = format!(" Pull request · read-only  {}/{} ", page.cursor + 1, page.lines.len());
            let width = popup.capacity().width;
            let has_links = !page.links.is_empty();
            let enter_label = if pr.allow_local_jumps && page.location(page.cursor).is_some() {
                Some(("Enter", "Enter jump"))
            } else if page.location(page.cursor).is_none() && page.url_at(page.cursor).is_some() {
                Some(("Enter", "Enter open"))
            } else {
                None
            };
            let mut parts: Vec<&str> = Vec::with_capacity(6);
            if width <= 50 {
                parts.push("/ PR");
                if has_links {
                    parts.push("n/N");
                }
                if let Some((short, _)) = enter_label {
                    parts.push(short);
                }
                parts.push("o");
                parts.push("r");
                parts.push("Esc");
            } else if width <= 72 {
                parts.push("/ find PR");
                if has_links {
                    parts.push("n/N");
                }
                if let Some((_, full)) = enter_label {
                    parts.push(full);
                }
                parts.push("o web");
                parts.push("r");
                parts.push("Esc");
            } else {
                parts.push("/ find PR");
                if has_links {
                    parts.push(if pr.allow_local_jumps {
                        "n/N inline"
                    } else {
                        "n/N"
                    });
                }
                if let Some((_, full)) = enter_label {
                    parts.push(full);
                }
                parts.push("o browser");
                parts.push("r refresh");
                parts.push("Esc close");
            }
            hint = parts.join(" · ");
        }
        if let Some(note) = &page.notice {
            hint = note.clone();
        }
    }
    if let Some(lookup) = &app.pr.lookup {
        hint = lookup.error.clone().unwrap_or_else(|| {
            if lookup.input.is_empty() {
                " Enter current branch · Esc cancel ".into()
            } else {
                " Enter open · Esc cancel ".into()
            }
        });
    }
    let border = Style::default().fg(t.accent);
    let rows = match &app.pr.response {
        Response::Ready(page) => page.lines.len().max(1),
        _ => 1,
    };
    let mut inner = popup.draw(
        frame,
        app,
        title.trim(),
        hint.trim(),
        rows + usize::from(app.pr.lookup.is_some()),
    );
    let mut map = app.hit_map.borrow_mut();
    if let Some(lookup) = &app.pr.lookup
        && inner.height > 0
    {
        let label = "PR  ";
        let area = Rect { height: 1, ..inner };
        let max = usize::from(area.width.saturating_sub(label.width() as u16 + 1));
        let (value, value_w) = lookup.input.window(max);
        let field = if lookup.input.is_empty() {
            Span::styled(
                "Number or pull request URL",
                Style::default().fg(t.text_muted),
            )
        } else {
            Span::styled(value, Style::default().fg(t.text))
        };
        let line = Line::from(vec![Span::styled(label, border), field]);
        let row_style = if t.uses_no_color() {
            Style::default().add_modifier(Modifier::UNDERLINED)
        } else {
            Style::default().bg(t.selected_unfocused_bg)
        };
        frame.render_widget(Paragraph::new(line).style(row_style), area);
        input::set_hardware_cursor(
            frame,
            area,
            area.x.saturating_add(label.width() as u16 + value_w),
            area.y,
        );
        inner.y += 1;
        inner.height -= 1;
    }
    let Response::Ready(page) = &app.pr.response else {
        frame.render_widget(
            Paragraph::new(match app.pr.target {
                PullRequestTarget::Current => "Finding this branch’s PR…",
                _ => "Loading pull request…",
            })
            .style(Style::default().fg(t.text_muted)),
            inner,
        );
        return;
    };
    let height = inner.height as usize;
    let start = render::compute_scroll(page.cursor, page.lines.len(), height);
    for (i, line) in page.lines.iter().enumerate().skip(start).take(height) {
        let row = Rect::new(inner.x, inner.y + (i - start) as u16, inner.width, 1);
        if (page.location(i).is_some() || page.url_at(i).is_some()) && app.pr.lookup.is_none() {
            map.push(row, ClickTarget::OverlayItem(i));
        }
        let mut paragraph = Paragraph::new(line.clone());
        if i == page.cursor && app.pr.lookup.is_none() {
            frame.render_widget(
                Paragraph::new("▸").style(border),
                Rect::new(row.x - 1, row.y, 1, 1),
            );
            let sel_style = if t.uses_no_color() {
                Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
            } else {
                Style::default()
                    .bg(t.selected_unfocused_bg)
                    .add_modifier(Modifier::BOLD)
            };
            paragraph = paragraph.style(sel_style);
        }
        frame.render_widget(paragraph, row);
    }
}
