use super::*;
use ratatui::Frame;
use ratatui::style::Style;
use ratatui::widgets::{Block, Borders, Paragraph};
use std::cell::Cell;

#[derive(Default)]
pub(super) struct Browser {
    pub(super) tree: Option<FileTree>,
}

#[derive(Default)]
pub(super) struct FileTree {
    rows: Vec<TreeRow>,
    closed: HashSet<String>,
    selected: usize,
    top: Cell<usize>,
    natural_width: u16,
}

struct TreeRow {
    path: String,
    directory: bool,
}

impl FileTree {
    fn rebuild(&mut self, files: &[String], reveal: Option<&str>) {
        let previous = self.rows.get(self.selected).map(|r| r.path.clone());
        let target = reveal.or(previous.as_deref());
        self.rows.clear();
        let mut seen = HashSet::new();
        'file: for file in files {
            for (i, _) in file.match_indices('/') {
                let folder = &file[..i];
                if seen.insert(folder) {
                    self.rows.push(TreeRow {
                        path: folder.into(),
                        directory: true,
                    });
                }
                if self.closed.contains(folder) {
                    continue 'file;
                }
            }
            self.rows.push(TreeRow {
                path: file.clone(),
                directory: false,
            });
        }
        self.selected = self
            .rows
            .iter()
            .position(|r| Some(r.path.as_str()) == target)
            .unwrap_or_else(|| self.selected.min(self.rows.len().saturating_sub(1)));

        // Auto rail width caps at 42 cols (`DisplayState::rail_width`), so stop scanning early.
        const MAX_AUTO_RAIL: usize = 42;
        let mut max_w = UnicodeWidthStr::width("  All Files [4]") + 2;
        for row in &self.rows {
            let depth = row.path.matches('/').count();
            let name = row.path.rsplit('/').next().unwrap_or_default();
            let w = depth * 2 + 4 + name.width() + usize::from(row.directory) + 2;
            max_w = max_w.max(w);
            if max_w >= MAX_AUTO_RAIL {
                max_w = MAX_AUTO_RAIL;
                break;
            }
        }
        self.natural_width = max_w as u16;
    }

    fn start(&self, area: Rect, scrolloff: usize) -> usize {
        let h = area.height.saturating_sub(1) as usize;
        render::keep_visible(&self.top, self.selected, self.rows.len(), h, scrolloff)
    }

    pub(super) fn shift(&mut self, delta: isize) {
        self.selected = apply_delta(self.selected, delta, self.rows.len());
    }

    pub(super) fn natural_width(&self) -> u16 {
        self.natural_width
    }

    pub(super) fn draw(&self, frame: &mut Frame<'_>, area: Rect, app: &App, frame_width: u16) {
        let t = &app.theme;
        let focused = app.focus == Focus::FileRail;
        let block = Block::default()
            .borders(Borders::RIGHT)
            .border_style(Style::default().fg(if focused {
                t.border_active
            } else {
                t.border_inactive
            }))
            .style(Style::default().fg(t.text).bg(t.canvas_bg));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let show_close = frame_width < NARROW_WIDTH_THRESHOLD && inner.width >= 18;
        let header_budget = if show_close {
            usize::from(inner.width).saturating_sub(5)
        } else {
            usize::from(inner.width).saturating_sub(1)
        };
        frame.render_widget(
            Paragraph::new(render::truncate_ellipsis("  All Files [4]", header_budget))
                .style(Style::default().fg(t.accent)),
            Rect::new(inner.x, inner.y, inner.width, 1),
        );
        if show_close {
            let close_x = inner.right().saturating_sub(4);
            let close_rect = Rect::new(close_x, inner.y, 3, 1);
            frame.render_widget(
                Paragraph::new("[×]").style(Style::default().fg(t.text_muted)),
                close_rect,
            );
            app.hit_map
                .borrow_mut()
                .push(close_rect, ClickTarget::ToggleRail);
        }
        if self.rows.is_empty() {
            frame.render_widget(
                Paragraph::new("\n  No files").style(Style::default().fg(t.text_muted)),
                inner,
            );
            return;
        }
        let start = self.start(inner, app.config.diff.scrolloff);
        let max_label_w = usize::from(inner.width).saturating_sub(1);
        for (i, row) in self
            .rows
            .iter()
            .enumerate()
            .skip(start)
            .take(inner.height.saturating_sub(1) as usize)
        {
            let icon = if !row.directory {
                " "
            } else if self.closed.contains(&row.path) {
                "▸"
            } else {
                "▾"
            };
            let depth = row.path.matches('/').count();
            let indent = "  ".repeat(depth.min(inner.width.saturating_sub(10) as usize / 2));
            let name = row.path.rsplit('/').next().unwrap_or_default();
            let suffix = if row.directory { "/" } else { "" };
            let label = render::truncate_ellipsis(&format!("  {indent}{icon} {name}{suffix}"), max_label_w);
            let style = render::list_selection_style(t, self.selected == i, focused);
            frame.render_widget(
                Paragraph::new(label).style(style),
                Rect::new(inner.x, inner.y + 1 + (i - start) as u16, inner.width, 1),
            );
        }
    }
}

