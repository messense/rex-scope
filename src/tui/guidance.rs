use super::*;
use crate::model::AgentNote;

#[derive(Default)]
pub(super) struct Guidance {
    pub visible: bool,
    pub selected: Option<String>,
    pub step: Option<usize>,
    pub scroll: usize,
}

#[derive(Clone, Copy)]
pub(super) enum NoteAction {
    Ask,
    Promote,
    Dismiss,
}

impl App {
    fn note_in_scope(&self, note: &AgentNote) -> bool {
        !note.dismissed && self.diffs.iter().any(|f| f.path == note.anchor.file)
    }

    pub(super) fn has_in_scope_notes(&self) -> bool {
        let active_files: HashSet<&str> = self
            .state
            .agent_notes
            .iter()
            .filter(|n| !n.dismissed)
            .map(|n| n.anchor.file.as_str())
            .collect();
        !active_files.is_empty()
            && self
                .diffs
                .iter()
                .any(|f| active_files.contains(f.path.as_str()))
    }

    pub(super) fn step_note(&mut self, forward: bool) {
        let notes: Vec<_> = self
            .state
            .agent_notes
            .iter()
            .filter(|n| self.note_in_scope(n))
            .collect();
        if notes.is_empty() {
            self.show_status("No agent notes in this scope.".into());
            return;
        }
        let index = notes
            .iter()
            .position(|n| Some(&n.id) == self.guidance.selected.as_ref());
        let next = match (index, forward) {
            (Some(i), true) => (i + 1) % notes.len(),
            (Some(i), false) => (i + notes.len() - 1) % notes.len(),
            (None, true) => 0,
            (None, false) => notes.len() - 1,
        };
        let id = notes[next].id.clone();
        self.focus_note(&id);
    }

    pub(super) fn focus_note(&mut self, id: &str) {
        let Some(note) = self
            .state
            .agent_notes
            .iter()
            .find(|n| n.id == id && !n.dismissed)
            .cloned()
        else {
            return;
        };
        let Some(idx) = self.diffs.iter().position(|f| f.path == note.anchor.file) else {
            return;
        };
        self.push_jump_origin();
        self.clear_selection();
        self.brief_expanded = false;
        self.guidance.visible = true;
        self.guidance.selected = Some(note.id.clone());
        self.guidance.scroll = 0;
        if self.diffs[idx].muted {
            self.show_muted = true;
        }
        self.select_file_by_idx(idx);
        self.sync_rail_to_active_file();
        self.focus = Focus::Main;
        self.view_mode = ViewMode::FullFileDiff;
        self.diff_cursor = 0;
        if !note.is_stale(&self.diffs[idx]) {
            match note.anchor.kind {
                AnchorKind::Lines => {
                    let target = if note.anchor.symbol_path.is_some()
                        && note.anchor.end_line > note.anchor.start_line
                    {
                        note.anchor.start_line
                    } else {
                        note.anchor.end_line
                    };
                    self.open_in_full_file_at(target);
                }
                AnchorKind::Hunk => {
                    if let Some(i) = self.diffs[idx]
                        .hunks
                        .iter()
                        .position(|h| h.hash == note.anchor.hunk_hash)
                    {
                        self.focus_hunk(i);
                        self.fold_at_cursor(Fold::Expand);
                    }
                }
                AnchorKind::File => {}
            }
        }
        self.clear_status();
    }

    pub(super) fn act_on_note(&mut self, action: NoteAction) {
        let active = self.hit_map.borrow().active_note.clone();
        let Some(note) = self
            .state
            .agent_notes
            .iter()
            .find(|n| Some(&n.id) == active.as_ref() && !n.dismissed)
            .cloned()
        else {
            self.show_status("Select an agent note with gn first.".into());
            return;
        };
        match action {
            NoteAction::Ask | NoteAction::Promote => {
                if self.active_file().is_none_or(|file| note.is_stale(file)) {
                    self.show_status(
                        "Code changed. Select current code to comment on it.".into(),
                    );
                    return;
                }
                let intent = if matches!(action, NoteAction::Ask) {
                    ThreadIntent::Question
                } else {
                    ThreadIntent::Fix
                };
                let mut comp = ComposerState::new_thread(note.anchor, intent, None);
                if matches!(action, NoteAction::Ask) {
                    comp.body = format!("> {}\n\n", note.body.replace('\n', "\n> ")).into();
                } else {
                    comp.body = note.body.into();
                }
                self.composer = Some(comp);
                if matches!(action, NoteAction::Promote)
                    && self.state.scope == DiffScope::PullRequest
                {
                    self.show_status(
                        "Promoted note to draft thread (press G in Threads/Preview to mark as GitHub draft)."
                            .into(),
                    );
                }
            }
            NoteAction::Dismiss => {
                if let Some(store) = &self.store
                    && let Err(err) = store.mutate(self.state.id.as_str(), |st| {
                        if let Some(n) = st.agent_notes.iter_mut().find(|n| n.id == note.id) {
                            n.dismissed = true;
                        }
                        Ok(())
                    })
                {
                    self.show_error(format!("Cannot dismiss note: {err}"));
                    return;
                }
                if let Some(n) = self.state.agent_notes.iter_mut().find(|n| n.id == note.id) {
                    n.dismissed = true;
                }
                self.show_status(format!("Dismissed note {}.", note.id));
            }
        }
    }

    pub(super) fn toggle_agent_notes(&mut self) -> bool {
        if !self.state.agent_notes.iter().any(|n| self.note_in_scope(n)) {
            self.show_status("No agent notes in this scope.".into());
            return false;
        }
        self.guidance.visible = !self.guidance.visible;
        self.guidance.scroll = 0;
        true
    }

    pub(super) fn step_walkthrough(&mut self, forward: bool) {
        let len = self.state.brief.as_ref().map_or(0, |b| b.steps.len());
        if len == 0 {
            self.show_status("No walkthrough steps in this review.".into());
            return;
        }
        let next = match (self.guidance.step.filter(|i| *i < len), forward) {
            (Some(i), true) => (i + 1) % len,
            (Some(i), false) => (i + len - 1) % len,
            (None, true) => 0,
            (None, false) => len - 1,
        };
        self.jump_to_brief_step(next);
    }
}
