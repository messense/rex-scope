use super::render::popup::{self, Popup};
use super::*;
use ratatui::Frame;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use unicode_width::UnicodeWidthStr;

const LIMIT: usize = 500;

struct Match {
    path: String,
    line: u32,
    context: String,
    term: String,
    tail: String,
}

struct Job {
    result: mpsc::Receiver<Result<Vec<Match>>>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(super) struct RepoSearch {
    query: TextInput,
    exact_case: bool,
    selected: usize,
    matches: Vec<Match>,
    job: Option<Job>,
    error: Option<String>,
}

fn make_match(path: String, line_no: u32, line: &str, pos: usize, needle_len: usize) -> Match {
    let before = line[..pos].trim_start();
    let context = before
        .char_indices()
        .rev()
        .nth(18)
        .map_or_else(|| before.into(), |(i, _)| format!("…{}", &before[i..]));
    Match {
        path,
        line: line_no,
        context,
        term: line[pos..pos + needle_len].chars().take(150).collect(),
        tail: line[pos + needle_len..].chars().take(150).collect(),
    }
}

fn search_git_grep(
    repo: &RepoContext,
    query: &str,
    exact_case: bool,
    cancelled: &AtomicBool,
) -> Option<Vec<Match>> {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    if repo.vcs != crate::model::VcsKind::Git {
        return None;
    }
    let mut cmd = Command::new("git");
    cmd.args(["grep", "-n", "-I", "--no-color", "-F", "--untracked", "-z"]);
    if !exact_case {
        cmd.arg("-i");
    }
    cmd.args(["--", query])
        .current_dir(&repo.root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let mut reader = BufReader::new(stdout);
    let needle = if exact_case {
        query.to_string()
    } else {
        query.to_ascii_lowercase()
    };
    let mut matches = Vec::new();
    let mut raw_line = Vec::new();
    let mut lower_buf = String::new();
    let mut stopped_early = false;

    loop {
        if cancelled.load(Ordering::Relaxed) || matches.len() >= LIMIT {
            stopped_early = true;
            break;
        }
        raw_line.clear();
        match reader.read_until(b'\n', &mut raw_line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        if raw_line.ends_with(b"\n") {
            raw_line.pop();
        }
        if raw_line.ends_with(b"\r") {
            raw_line.pop();
        }
        let Ok(record) = std::str::from_utf8(&raw_line) else {
            continue;
        };
        let Some((path, rest)) = record.split_once('\0') else {
            continue;
        };
        let Some((line_str, line_text)) = rest.split_once('\0') else {
            continue;
        };
        let Ok(line_no) = line_str.parse::<u32>() else {
            continue;
        };
        let pos = if exact_case {
            line_text.find(&needle)
        } else {
            lower_buf.clear();
            lower_buf.push_str(line_text);
            lower_buf.make_ascii_lowercase();
            lower_buf.find(&needle)
        };
        let Some(pos) = pos else {
            continue;
        };
        matches.push(make_match(
            path.to_owned(),
            line_no,
            line_text,
            pos,
            needle.len(),
        ));
    }

    if stopped_early {
        let _ = child.kill();
        let _ = child.wait();
        return Some(matches);
    }
    let status = child.wait().ok()?;
    // git grep returns 0 for matches found, 1 for no matches, >1 for error.
    match status.code() {
        Some(0 | 1) => Some(matches),
        _ => None,
    }
}

fn search(
    repo: RepoContext,
    query: String,
    exact_case: bool,
    cancelled: &AtomicBool,
) -> Result<Vec<Match>> {
    if let Some(matches) = search_git_grep(&repo, &query, exact_case, cancelled) {
        return Ok(matches);
    }

    let mut matches = Vec::new();
    let needle = if exact_case {
        query
    } else {
        query.to_ascii_lowercase()
    };
    let root = repo.root.canonicalize()?;
    let mut lower_buf = String::new();
    for path in vcs::list_worktree_files(&repo)? {
        if cancelled.load(Ordering::Relaxed) || matches.len() >= LIMIT {
            break;
        }
        if path.contains("..") {
            continue;
        }
        let file = root.join(&path);
        let Ok(meta) = file.symlink_metadata() else {
            continue;
        };
        let ft = meta.file_type();
        if ft.is_symlink() {
            if !file.canonicalize().is_ok_and(|p| p.starts_with(&root) && p.is_file()) {
                continue;
            }
        } else if !ft.is_file() || meta.len() > 8 * 1024 * 1024 {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(file) else {
            continue;
        };
        if content.contains('\0') {
            continue;
        }
        for (idx, line) in content.lines().enumerate() {
            let pos = if exact_case {
                line.find(&needle)
            } else {
                lower_buf.clear();
                lower_buf.push_str(line);
                lower_buf.make_ascii_lowercase();
                lower_buf.find(&needle)
            };
            let Some(pos) = pos else { continue };
            matches.push(make_match(
                path.clone(),
                idx as u32 + 1,
                line,
                pos,
                needle.len(),
            ));
            if matches.len() >= LIMIT {
                break;
            }
        }
    }
    Ok(matches)
}

impl RepoSearch {
    pub(super) fn paste(&mut self, line: &str, repo: RepoContext) {
        self.query.insert(line);
        self.restart(repo);
    }

    fn restart(&mut self, repo: RepoContext) {
        self.job = None;
        self.selected = 0;
        self.matches.clear();
        self.error = None;
        if self.query.is_empty() {
            return;
        }
        let (tx, result) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        self.job = Some(Job {
            result,
            cancelled: cancelled.clone(),
        });
        let query = self.query.to_string();
        let exact_case = self.exact_case;
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(140));
            if !cancelled.load(Ordering::Relaxed) {
                let _ = tx.send(search(repo, query, exact_case, &cancelled));
            }
        });
    }

    pub(super) fn draw(&self, frame: &mut Frame<'_>, area: Rect, app: &App) {
        let t = &app.theme;
        let inner = Popup::picker(area, 104).draw(
            frame,
            app,
            "Search worktree",
            "↑↓ select   Enter open   Esc close",
            2 + self.matches.len().max(1),
        );
        let accent = Style::default().fg(t.accent).add_modifier(Modifier::BOLD);
        let status = if let Some(e) = &self.error {
            e.clone()
        } else if self.job.is_some() {
            "Searching…".into()
        } else if self.query.is_empty() {
            "Type to search".into()
        } else if self.matches.len() == LIMIT {
            format!("{LIMIT}+ lines")
        } else {
            format!("{} lines", self.matches.len())
        };
        let case = if self.exact_case { "Aa" } else { "aa" };
        let query_row = Rect {
            height: inner.height.min(1),
            ..inner
        };
        popup::render_query_with_chip(
            frame,
            query_row,
            t,
            "Search",
            &self.query,
            "Search the worktree",
        );
        let rest = Rect {
            y: inner.y.saturating_add(1),
            height: inner.height.saturating_sub(1),
            ..inner
        };
        let mut items = vec![popup::section_header(&format!("Ctrl+R {case}  ·  {status}"), t)];
        for (i, m) in self
            .matches
            .iter()
            .enumerate()
            .skip(render::compute_scroll(
                self.selected,
                self.matches.len(),
                inner.height.saturating_sub(2) as usize,
            ))
            .take(inner.height.saturating_sub(2) as usize)
        {
            app.hit_map.borrow_mut().push(
                Rect::new(rest.x, rest.y + items.len() as u16, rest.width, 1),
                ClickTarget::OverlayItem(i),
            );
            let selected = i == self.selected;
            let style = render::list_selection_style(t, selected, true);
            let path = render::truncate_ellipsis(&m.path, inner.width as usize / 3);
            let term = if selected {
                style.add_modifier(Modifier::UNDERLINED)
            } else {
                accent
            };
            let location = format!(" {path}:{}  ", m.line);
            let budget = (inner.width as usize).saturating_sub(location.width());
            let mut spans = vec![Span::styled(
                location,
                if selected {
                    style
                } else {
                    Style::default().fg(t.changed_fg)
                },
            )];
            spans.extend(popup::snippet(&m.context, &m.term, &m.tail, budget, term));
            items.push(popup::item(Line::from(spans), t, selected));
        }
        frame.render_widget(ratatui::widgets::List::new(items), rest);
    }
}

impl App {
    pub(super) fn repo_search_running(&self) -> bool {
        self.repo_search.as_ref().is_some_and(|s| s.job.is_some())
    }

