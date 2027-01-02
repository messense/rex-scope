use super::keymap::Command;
use super::*;

/// Where the reviewer was and what they were writing, for the next time the review opens.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Resume {
    location: Option<history::Location>,
    draft: Option<ComposerState>,
    /// The review closed while `draft` was still being written.
    interrupted: bool,
}

impl App {
    pub(super) fn save_resume(&mut self) {
        let Some(store) = &self.store else { return };
        let written = |comp: &&ComposerState| !comp.body.is_empty() || !comp.suggestion.is_empty();
        let open = self.composer.as_ref().filter(written);
        let now = Resume {
            location: self.location(),
            draft: open.or(self.recoverable.as_ref()).cloned(),
            interrupted: open.is_some(),
        };
        if now != self.resume
            && store.save_resume(&self.state.repo_root, self.state.id.as_str(), &now).is_ok()
        {
            self.resume = now;
        }
    }

    pub(super) fn restore_resume(&mut self, place: bool) {
        let Some(store) = &self.store else { return };
        let Some(saved) = store.load_resume::<Resume>(&self.state.repo_root, self.state.id.as_str())
        else {
            return;
        };
        self.resume = saved.clone();
        if place && let Some(location) = saved.location {
            self.go_to(location);
        }
        self.recoverable = saved.draft;
        if saved.interrupted && place {
            self.run(Command::RecoverDraft);
        } else if saved.interrupted {
            self.show_status("Kept your unfinished comment · U to recover".into());
        }
    }

    /// Opens what was picked outside Scope, and keeps a comment that was being written.
    #[cfg(any(unix, test))]
    pub(super) fn open_target(&mut self, file: &str, symbol: Option<&str>) {
        self.overlay = Overlay::None;
        self.rounds = None;
        self.repo_search = None;
        self.checkout = None;
        self.goto_line = None;
        self.nav.draft = None;
        self.pending_g = false;
        self.gutter_dragging = false;
        self.display.drag = None;
        self.batch.picking = false;
        self.close_markdown_preview();
        let kept = self.keep_composer();
        self.push_jump_origin();
        self.open_repo_file(file, None);
        let opened = self.active_file().is_some_and(|active| active.path == file);
        if opened
            && let Some(active) = self.active_file()
            && let Some(idx) = symbol.and_then(|name| active.find_symbol(name))
        {
            self.symbol_index = idx;
            self.sync_symbol_row_cursor_to_symbol();
            self.view_mode = ViewMode::SymbolDiff;
            self.diff_cursor = 0;
            self.code_offset = 0;
        }
        if opened && kept {
            self.show_status("Kept your unfinished comment · U to recover".into());
        }
    }

    /// Closes the composer. Returns whether it had text to recover.
    pub(super) fn keep_composer(&mut self) -> bool {
        match self.composer.take() {
            Some(comp) if !comp.body.is_empty() || !comp.suggestion.is_empty() => {
                self.recoverable = Some(comp);
                true
            }
            _ => false,
        }
    }
}
