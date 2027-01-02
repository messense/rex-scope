use super::*;

#[derive(Clone, Copy)]
pub(super) enum Fold {
    Collapse,
    Expand,
    Toggle,
}

impl App {
    pub(super) fn hunk_folded(&self, idx: usize) -> bool {
        self.active_file().is_some_and(|file| {
            self.folded_hunks.get(&file.path).is_some_and(|hashes| {
                file.hunks
                    .get(idx)
                    .is_some_and(|h| hashes.contains(&h.hash))
            })
        })
    }

    pub(super) fn visible_hunks(&self) -> impl Iterator<Item = usize> + '_ {
        let symbol = (self.view_mode == ViewMode::SymbolDiff)
            .then(|| self.active_symbol())
            .flatten();
        self.active_file()
            .into_iter()
            .flat_map(|f| f.hunks.iter().enumerate())
            .filter_map(move |(idx, h)| {
                symbol
                    .is_none_or(|s| hunk_overlaps_symbol(h, s))
                    .then_some(idx)
            })
    }

    pub(super) fn can_fold_file(&self) -> bool {
        let Some(file) = self.active_file() else {
            return false;
        };
        if self.view_mode == ViewMode::SymbolTree {
            return file
                .symbols
                .iter()
                .any(|s| self.show_unchanged_symbols || s.change != SymbolChange::Unchanged);
        }
        self.visible_hunks().next().is_some()
    }

    pub(super) fn file_folded(&self) -> Option<bool> {
        let file = self.active_file()?;
        if self.view_mode == ViewMode::SymbolTree {
            let indices = self.visible_symbol_indices();
            return (!indices.is_empty()).then(|| {
                indices
                    .into_iter()
                    .all(|i| !self.is_symbol_expanded(&file.path, &file.symbols[i].id))
            });
        }
        let mut hunks = self.visible_hunks().peekable();
        hunks.peek()?;
        Some(hunks.all(|i| self.hunk_folded(i)))
    }

    pub(super) fn toggle_file_fold(&mut self) {
        let Some(expand) = self.file_folded() else {
            return;
        };
        self.clear_selection();
        self.display.wrap_offset = 0;
        self.focus = Focus::Main;
        if self.view_mode == ViewMode::SymbolTree {
            if expand {
                self.ensure_active_file_cached();
            }
            let file = &self.diffs[self.active_file_idx];
            for i in self.visible_symbol_indices() {
                let key = format!("{}::{}", file.path, file.symbols[i].id);
                if expand {
                    self.expanded_symbols.insert(key);
                } else {
                    self.expanded_symbols.remove(&key);
                }
            }
            self.sync_symbol_row_cursor_to_symbol();
        } else {
            let current = self
                .hunk_headers()
                .into_iter()
                .take_while(|(row, _)| *row <= self.diff_cursor)
                .last();
            let indices: Vec<_> = self.visible_hunks().collect();
            for i in indices {
                self.set_hunk_fold(i, !expand);
            }
            let target = current.map_or(0, |(_, idx)| idx);
            self.focus_hunk(target);
        }
    }

    pub(super) fn set_hunk_fold(&mut self, idx: usize, folded: bool) {
        let file = &self.diffs[self.active_file_idx];
        let hash = &file.hunks[idx].hash;
        if folded {
            self.folded_hunks
                .entry(file.path.clone())
                .or_default()
                .insert(hash.clone());
        } else if let Some(hashes) = self.folded_hunks.get_mut(&file.path) {
            hashes.remove(hash);
        }
    }

    pub(super) fn reveal_line(&mut self, line: u32) {
        let Some(file) = self.active_file() else {
            return;
        };
        if !self.folded_hunks.contains_key(&file.path) {
            return;
        }
        if let Some(idx) = file
            .hunks
            .iter()
            .position(|h| (h.new_start..h.new_start.saturating_add(h.new_count)).contains(&line))
            .or_else(|| {
                file.hunks.iter().position(|h| {
                    (h.old_start..h.old_start.saturating_add(h.old_count)).contains(&line)
                })
            })
        {
            self.set_hunk_fold(idx, false);
        }
    }

    // Display row and original hunk index differ across layouts and symbol filters.
    pub(super) fn hunk_headers(&self) -> Vec<(usize, usize)> {
        if self.whole_file_hunk().is_some() {
            return vec![(0, 0)];
        }
        let header = |i, row: &DiffRow| match row {
            DiffRow::HunkHeader { hunk_idx, .. } => Some((i, *hunk_idx)),
            _ => None,
        };
        if self.effective_diff_layout(self.last_width) == DiffLayout::Split {
            self.split_diff_rows()
                .iter()
                .enumerate()
                .filter_map(|(i, r)| match r {
                    SplitRow::Full(row) => header(i, row),
                    _ => None,
                })
                .collect()
        } else {
            self.diff_rows()
                .iter()
                .enumerate()
                .filter_map(|(i, r)| header(i, r))
                .collect()
        }
    }

    pub(super) fn header_at_cursor(&self) -> Option<usize> {
        self.cursor_hunk(false)
    }

    fn cursor_hunk(&self, include_code: bool) -> Option<usize> {
        if let Some(hunk) = self.whole_file_hunk() {
            return (self.diff_cursor == 0
                || (include_code && self.diff_cursor <= hunk.lines.len()))
            .then_some(0);
        }
        let index = |row: &DiffRow| match row {
            DiffRow::HunkHeader { hunk_idx, .. } => Some(*hunk_idx),
            DiffRow::Line { hunk_idx, .. } if include_code => *hunk_idx,
            _ => None,
        };
        if self.effective_diff_layout(self.last_width) != DiffLayout::Split {
            return index(self.diff_rows().get(self.diff_cursor)?);
        }
        match self.split_diff_rows().get(self.diff_cursor)? {
            SplitRow::Full(row) => index(row),
            SplitRow::Pair { left, right } if include_code => {
                let side = right.as_ref().or(left.as_ref())?;
                self.active_file()?
                    .hunks
                    .iter()
                    .position(|h| h.hash == side.hunk_hash)
            }
            _ => None,
        }
    }

    pub(super) fn focus_hunk(&mut self, target: usize) {
        self.diff_cursor = self
            .hunk_headers()
            .into_iter()
            .find(|(_, idx)| *idx == target)
            .map_or(0, |(row, _)| row);
    }

    pub(super) fn fold_at_cursor(&mut self, action: Fold) -> bool {
        let Some(idx) = self.cursor_hunk(matches!(action, Fold::Collapse)) else {
            return false;
        };
        let already_folded = self.hunk_folded(idx);
        let folded = match action {
            Fold::Toggle => !already_folded,
            Fold::Expand => false,
            Fold::Collapse => true,
        };
        if folded == already_folded {
            return false;
        }
        self.set_hunk_fold(idx, folded);
        if matches!(action, Fold::Collapse) {
            self.focus_hunk(idx);
        }
        self.display.wrap_offset = 0;
        true
    }
}
