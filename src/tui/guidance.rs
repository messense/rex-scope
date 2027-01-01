use super::*;
use crate::model::AgentNote;

#[derive(Default)]
pub(super) struct Guidance {
    pub visible: bool,
    pub selected: Option<String>,
    pub step: Option<usize>,
    pub scroll: usize,
}

impl App {
    fn note_in_scope(&self, note: &AgentNote) -> bool {
        !note.dismissed && self.diffs.iter().any(|f| f.path == note.anchor.file)
    }

    fn step_note(&mut self, forward: bool) {
        let notes: Vec<_> = self
            .state
            .agent_notes
            .iter()
            .filter(|n| self.note_in_scope(n))
            .collect();
        if notes.is_empty() {
            self.status_message = Some("No agent notes in this scope.".into());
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
                AnchorKind::Lines => self.open_in_full_file_at(note.anchor.end_line),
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
        self.status_message = None;
    }

    fn act_on_note(&mut self, ask: bool) {
        let active = self.hit_map.borrow().active_note.clone();
        let Some(note) = self
            .state
            .agent_notes
            .iter()
            .find(|n| Some(&n.id) == active.as_ref() && !n.dismissed)
            .cloned()
        else {
            self.status_message = Some("Select an agent note with gn first.".into());
            return;
        };
        if ask {
            if self.active_file().is_none_or(|file| note.is_stale(file)) {
                self.status_message =
                    Some("Code changed. Select current code to ask a question.".into());
                return;
            }
            let mut comp = ComposerState::new_thread(note.anchor, ThreadIntent::Question, None);
            comp.body = format!("> {}\n\n", note.body.replace('\n', "\n> "));
            self.composer = Some(comp);
        } else {
            if let Some(store) = &self.store
                && let Err(err) = store.mutate(self.state.id.as_str(), |st| {
                    if let Some(n) = st.agent_notes.iter_mut().find(|n| n.id == note.id) {
                        n.dismissed = true;
                    }
                    Ok(())
                })
            {
                self.status_message = Some(format!("Cannot dismiss note: {err}"));
                return;
            }
            if let Some(n) = self.state.agent_notes.iter_mut().find(|n| n.id == note.id) {
                n.dismissed = true;
            }
            self.status_message = Some(format!("Dismissed note {}.", note.id));
        }
    }

    pub(super) fn guidance_key(&mut self, key: KeyCode) -> bool {
        match key {
            KeyCode::Char('a') => {
                if !self.state.agent_notes.iter().any(|n| self.note_in_scope(n)) {
                    self.status_message = Some("No agent notes in this scope.".into());
                } else {
                    self.guidance.visible = !self.guidance.visible;
                    self.guidance.scroll = 0;
                    self.status_message = if self.guidance.visible {
                        Some("Agent notes visible · gn next".into())
                    } else {
                        None
                    };
                }
            }
            KeyCode::Char('n' | 'N') => self.step_note(key == KeyCode::Char('n')),
            KeyCode::Char('q' | 'x') => self.act_on_note(key == KeyCode::Char('q')),
            KeyCode::Char('w' | 'W') => {
                let len = self.state.brief.as_ref().map_or(0, |b| b.steps.len());
                if len == 0 {
                    self.status_message = Some("No walkthrough steps in this review.".into());
                } else {
                    let i = match (
                        self.guidance.step.filter(|i| *i < len),
                        key == KeyCode::Char('w'),
                    ) {
                        (Some(i), true) => (i + 1) % len,
                        (Some(i), false) => (i + len - 1) % len,
                        (None, true) => 0,
                        (None, false) => len - 1,
                    };
                    self.jump_to_brief_step(i);
                }
            }
            _ => return false,
        }
        true
    }
}
