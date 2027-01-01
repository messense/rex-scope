use super::{App, ClickTarget, DiffLayout, DiffRow, Overlay, SplitRow, apply_delta, render};
use crate::forge::{Forge, GitHub, Location, PullRequest, PullRequestTarget};
use crate::theme::Theme;
use anyhow::Result;
use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Padding, Paragraph};
use std::ops::Range;
use std::path::{Component, Path};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use unicode_width::UnicodeWidthStr;

#[derive(Default)]
pub(super) struct Panel {
    target: PullRequestTarget,
    lookup: Option<Lookup>,
    response: Response,
}

#[derive(Default)]
struct Lookup {
    input: String,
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
    notice: Option<String>,
}

impl Page {
    fn layout(&mut self, width: u16, theme: &Theme) {
        self.links.clear();
        self.lines.clear();
        let width = usize::from(width.saturating_sub(6));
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
        lines.extend(render::render_markdown_block(&pr.body, width, theme, text));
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
                    .fg(theme.thread_fg)
                    .add_modifier(Modifier::BOLD),
            ));
            lines.extend(render::render_markdown_block(
                &comment.body,
                width,
                theme,
                text,
            ));
            if let Some(loc) = &comment.location {
                self.links.push((start..lines.len(), loc.clone()));
            }
            lines.push(Line::raw(""));
        }
        self.cursor = self.cursor.min(lines.len().saturating_sub(1));
    }

    fn location(&self, row: usize) -> Option<&Location> {
        self.links
            .iter()
            .find(|(rows, _)| rows.contains(&row))
            .map(|(_, loc)| loc)
    }
}

impl Panel {
    pub(super) fn receiving(target: PullRequestTarget, rx: Receiver<Result<PullRequest>>) -> Self {
        Self {
            target,
            lookup: None,
            response: Response::Loading(rx),
        }
    }

    pub(super) fn paste(&mut self, text: &str) {
        if let Some(lookup) = &mut self.lookup {
            lookup.error = None;
            lookup
                .input
                .push_str(text.trim().lines().next().unwrap_or_default());
        }
    }

    pub(super) fn resize(&mut self, width: u16, theme: &Theme) {
        if width >= 40
            && let Response::Ready(page) = &mut self.response
        {
            let selected = page
                .links
                .iter()
                .position(|(rows, _)| rows.contains(&page.cursor));
            page.layout(width, theme);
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

    pub(super) fn poll_pr(&mut self) -> bool {
        let Response::Loading(rx) = &self.pr.response else {
            return false;
        };
        let data = match rx.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!("Pull request lookup stopped")),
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
            notice: None,
        }));
        self.pr.resize(self.last_width, &self.theme);
        true
    }

    pub(super) fn pr_key(&mut self, key: KeyCode) {
        if let Some(lookup) = &mut self.pr.lookup {
            lookup.error = None;
            match key {
                KeyCode::Esc => self.pr.lookup = None,
                KeyCode::Enter => match lookup.input.parse() {
                    Ok(target) => self.fetch_pr(target),
                    Err(e) => lookup.error = Some(format!("{e}")),
                },
                KeyCode::Backspace => {
                    lookup.input.pop();
                }
                KeyCode::Char(c) if !c.is_control() => lookup.input.push(c),
                _ => {}
            }
            return;
        }
        match key {
            KeyCode::Char('P' | 'q') | KeyCode::Esc => self.overlay = Overlay::None,
            KeyCode::Char('/') => self.pr.lookup = Some(Lookup::default()),
            KeyCode::Char('r') if !self.pr.loading() => self.fetch_pr(self.pr.target.clone()),
            KeyCode::Char('j') | KeyCode::Down => self.pr.scroll(1),
            KeyCode::Char('k') | KeyCode::Up => self.pr.scroll(-1),
            KeyCode::PageDown | KeyCode::PageUp | KeyCode::Char(' ') => {
                let height = self
                    .hit_map
                    .borrow()
                    .overlay_modal_area
                    .map_or(8, |rect| rect.height.saturating_sub(3) as isize);
                self.pr.scroll(if key == KeyCode::PageUp {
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
                match key {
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
                                key == KeyCode::Char('n'),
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
                self.status_message =
                    Some("Old side unavailable in this scope. Showing local file.".into());
                return;
            }
        }
        if !loc.old_side && loc.line.is_some() && self.current_diff_cursor_line() != loc.line {
            self.status_message =
                Some("PR line unavailable in this scope. Showing local file.".into());
        } else if loc.outdated {
            self.status_message = Some("Outdated PR comment. Original line may have moved.".into());
        }
    }
}

pub(super) fn draw(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let modal = area.inner(Margin::new(1, 1));
    let t = &app.theme;
    let mut map = app.hit_map.borrow_mut();
    map.overlay_modal_area = Some(modal);
    let mut title = " Pull request ".to_string();
    let mut hint = " / find PR · r refresh · Esc close ".to_string();
    if let Response::Ready(page) = &app.pr.response {
        if let Ok(pr) = &page.data {
            title = format!(" Pull request  {}/{} ", page.cursor + 1, page.lines.len());
            hint = match (pr.allow_local_jumps, modal.width) {
                (false, _) => " / find PR · n/N · o web · r · Esc ",
                (_, 0..=50) => " / PR · n/N · Enter · o · r · Esc ",
                (_, 51..=72) => " / find PR · n/N · Enter jump · o web · r · Esc ",
                _ => " / find PR · n/N inline · Enter jump · o browser · r refresh · Esc close ",
            }
            .into();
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
    let block = Block::bordered()
        .padding(Padding::horizontal(1))
        .border_style(border)
        .style(Style::default().fg(t.text).bg(t.surface_bg))
        .title(Line::styled(title, border.add_modifier(Modifier::BOLD)))
        .title_bottom(Line::styled(hint, Style::default().fg(t.text_muted)));
    let mut inner = block.inner(modal);
    frame.render_widget(Clear, modal);
    frame.render_widget(block, modal);
    if let Some(lookup) = &app.pr.lookup
        && inner.height > 0
    {
        let label = "PR  ";
        let area = Rect { height: 1, ..inner };
        let max = usize::from(area.width.saturating_sub(label.width() as u16 + 1));
        let input = lookup.input.as_str();
        let mut value = input;
        if input.width() > max {
            let mut width = 0;
            for (i, c) in input.char_indices().rev() {
                width += unicode_width::UnicodeWidthChar::width(c).unwrap_or_default();
                if width > max {
                    value = &input[i + c.len_utf8()..];
                    break;
                }
            }
        }
        let field = if input.is_empty() {
            Span::styled(
                "Number or pull request URL",
                Style::default().fg(t.text_muted),
            )
        } else {
            Span::styled(value, Style::default().fg(t.text))
        };
        let line = Line::from(vec![Span::styled(label, border), field]);
        frame.render_widget(
            Paragraph::new(line).style(Style::default().bg(t.selected_unfocused_bg)),
            area,
        );
        frame.set_cursor_position((area.x + (label.width() + value.width()) as u16, area.y));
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
        if page.location(i).is_some() && app.pr.lookup.is_none() {
            map.push(row, ClickTarget::OverlayItem(i));
        }
        let mut paragraph = Paragraph::new(line.clone());
        if i == page.cursor && app.pr.lookup.is_none() {
            frame.render_widget(
                Paragraph::new("▸").style(border),
                Rect::new(row.x - 1, row.y, 1, 1),
            );
            paragraph = paragraph.style(
                Style::default()
                    .bg(t.selected_unfocused_bg)
                    .add_modifier(Modifier::BOLD),
            );
        }
        frame.render_widget(paragraph, row);
    }
}
