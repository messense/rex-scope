use super::render::popup::{self, Popup};
use super::*;
use ratatui::Frame;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::{List, ListItem};
use std::path::PathBuf;

struct Destination {
    root: PathBuf,
    label: String,
}

fn destinations(repo: &RepoContext) -> Result<Vec<Destination>> {
    let mut choices = Vec::new();
    let parent = vcs::run_cmd_raw(
        "git",
        &["rev-parse", "--show-superproject-working-tree"],
        &repo.root,
    )?;
    if !parent.is_empty() {
        let parent = String::from_utf8(parent)?;
        choices.push(Destination {
            root: PathBuf::from(parent.trim_end_matches(['\r', '\n'])),
            label: "↑ Parent".into(),
        });
    }

    let worktrees = vcs::run_cmd_raw(
        "git",
        &["worktree", "list", "--porcelain", "-z"],
        &repo.root,
    )?;
    let mut records = worktrees.split(|&b| b == 0);
    while let Some(field) = records.next() {
        let Some(path) = field.strip_prefix(b"worktree ") else {
            continue;
        };
        let Ok(root) = std::str::from_utf8(path) else {
            continue;
        };
        let mut branch = "detached".to_string();
        let mut available = true;
        for field in records.by_ref().take_while(|f| !f.is_empty()) {
            if let Some(name) = field.strip_prefix(b"branch refs/heads/") {
                branch = String::from_utf8_lossy(name).into_owned();
            } else if field == b"bare" || field.starts_with(b"prunable") {
                available = false;
            }
        }
        let Ok(root) = Path::new(root).canonicalize() else {
            continue;
        };
        if available && root != repo.root && root.join(".git").exists() {
            choices.push(Destination {
                root,
                label: format!("Worktree · {branch}"),
            });
        }
    }

    if repo.root.join(".gitmodules").is_file()
        && let Ok(raw) = vcs::run_cmd_raw(
            "git",
            &[
                "config",
                "--file",
                ".gitmodules",
                "--get-regexp",
                r"^submodule\..*\.path$",
            ],
            &repo.root,
        )
    {
        let out = String::from_utf8_lossy(&raw);
        for line in out.lines() {
            let Some((_, path)) = line.split_once(' ') else {
                continue;
            };
            let path = path.trim();
            let Ok(root) = repo.root.join(path).canonicalize() else {
                continue;
            };
            if root.starts_with(&repo.root)
                && root.join(".git").exists()
                && !choices.iter().any(|c| c.root == root)
            {
                choices.push(Destination {
                    root,
                    label: format!("Submodule · {path}"),
                });
            }
        }
    }
    Ok(choices)
}

pub(super) struct Picker {
    choices: Vec<Destination>,
    query: TextInput,
    selected: usize,
}

impl Picker {
    pub(super) fn paste(&mut self, line: &str) {
        self.query.insert(line);
        self.selected = 0;
    }

    fn matches(&self) -> Vec<&Destination> {
        let query = self.query.to_lowercase();
        self.choices
            .iter()
            .filter(|d| {
                d.label.to_lowercase().contains(&query)
                    || d.root.to_string_lossy().to_lowercase().contains(&query)
            })
            .collect()
    }

