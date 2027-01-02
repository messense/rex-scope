use super::input;
use super::render::popup::{self, Popup};
use super::{
    App, ClickTarget, DiffLayout, DiffRow, Overlay, SplitRow, TextInput, apply_delta, render,
};
use crate::forge::{
    Check, Forge, GitHub, Location, MergeMethod, PrReviewEvent, PullRequest, PullRequestTarget,
};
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

const CI_POLL_INTERVAL: Duration = Duration::from_secs(10);
const JOB_LOG_POLL_INTERVAL: Duration = Duration::from_secs(5);
pub(super) const PR_IDLE_PAUSE: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CiState {
    Pending { count: usize },
    Failed { count: usize },
    Passed { count: usize },
}

fn check_is_pending(check: &Check) -> bool {
    !matches!(
        check.status.trim().to_ascii_uppercase().as_str(),
        "SUCCESS"
            | "NEUTRAL"
            | "SKIPPED"
            | "FAILURE"
            | "ERROR"
            | "TIMED_OUT"
            | "CANCELLED"
            | "ACTION_REQUIRED"
            | "STARTUP_FAILURE"
    )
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
    action_bar: Option<PrActionBar>,
    action_job: Option<PendingAction>,
    job_log: Option<JobLogView>,
    response: Response,
    refreshing: Option<Receiver<Result<PullRequest>>>,
    next_poll: Option<Instant>,
    idle_paused: bool,
}

#[derive(Default)]
struct Lookup {
    input: TextInput,
    error: Option<String>,
}

enum PrActionBar {
    Approve {
        note: TextInput,
    },
    Review {
        request_changes: bool,
        body: TextInput,
        error: Option<String>,
    },
    Merge {
        method: MergeMethod,
    },
    RerunCheck {
        check_index: usize,
        check_name: String,
    },
}

struct PendingAction {
    rx: Receiver<Result<String>>,
    refresh_after: bool,
}

struct JobLogView {
    check_index: usize,
    check_name: String,
    details_url: Option<String>,
    pending: bool,
    lines: Vec<String>,
    scroll: usize,
    follow_tail: bool,
    loading: Option<Receiver<Result<String>>>,
    error: Option<String>,
    next_poll: Option<Instant>,
}

impl JobLogView {
    fn max_scroll(&self, viewport_height: usize) -> usize {
        self.lines.len().saturating_sub(viewport_height.max(1))
    }

    fn scroll_by(&mut self, delta: isize, viewport_height: usize) {
        let max = self.max_scroll(viewport_height);
        if delta < 0 {
            self.scroll = self.scroll.saturating_sub(delta.unsigned_abs());
            self.follow_tail = false;
        } else {
            self.scroll = self.scroll.saturating_add(delta as usize).min(max);
            self.follow_tail = self.scroll >= max;
        }
    }

    fn jump_top(&mut self) {
        self.scroll = 0;
        self.follow_tail = false;
    }

    fn jump_bottom(&mut self, viewport_height: usize) {
        self.scroll = self.max_scroll(viewport_height);
        self.follow_tail = true;
    }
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
    check_rows: Vec<(usize, usize)>,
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
        self.check_rows.clear();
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
        for (check_idx, check) in pr.checks.iter().enumerate() {
            let start = lines.len();
            let color = match check.status.as_str() {
                "SUCCESS" => theme.added_fg,
                "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" => theme.deleted_fg,
                "NEUTRAL" | "SKIPPED" => theme.text_muted,
                _ => theme.changed_fg,
            };
            let display_name = match check.workflow_name.as_deref() {
                Some(wf) if !wf.is_empty() && wf != check.name => format!("{wf} / {}", check.name),
                _ => check.name.clone(),
            };
            lines.extend(wrapped(
                &format!("  {}  {display_name}", check.status),
                Style::default().fg(color),
            ));
            for row in start..lines.len() {
                self.check_rows.push((row, check_idx));
            }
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

    fn check_index_at(&self, row: usize) -> Option<usize> {
        self.check_rows
            .iter()
            .find(|(r, _)| *r == row)
            .map(|(_, idx)| *idx)
    }

    fn check_at(&self, row: usize) -> Option<&Check> {
        let idx = self.check_index_at(row)?;
        self.data.as_ref().ok()?.checks.get(idx)
    }
}

impl Panel {
    pub(super) fn receiving(target: PullRequestTarget, rx: Receiver<Result<PullRequest>>) -> Self {
        Self {
            target,
            lookup: None,
            action_bar: None,
            action_job: None,
            job_log: None,
            response: Response::Loading(rx),
            refreshing: None,
            next_poll: None,
            idle_paused: false,
        }
    }

