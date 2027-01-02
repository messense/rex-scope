use super::*;
use crate::lsp::{LspManager, server_spec_for_path};
use crate::nav::{self, NavCache, NavSide};
use std::sync::{Arc, Mutex, PoisonError};

/// Language servers can take seconds to start or answer, so requests run on a worker thread.
#[derive(Default)]
pub(super) struct CodeIntel {
    servers: Arc<Mutex<LspManager>>,
    nav_cache: Arc<Mutex<NavCache>>,
    job: Option<Job>,
}

struct Job {
    answer: mpsc::Receiver<Result<Answer>>,
    cancelled: Arc<AtomicBool>,
    /// The answer is dropped when the reviewer has moved on.
    asked_at: Option<history::Location>,
    place: String,
    waiting: String,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

enum Answer {
    Hover(HoverInfo),
    Definition {
        server: String,
        symbol: String,
        locations: Vec<LspLocation>,
    },
}

enum Question {
    Hover {
        column: u32,
        candidates: Vec<(String, u32)>,
    },
    Definition {
        candidates: Vec<(String, u32)>,
    },
}

impl CodeIntel {
    pub(super) fn waiting(&self) -> bool {
        self.job.is_some()
    }

    #[cfg(test)]
    pub(super) fn servers(&self) -> std::sync::MutexGuard<'_, LspManager> {
        self.servers.lock().unwrap()
    }
}

impl Question {
    #[allow(clippy::too_many_arguments)]
    fn ask(
        self,
        servers: &mut LspManager,
        nav_cache: &mut NavCache,
        repo: &RepoContext,
        state: &ReviewState,
        path: &str,
        content: &str,
        side: NavSide,
        line: u32,
        prefer_treesitter: bool,
        cancelled: &AtomicBool,
    ) -> Result<Answer> {
        let root = &repo.root;
        match self {
            Self::Hover { column, candidates } => {
                if !prefer_treesitter {
                    if let Ok(info) = servers.hover_and_references(root, path, content, line, column)
                        && (!info.signature_and_docs.is_empty() || !info.references.is_empty())
                    {
                        return Ok(Answer::Hover(info));
                    }
                    if cancelled.load(Ordering::Relaxed) {
                        anyhow::bail!("cancelled");
                    }
                }
                nav::lookup_hover(
                    repo,
                    state,
                    path,
                    content,
                    side,
                    line,
                    &candidates,
                    nav_cache,
                    cancelled,
                )
                .map(Answer::Hover)
            }
            Self::Definition { candidates } => {
                if !prefer_treesitter {
                    let mut server = String::new();
                    let mut here: Vec<LspLocation> = Vec::new();
                    let mut lsp_failed = false;
                    for (symbol, column) in candidates.iter().take(6) {
                        if cancelled.load(Ordering::Relaxed) {
                            anyhow::bail!("cancelled");
                        }
                        match servers.definition(root, path, content, line, *column) {
                            Ok(found) => {
                                server = found.server_name;
                                let mut elsewhere: Vec<LspLocation> = Vec::new();
                                for location in found.locations {
                                    let list = if location.file == path && location.line == line {
                                        &mut here
                                    } else {
                                        &mut elsewhere
                                    };
                                    if !list.contains(&location) {
                                        list.push(location);
                                    }
                                }
                                if !elsewhere.is_empty() {
                                    return Ok(Answer::Definition {
                                        server,
                                        symbol: symbol.clone(),
                                        locations: elsewhere,
                                    });
                                }
                            }
                            Err(_) => {
                                lsp_failed = true;
                                break;
                            }
                        }
                    }
                    if !lsp_failed && !here.is_empty() {
                        return Ok(Answer::Definition {
                            server,
                            symbol: String::new(),
                            locations: here,
                        });
                    }
                    if cancelled.load(Ordering::Relaxed) {
                        anyhow::bail!("cancelled");
                    }
                }
                let (symbol, found) = nav::lookup_definition(
                    repo,
                    state,
                    path,
                    content,
                    side,
                    line,
                    &candidates,
                    nav_cache,
                    cancelled,
                )?;
                Ok(Answer::Definition {
                    server: found.server_name,
                    symbol,
                    locations: found.locations,
                })
            }
        }
    }
}

pub(super) struct NavCursor {
    pub(super) line: u32,
    pub(super) column: u32,
    pub(super) side: NavSide,
    pub(super) candidates: Vec<(String, u32)>,
}

impl App {
    pub fn trigger_lsp_hover(&mut self) {
        let Some(file) = self.active_file() else {
            self.show_status("No active file for LSP hover.".into());
            return;
        };
        let Some(target) = self.lsp_hover_target(file) else {
            self.show_status("Move cursor onto a code line or symbol for LSP hover.".into());
            return;
        };
        self.ask_lsp(
            target.line,
            target.side,
            Question::Hover {
                column: target.column,
                candidates: target.candidates,
            },
        );
    }

    pub fn trigger_lsp_definition(&mut self) {
        let Some(file) = self.active_file() else {
            self.show_status("No active file for LSP go-to-definition.".into());
            return;
        };
        let Some(target) = self.lsp_definition_candidates(file) else {
            self.show_status("Move cursor onto a code line or symbol for go-to-definition.".into());
            return;
        };
        self.ask_lsp(
            target.line,
            target.side,
            Question::Definition {
                candidates: target.candidates,
            },
        );
    }