impl App {
    pub(super) fn refresh_tree(&mut self, reveal: Option<&str>) {
        match vcs::list_worktree_files(&self.repo) {
            Ok(files) => {
                self.browse
                    .tree
                    .get_or_insert_default()
                    .rebuild(&files, reveal);
                self.repo_files_cache = Some(files);
                self.refresh_natural_rail_width();
            }
            Err(e) => self.show_error(format!("Cannot list worktree files: {e}")),
        }
    }

    fn open_tree_row(&mut self) {
        let Some(tree) = &mut self.browse.tree else {
            return;
        };
        let Some(row) = tree.rows.get(tree.selected) else {
            return;
        };
        if row.directory {
            if !tree.closed.remove(&row.path) {
                tree.closed.insert(row.path.clone());
            }
            tree.rebuild(self.repo_files_cache.as_deref().unwrap_or_default(), None);
            self.refresh_natural_rail_width();
        } else {
            let path = row.path.clone();
            self.push_jump_origin();
            self.open_repo_file(&path, Some(1));
        }
    }

    pub(super) fn toggle_all_files(&mut self) {
        if self.browse.tree.take().is_some() {
            self.sync_rail_to_active_file();
            self.refresh_natural_rail_width();
        } else {
            let path = self.active_file().map(|f| f.path.clone());
            self.refresh_tree(path.as_deref());
            if !self.is_rail_visible(self.last_width) {
                self.toggle_rail();
            }
            self.focus = Focus::FileRail;
        }
        self.clear_selection();
    }

    pub(super) fn browse_key(&mut self, key: KeyEvent) -> bool {
        let Some(tree) = self
            .browse
            .tree
            .as_mut()
            .filter(|_| self.focus == Focus::FileRail)
        else {
            return false;
        };
        let last = tree.rows.len().saturating_sub(1);
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => tree.selected = (tree.selected + 1).min(last),
            KeyCode::Char('k') | KeyCode::Up => tree.selected = tree.selected.saturating_sub(1),
            KeyCode::Home | KeyCode::Char('g') => tree.selected = 0,
            KeyCode::End | KeyCode::Char('G') => tree.selected = last,
            KeyCode::Enter => self.open_tree_row(),
            KeyCode::Right | KeyCode::Char('l') => {
                if let Some(row) = tree.rows.get(tree.selected)
                    && row.directory
                    && !tree.closed.contains(&row.path)
                {
                    self.focus = Focus::Main;
                } else {
                    self.open_tree_row();
                }
            }
            KeyCode::Left | KeyCode::Backspace | KeyCode::Delete | KeyCode::Char('h') => {
                if let Some(row) = tree.rows.get(tree.selected) {
                    if row.directory && !tree.closed.contains(&row.path) {
                        self.open_tree_row();
                    } else if let Some((parent, _)) = row.path.rsplit_once('/')
                        && let Some(pos) = tree.rows.iter().position(|r| r.path == parent)
                    {
                        tree.selected = pos;
                    }
                }
            }
            KeyCode::Char(' ') | KeyCode::Char('V') => {
                self.show_status("Press 4 to mark files reviewed in Changes.".into());
            }
            KeyCode::Esc => self.focus = Focus::Main,
            _ => return false,
        }
        true
    }

    pub(super) fn browse_select_at_row(&mut self, row: u16, area: Rect) {
        let scrolloff = self.config.diff.scrolloff;
        let Some(tree) = &mut self.browse.tree else {
            return;
        };
        if row <= area.y {
            return;
        }
        let i = tree.start(area, scrolloff) + (row - area.y - 1) as usize;
        if i < tree.rows.len() {
            tree.selected = i;
            self.focus = Focus::FileRail;
            self.open_tree_row();
        }
    }

    pub(super) fn browse_mouse(&mut self, mouse: MouseEvent, rail: Option<Rect>) -> bool {
        let scrolloff = self.config.diff.scrolloff;
        let Some(tree) = &mut self.browse.tree else {
            return false;
        };
        let Some(area) = rail.filter(|r| rect_contains(*r, mouse.column, mouse.row)) else {
            return false;
        };
        if mouse.column + 1 == area.right() {
            return false;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) if mouse.row > area.y => {
                let i = tree.start(area, scrolloff) + (mouse.row - area.y - 1) as usize;
                if i < tree.rows.len() {
                    tree.selected = i;
                    self.focus = Focus::FileRail;
                    self.open_tree_row();
                }
            }
            MouseEventKind::ScrollDown => {
                tree.selected = (tree.selected + 1).min(tree.rows.len().saturating_sub(1))
            }
            MouseEventKind::ScrollUp => tree.selected = tree.selected.saturating_sub(1),
            _ => return false,
        }
        true
    }
}
