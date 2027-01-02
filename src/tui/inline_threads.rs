use super::*;

#[derive(Default)]
pub(super) struct InlineThreads {
    pub(super) hidden: bool,
    expanded: HashSet<String>,
}

impl InlineThreads {
    pub(super) fn folded(&self, thread: &ReviewThread) -> bool {
        thread.status == ThreadStatus::Resolved && !self.expanded.contains(thread.id.as_str())
    }

    pub(super) fn hash_into(&self, h: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        self.hidden.hash(h);
        self.expanded.len().hash(h);
        let mut xor = 0u64;
        for id in &self.expanded {
            let mut item = std::collections::hash_map::DefaultHasher::new();
            id.hash(&mut item);
            xor ^= std::hash::Hasher::finish(&item);
        }
        xor.hash(h);
    }
}

// Thread rows are inserted between source rows. Keep both ends of a selection on
// the same source rows when a conversation shrinks or disappears.
#[derive(Default)]
struct ThreadRows(Vec<(usize, String)>);

impl ThreadRows {
    fn collect<T>(rows: &[T], id: fn(&T) -> Option<&str>) -> Self {
        Self(
            rows.iter()
                .enumerate()
                .filter_map(|(i, row)| id(row).map(|id| (i, id.to_owned())))
                .collect(),
        )
    }

    fn remap(&self, row: usize, after: &Self) -> usize {
        let before = self.0.partition_point(|(i, _)| *i < row);
        if let Some((i, id)) = self.0.get(before)
            && *i == row
        {
            let offset = self.0[..before]
                .iter()
                .rev()
                .take_while(|(_, t)| t == id)
                .count();
            let mut matching = after.0.iter().filter(|(_, t)| t == id);
            if let Some((header, _)) = matching.next() {
                return *header + matching.take(offset).count();
            }
            return row.saturating_sub(before + 1);
        }
        let mut target = row - before;
        for (i, _) in &after.0 {
            if *i > target {
                break;
            }
            target += 1;
        }
        target
    }
}

impl App {
    pub(super) fn inline_threads_for(
        &self,
        file: &FileDiff,
        symbol: Option<&SymbolNode>,
    ) -> Vec<&ReviewThread> {
        if self.inline_threads.hidden {
            return Vec::new();
        }
        let mut threads = match symbol {
            Some(sym) => self.threads_for_symbol(file, sym),
            None => self.threads_for_file(&file.path),
        };
        threads
            .retain(|t| !(t.intent == ThreadIntent::Explain && t.status == ThreadStatus::Resolved));
        threads
    }

    fn thread_rows(&self) -> ThreadRows {
        if self.inline_threads.hidden
            || !self
                .active_file()
                .is_some_and(|f| self.state.threads.iter().any(|t| t.anchor.file == f.path))
        {
            return ThreadRows::default();
        }
        if self.view_mode == ViewMode::SymbolTree {
            ThreadRows::collect(&self.symbol_tree_rows(), SymbolTreeRow::thread_id)
        } else if self.effective_diff_layout(self.last_width) == DiffLayout::Split {
            ThreadRows::collect(&self.split_diff_rows(), SplitRow::thread_id)
        } else {
            ThreadRows::collect(&self.diff_rows(), DiffRow::thread_id)
        }
    }

    fn restore_thread_position(&mut self, before: ThreadRows) {
        let after = self.thread_rows();
        let cursor = if self.view_mode == ViewMode::SymbolTree {
            &mut self.symbol_row_cursor
        } else {
            &mut self.diff_cursor
        };
        *cursor = before.remap(*cursor, &after);
        self.selection_anchor = self.selection_anchor.map(|row| before.remap(row, &after));
    }

    pub(super) fn toggle_inline_threads(&mut self) {
        let before = self.thread_rows();
        self.inline_threads.hidden = !self.inline_threads.hidden;
        self.restore_thread_position(before);
    }

    pub(super) fn toggle_resolved_thread(&mut self) -> bool {
        if self.inline_threads.hidden
            || !self
                .state
                .threads
                .iter()
                .any(|t| t.status == ThreadStatus::Resolved)
        {
            return false;
        }
        let cursor = if self.view_mode == ViewMode::SymbolTree {
            self.symbol_row_cursor
        } else {
            self.diff_cursor
        };
        let rows = self.thread_rows();
        let Some((_, id)) = rows.0.iter().find(|(i, _)| *i == cursor) else {
            return false;
        };
        if !self
            .state
            .threads
            .iter()
            .any(|t| t.id.as_str() == id && t.status == ThreadStatus::Resolved)
        {
            return false;
        }
        if !self.inline_threads.expanded.remove(id) {
            self.inline_threads.expanded.insert(id.clone());
        }
        self.restore_thread_position(rows);
        true
    }

    pub(super) fn resolve_inline_thread(&mut self, id: &str) {
        let before = self.thread_rows();
        if let Err(e) = store::resolve_thread(&mut self.state, id) {
            self.show_error(format!("Failed to resolve {id}: {e}"));
            return;
        }
        self.inline_threads.expanded.remove(id);
        self.restore_thread_position(before);
        match self.save_review() {
            Ok(()) => self.show_status(format!("Resolved {id}.")),
            Err(e) => self.show_error(format!("Failed to save resolve: {e}")),
        }
    }
}