    fn ask_lsp(&mut self, line: u32, side: NavSide, question: Question) {
        let Some((path, old_path)) = self
            .active_file()
            .map(|f| (f.path.clone(), f.old_path.clone()))
        else {
            return;
        };
        let lookup_path = if side == NavSide::Old {
            old_path.unwrap_or_else(|| path.clone())
        } else {
            path.clone()
        };
        let content = if side == NavSide::Old {
            let (before, _) = vcs::review_revisions(&self.repo, &self.state);
            vcs::read_revision(&self.repo, &before, &lookup_path)
                .and_then(|bytes| String::from_utf8(bytes).map_err(Into::into))
                .or_else(|_| self.read_view_file(&path))
        } else {
            self.file_lines_cache
                .get(&path)
                .map(|lines| lines.join("\n"))
                .ok_or_else(|| anyhow::anyhow!("not cached"))
                .or_else(|_| self.read_view_file(&path))
        };
        let content = match content {
            Ok(content) => content,
            Err(e) => {
                self.show_error(format!("LSP: cannot read `{lookup_path}`: {e}"));
                return;
            }
        };

        let worktree_scope = !matches!(self.state.scope, DiffScope::PullRequest | DiffScope::Commit);
        let prefer_treesitter = side == NavSide::Old
            || !worktree_scope
            || server_spec_for_path(&lookup_path).is_none();
        let server = if prefer_treesitter {
            if side == NavSide::Old {
                "tree-sitter (old)"
            } else {
                "tree-sitter"
            }
        } else {
            server_spec_for_path(&lookup_path).map_or("language server", |spec| spec.name)
        };
        let waiting = format!("Waiting for {server} · Esc cancel");
        let (tx, answer) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        self.lsp.job = Some(Job {
            answer,
            cancelled: cancelled.clone(),
            asked_at: self.location(),
            place: format!("{lookup_path}:{line}"),
            waiting: waiting.clone(),
        });
        self.show_status(waiting);
        self.status_deadline = None;
        let servers = self.lsp.servers.clone();
        let nav_cache = self.lsp.nav_cache.clone();
        let repo = self.repo.clone();
        let state = self.state.clone();
        std::thread::spawn(move || {
            let mut servers = servers.lock().unwrap_or_else(PoisonError::into_inner);
            let mut nav_cache = nav_cache.lock().unwrap_or_else(PoisonError::into_inner);
            // An earlier request can hold the servers until it times out.
            if !cancelled.load(Ordering::Relaxed) {
                let _ = tx.send(question.ask(
                    &mut servers,
                    &mut nav_cache,
                    &repo,
                    &state,
                    &lookup_path,
                    &content,
                    side,
                    line,
                    prefer_treesitter,
                    &cancelled,
                ));
            }
        });
    }

    pub(super) fn cancel_lsp(&mut self) -> bool {
        let Some(job) = self.lsp.job.take() else {
            return false;
        };
        if self.status_message.as_ref() == Some(&job.waiting) {
            self.clear_status();
        }
        true
    }

    pub(super) fn poll_lsp(&mut self) -> bool {
        let Some(job) = &self.lsp.job else {
            return false;
        };
        let answer = match job.answer.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err(anyhow::anyhow!("language server request stopped"))
            }
            Ok(answer) => answer,
        };
        let moved_on = job.asked_at != self.location()
            || self.has_active_text_input()
            || self.has_blocking_modal()
            || self.rounds.is_some()
            || self.preview.is_some();
        let place = job.place.clone();
        self.cancel_lsp();
        if !moved_on {
            self.show_lsp_answer(&place, answer);
        }
        true
    }

    fn show_lsp_answer(&mut self, place: &str, answer: Result<Answer>) {
        match answer {
            Err(e) => self.show_error(format!("LSP: {e}")),
            Ok(Answer::Hover(info))
                if info.signature_and_docs.is_empty() && info.references.is_empty() =>
            {
                self.show_status(format!(
                    "LSP ({}): no hover info or references at {place}.",
                    info.server_name
                ));
            }
            Ok(Answer::Hover(info)) => {
                self.overlay = Overlay::LspHover {
                    info,
                    selected_ref: 0,
                    scroll: 0,
                };
            }
            Ok(Answer::Definition {
                server, locations, ..
            }) if locations.is_empty() => {
                self.show_status(format!("LSP ({server}): no definition found at {place}."));
            }
            Ok(Answer::Definition { locations, .. }) if locations.len() == 1 => {
                let location = &locations[0];
                self.push_jump_origin();
                self.open_repo_file(&location.file, Some(location.line));
                self.show_status(format!(
                    "Definition {}:{} (Ctrl+T to go back).",
                    location.file, location.line
                ));
            }
            Ok(Answer::Definition {
                server,
                symbol,
                locations,
            }) => {
                self.overlay = Overlay::LspDefinitions {
                    server_name: server,
                    symbol_hint: symbol,
                    locations,
                    selected: 0,
                };
            }
        }
    }
}
