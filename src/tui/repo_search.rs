use super::*;
use ratatui::Frame;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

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
    query: String,
    exact_case: bool,
    selected: usize,
    matches: Vec<Match>,
    job: Option<Job>,
    error: Option<String>,
}

fn search(
    repo: RepoContext,
    query: String,
    exact_case: bool,
    cancelled: &AtomicBool,
) -> Result<Vec<Match>> {
    let mut matches = Vec::new();
    let needle = if exact_case {
        query
    } else {
        query.to_ascii_lowercase()
    };
    let root = repo.root.canonicalize()?;
    for path in vcs::list_worktree_files(&repo)? {
        if cancelled.load(Ordering::Relaxed) || matches.len() >= LIMIT {
            break;
        }
        let file = root.join(&path);
        let Ok(meta) = file.symlink_metadata() else {
            continue;
        };
        if !meta.is_file()
            || meta.len() > 8 * 1024 * 1024
            || !file.canonicalize().is_ok_and(|p| p.starts_with(&root))
        {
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
                line.to_ascii_lowercase().find(&needle)
            };
            let Some(pos) = pos else { continue };
            let before = line[..pos].trim_start();
            let context = before
                .char_indices()
                .rev()
                .nth(18)
                .map_or_else(|| before.into(), |(i, _)| format!("…{}", &before[i..]));
            matches.push(Match {
                path: path.clone(),
                line: idx as u32 + 1,
                context,
                term: line[pos..pos + needle.len()].chars().take(150).collect(),
                tail: line[pos + needle.len()..].chars().take(150).collect(),
            });
            if matches.len() >= LIMIT {
                break;
            }
        }
    }
    Ok(matches)
}

impl RepoSearch {
    pub(super) fn paste(&mut self, line: &str, repo: RepoContext) {
        self.query.push_str(line);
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
        let query = self.query.clone();
        let exact_case = self.exact_case;
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(140));
            if !cancelled.load(Ordering::Relaxed) {
                let _ = tx.send(search(repo, query, exact_case, &cancelled));
            }
        });
    }

    fn start(&self, modal: Rect) -> usize {
        render::compute_scroll(
            self.selected,
            self.matches.len(),
            modal.height.saturating_sub(4) as usize,
        )
    }

    pub(super) fn draw(&self, frame: &mut Frame<'_>, area: Rect, app: &App) {
        let t = &app.theme;
        let modal = render::centered_rect(area, 88, area.height.saturating_sub(3).min(24));
        app.hit_map.borrow_mut().overlay_modal_area = Some(modal);
        frame.render_widget(Clear, modal);
        let block = Block::default()
            .borders(Borders::ALL)
            .title(" Search worktree ")
            .title_bottom(" ↑↓ select · Enter open · Esc close ")
            .border_style(Style::default().fg(t.border_active))
            .style(render::modal_block_style(t));
        let inner = block.inner(modal);
        frame.render_widget(block, modal);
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
        let mut lines = vec![
            Line::from(vec![
                Span::styled(" › ", accent),
                Span::raw(self.query.as_str()),
                Span::styled("▏", accent),
            ]),
            Line::styled(
                format!(" [Alt+C {case}]  {status}"),
                Style::default().fg(t.text_dim),
            ),
        ];
        for (i, m) in self
            .matches
            .iter()
            .enumerate()
            .skip(self.start(modal))
            .take(inner.height.saturating_sub(2) as usize)
        {
            let selected = i == self.selected;
            let style = render::list_selection_style(t, selected, true);
            let path = render::truncate_ellipsis(&m.path, inner.width as usize / 3);
            let term = if selected {
                style.add_modifier(Modifier::UNDERLINED)
            } else {
                accent
            };
            lines.push(
                Line::from(vec![
                    Span::styled(
                        format!(" {path}:{}  ", m.line),
                        if selected {
                            style
                        } else {
                            Style::default().fg(t.changed_fg)
                        },
                    ),
                    Span::raw(&m.context),
                    Span::styled(&m.term, term),
                    Span::raw(&m.tail),
                ])
                .style(style),
            );
        }
        frame.render_widget(Paragraph::new(lines), inner);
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
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::ALT) => {
                s.exact_case = !s.exact_case;
                s.restart(self.repo.clone());
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                s.query.push(c);
                s.restart(self.repo.clone());
            }
            KeyCode::Backspace => {
                s.query.pop();
                s.restart(self.repo.clone());
            }
            _ => {}
        }
    }

    pub(super) fn repo_search_mouse(&mut self, mouse: MouseEvent, modal: Option<Rect>) {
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
                } else if mouse.row >= modal.y + 3
                    && mouse.row < modal.bottom() - 1
                    && let Some(s) = &self.repo_search
                {
                    self.open_repo_match(s.start(modal) + (mouse.row - modal.y - 3) as usize);
                }
            }
            _ => {}
        }
    }
}