    pub(super) fn poll_repo_search(&mut self) -> bool {
        let Some(search) = &mut self.repo_search else {
            return false;
        };
        let Some(job) = &search.job else { return false };
        match job.result.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(_) => search.error = Some("Search interrupted".into()),
            Ok(Err(e)) => search.error = Some(e.to_string()),
            Ok(Ok(results)) => search.matches = results,
        }
        search.job = None;
        true
    }

    fn open_repo_match(&mut self, idx: usize) {
        let Some(hit) = self.repo_search.as_ref().and_then(|s| s.matches.get(idx)) else {
            return;
        };
        let (path, line) = (hit.path.clone(), hit.line);
        self.repo_search = None;
        self.push_jump_origin();
        self.open_repo_file(&path, Some(line));
    }

    pub(super) fn repo_search_key(&mut self, key: KeyEvent) {
        let Some(s) = &mut self.repo_search else {
            return;
        };
        let last = s.matches.len().saturating_sub(1);
        match key.code {
            KeyCode::Esc => self.repo_search = None,
            KeyCode::Enter => {
                let idx = s.selected;
                self.open_repo_match(idx);
            }
            KeyCode::Down => s.selected = (s.selected + 1).min(last),
            KeyCode::Up => s.selected = s.selected.saturating_sub(1),
            KeyCode::PageDown => s.selected = (s.selected + 10).min(last),
            KeyCode::PageUp => s.selected = s.selected.saturating_sub(10),
            KeyCode::Char('r' | 'R') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                s.exact_case = !s.exact_case;
                s.restart(self.repo.clone());
            }
            KeyCode::Char('c' | 'C') if key.modifiers.contains(KeyModifiers::ALT) => {
                s.exact_case = !s.exact_case;
                s.restart(self.repo.clone());
            }
            _ => {
                if s.query.edit(key) == Edit::Changed {
                    s.restart(self.repo.clone());
                }
            }
        }
    }

    pub(super) fn repo_search_mouse(
        &mut self,
        mouse: MouseEvent,
        modal: Option<Rect>,
        hit: Option<ClickTarget>,
    ) {
        let Some(modal) = modal else { return };
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                self.repo_search_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE))
            }
            MouseEventKind::ScrollDown => {
                self.repo_search_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if !rect_contains(modal, mouse.column, mouse.row) {
                    self.repo_search = None;
                } else if let Some(ClickTarget::OverlayItem(i)) = hit {
                    self.open_repo_match(i);
                }
            }
            _ => {}
        }
    }
}