    pub(super) fn draw(&self, frame: &mut Frame<'_>, area: Rect, app: &App) {
        let t = &app.theme;
        let choices = self.matches();
        let inner = Popup::picker(area, 96).draw(
            frame,
            app,
            "Worktrees & submodules",
            "↑↓ select   Enter open   Esc close",
            2 + choices.len().max(1),
        );
        let current = app.repo.root.to_string_lossy();
        let query_row = Rect {
            height: inner.height.min(1),
            ..inner
        };
        popup::render_query_with_chip(
            frame,
            query_row,
            t,
            "Checkouts",
            &self.query,
            "Filter worktrees and submodules",
        );
        let rest = Rect {
            y: inner.y.saturating_add(1),
            height: inner.height.saturating_sub(1),
            ..inner
        };
        let mut items = vec![popup::section_header(
            &format!(
                "Current · {}",
                popup::tail(&current, inner.width.saturating_sub(11) as usize)
            ),
            t,
        )];
        if choices.is_empty() {
            items.push(ListItem::new(Line::styled(
                " No matches",
                Style::default().fg(t.text_muted),
            )));
        }
        for (i, d) in choices
            .iter()
            .enumerate()
            .skip(render::compute_scroll(
                self.selected,
                choices.len(),
                inner.height.saturating_sub(2) as usize,
            ))
            .take(inner.height.saturating_sub(2) as usize)
        {
            app.hit_map.borrow_mut().push(
                Rect::new(rest.x, rest.y + items.len() as u16, rest.width, 1),
                ClickTarget::OverlayItem(i),
            );
            let path = d.root.to_string_lossy();
            let icon = if d.label.starts_with('↑') {
                "↑"
            } else if d.label.starts_with("Submodule") {
                "▣"
            } else {
                "⎇"
            };
            let detail = popup::tail(&path, usize::from(rest.width) / 2);
            items.push(popup::picker_row(
                icon,
                &d.label,
                detail,
                false,
                rest.width,
                t,
                i == self.selected,
            ));
        }
        frame.render_widget(List::new(items), rest);
    }
}

impl App {
    pub(super) fn show_checkouts(&mut self) {
        if self.repo.vcs != crate::model::VcsKind::Git {
            self.show_status("Worktrees and submodules require Git.".into());
            return;
        }
        match destinations(&self.repo) {
            Err(e) => self.show_error(format!("Cannot list checkouts: {e}")),
            Ok(choices) if choices.is_empty() => {
                self.show_status("No other worktrees or initialized submodules.".into())
            }
            Ok(choices) => {
                self.checkout = Some(Picker {
                    choices,
                    query: TextInput::default(),
                    selected: 0,
                })
            }
        }
    }

