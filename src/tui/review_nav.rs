use super::*;

#[derive(Default)]
pub(super) struct ReviewNav {
    pub paths: String,
    pub draft: Option<String>,
    pub hide_reviewed: bool,
    pub advance: bool,
    pub hide_tests: bool,
    pub revealed_test: Option<String>,
}

impl ReviewNav {
    pub fn query(&self) -> &str {
        self.draft.as_deref().unwrap_or(&self.paths)
    }
    pub fn filtered(&self) -> bool {
        self.hide_tests || self.hide_reviewed || !self.query().is_empty()
    }
    fn matches(&self, path: &str) -> bool {
        let mut includes = false;
        let mut matched = false;
        for term in self.query().split_whitespace() {
            if let Some(exclude) = term.strip_prefix('!') {
                if !exclude.is_empty() && path.contains(exclude) {
                    return false;
                }
            } else {
                includes = true;
                matched |= path.contains(term);
            }
        }
        !includes || matched
    }
}

impl App {
    pub(super) fn test_hidden(&self, file: &FileDiff) -> bool {
        self.nav.hide_tests
            && file.importance == crate::model::FileImportance::Tests
            && self.nav.revealed_test.as_deref() != Some(file.path.as_str())
    }

    pub(super) fn reveal_test(&mut self, idx: usize) {
        self.nav.revealed_test = self
            .diffs
            .get(idx)
            .filter(|f| self.nav.hide_tests && f.importance == crate::model::FileImportance::Tests)
            .map(|f| f.path.clone());
    }

    pub(super) fn passes_filters(&self, file: &FileDiff) -> bool {
        !self.test_hidden(file)
            && self.nav.matches(&file.path)
            && (!self.nav.hide_reviewed
                || !self.is_file_reviewed(file)
                || self
                    .state
                    .threads
                    .iter()
                    .any(|t| t.anchor.file == file.path && t.status != ThreadStatus::Resolved))
            && (!self.focus_only
                || self
                    .file_salience(&file.path)
                    .is_some_and(|(p, _)| p == ReviewSalience::Focus))
    }

    pub(super) fn edit_filter(&mut self, key: KeyEvent) {
        let Some(input) = self.nav.draft.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc => {
                self.nav.draft = None;
                self.clear_status();
            }
            KeyCode::Enter => {
                self.nav.paths = input.trim().to_owned();
                self.nav.draft = None;
                self.apply_filters();
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => input.clear(),
            KeyCode::Backspace => {
                input.pop();
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                input.push(c)
            }
            _ => {}
        }
    }

    fn apply_filters(&mut self) {
        self.clear_selection();
        self.browse.tree = None;
        let visible: Vec<_> = self
            .rail_entries()
            .into_iter()
            .filter_map(|e| match e {
                RailEntry::File { file_idx, .. } => Some(file_idx),
                _ => None,
            })
            .collect();
        if !visible.contains(&self.active_file_idx)
            && let Some(first) = visible.first()
        {
            self.push_jump_origin();
            self.select_file_by_idx(*first);
        }
        self.sync_rail_to_active_file();
        if visible.is_empty() {
            self.show_status(if self.nav.hide_tests {
                "No visible files · gt tests · g/ paths".into()
            } else {
                "No visible matches · g/ paths · gU reviewed".into()
            });
        } else {
            self.clear_status();
        }
    }

    pub(super) fn review_nav_key(&mut self, key: KeyCode) -> bool {
        match key {
            KeyCode::Char('/') => {
                self.nav.draft = Some(self.nav.paths.clone());
                self.clear_status();
            }
            KeyCode::Char('t') => {
                self.nav.hide_tests = !self.nav.hide_tests;
                self.nav.revealed_test = None;
                self.apply_filters();
                if let Some(store) = &self.store
                    && let Err(err) =
                        store.set_tests_hidden(&self.state.repo_root, self.nav.hide_tests)
                {
                    self.show_status(format!("Could not remember test visibility: {err}"));
                }
            }
            KeyCode::Char('U') => {
                self.nav.hide_reviewed = !self.nav.hide_reviewed;
                self.apply_filters();
            }
            KeyCode::Char('A') => {
                self.nav.advance = !self.nav.advance;
                self.show_status(
                    if self.nav.advance {
                        "Advance after marking reviewed."
                    } else {
                        "Stay after marking reviewed."
                    }
                    .into(),
                );
            }
            KeyCode::Char('[' | ']') => self.next_unreviewed(key == KeyCode::Char(']')),
            _ => return false,
        }
        true
    }

    pub(super) fn after_mark(&mut self, mark: bool) {
        if mark
            && (self.nav.advance
                || (self.nav.hide_reviewed
                    && self.active_file().is_some_and(|f| !self.passes_filters(f))))
        {
            self.next_unreviewed(true);
        }
        self.rail_index = self
            .rail_index
            .min(self.rail_entries().len().saturating_sub(1));
    }

    fn next_unreviewed(&mut self, forward: bool) {
        let mut items = Vec::new();
        let mut origin = 0;
        for entry in self.build_rail_entries(true) {
            let RailEntry::File { file_idx, .. } = entry else {
                continue;
            };
            let file = &self.diffs[file_idx];
            if file_idx == self.active_file_idx {
                origin = items.len();
            }
            if file.muted || self.transient_paths.contains(&file.path) || !self.passes_filters(file)
            {
                continue;
            }
            let start = items.len();
            for (idx, symbol) in file.symbols.iter().enumerate() {
                if symbol.change == SymbolChange::Unchanged {
                    continue;
                }
                if file_idx == self.active_file_idx && idx == self.symbol_index {
                    origin = items.len();
                }
                items.push((file_idx, Some(idx), self.item_reviewed(file, Some(symbol))));
            }
            if items.len() == start {
                items.push((file_idx, None, self.item_reviewed(file, None)));
            }
        }
        let here = items
            .get(origin)
            .is_some_and(|(idx, ..)| *idx == self.active_file_idx);
        let len = items.len();
        let target = (0..len)
            .map(|step| {
                if forward {
                    (origin + step + usize::from(here)) % len
                } else {
                    (origin + len - 1 - step) % len
                }
            })
            .map(|i| items[i])
            .find(|(_, _, reviewed)| !*reviewed);
        let Some((idx, sym, _)) = target else {
            self.show_status("No unreviewed items in this selection.".into());
            return;
        };
        self.push_jump_origin();
        self.clear_selection();
        self.browse.tree = None;
        self.select_file_by_idx(idx);
        self.sync_rail_to_active_file();
        self.focus = Focus::Main;
        if let Some(symbol) = sym {
            self.view_mode = ViewMode::SymbolTree;
            self.symbol_index = symbol;
            self.sync_symbol_row_cursor_to_symbol();
        } else {
            self.view_mode = ViewMode::FullFileDiff;
            self.diff_cursor = 0;
        }
        self.clear_status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn path_terms_include_alternatives_and_exclude_substrings() {
        let nav = ReviewNav {
            paths: "src/ tests/ !generated".into(),
            ..Default::default()
        };
        assert!(nav.matches("src/f.rs") && nav.matches("tests/f.rs"));
        assert!(!nav.matches("src/generated/f.rs") && !nav.matches("docs/f.rs"));
    }
}