    pub(super) fn paste(&mut self, text: &str) {
        let clean = input::clean_paste(text, false);
        if let Some(lookup) = &mut self.lookup {
            lookup.error = None;
            lookup.input.insert(&clean);
        } else if let Some(bar) = &mut self.action_bar {
            match bar {
                PrActionBar::Approve { note } => note.insert(&clean),
                PrActionBar::Review { body, error, .. } => {
                    *error = None;
                    body.insert(&clean);
                }
                PrActionBar::Merge { .. } | PrActionBar::RerunCheck { .. } => {}
            }
        }
    }

    pub(super) fn has_lookup(&self) -> bool {
        self.lookup.is_some()
            || matches!(
                self.action_bar,
                Some(PrActionBar::Approve { .. } | PrActionBar::Review { .. })
            )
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
        if let Some(log) = &mut self.job_log {
            log.scroll_by(delta, 10);
            return;
        }
        if let Response::Ready(page) = &mut self.response {
            page.cursor = apply_delta(page.cursor, delta, page.lines.len());
            page.notice = None;
        }
    }

    pub(super) fn loading(&self) -> bool {
        matches!(self.response, Response::Loading(_))
            || self.action_job.is_some()
            || self.job_log.as_ref().is_some_and(|l| l.loading.is_some())
    }

    pub(super) fn is_refreshing(&self) -> bool {
        self.refreshing.is_some()
            || self.action_job.is_some()
            || self.job_log.as_ref().is_some_and(|l| l.loading.is_some())
    }

    pub(super) fn poll_deadline(&self) -> Option<Instant> {
        if self.idle_paused {
            return None;
        }
        let pr_poll = if self.refreshing.is_some() || matches!(self.response, Response::Loading(_))
        {
            None
        } else {
            self.next_poll
        };
        let log_poll = self.job_log.as_ref().and_then(|l| {
            if l.loading.is_some() {
                None
            } else {
                l.next_poll
            }
        });
        [pr_poll, log_poll].into_iter().flatten().min()
    }

    pub(super) fn resume_from_idle(&mut self, now: Instant) {
        if !self.idle_paused {
            return;
        }
        self.idle_paused = false;
        if matches!(self.ci_state(), Some(CiState::Pending { .. })) && self.refreshing.is_none() {
            self.next_poll = Some(now);
        }
        if let Some(log) = &mut self.job_log
            && log.pending
            && log.loading.is_none()
        {
            log.next_poll = Some(now);
        }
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
        self.idle_paused = false;
        if let Some(log) = &mut self.job_log {
            log.loading = None;
            log.next_poll = None;
        }
    }

    fn schedule_ci_poll(&mut self, now: Instant) {
        if matches!(self.ci_state(), Some(CiState::Pending { .. })) {
            let interval = crate::forge::recommended_poll_interval(
                CI_POLL_INTERVAL,
                &crate::forge::current_rate_limit(),
                super::unix_now(),
            );
            self.next_poll = Some(now + interval);
        } else {
            self.next_poll = None;
        }
    }

