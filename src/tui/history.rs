use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Location {
    file: String,
    symbol: Option<String>,
    expanded: bool,
    view: ViewMode,
    layout: DiffLayout,
    line: Option<u32>,
    row: usize,
    column: usize,
}

#[derive(Default)]
pub(super) struct History {
    back: Vec<Location>,
    forward: Vec<Location>,
}

impl History {
    pub(super) fn has_back(&self) -> bool {
        !self.back.is_empty()
    }
}

pub(super) struct Position {
    location: Location,
    top: Option<usize>,
}

impl App {
    pub(super) fn remember_position(&mut self) {
        if let Some(location) = self.location() {
            let top = self.viewport_top();
            self.positions
                .insert(location.file.clone(), Position { location, top });
        }
    }

    /// Returns to where the open file was left, if it was left in the current view.
    pub(super) fn restore_position(&mut self) {
        let Some(Position { location, top }) = self
            .diffs
            .get(self.active_file_idx)
            .and_then(|file| self.positions.remove(&file.path))
            .filter(|p| p.location.view == self.view_mode)
        else {
            return;
        };
        if self.view_mode == ViewMode::SymbolTree {
            let symbol = location
                .symbol
                .as_ref()
                .and_then(|id| {
                    let symbols = &self.diffs[self.active_file_idx].symbols;
                    symbols.iter().position(|s| &s.id == id)
                });
            let rows = self.symbol_tree_rows();
            if symbol.is_none()
                || rows.get(location.row).and_then(SymbolTreeRow::sym_idx) != symbol
            {
                return;
            }
            self.set_symbol_row_cursor(location.row);
        } else {
            self.diff_cursor = location.row;
            self.clamp_diff_cursor();
            if let Some(line) = location.line
                && self.current_diff_cursor_line() != Some(line)
            {
                self.position_diff_cursor_at_line(line);
            }
        }
        if let Some(top) = top {
            self.set_viewport(top);
        }
    }

    pub(super) fn location(&self) -> Option<Location> {
        let file = self.active_file()?;
        let tree = self.view_mode == ViewMode::SymbolTree;
        Some(Location {
            file: file.path.clone(),
            symbol: self.active_symbol().map(|s| s.id.clone()),
            expanded: self.is_active_symbol_expanded(),
            view: self.view_mode,
            layout: self.diff_layout,
            line: if tree {
                None
            } else {
                self.current_diff_cursor_line()
            },
            row: if tree {
                self.symbol_row_cursor
            } else {
                self.diff_cursor
            },
            column: self.code_offset,
        })
    }

    pub(super) fn push_jump_origin(&mut self) {
        let Some(origin) = self.location() else {
            return;
        };
        self.history.forward.clear();
        if self.history.back.last() != Some(&origin) {
            self.history.back.push(origin);
            if self.history.back.len() > 64 {
                self.history.back.remove(0);
            }
        }
    }

    pub fn jump_back(&mut self) {
        self.history_step(false);
    }

    pub(super) fn history_step(&mut self, forward: bool) {
        let here = self.location();
        let (from, to) = if forward {
            (&mut self.history.forward, &mut self.history.back)
        } else {
            (&mut self.history.back, &mut self.history.forward)
        };
        let Some(dest) = from.pop() else {
            self.show_status("No more locations.".into());
            return;
        };
        if let Some(here) = here {
            to.push(here);
        }
        self.go_to(dest);
    }

    pub(super) fn go_to(&mut self, dest: Location) {
        self.open_repo_file(&dest.file, None);
        let Some(file) = self.active_file().filter(|file| file.path == dest.file) else {
            return;
        };
        let symbol = dest
            .symbol
            .as_ref()
            .and_then(|id| file.symbols.iter().position(|s| &s.id == id));
        self.diff_layout = dest.layout;
        self.code_offset = dest.column;
        self.focus = Focus::Main;
        self.view_mode = if symbol.is_some() {
            dest.view
        } else {
            ViewMode::FullFileDiff
        };
        if let Some(idx) = symbol {
            self.symbol_index = idx;
        }
        if self.view_mode == ViewMode::SymbolTree {
            if self.is_active_symbol_expanded() != dest.expanded {
                self.toggle_symbol_expanded(self.symbol_index);
            }
            self.sync_symbol_row_cursor_to_symbol();
            if self
                .symbol_tree_rows()
                .get(dest.row)
                .and_then(SymbolTreeRow::sym_idx)
                == symbol
            {
                self.set_symbol_row_cursor(dest.row);
            }
        } else if let Some(line) = dest.line {
            self.reveal_line(line);
            self.diff_cursor = dest.row;
            if self.current_diff_cursor_line() != Some(line) {
                self.position_diff_cursor_at_line(line);
            }
        } else {
            self.diff_cursor = dest.row;
            self.clamp_diff_cursor();
        }
        self.clear_status();
    }
}