    pub(super) fn checkout_key(&mut self, key: KeyEvent) {
        let Some(picker) = &mut self.checkout else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.checkout = None,
            KeyCode::Enter => {
                if let Some(d) = picker.matches().get(picker.selected) {
                    self.pending_checkout = Some(d.root.clone());
                    self.checkout = None;
                }
            }
            KeyCode::Up => picker.selected = picker.selected.saturating_sub(1),
            KeyCode::Down => {
                picker.selected =
                    (picker.selected + 1).min(picker.matches().len().saturating_sub(1))
            }
            _ => {
                if picker.query.edit(key) == Edit::Changed {
                    picker.selected = 0;
                }
            }
        }
    }

    pub(super) fn checkout_mouse(
        &mut self,
        mouse: MouseEvent,
        modal: Option<Rect>,
        hit: Option<ClickTarget>,
    ) {
        let Some(modal) = modal else { return };
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                self.checkout_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE))
            }
            MouseEventKind::ScrollDown => {
                self.checkout_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if !rect_contains(modal, mouse.column, mouse.row) {
                    self.checkout = None;
                } else if let Some(ClickTarget::OverlayItem(i)) = hit
                    && let Some(picker) = &mut self.checkout
                    && i < picker.matches().len()
                {
                    picker.selected = i;
                    self.checkout_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                }
            }
            _ => {}
        }
    }

    pub(super) fn switch_checkout(
        &mut self,
        path: &Path,
        memory: &mut HashMap<PathBuf, ReviewState>,
    ) -> Result<()> {
        let repo = vcs::detect_repo(path)?;
        anyhow::ensure!(repo.root == path, "checkout moved or disappeared");
        let root = repo.root.to_string_lossy();
        let state = match &self.store {
            Some(store) => {
                store.load_or_create(&root, repo.vcs, Some(vcs::checkout_branch(&repo)?), None)?
            }
            None => memory
                .get(path)
                .cloned()
                .unwrap_or_else(|| Store::fresh(&root, repo.vcs, DiffScope::default(), None)),
        };
        let mut next = prepare_app(repo, self.store.clone(), state, LaunchOptions::default())?;
        next.raw_mode_active = self.raw_mode_active;
        next.theme = self.theme.clone();
        next.on_resize(self.last_width);
        if self.store.is_none() {
            memory.remove(path);
            memory.insert(self.repo.root.clone(), std::mem::replace(self, next).state);
        } else {
            *self = next;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use tempfile::TempDir;

    fn git(root: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(root)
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
    }

    fn init(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-b", "main"]);
        std::fs::write(dir.join("demo.rs"), "fn main() {}\n").unwrap();
        git(dir, &["add", "demo.rs"]);
        git(dir, &["commit", "-m", "initial"]);
    }

    #[test]
    fn linked_worktree_roundtrip_keeps_ephemeral_drafts_separate() {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("primary");
        init(&root);
        git(
            &root,
            &["worktree", "add", "-b", "feature", "../other checkout"],
        );
        let repo = vcs::detect_repo(&root).unwrap();
        let root = repo.root.clone();
        let state = Store::fresh(
            root.to_str().unwrap(),
            repo.vcs,
            DiffScope::LastCommit,
            None,
        );
        let id = state.id.clone();
        let mut app = prepare_app(repo, None, state, LaunchOptions::default()).unwrap();
        let mut memory = HashMap::new();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        app.handle_key(key(KeyCode::Char('c')));
        app.handle_key(key(KeyCode::Char('a')));
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.state.threads.len(), 1);
        app.handle_key(key(KeyCode::Char('W')));
        app.handle_key(key(KeyCode::Char('f')));
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| render::draw(frame, &app)).unwrap();
        let row = app
            .hit_map
            .borrow()
            .regions
            .iter()
            .find_map(|(rect, target)| {
                matches!(target, ClickTarget::OverlayItem(0)).then_some(*rect)
            })
            .unwrap();
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: row.x,
            row: row.y,
            modifiers: KeyModifiers::NONE,
        });
        let target = app.pending_checkout.take().unwrap();
        app.switch_checkout(&target, &mut memory).unwrap();
        assert_eq!(app.repo.root.file_name().unwrap(), "other checkout");
        assert!(app.store.is_none() && app.state.threads.is_empty());
        assert_ne!(app.state.id, id);
        assert_eq!(destinations(&app.repo).unwrap()[0].root, root);
        app.switch_checkout(&root, &mut memory).unwrap();
        assert_eq!(app.state.id, id);
        assert_eq!(app.state.threads[0].body, "a");
    }

    #[test]
    fn submodule_picker_lists_initialized_children_and_their_parent() {
        let temp = TempDir::new().unwrap();
        let parent = temp.path().join("primary");
        init(&parent);
        init(&temp.path().join("dependency"));
        git(
            &parent,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "../dependency",
                "libs/vendor",
            ],
        );
        git(&parent, &["commit", "-m", "add dependency"]);
        let repo = vcs::detect_repo(&parent).unwrap();
        let options = destinations(&repo).unwrap();
        assert_eq!(options.len(), 1);
        assert!(options[0].label.contains("libs/vendor"));
        let child = vcs::detect_repo(&options[0].root).unwrap();
        assert_eq!(destinations(&child).unwrap()[0].root, repo.root);
        let store = Store::with_root(temp.path().join("state"));
        let mut state = store
            .load_or_create(
                repo.root.to_str().unwrap(),
                repo.vcs,
                Some("main".into()),
                None,
            )
            .unwrap();
        state.rex.agent_block_id = Some("old".into());
        store.save(&state).unwrap();
        let id = state.id.clone();
        let mut app =
            prepare_app(repo.clone(), Some(store), state, LaunchOptions::default()).unwrap();
        let mut memory = HashMap::new();
        app.switch_checkout(&child.root, &mut memory).unwrap();
        assert!(app.state.rex.agent_block_id.is_none());
        assert!(app.store.is_some());
        app.switch_checkout(&repo.root, &mut memory).unwrap();
        assert_eq!(app.state.id, id);
        assert_eq!(app.state.rex.agent_block_id.as_deref(), Some("old"));
        assert!(memory.is_empty());
    }
}