    #[cfg(test)]
    pub(super) fn is_idle_paused_for_test(&self) -> bool {
        self.idle_paused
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

    #[cfg(test)]
    pub(super) fn first_check_row_for_test(&self) -> Option<usize> {
        match &self.response {
            Response::Ready(page) => page.check_rows.first().map(|(row, _)| *row),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) fn set_job_log_rx_for_test(&mut self, rx: Receiver<Result<String>>) {
        if let Some(log) = &mut self.job_log {
            log.loading = Some(rx);
        }
    }

    #[cfg(test)]
    pub(super) fn job_log_open_for_test(&self) -> bool {
        self.job_log.is_some()
    }

    #[cfg(test)]
    pub(super) fn has_action_bar_for_test(&self) -> bool {
        self.action_bar.is_some()
    }
}

impl App {
    pub(super) fn open_pr(&mut self) {
        self.overlay = Overlay::PullRequest;
        self.pr.lookup = None;
        self.pr.action_bar = None;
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

    fn start_job_log_fetch(&mut self, check_index: usize, reset_view: bool) {
        let Response::Ready(page) = &mut self.pr.response else {
            return;
        };
        let Ok(pr) = &page.data else {
            return;
        };
        let Some(check) = pr.checks.get(check_index).cloned() else {
            return;
        };
        if check.job_id.is_none() && check.run_id.is_none() {
            if let Some(url) = &check.details_url {
                if let Err(e) = crate::editor::open_url(url) {
                    page.notice = Some(format!("Cannot open check: {e}"));
                }
            } else {
                page.notice = Some("Check has no Actions log or URL".into());
            }
            return;
        }
        let pending = check_is_pending(&check);
        let pr_clone = pr.clone();
        let root = self.repo.root.clone();
        let (tx, rx) = mpsc::channel();
        let check_for_thread = check.clone();
        std::thread::spawn(move || {
            let _ = tx.send(GitHub::default().fetch_job_log(&root, &pr_clone, &check_for_thread));
        });
        if reset_view || self.pr.job_log.is_none() {
            self.pr.job_log = Some(JobLogView {
                check_index,
                check_name: check.name,
                details_url: check.details_url,
                pending,
                lines: Vec::new(),
                scroll: 0,
                follow_tail: true,
                loading: Some(rx),
                error: None,
                next_poll: None,
            });
        } else if let Some(log) = &mut self.pr.job_log {
            log.pending = pending;
            log.loading = Some(rx);
            log.error = None;
            log.next_poll = None;
        }
    }

    fn start_pr_action(
        &mut self,
        notice: String,
        refresh_after: bool,
        task: impl FnOnce(std::path::PathBuf, PullRequest) -> Result<String> + Send + 'static,
    ) {
        let Response::Ready(page) = &mut self.pr.response else {
            return;
        };
        let Ok(pr) = &page.data else {
            return;
        };
        let pr_clone = pr.clone();
        let root = self.repo.root.clone();
        page.notice = Some(notice);
        let (tx, rx) = mpsc::channel();
        self.pr.action_job = Some(PendingAction { rx, refresh_after });
        std::thread::spawn(move || {
            let _ = tx.send(task(root, pr_clone));
        });
    }

    fn sync_pr_host_threads(&mut self, pr: &PullRequest) {
        if pr
            .warnings
            .iter()
            .any(|w| w.starts_with("Inline comments unavailable"))
        {
            return;
        }
        let summary = crate::store::sync_host_threads(&mut self.state, pr.number, &pr.discussion);
        if (summary.host_resolved_updated > 0 || summary.tombstoned > 0)
            && let Some(store) = &self.store
        {
            let _ = store.save(&self.state);
        }
    }

    pub(super) fn resize_pr(&mut self, width: u16) {
        let mut pr = std::mem::take(&mut self.pr);
        pr.resize(width, self);
        self.pr = pr;
    }

    pub(super) fn poll_pr(&mut self) -> bool {
        self.poll_pr_at(Instant::now())
    }

    pub(super) fn poll_pr_at(&mut self, now: Instant) -> bool {
        let mut changed = false;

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
            if let Ok(pr) = &data {
                self.sync_pr_host_threads(pr);
            }
            self.pr.response = Response::Ready(Box::new(Page {
                data,
                cursor: 0,
                lines: Vec::new(),
                links: Vec::new(),
                urls: Vec::new(),
                check_rows: Vec::new(),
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

        let is_idle = now.saturating_duration_since(self.last_activity) >= PR_IDLE_PAUSE;
        if is_idle {
            if !self.pr.idle_paused {
                self.pr.idle_paused = true;
                changed = true;
            }
        } else if self.pr.idle_paused {
            self.pr.resume_from_idle(now);
            changed = true;
        }

        if let Some(job) = &self.pr.action_job {
            match job.rx.try_recv() {
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.pr.action_job = None;
                    if let Response::Ready(page) = &mut self.pr.response {
                        page.notice = Some("GitHub action stopped unexpectedly".into());
                    }
                    changed = true;
                }
                Ok(result) => {
                    let refresh_after = job.refresh_after;
                    self.pr.action_job = None;
                    match result {
                        Ok(msg) => {
                            if let Response::Ready(page) = &mut self.pr.response {
                                page.notice = Some(msg);
                            }
                            if refresh_after {
                                self.start_silent_pr_refresh();
                            }
                        }
                        Err(e) => {
                            if let Response::Ready(page) = &mut self.pr.response {
                                page.notice = Some(format!("Action failed: {e}"));
                            }
                        }
                    }
                    changed = true;
                }
            }
        }

        if let Some(log) = &mut self.pr.job_log {
            if let Some(rx) = &log.loading {
                match rx.try_recv() {
                    Err(TryRecvError::Empty) => {}
                    Err(TryRecvError::Disconnected) => {
                        log.loading = None;
                        log.error = Some("Job log fetch stopped".into());
                        changed = true;
                    }
                    Ok(Ok(text)) => {
                        log.loading = None;
                        log.error = None;
                        let viewport = self.hit_map.borrow().popup_height.max(1);
                        log.lines = if text.is_empty() {
                            vec!["(no log output yet)".into()]
                        } else {
                            text.lines().map(str::to_owned).collect()
                        };
                        let max = log.max_scroll(viewport);
                        if log.follow_tail {
                            log.scroll = max;
                        } else {
                            log.scroll = log.scroll.min(max);
                        }
                        log.next_poll = if log.pending {
                            let interval = crate::forge::recommended_poll_interval(
                                JOB_LOG_POLL_INTERVAL,
                                &crate::forge::current_rate_limit(),
                                super::unix_now(),
                            );
                            Some(now + interval)
                        } else {
                            None
                        };
                        changed = true;
                    }
                    Ok(Err(e)) => {
                        log.loading = None;
                        log.error = Some(format!("{e}"));
                        log.next_poll = if log.pending {
                            let interval = crate::forge::recommended_poll_interval(
                                JOB_LOG_POLL_INTERVAL,
                                &crate::forge::current_rate_limit(),
                                super::unix_now(),
                            );
                            Some(now + interval)
                        } else {
                            None
                        };
                        changed = true;
                    }
                }
            } else if !is_idle && log.next_poll.is_some_and(|deadline| now >= deadline) {
                log.next_poll = None;
                let check_idx = log.check_index;
                if log.pending {
                    self.start_job_log_fetch(check_idx, false);
                }
            }
        }

        if let Some(rx) = &self.pr.refreshing {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => return changed,
                Err(TryRecvError::Disconnected) => {
                    self.pr.refreshing = None;
                    self.pr.schedule_ci_poll(now);
                    return changed;
                }
                Ok(Ok(pr)) => {
                    self.pr.refreshing = None;
                    self.sync_pr_host_threads(&pr);
                    if let Some(log) = &mut self.pr.job_log
                        && let Some(check) = pr.checks.get(log.check_index)
                    {
                        log.pending = check_is_pending(check);
                        if !log.pending {
                            log.next_poll = None;
                        }
                    }
                    let mut saved_cursor = None;
                    if let Response::Ready(page) = &mut self.pr.response
                        && page.data.as_ref().ok() != Some(&pr)
                    {
                        saved_cursor = Some(page.cursor);
                        page.data = Ok(pr);
                    }
                    if let Some(cursor) = saved_cursor {
                        self.resize_pr(self.last_width);
                        if let Response::Ready(page) = &mut self.pr.response {
                            page.cursor = cursor.min(page.lines.len().saturating_sub(1));
                        }
                        changed = true;
                    }
                    self.pr.schedule_ci_poll(now);
                    return changed;
                }
                Ok(Err(_)) => {
                    self.pr.refreshing = None;
                    self.pr.schedule_ci_poll(now);
                    return changed;
                }
            }
        }

        if !is_idle
            && self
                .pr
                .next_poll
                .is_some_and(|deadline| now >= deadline)
        {
            self.pr.next_poll = None;
            if matches!(self.pr.ci_state(), Some(CiState::Pending { .. }))
                && self.pr.lookup.is_none()
                && self.pr.action_bar.is_none()
            {
                self.start_silent_pr_refresh();
            }
        }

        changed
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

        if self.pr.action_bar.is_some() {
            self.pr_action_bar_key(key);
            return;
        }

        if self.pr.job_log.is_some() {
            self.pr_job_log_key(key);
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
                    KeyCode::Char('A') => {
                        if page.data.is_ok() {
                            self.pr.action_bar = Some(PrActionBar::Approve {
                                note: TextInput::default(),
                            });
                        }
                    }
                    KeyCode::Char('C') => {
                        if page.data.is_ok() {
                            self.pr.action_bar = Some(PrActionBar::Review {
                                request_changes: false,
                                body: TextInput::default(),
                                error: None,
                            });
                        }
                    }
                    KeyCode::Char('M') => {
                        if page.data.is_ok() {
                            self.pr.action_bar = Some(PrActionBar::Merge {
                                method: MergeMethod::Squash,
                            });
                        }
                    }
                    KeyCode::Char('R') => {
                        let row = page.cursor;
                        if let Some(check_index) = page.check_index_at(row)
                            && let Some(check) = page.check_at(row)
                        {
                            if check.run_id.is_some()
                                || check
                                    .details_url
                                    .as_deref()
                                    .is_some_and(|u| crate::forge::parse_actions_ids(u).0.is_some())
                            {
                                let check_name = check.name.clone();
                                self.pr.action_bar = Some(PrActionBar::RerunCheck {
                                    check_index,
                                    check_name,
                                });
                            } else {
                                page.notice = Some("Check cannot be rerun via GitHub Actions".into());
                            }
                        } else {
                            page.notice = Some("Select a check row to rerun".into());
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

    fn pr_action_bar_key(&mut self, key: KeyEvent) {
        let Some(mut bar) = self.pr.action_bar.take() else {
            return;
        };
        match &mut bar {
            PrActionBar::Approve { note } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    let body = note.trim().to_owned();
                    self.start_pr_action("Submitting approval…".into(), true, move |root, pr| {
                        GitHub::default().submit_review(&root, &pr, PrReviewEvent::Approve, &body)?;
                        Ok(format!("Approved PR #{}", pr.number))
                    });
                }
                _ => {
                    note.edit(key);
                    self.pr.action_bar = Some(bar);
                }
            },
            PrActionBar::Review {
                request_changes,
                body,
                error,
            } => {
                *error = None;
                match key.code {
                    KeyCode::Esc => {}
                    KeyCode::Tab => {
                        *request_changes = !*request_changes;
                        self.pr.action_bar = Some(bar);
                    }
                    KeyCode::Enter => {
                        let text = body.trim().to_owned();
                        if text.is_empty() {
                            *error = Some("Enter a review comment".into());
                            self.pr.action_bar = Some(bar);
                            return;
                        }
                        let event = if *request_changes {
                            PrReviewEvent::RequestChanges
                        } else {
                            PrReviewEvent::Comment
                        };
                        let verb = if *request_changes {
                            "Requested changes on"
                        } else {
                            "Commented on"
                        };
                        self.start_pr_action("Submitting review…".into(), true, move |root, pr| {
                            GitHub::default().submit_review(&root, &pr, event, &text)?;
                            Ok(format!("{verb} PR #{}", pr.number))
                        });
                    }
                    _ => {
                        body.edit(key);
                        self.pr.action_bar = Some(bar);
                    }
                }
            }
            PrActionBar::Merge { method } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
                    *method = method.next();
                    self.pr.action_bar = Some(bar);
                }
                KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
                    *method = method.next().next();
                    self.pr.action_bar = Some(bar);
                }
                KeyCode::Enter => {
                    let chosen = *method;
                    self.start_pr_action(
                        format!("Merging PR ({})…", chosen.label()),
                        true,
                        move |root, pr| {
                            GitHub::default().merge_pr(&root, &pr, chosen)?;
                            Ok(format!("Merged PR #{} ({})", pr.number, chosen.label()))
                        },
                    );
                }
                _ => {
                    self.pr.action_bar = Some(bar);
                }
            },
            PrActionBar::RerunCheck {
                check_index,
                check_name,
            } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    let idx = *check_index;
                    let name = check_name.clone();
                    self.start_pr_action(
                        format!("Re-running {name}…"),
                        true,
                        move |root, pr| {
                            let check = pr
                                .checks
                                .get(idx)
                                .ok_or_else(|| anyhow::anyhow!("Check no longer present"))?;
                            GitHub::default().rerun_check(&root, &pr, check)
                        },
                    );
                }
                _ => {
                    self.pr.action_bar = Some(bar);
                }
            },
        }
    }

    fn pr_job_log_key(&mut self, key: KeyEvent) {
        let viewport = self.hit_map.borrow().popup_height.saturating_sub(1).max(1);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.pr.job_log = None;
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if let Some(log) = &mut self.pr.job_log {
                    log.scroll_by(1, viewport);
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let Some(log) = &mut self.pr.job_log {
                    log.scroll_by(-1, viewport);
                }
            }
            KeyCode::PageDown | KeyCode::Char(' ') => {
                if let Some(log) = &mut self.pr.job_log {
                    log.scroll_by(viewport as isize, viewport);
                }
            }
            KeyCode::PageUp => {
                if let Some(log) = &mut self.pr.job_log {
                    log.scroll_by(-(viewport as isize), viewport);
                }
            }
            KeyCode::Char('g') | KeyCode::Home => {
                if let Some(log) = &mut self.pr.job_log {
                    log.jump_top();
                }
            }
            KeyCode::Char('G') | KeyCode::End => {
                if let Some(log) = &mut self.pr.job_log {
                    log.jump_bottom(viewport);
                }
            }
            KeyCode::Char('r') => {
                if let Some(check_idx) = self.pr.job_log.as_ref().map(|l| l.check_index) {
                    self.start_job_log_fetch(check_idx, false);
                }
            }
            KeyCode::Char('o') => {
                let url = self
                    .pr
                    .job_log
                    .as_ref()
                    .and_then(|l| l.details_url.clone())
                    .or_else(|| match &self.pr.response {
                        Response::Ready(page) => page.data.as_ref().ok().map(|pr| pr.url.clone()),
                        _ => None,
                    });
                if let Some(url) = url
                    && let Err(e) = crate::editor::open_url(&url)
                    && let Some(log) = &mut self.pr.job_log
                {
                    log.error = Some(format!("Cannot open URL: {e}"));
                }
            }
            _ => {}
        }
    }

    pub(super) fn pr_jump(&mut self, row: usize) {
        if self.pr.job_log.is_some() || self.pr.action_bar.is_some() {
            return;
        }
        let check_idx = match &self.pr.response {
            Response::Ready(page) => page.check_index_at(row),
            _ => None,
        };
        if let Some(idx) = check_idx {
            self.start_job_log_fetch(idx, true);
            return;
        }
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

fn draw_job_log(frame: &mut Frame<'_>, area: Rect, app: &App, log: &JobLogView) {
    let popup = Popup::picker(area, 112);
    let t = &app.theme;
    let state = if app.pr.idle_paused {
        " · PR sync paused (idle)"
    } else if log.loading.is_some() {
        " · loading…"
    } else if log.pending {
        " · live"
    } else {
        ""
    };
    let title = format!("Pull request · Job log: {}{state}", log.check_name);
    let width = popup.capacity().width;
    let hint = if let Some(err) = &log.error {
        err.clone()
    } else if width <= 50 {
        "j/k · g/G · r · o · Esc".into()
    } else {
        "j/k scroll · g/G top/tail · r reload · o browser · Esc back".into()
    };
    let rows = log.lines.len().max(1);
    let inner = popup.draw(frame, app, &title, &hint, rows);
    if log.lines.is_empty() && log.loading.is_some() {
        frame.render_widget(
            Paragraph::new("Loading CI job log…").style(Style::default().fg(t.text_muted)),
            inner,
        );
        return;
    }
    if let Some(err) = &log.error
        && log.lines.is_empty()
    {
        frame.render_widget(
            Paragraph::new(err.as_str()).style(Style::default().fg(t.deleted_fg)),
            inner,
        );
        return;
    }
    let height = inner.height as usize;
    let max = log.max_scroll(height);
    let start = if log.follow_tail {
        max
    } else {
        log.scroll.min(max)
    };
    let text_style = Style::default().fg(t.text);
    for (offset, line) in log.lines.iter().skip(start).take(height).enumerate() {
        let row = Rect::new(inner.x, inner.y + offset as u16, inner.width, 1);
        frame.render_widget(
            Paragraph::new(render::truncate_ellipsis(line, inner.width as usize)).style(text_style),
            row,
        );
    }
}

pub(super) fn draw(frame: &mut Frame<'_>, area: Rect, app: &App) {
    if let Some(log) = &app.pr.job_log {
        draw_job_log(frame, area, app, log);
        return;
    }

    let popup = Popup::picker(area, 112);
    let t = &app.theme;
    let mut title = " Pull request ".to_string();
    let mut hint = " / find PR · r refresh · Esc close ".to_string();
    if let Response::Ready(page) = &app.pr.response {
        if let Ok(pr) = &page.data {
            title = format!(" Pull request  {}/{} ", page.cursor + 1, page.lines.len());
            let width = popup.capacity().width;
            let has_links = !page.links.is_empty();
            let on_check = page.check_at(page.cursor);
            let enter_label = if let Some(check) = on_check {
                if check.job_id.is_some() || check.run_id.is_some() {
                    Some(("Enter log", "Enter log"))
                } else if check.details_url.is_some() {
                    Some(("Enter open", "Enter open"))
                } else {
                    None
                }
            } else if pr.allow_local_jumps && page.location(page.cursor).is_some() {
                Some(("Enter", "Enter jump"))
            } else if page.location(page.cursor).is_none() && page.url_at(page.cursor).is_some() {
                Some(("Enter", "Enter open"))
            } else {
                None
            };
            let mut parts: Vec<&str> = Vec::with_capacity(9);
            if width <= 50 {
                parts.push("/ PR");
                if has_links {
                    parts.push("n/N");
                }
                if let Some((short, _)) = enter_label {
                    parts.push(short);
                }
                if on_check.is_some() {
                    parts.push("R");
                }
                parts.push("A/C/M");
                parts.push("Esc");
            } else if width <= 72 {
                parts.push("/ find PR");
                if has_links {
                    parts.push("n/N");
                }
                if let Some((_, full)) = enter_label {
                    parts.push(full);
                }
                if on_check.is_some() {
                    parts.push("R rerun");
                }
                parts.push("A/C/M");
                parts.push("o");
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
                if on_check.is_some() {
                    parts.push("R rerun");
                } else if width >= 92 {
                    parts.push("A approve");
                    parts.push("C review");
                    parts.push("M merge");
                } else {
                    parts.push("A/C/M");
                }
                parts.push("o browser");
                parts.push("r refresh");
                parts.push("Esc");
            }
            hint = parts.join(" · ");
        }
        if let Some(note) = &page.notice {
            hint = note.clone();
        } else if app.pr.idle_paused {
            hint = format!("PR sync paused (idle) · {hint}");
        } else if crate::forge::is_rate_limited(&crate::forge::current_rate_limit()) {
            hint = format!("rate limit low · {hint}");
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
    } else if let Some(bar) = &app.pr.action_bar {
        hint = match bar {
            PrActionBar::Approve { .. } => " Enter approve · Esc cancel ".into(),
            PrActionBar::Review {
                error: Some(err), ..
            } => err.clone(),
            PrActionBar::Review {
                request_changes: true,
                ..
            } => " Tab Comment · Enter request changes · Esc cancel ".into(),
            PrActionBar::Review {
                request_changes: false,
                ..
            } => " Tab Request changes · Enter comment · Esc cancel ".into(),
            PrActionBar::Merge { .. } => " Tab method · Enter confirm merge · Esc cancel ".into(),
            PrActionBar::RerunCheck { .. } => " Enter confirm rerun · Esc cancel ".into(),
        };
    }
    let border = Style::default().fg(t.accent);
    let has_top_bar = app.pr.lookup.is_some() || app.pr.action_bar.is_some();
    let rows = match &app.pr.response {
        Response::Ready(page) => page.lines.len().max(1),
        _ => 1,
    };
    let mut inner = popup.draw(
        frame,
        app,
        title.trim(),
        hint.trim(),
        rows + usize::from(has_top_bar),
    );
    let mut map = app.hit_map.borrow_mut();
    if let Some(lookup) = &app.pr.lookup
        && inner.height > 0
    {
        let area = Rect { height: 1, ..inner };
        popup::render_query_with_chip(
            frame,
            area,
            t,
            "PR",
            &lookup.input,
            "Number or pull request URL",
        );
        inner.y += 1;
        inner.height -= 1;
    } else if let Some(bar) = &app.pr.action_bar
        && inner.height > 0
    {
        let area = Rect { height: 1, ..inner };
        let row_style = if t.uses_no_color() {
            Style::default().add_modifier(Modifier::UNDERLINED)
        } else {
            Style::default().bg(t.selected_unfocused_bg)
        };
        match bar {
            PrActionBar::Approve { note } => {
                popup::render_query_with_chip(
                    frame,
                    area,
                    t,
                    "Approve",
                    note,
                    "Optional note (Enter to approve)",
                );
            }
            PrActionBar::Review {
                request_changes,
                body,
                ..
            } => {
                let chip = if *request_changes {
                    "Request changes"
                } else {
                    "Comment"
                };
                popup::render_query_with_chip(frame, area, t, chip, body, "Write review comment");
            }
            PrActionBar::Merge { method } => {
                let line = Line::from(vec![
                    Span::styled(
                        "Merge PR  ",
                        Style::default()
                            .fg(t.changed_fg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("[{}]", method.label()),
                        Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "  Confirm merge?  Enter merge · Tab switch · Esc cancel",
                        Style::default().fg(t.text),
                    ),
                ]);
                frame.render_widget(Paragraph::new(line).style(row_style), area);
            }
            PrActionBar::RerunCheck { check_name, .. } => {
                let line = Line::from(vec![
                    Span::styled(
                        "Rerun check  ",
                        Style::default()
                            .fg(t.changed_fg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        render::truncate_ellipsis(
                            check_name,
                            usize::from(area.width).saturating_sub(36),
                        ),
                        Style::default().fg(t.text).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "  Enter confirm · Esc cancel",
                        Style::default().fg(t.text_muted),
                    ),
                ]);
                frame.render_widget(Paragraph::new(line).style(row_style), area);
            }
        }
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
        if (page.location(i).is_some()
            || page.url_at(i).is_some()
            || page.check_index_at(i).is_some())
            && !has_top_bar
        {
            map.push(row, ClickTarget::OverlayItem(i));
        }
        let mut paragraph = Paragraph::new(line.clone());
        if i == page.cursor && !has_top_bar {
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
