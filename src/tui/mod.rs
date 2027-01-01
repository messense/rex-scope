pub mod render;

use crate::agent::{self, DispatchMode};
use crate::model::{
    DiffHunk, DiffLineKind, DiffScope, FileDiff, LineDrift, ReplyAuthor, ReviewState,
    ReviewThread, RoundSnapshot, SymbolChange, SymbolNode, ThreadAnchor, ThreadId, ThreadIntent,
    ThreadStatus, review_key,
};
use crate::protocol::{
    Osc7501BlockedKind, Osc7501State, ProgramStatusReport, encode_osc7501, encode_osc7577_clear,
    encode_osc7577_resume,
};
use crate::rex::{AgentActivity, RexClient};
use crate::store::{self, Store};
use crate::vcs::{self, RepoContext};
use anyhow::{Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use notify::{Config as NotifyConfig, Event as NotifyEvent, RecommendedWatcher, RecursiveMode, Watcher};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::io::{self, Write};
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const NARROW_WIDTH_THRESHOLD: u16 = 72;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    SymbolTree,
    SymbolDiff,
    FullFileDiff,
}

impl ViewMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::SymbolTree => "Symbols",
            Self::SymbolDiff => "Symbol Diff",
            Self::FullFileDiff => "Full Diff",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    FileRail,
    Main,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Overlay {
    None,
    Threads { selected: usize },
    Help,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposerMode {
    NewThread {
        anchor: ThreadAnchor,
        intent: ThreadIntent,
    },
    ReopenThread {
        thread_id: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerField {
    Body,
    Suggestion,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposerState {
    pub mode: ComposerMode,
    pub body: String,
    pub suggestion: String,
    pub active_field: ComposerField,
}

impl ComposerState {
    pub fn new_thread(anchor: ThreadAnchor, intent: ThreadIntent) -> Self {
        Self {
            mode: ComposerMode::NewThread { anchor, intent },
            body: String::new(),
            suggestion: String::new(),
            active_field: ComposerField::Body,
        }
    }

    pub fn reopen(thread_id: String) -> Self {
        Self {
            mode: ComposerMode::ReopenThread { thread_id },
            body: String::new(),
            suggestion: String::new(),
            active_field: ComposerField::Body,
        }
    }

    pub fn intent(&self) -> Option<ThreadIntent> {
        match &self.mode {
            ComposerMode::NewThread { intent, .. } => Some(*intent),
            ComposerMode::ReopenThread { .. } => None,
        }
    }

    pub fn is_suggestion(&self) -> bool {
        self.intent() == Some(ThreadIntent::Suggestion)
    }

    pub fn current_buffer_mut(&mut self) -> &mut String {
        if self.is_suggestion() && self.active_field == ComposerField::Suggestion {
            &mut self.suggestion
        } else {
            &mut self.body
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RailEntry {
    File(usize),
    MutedHeader(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffRow {
    HunkHeader {
        hunk_idx: usize,
        text: String,
    },
    Line {
        hunk_idx: usize,
        hunk_hash: String,
        kind: DiffLineKind,
        old_line: Option<u32>,
        new_line: Option<u32>,
        text: String,
    },
    ThreadHeader {
        thread_id: String,
    },
    ThreadBody {
        thread_id: String,
        text: String,
    },
    ThreadSuggestion {
        thread_id: String,
        text: String,
    },
    ThreadReply {
        thread_id: String,
        author: ReplyAuthor,
        round: u32,
        text: String,
    },
    EmptyNotice(String),
}

impl DiffRow {
    pub fn thread_id(&self) -> Option<&str> {
        match self {
            Self::ThreadHeader { thread_id }
            | Self::ThreadBody { thread_id, .. }
            | Self::ThreadSuggestion { thread_id, .. }
            | Self::ThreadReply { thread_id, .. } => Some(thread_id.as_str()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LaunchOptions {
    pub file: Option<String>,
    pub symbol: Option<String>,
    pub agent_block: Option<String>,
    pub scope: Option<DiffScope>,
}

pub struct App {
    pub repo: RepoContext,
    pub store: Store,
    pub state: ReviewState,
    pub diffs: Vec<FileDiff>,
    pub rex: Option<RexClient>,

    pub view_mode: ViewMode,
    pub focus: Focus,
    pub overlay: Overlay,
    pub composer: Option<ComposerState>,

    pub active_file_idx: usize,
    pub rail_index: usize,
    pub symbol_index: usize,
    pub diff_cursor: usize,

    pub show_muted: bool,
    pub show_unchanged_symbols: bool,
    pub brief_expanded: bool,
    pub rail_override: Option<bool>,
    pub last_width: u16,

    pub status_message: Option<String>,
    pub should_quit: bool,
    pub explicit_quit: bool,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl App {
    pub fn new(
        repo: RepoContext,
        store: Store,
        mut state: ReviewState,
        diffs: Vec<FileDiff>,
        rex: Option<RexClient>,
        initial_width: u16,
        launch: &LaunchOptions,
    ) -> Self {
        let is_narrow = initial_width < NARROW_WIDTH_THRESHOLD;
        store::recompute_drift(&mut state, &diffs);

        let mut app = Self {
            repo,
            store,
            state,
            diffs,
            rex,
            view_mode: ViewMode::SymbolTree,
            focus: if is_narrow {
                Focus::Main
            } else {
                Focus::FileRail
            },
            overlay: Overlay::None,
            composer: None,
            active_file_idx: 0,
            rail_index: 0,
            symbol_index: 0,
            diff_cursor: 0,
            show_muted: false,
            show_unchanged_symbols: false,
            brief_expanded: false,
            rail_override: None,
            last_width: initial_width,
            status_message: None,
            should_quit: false,
            explicit_quit: false,
        };

        app.select_initial_target(launch.file.as_deref(), launch.symbol.as_deref(), is_narrow);
        app
    }

    fn select_initial_target(
        &mut self,
        target_file: Option<&str>,
        target_symbol: Option<&str>,
        is_narrow: bool,
    ) {
        if let Some(file_arg) = target_file {
            if let Some(idx) = self.diffs.iter().position(|d| {
                d.path == file_arg
                    || d.path.ends_with(file_arg)
                    || file_arg.ends_with(&d.path)
            }) {
                if self.diffs[idx].muted {
                    self.show_muted = true;
                }
                self.active_file_idx = idx;
                self.sync_rail_to_active_file();
            }
        } else if let Some(first_normal) = self.diffs.iter().position(|d| !d.muted) {
            self.active_file_idx = first_normal;
            self.sync_rail_to_active_file();
        } else if !self.diffs.is_empty() {
            self.show_muted = true;
            self.active_file_idx = 0;
            self.sync_rail_to_active_file();
        }

        let has_symbols = self
            .active_file()
            .is_some_and(|f| !f.symbols.is_empty());

        if let Some(sym_arg) = target_symbol
            && let Some(file) = self.active_file()
            && let Some(sym_idx) = file
                .symbols
                .iter()
                .position(|s| s.id == sym_arg || s.name == sym_arg)
        {
            self.symbol_index = sym_idx;
            self.view_mode = ViewMode::SymbolDiff;
            self.focus = Focus::Main;
            self.diff_cursor = 0;
            return;
        }

        if has_symbols {
            self.view_mode = ViewMode::SymbolTree;
            self.select_first_changed_symbol();
        } else {
            self.view_mode = ViewMode::FullFileDiff;
        }

        if is_narrow {
            self.focus = Focus::Main;
        }
    }

    pub fn is_rail_visible(&self, width: u16) -> bool {
        match self.rail_override {
            Some(visible) => visible,
            None => width >= NARROW_WIDTH_THRESHOLD,
        }
    }

    pub fn on_resize(&mut self, width: u16) {
        let was_narrow = self.last_width < NARROW_WIDTH_THRESHOLD;
        let now_narrow = width < NARROW_WIDTH_THRESHOLD;
        self.last_width = width;
        if !self.is_rail_visible(width) && self.focus == Focus::FileRail {
            self.focus = Focus::Main;
        }
        if !was_narrow
            && now_narrow
            && self.rail_override.is_none()
            && self.active_file().is_some_and(|f| !f.symbols.is_empty())
            && self.view_mode == ViewMode::FullFileDiff
        {
            self.view_mode = ViewMode::SymbolTree;
        }
    }

    pub fn active_file(&self) -> Option<&FileDiff> {
        self.diffs.get(self.active_file_idx)
    }

    pub fn active_symbol(&self) -> Option<&SymbolNode> {
        let file = self.active_file()?;
        file.symbols.get(self.symbol_index)
    }

    pub fn visible_symbol_indices(&self) -> Vec<usize> {
        let Some(file) = self.active_file() else {
            return Vec::new();
        };
        if self.show_unchanged_symbols {
            return (0..file.symbols.len()).collect();
        }
        let changed: Vec<usize> = file
            .symbols
            .iter()
            .enumerate()
            .filter_map(|(i, s)| (s.change != SymbolChange::Unchanged).then_some(i))
            .collect();
        if changed.is_empty() {
            (0..file.symbols.len()).collect()
        } else {
            changed
        }
    }

    pub fn hidden_unchanged_symbol_count(&self) -> usize {
        if self.show_unchanged_symbols {
            return 0;
        }
        let Some(file) = self.active_file() else {
            return 0;
        };
        let changed_count = file
            .symbols
            .iter()
            .filter(|s| s.change != SymbolChange::Unchanged)
            .count();
        if changed_count == 0 {
            0
        } else {
            file.symbols.len().saturating_sub(changed_count)
        }
    }

    pub fn preview_diff_rows_for_active_symbol(&self) -> Vec<DiffRow> {
        let Some(file) = self.active_file() else {
            return Vec::new();
        };
        let Some(sym) = self.active_symbol() else {
            return Vec::new();
        };
        self.build_diff_rows_for(file, Some(sym))
    }

    pub fn rail_entries(&self) -> Vec<RailEntry> {
        let mut entries = Vec::new();
        let mut muted_indices = Vec::new();
        for (idx, diff) in self.diffs.iter().enumerate() {
            if diff.muted {
                muted_indices.push(idx);
            } else {
                entries.push(RailEntry::File(idx));
            }
        }
        if !muted_indices.is_empty() {
            entries.push(RailEntry::MutedHeader(muted_indices.len()));
            if self.show_muted {
                for idx in muted_indices {
                    entries.push(RailEntry::File(idx));
                }
            }
        }
        entries
    }

    fn sync_rail_to_active_file(&mut self) {
        let entries = self.rail_entries();
        if let Some(pos) = entries
            .iter()
            .position(|e| matches!(e, RailEntry::File(idx) if *idx == self.active_file_idx))
        {
            self.rail_index = pos;
        } else {
            self.rail_index = 0;
        }
    }

    fn select_first_changed_symbol(&mut self) {
        if let Some(file) = self.active_file() {
            if let Some(pos) = file
                .symbols
                .iter()
                .position(|s| s.change != SymbolChange::Unchanged)
            {
                self.symbol_index = pos;
            } else {
                self.symbol_index = 0;
            }
        } else {
            self.symbol_index = 0;
        }
    }

    pub fn threads_for_file(&self, path: &str) -> Vec<&ReviewThread> {
        self.state
            .threads
            .iter()
            .filter(|t| t.anchor.file == path)
            .collect()
    }

    pub fn threads_for_symbol(&self, path: &str, sym: &SymbolNode) -> Vec<&ReviewThread> {
        self.state
            .threads
            .iter()
            .filter(|t| {
                t.anchor.file == path
                    && (t.anchor.symbol_path.as_deref() == Some(sym.id.as_str())
                        || (t.anchor.start_line >= sym.start_line
                            && t.anchor.start_line <= sym.end_line))
            })
            .collect()
    }

    pub fn review_progress(&self) -> (usize, usize, u8) {
        let mut total = 0usize;
        let mut reviewed = 0usize;
        for file in &self.diffs {
            if file.muted {
                continue;
            }
            let changed_syms: Vec<&SymbolNode> = file
                .symbols
                .iter()
                .filter(|s| s.change != SymbolChange::Unchanged)
                .collect();
            if !changed_syms.is_empty() {
                for sym in changed_syms {
                    total += 1;
                    let key = review_key(&file.path, Some(&sym.id));
                    if self.state.is_reviewed(&key, &sym.span_hash) {
                        reviewed += 1;
                    }
                }
            } else {
                total += 1;
                let key = review_key(&file.path, None);
                if self.state.is_reviewed(&key, &file.file_sha) {
                    reviewed += 1;
                }
            }
        }
        let pct = (reviewed * 100)
            .checked_div(total)
            .map_or(100, |v| v.min(100) as u8);
        (reviewed, total, pct)
    }

    pub fn is_file_reviewed(&self, file: &FileDiff) -> bool {
        let changed_syms: Vec<&SymbolNode> = file
            .symbols
            .iter()
            .filter(|s| s.change != SymbolChange::Unchanged)
            .collect();
        if !changed_syms.is_empty() {
            changed_syms.iter().all(|sym| {
                let key = review_key(&file.path, Some(&sym.id));
                self.state.is_reviewed(&key, &sym.span_hash)
            })
        } else {
            let key = review_key(&file.path, None);
            self.state.is_reviewed(&key, &file.file_sha)
        }
    }

    pub fn diff_rows(&self) -> Vec<DiffRow> {
        let Some(file) = self.active_file() else {
            return vec![DiffRow::EmptyNotice(format!(
                "No changed files in `{}` scope. Press Shift+Tab or v to change scope.",
                self.state.scope.label()
            ))];
        };

        let symbol_filter = if self.view_mode == ViewMode::SymbolDiff {
            self.active_symbol()
        } else {
            None
        };
        self.build_diff_rows_for(file, symbol_filter)
    }

    fn build_diff_rows_for(&self, file: &FileDiff, symbol_filter: Option<&SymbolNode>) -> Vec<DiffRow> {
        if file.binary {
            return vec![DiffRow::EmptyNotice(format!(
                "Binary file `{}` ({}).",
                file.path,
                file.status.code()
            ))];
        }

        let matching_threads: Vec<&ReviewThread> = match symbol_filter {
            Some(sym) => self.threads_for_symbol(&file.path, sym),
            None => self.threads_for_file(&file.path),
        };

        let mut placed_thread_ids: Vec<&str> = Vec::new();
        let mut rows = Vec::new();

        for (hunk_idx, hunk) in file.hunks.iter().enumerate() {
            if let Some(sym) = symbol_filter
                && !hunk_overlaps_symbol(hunk, sym)
            {
                continue;
            }

            rows.push(DiffRow::HunkHeader {
                hunk_idx,
                text: hunk.header.clone(),
            });

            for line in &hunk.lines {
                if let Some(sym) = symbol_filter {
                    let line_no = line.new_line.or(line.old_line).unwrap_or(0);
                    let margin = 2u32;
                    let lo = sym.start_line.saturating_sub(margin);
                    let hi = sym.end_line.saturating_add(margin);
                    if line_no != 0 && (line_no < lo || line_no > hi) {
                        continue;
                    }
                }

                let anchor_ln = line.new_line.or(line.old_line);
                rows.push(DiffRow::Line {
                    hunk_idx,
                    hunk_hash: hunk.hash.clone(),
                    kind: line.kind,
                    old_line: line.old_line,
                    new_line: line.new_line,
                    text: line.text.clone(),
                });

                if let Some(ln) = anchor_ln {
                    for thread in &matching_threads {
                        if !placed_thread_ids.contains(&thread.id.as_str())
                            && thread.anchor.end_line == ln
                        {
                            placed_thread_ids.push(thread.id.as_str());
                            push_thread_rows(&mut rows, thread);
                        }
                    }
                }
            }
        }

        if rows.is_empty() {
            if let Some(sym) = symbol_filter {
                rows.push(DiffRow::EmptyNotice(format!(
                    "No diff hunks overlap `{}` (L{}–{}). Press Esc for Symbol Tree or 3 for Full Diff.",
                    sym.id, sym.start_line, sym.end_line
                )));
            } else {
                rows.push(DiffRow::EmptyNotice(format!(
                    "No diff hunks in `{}`.",
                    file.path
                )));
            }
        }

        // Append any threads whose anchored line did not appear in the visible hunks.
        for thread in &matching_threads {
            if !placed_thread_ids.contains(&thread.id.as_str()) {
                placed_thread_ids.push(thread.id.as_str());
                push_thread_rows(&mut rows, thread);
            }
        }

        rows
    }

    pub fn build_osc7501_report(&self) -> ProgramStatusReport {
        let (reviewed, total, progress) = self.review_progress();
        let needs_human = self
            .state
            .threads
            .iter()
            .filter(|t| t.status == ThreadStatus::NeedsHuman)
            .count();
        let waiting_agent = self
            .state
            .threads
            .iter()
            .filter(|t| {
                matches!(
                    t.status,
                    ThreadStatus::Sent | ThreadStatus::InProgress | ThreadStatus::Queued
                )
            })
            .count();
        let open_threads = self
            .state
            .threads
            .iter()
            .filter(|t| t.status != ThreadStatus::Resolved)
            .count();

        let (state, kind, msg) = if needs_human > 0 {
            (
                Osc7501State::Blocked,
                Some(Osc7501BlockedKind::Question),
                format!("{needs_human} thread(s) need human decision"),
            )
        } else if waiting_agent > 0 {
            (
                Osc7501State::Working,
                None,
                format!("Waiting on agent ({waiting_agent} active thread(s))"),
            )
        } else if total > 0 && reviewed == total && open_threads == 0 {
            (
                Osc7501State::Done,
                None,
                format!("Review complete ({reviewed}/{total})"),
            )
        } else {
            (
                Osc7501State::Working,
                None,
                format!("Reviewing ({reviewed}/{total}, {open_threads} open thread(s))"),
            )
        };

        let title = self
            .active_file()
            .map(|f| format!("Rex Scope · {}", f.path))
            .unwrap_or_else(|| "Rex Scope".to_string());

        ProgramStatusReport {
            state,
            id: Some(self.state.id.as_str().to_string()),
            kind,
            progress: Some(progress),
            app: Some("rex-scope".to_string()),
            title: Some(title),
            msg: Some(msg),
        }
    }

    pub fn build_osc7577_argv(&self) -> Vec<String> {
        let mut argv = vec![
            "rex-scope".to_string(),
            "view".to_string(),
            "--review".to_string(),
            self.state.id.as_str().to_string(),
            "--cwd".to_string(),
            self.state.repo_root.clone(),
        ];
        if let Some(file) = self.active_file() {
            argv.push("--file".to_string());
            argv.push(file.path.clone());
        }
        argv
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }

        // Ctrl+C quits immediately (non-explicit quit -> does NOT clear OSC 7577 resume).
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }

        if self.composer.is_some() {
            self.handle_composer_key(key);
            return;
        }

        match self.overlay.clone() {
            Overlay::Help => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q')) {
                    self.overlay = Overlay::None;
                }
                return;
            }
            Overlay::Threads { selected } => {
                self.handle_threads_overlay_key(key, selected);
                return;
            }
            Overlay::None => {}
        }

        match key.code {
            KeyCode::Char('q') => {
                self.explicit_quit = true;
                self.should_quit = true;
            }
            KeyCode::Char('?') => {
                self.overlay = Overlay::Help;
            }
            KeyCode::Char('d') => {
                self.overlay = Overlay::Threads { selected: 0 };
            }
            KeyCode::Char('b') => {
                if self.state.brief.is_some() {
                    self.brief_expanded = !self.brief_expanded;
                } else {
                    self.status_message =
                        Some("No agent brief attached yet (`rex-scope brief --summary ...`).".into());
                }
            }
            KeyCode::Char('z') => {
                let current = self.is_rail_visible(self.last_width);
                let next = !current;
                self.rail_override = Some(next);
                if !next && self.focus == Focus::FileRail {
                    self.focus = Focus::Main;
                }
            }
            KeyCode::Char('M') => {
                self.show_muted = !self.show_muted;
                let max = self.rail_entries().len().saturating_sub(1);
                self.rail_index = self.rail_index.min(max);
            }
            KeyCode::Char('u') => {
                self.show_unchanged_symbols = !self.show_unchanged_symbols;
                let vis = self.visible_symbol_indices();
                if !vis.contains(&self.symbol_index)
                    && let Some(&first) = vis.first()
                {
                    self.symbol_index = first;
                }
            }
            KeyCode::Char('1') => {
                if self.active_file().is_some_and(|f| !f.symbols.is_empty()) {
                    self.view_mode = ViewMode::SymbolTree;
                    self.focus = Focus::Main;
                } else {
                    self.status_message = Some("No symbols extracted for this file.".into());
                }
            }
            KeyCode::Char('2') => {
                if self.active_symbol().is_some() {
                    self.view_mode = ViewMode::SymbolDiff;
                    self.diff_cursor = 0;
                    self.focus = Focus::Main;
                } else {
                    self.status_message = Some("No symbol selected to diff.".into());
                }
            }
            KeyCode::Char('3') => {
                self.view_mode = ViewMode::FullFileDiff;
                self.diff_cursor = 0;
                self.focus = Focus::Main;
            }
            KeyCode::Tab => {
                if self.is_rail_visible(self.last_width) {
                    self.focus = match self.focus {
                        Focus::FileRail => Focus::Main,
                        Focus::Main => Focus::FileRail,
                    };
                } else {
                    self.toggle_narrow_view();
                }
            }
            KeyCode::BackTab | KeyCode::Char('v') => {
                self.cycle_scope();
            }
            KeyCode::Char('[') => self.step_active_file(-1),
            KeyCode::Char(']') => self.step_active_file(1),
            KeyCode::Char('j') | KeyCode::Down => self.move_cursor(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_cursor(-1),
            KeyCode::Char('g') => self.move_cursor_top(),
            KeyCode::Char('G') => self.move_cursor_bottom(),
            KeyCode::Enter => self.handle_enter(),
            KeyCode::Esc => {
                if self.view_mode == ViewMode::SymbolDiff {
                    self.view_mode = ViewMode::SymbolTree;
                } else if self.focus == Focus::Main && self.is_rail_visible(self.last_width) {
                    self.focus = Focus::FileRail;
                }
            }
            KeyCode::Char(' ') => self.toggle_reviewed(),
            KeyCode::Char('c') => self.open_new_composer(ThreadIntent::Fix),
            KeyCode::Char('x') => self.open_new_composer(ThreadIntent::Explain),
            KeyCode::Char('a') => self.resolve_active_thread(),
            KeyCode::Char('A') => self.apply_active_suggestion(),
            KeyCode::Char('R') => self.open_reopen_composer(),
            KeyCode::Char('s') => self.dispatch_pending_threads(false),
            KeyCode::Char('S') => self.dispatch_pending_threads(true),
            KeyCode::Char('o') => self.sync_viewer_active_file(),
            KeyCode::Char('r') => self.reload_all(true),
            _ => {}
        }
    }

    fn toggle_narrow_view(&mut self) {
        let has_symbols = self.active_file().is_some_and(|f| !f.symbols.is_empty());
        self.view_mode = match self.view_mode {
            ViewMode::SymbolTree => ViewMode::FullFileDiff,
            ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
                if has_symbols {
                    ViewMode::SymbolTree
                } else {
                    ViewMode::FullFileDiff
                }
            }
        };
        self.diff_cursor = 0;
    }

    fn handle_composer_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.composer = None;
                self.status_message = Some("Cancelled comment.".into());
            }
            KeyCode::Tab => {
                if let Some(comp) = self.composer.as_mut()
                    && let ComposerMode::NewThread { intent, .. } = &mut comp.mode
                {
                    *intent = intent.cycle();
                    if *intent != ThreadIntent::Suggestion {
                        comp.active_field = ComposerField::Body;
                    }
                }
            }
            KeyCode::Down => {
                if let Some(comp) = self.composer.as_mut()
                    && comp.is_suggestion()
                {
                    comp.active_field = ComposerField::Suggestion;
                }
            }
            KeyCode::Up => {
                if let Some(comp) = self.composer.as_mut()
                    && comp.is_suggestion()
                {
                    comp.active_field = ComposerField::Body;
                }
            }
            KeyCode::Backspace => {
                if let Some(comp) = self.composer.as_mut() {
                    comp.current_buffer_mut().pop();
                }
            }
            KeyCode::Enter => {
                self.submit_composer();
            }
            KeyCode::Char(ch) => {
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && let Some(comp) = self.composer.as_mut()
                {
                    comp.current_buffer_mut().push(ch);
                }
            }
            _ => {}
        }
    }

    fn submit_composer(&mut self) {
        let Some(comp) = self.composer.take() else {
            return;
        };
        let body = comp.body.trim().to_string();
        if body.is_empty() {
            self.status_message = Some("Empty comment discarded.".into());
            return;
        }

        match comp.mode {
            ComposerMode::NewThread { anchor, intent } => {
                let suggestion = if intent == ThreadIntent::Suggestion
                    && !comp.suggestion.trim().is_empty()
                {
                    Some(comp.suggestion)
                } else {
                    None
                };
                let tid = store::add_thread(&mut self.state, anchor, intent, body, suggestion);
                match self.store.save(&self.state) {
                    Ok(()) => {
                        self.status_message = Some(format!(
                            "Saved draft {tid} [{}] — press `s` to dispatch.",
                            intent.label()
                        ));
                    }
                    Err(e) => {
                        self.status_message = Some(format!("Failed to save thread: {e}"));
                    }
                }
            }
            ComposerMode::ReopenThread { thread_id } => {
                match store::reopen_thread(&mut self.state, &thread_id, body) {
                    Ok(()) => match self.store.save(&self.state) {
                        Ok(()) => {
                            self.status_message = Some(format!(
                                "Reopened {thread_id} — press `s` to send follow-up."
                            ));
                        }
                        Err(e) => {
                            self.status_message = Some(format!("Failed to save reopen: {e}"));
                        }
                    },
                    Err(e) => {
                        self.status_message = Some(format!("Cannot reopen {thread_id}: {e}"));
                    }
                }
            }
        }
    }

    fn handle_threads_overlay_key(&mut self, key: KeyEvent, selected: usize) {
        let count = self.state.threads.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('d') | KeyCode::Char('q') => {
                self.overlay = Overlay::None;
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if count > 0 {
                    self.overlay = Overlay::Threads {
                        selected: (selected + 1).min(count - 1),
                    };
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.overlay = Overlay::Threads {
                    selected: selected.saturating_sub(1),
                };
            }
            KeyCode::Enter => {
                if let Some(thread) = self.state.threads.get(selected).cloned() {
                    self.overlay = Overlay::None;
                    self.jump_to_thread(&thread);
                }
            }
            KeyCode::Char('a') => {
                if let Some(tid) = self
                    .state
                    .threads
                    .get(selected)
                    .map(|t| t.id.as_str().to_string())
                    && store::resolve_thread(&mut self.state, &tid).is_ok()
                {
                    let _ = self.store.save(&self.state);
                    self.status_message = Some(format!("Resolved {tid}."));
                }
            }
            KeyCode::Char('R') => {
                if let Some(tid) = self.state.threads.get(selected).map(|t| t.id.as_str().to_string()) {
                    self.overlay = Overlay::None;
                    self.composer = Some(ComposerState::reopen(tid));
                }
            }
            _ => {}
        }
    }

    pub fn jump_to_thread(&mut self, thread: &ReviewThread) {
        if let Some(idx) = self.diffs.iter().position(|d| d.path == thread.anchor.file) {
            if self.diffs[idx].muted {
                self.show_muted = true;
            }
            self.active_file_idx = idx;
            self.sync_rail_to_active_file();

            if let Some(sym_path) = thread.anchor.symbol_path.as_deref()
                && let Some(sym_idx) = self.diffs[idx]
                    .symbols
                    .iter()
                    .position(|s| s.id == sym_path)
            {
                self.symbol_index = sym_idx;
                self.view_mode = ViewMode::SymbolDiff;
            } else {
                self.view_mode = ViewMode::FullFileDiff;
            }

            let rows = self.diff_rows();
            if let Some(row_idx) = rows
                .iter()
                .position(|r| r.thread_id() == Some(thread.id.as_str()))
            {
                self.diff_cursor = row_idx;
            } else {
                self.diff_cursor = 0;
            }
            self.focus = Focus::Main;
            self.status_message = Some(format!(
                "Jumped to {} ({}:{})",
                thread.id, thread.anchor.file, thread.anchor.start_line
            ));
        } else {
            self.status_message = Some(format!(
                "File `{}` not in current diff scope.",
                thread.anchor.file
            ));
        }
    }

    fn move_cursor(&mut self, delta: isize) {
        match self.focus {
            Focus::FileRail => {
                let len = self.rail_entries().len();
                if len == 0 {
                    return;
                }
                self.rail_index = apply_delta(self.rail_index, delta, len);
                if let Some(RailEntry::File(file_idx)) = self.rail_entries().get(self.rail_index).copied() {
                    self.select_file_by_idx(file_idx);
                }
            }
            Focus::Main => match self.view_mode {
                ViewMode::SymbolTree => {
                    let vis = self.visible_symbol_indices();
                    if !vis.is_empty() {
                        let cur_pos = vis
                            .iter()
                            .position(|&i| i == self.symbol_index)
                            .unwrap_or(0);
                        let next_pos = apply_delta(cur_pos, delta, vis.len());
                        self.symbol_index = vis[next_pos];
                    }
                }
                ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
                    let len = self.diff_rows().len();
                    if len > 0 {
                        self.diff_cursor = apply_delta(self.diff_cursor, delta, len);
                    }
                }
            },
        }
    }

    fn move_cursor_top(&mut self) {
        match self.focus {
            Focus::FileRail => {
                self.rail_index = 0;
                if let Some(RailEntry::File(file_idx)) = self.rail_entries().first().copied() {
                    self.select_file_by_idx(file_idx);
                }
            }
            Focus::Main => match self.view_mode {
                ViewMode::SymbolTree => {
                    if let Some(&first) = self.visible_symbol_indices().first() {
                        self.symbol_index = first;
                    }
                }
                ViewMode::SymbolDiff | ViewMode::FullFileDiff => self.diff_cursor = 0,
            },
        }
    }

    fn move_cursor_bottom(&mut self) {
        match self.focus {
            Focus::FileRail => {
                let entries = self.rail_entries();
                if !entries.is_empty() {
                    self.rail_index = entries.len() - 1;
                    if let Some(RailEntry::File(file_idx)) = entries.get(self.rail_index).copied() {
                        self.select_file_by_idx(file_idx);
                    }
                }
            }
            Focus::Main => match self.view_mode {
                ViewMode::SymbolTree => {
                    if let Some(&last) = self.visible_symbol_indices().last() {
                        self.symbol_index = last;
                    }
                }
                ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
                    let len = self.diff_rows().len();
                    self.diff_cursor = len.saturating_sub(1);
                }
            },
        }
    }

    fn step_active_file(&mut self, delta: isize) {
        if self.diffs.is_empty() {
            return;
        }
        let next = apply_delta(self.active_file_idx, delta, self.diffs.len());
        if self.diffs[next].muted {
            self.show_muted = true;
        }
        self.select_file_by_idx(next);
        self.sync_rail_to_active_file();
    }

    fn select_file_by_idx(&mut self, file_idx: usize) {
        if self.active_file_idx == file_idx {
            return;
        }
        self.active_file_idx = file_idx;
        self.diff_cursor = 0;
        let has_symbols = self.active_file().is_some_and(|f| !f.symbols.is_empty());
        if has_symbols {
            self.select_first_changed_symbol();
            if self.view_mode == ViewMode::SymbolDiff || self.last_width < NARROW_WIDTH_THRESHOLD {
                self.view_mode = ViewMode::SymbolTree;
            }
        } else {
            self.symbol_index = 0;
            self.view_mode = ViewMode::FullFileDiff;
        }
    }

    fn handle_enter(&mut self) {
        match self.focus {
            Focus::FileRail => {
                let entries = self.rail_entries();
                match entries.get(self.rail_index).copied() {
                    Some(RailEntry::MutedHeader(_)) => {
                        self.show_muted = !self.show_muted;
                    }
                    Some(RailEntry::File(file_idx)) => {
                        self.select_file_by_idx(file_idx);
                        self.focus = Focus::Main;
                    }
                    None => {}
                }
            }
            Focus::Main => {
                if self.view_mode == ViewMode::SymbolTree && self.active_symbol().is_some() {
                    self.view_mode = ViewMode::SymbolDiff;
                    self.diff_cursor = 0;
                }
            }
        }
    }

    fn toggle_reviewed(&mut self) {
        let Some(file) = self.active_file().cloned() else {
            return;
        };

        let (key, hash, label) = match self.view_mode {
            ViewMode::SymbolTree | ViewMode::SymbolDiff => {
                if let Some(sym) = file.symbols.get(self.symbol_index) {
                    (
                        review_key(&file.path, Some(&sym.id)),
                        sym.span_hash.clone(),
                        sym.id.clone(),
                    )
                } else {
                    (
                        review_key(&file.path, None),
                        file.file_sha.clone(),
                        file.path.clone(),
                    )
                }
            }
            ViewMode::FullFileDiff => (
                review_key(&file.path, None),
                file.file_sha.clone(),
                file.path.clone(),
            ),
        };

        let now_reviewed = if self.state.is_reviewed(&key, &hash) {
            self.state.unmark_reviewed(&key);
            false
        } else {
            self.state.mark_reviewed(key, hash);
            true
        };

        match self.store.save(&self.state) {
            Ok(()) => {
                self.status_message = Some(if now_reviewed {
                    format!("Marked `{label}` reviewed.")
                } else {
                    format!("Unmarked `{label}`.")
                });
            }
            Err(e) => {
                self.status_message = Some(format!("Failed to persist review mark: {e}"));
            }
        }
    }

    fn build_anchor_at_cursor(&self) -> Option<ThreadAnchor> {
        let file = self.active_file()?;
        match self.view_mode {
            ViewMode::SymbolTree => {
                if let Some(sym) = self.active_symbol() {
                    let hunk_hash = file
                        .hunks
                        .iter()
                        .find(|h| hunk_overlaps_symbol(h, sym))
                        .map(|h| h.hash.clone())
                        .unwrap_or_else(|| sym.span_hash.clone());
                    Some(ThreadAnchor {
                        file: file.path.clone(),
                        symbol_path: Some(sym.id.clone()),
                        start_line: sym.start_line,
                        end_line: sym.end_line,
                        hunk_hash,
                        snippet: sym.signature.clone(),
                        file_sha: Some(file.file_sha.clone()),
                    })
                } else {
                    Some(ThreadAnchor {
                        file: file.path.clone(),
                        symbol_path: None,
                        start_line: 1,
                        end_line: 1,
                        hunk_hash: file.file_sha.clone(),
                        snippet: String::new(),
                        file_sha: Some(file.file_sha.clone()),
                    })
                }
            }
            ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
                let rows = self.diff_rows();
                if let Some(DiffRow::Line {
                    hunk_hash,
                    old_line,
                    new_line,
                    text,
                    ..
                }) = rows.get(self.diff_cursor)
                {
                    let ln = (*new_line).or(*old_line).unwrap_or(1);
                    let sym_path = if self.view_mode == ViewMode::SymbolDiff {
                        self.active_symbol().map(|s| s.id.clone())
                    } else {
                        find_containing_symbol(file, ln).map(|s| s.id.clone())
                    };
                    Some(ThreadAnchor {
                        file: file.path.clone(),
                        symbol_path: sym_path,
                        start_line: ln,
                        end_line: ln,
                        hunk_hash: hunk_hash.clone(),
                        snippet: text.clone(),
                        file_sha: Some(file.file_sha.clone()),
                    })
                } else if let Some(sym) = self.active_symbol() {
                    Some(ThreadAnchor {
                        file: file.path.clone(),
                        symbol_path: Some(sym.id.clone()),
                        start_line: sym.start_line,
                        end_line: sym.end_line,
                        hunk_hash: sym.span_hash.clone(),
                        snippet: sym.signature.clone(),
                        file_sha: Some(file.file_sha.clone()),
                    })
                } else {
                    Some(ThreadAnchor {
                        file: file.path.clone(),
                        symbol_path: None,
                        start_line: 1,
                        end_line: 1,
                        hunk_hash: file.file_sha.clone(),
                        snippet: String::new(),
                        file_sha: Some(file.file_sha.clone()),
                    })
                }
            }
        }
    }

    fn open_new_composer(&mut self, intent: ThreadIntent) {
        let Some(anchor) = self.build_anchor_at_cursor() else {
            self.status_message = Some("No file selected to comment on.".into());
            return;
        };
        self.composer = Some(ComposerState::new_thread(anchor, intent));
    }

    fn thread_at_cursor(&self) -> Option<&ReviewThread> {
        let file = self.active_file()?;
        match self.view_mode {
            ViewMode::SymbolTree => {
                if let Some(sym) = self.active_symbol() {
                    self.threads_for_symbol(&file.path, sym)
                        .into_iter()
                        .find(|t| t.status != ThreadStatus::Resolved)
                        .or_else(|| self.threads_for_symbol(&file.path, sym).into_iter().next())
                } else {
                    self.threads_for_file(&file.path).into_iter().next()
                }
            }
            ViewMode::SymbolDiff | ViewMode::FullFileDiff => {
                let rows = self.diff_rows();
                if let Some(row) = rows.get(self.diff_cursor) {
                    if let Some(tid) = row.thread_id() {
                        return self.state.threads.iter().find(|t| t.id.as_str() == tid);
                    }
                    if let DiffRow::Line {
                        old_line, new_line, ..
                    } = row
                        && let Some(ln) = (*new_line).or(*old_line)
                        && let Some(t) = self.state.threads.iter().find(|t| {
                            t.anchor.file == file.path
                                && ln >= t.anchor.start_line
                                && ln <= t.anchor.end_line
                        })
                    {
                        return Some(t);
                    }
                }
                if self.view_mode == ViewMode::SymbolDiff
                    && let Some(sym) = self.active_symbol()
                {
                    return self
                        .threads_for_symbol(&file.path, sym)
                        .into_iter()
                        .find(|t| t.status != ThreadStatus::Resolved)
                        .or_else(|| self.threads_for_symbol(&file.path, sym).into_iter().next());
                }
                self.threads_for_file(&file.path)
                    .into_iter()
                    .find(|t| t.status != ThreadStatus::Resolved)
            }
        }
    }

    fn resolve_active_thread(&mut self) {
        let Some(tid) = self.thread_at_cursor().map(|t| t.id.as_str().to_string()) else {
            self.status_message = Some("No thread at cursor to resolve.".into());
            return;
        };
        match store::resolve_thread(&mut self.state, &tid) {
            Ok(()) => match self.store.save(&self.state) {
                Ok(()) => self.status_message = Some(format!("Resolved {tid}.")),
                Err(e) => self.status_message = Some(format!("Failed to save resolve: {e}")),
            },
            Err(e) => self.status_message = Some(format!("Failed to resolve {tid}: {e}")),
        }
    }

    fn apply_active_suggestion(&mut self) {
        let Some(thread) = self.thread_at_cursor().cloned() else {
            self.status_message = Some("No thread at cursor.".into());
            return;
        };
        if thread.intent != ThreadIntent::Suggestion || thread.suggestion.is_none() {
            self.status_message = Some(format!(
                "Thread {} has no local suggestion replacement to apply.",
                thread.id
            ));
            return;
        }
        if let Err(e) = store::apply_suggestion_to_file(&self.repo.root, &thread) {
            self.status_message = Some(format!("Failed to apply suggestion {}: {e}", thread.id));
            return;
        }
        if let Some(t) = self.state.threads.iter_mut().find(|t| t.id == thread.id) {
            t.status = ThreadStatus::Resolved;
            t.drift = Some(LineDrift::AppliedLocally);
        }
        if let Err(e) = self.store.save(&self.state) {
            self.status_message = Some(format!("Applied file change, but failed saving state: {e}"));
            return;
        }
        self.reload_all(false);
        self.status_message = Some(format!(
            "Applied suggestion {} locally and marked resolved.",
            thread.id
        ));
    }

    fn open_reopen_composer(&mut self) {
        let Some(thread) = self.thread_at_cursor() else {
            self.status_message = Some("No thread at cursor to reopen.".into());
            return;
        };
        if !matches!(
            thread.status,
            ThreadStatus::Addressed
                | ThreadStatus::Explained
                | ThreadStatus::NeedsHuman
                | ThreadStatus::Resolved
        ) {
            self.status_message = Some(format!(
                "Thread {} is `{}` — only addressed/explained/needs_human threads can be reopened.",
                thread.id,
                thread.status.label()
            ));
            return;
        }
        self.composer = Some(ComposerState::reopen(thread.id.as_str().to_string()));
    }

    fn resolve_agent_block(&mut self) -> Option<String> {
        if let Some(id) = self.state.rex.agent_block_id.clone() {
            return Some(id);
        }
        let rex = self.rex.as_ref()?;
        let panes = rex.list_agent_panes().ok()?;
        let self_block = rex.current_block.as_deref();
        let chosen = panes
            .iter()
            .find(|p| {
                Some(p.block_id.as_str()) != self_block
                    && p.cwd
                        .as_deref()
                        .is_some_and(|c| c.starts_with(&self.state.repo_root))
            })
            .or_else(|| {
                panes
                    .iter()
                    .find(|p| Some(p.block_id.as_str()) != self_block)
            })?;
        self.state.rex.agent_block_id = Some(chosen.block_id.clone());
        let _ = self.store.save(&self.state);
        Some(chosen.block_id.clone())
    }

    fn dispatch_pending_threads(&mut self, submit: bool) {
        let pending_ids: Vec<ThreadId> = self
            .state
            .threads
            .iter()
            .filter(|t| t.status.is_pending_send())
            .map(|t| t.id.clone())
            .collect();
        if pending_ids.is_empty() {
            self.status_message = Some("No draft or reopened threads to dispatch.".into());
            return;
        }

        // Capture a VCS snapshot and advance round for Round Interdiff.
        if let Ok(ref_id) = vcs::capture_snapshot(&self.repo) {
            self.state.snapshots.push(RoundSnapshot {
                round: self.state.round,
                ref_id,
                created_at: unix_now(),
            });
        }
        self.state.round += 1;

        let pending_refs: Vec<&ReviewThread> = self
            .state
            .threads
            .iter()
            .filter(|t| pending_ids.contains(&t.id))
            .collect();
        let prompt = agent::build_dispatch_prompt(&self.state, &pending_refs, DispatchMode::Auto);
        let count = pending_ids.len();

        let agent_block = self.resolve_agent_block();
        if let (Some(rex), Some(block_id)) = (self.rex.as_ref(), agent_block) {
            match rex.agent_status(&block_id) {
                Ok(AgentActivity::Working | AgentActivity::Blocked) => {
                    store::mark_threads_sent(&mut self.state, &pending_ids, true);
                    let _ = self.store.save(&self.state);
                    self.status_message = Some(format!(
                        "Agent busy — queued {count} thread(s) until idle"
                    ));
                    return;
                }
                _ => {
                    if let Err(e) = rex.send_to_block(&block_id, &prompt, submit) {
                        self.status_message = Some(format!("Failed to send to Rex pane: {e}"));
                        return;
                    }
                    store::mark_threads_sent(&mut self.state, &pending_ids, false);
                    let _ = self.store.save(&self.state);
                    self.status_message = Some(if submit {
                        format!("Sent & submitted {count} thread(s) to agent ({block_id}).")
                    } else {
                        format!(
                            "Pasted {count} thread(s) to agent ({block_id}) — press Shift+S to auto-submit."
                        )
                    });
                    return;
                }
            }
        }

        // Fallback when not running paired with a Rex agent pane: copy prompt to clipboard.
        match RexClient::copy_to_clipboard(&prompt) {
            Ok(()) => {
                store::mark_threads_sent(&mut self.state, &pending_ids, false);
                let _ = self.store.save(&self.state);
                self.status_message = Some(format!(
                    "No Rex agent pane — copied {count} thread(s) prompt to clipboard."
                ));
            }
            Err(e) => {
                self.status_message = Some(format!(
                    "No Rex agent pane and clipboard copy failed: {e}"
                ));
            }
        }
    }

    fn sync_viewer_active_file(&mut self) {
        let Some(file) = self.active_file() else {
            self.status_message = Some("No active file to open in Rex viewer.".into());
            return;
        };
        let abs = self.repo.root.join(&file.path);
        let abs_str = abs.to_string_lossy().into_owned();
        if let (Some(rex), Some(viewer_id)) = (
            self.rex.as_ref(),
            self.state.rex.viewer_block_id.as_deref(),
        ) {
            match rex.sync_viewer(viewer_id, &abs_str) {
                Ok(()) => {
                    self.status_message = Some(format!("Synced `{}` to Rex viewer.", file.path));
                }
                Err(e) => {
                    self.status_message = Some(format!("Failed syncing Rex viewer: {e}"));
                }
            }
        } else {
            self.status_message = Some(
                "No Rex viewer block linked — open one via Rex action `Open Rex File Viewer` (scope/v)."
                    .into(),
            );
        }
    }

    fn cycle_scope(&mut self) {
        let has_interdiff = self.state.latest_snapshot().is_some();
        self.state.scope = self.state.scope.next(has_interdiff);
        let _ = self.store.save(&self.state);
        self.reload_all(false);
        self.status_message = Some(format!("Diff scope: {}", self.state.scope.label()));
    }

    pub fn reload_all(&mut self, harvest_replies: bool) {
        let prev_path = self.active_file().map(|f| f.path.clone());

        if let Ok(fresh_state) = self.store.load_by_id(self.state.id.as_str()) {
            // Preserve local scope/link changes if the disk file matches, otherwise adopt disk updates (brief/replies).
            self.state = fresh_state;
        }

        let snapshot_ref = self.state.latest_snapshot().map(|s| s.ref_id.as_str());
        match vcs::load_diffs(
            &self.repo,
            self.state.scope,
            self.state.base_ref.as_deref(),
            snapshot_ref,
        ) {
            Ok(diffs) => {
                self.diffs = diffs;
            }
            Err(e) => {
                self.status_message = Some(format!("Diff reload error: {e}"));
                return;
            }
        }

        store::recompute_drift(&mut self.state, &self.diffs);

        let mut harvested = 0usize;
        if harvest_replies
            && let (Some(rex), Some(block_id)) = (
                self.rex.as_ref(),
                self.state.rex.agent_block_id.clone(),
            )
            && let Ok(captured) = rex.capture_block(&block_id, 250)
        {
            harvested = apply_harvested_replies(&mut self.state, &self.diffs, &captured);
        }

        let _ = self.store.save(&self.state);

        // Restore active file selection if still present.
        if let Some(prev) = prev_path
            && let Some(idx) = self.diffs.iter().position(|d| d.path == prev)
        {
            self.active_file_idx = idx;
        } else if self.active_file_idx >= self.diffs.len() {
            self.active_file_idx = 0;
        }
        self.sync_rail_to_active_file();

        let sym_len = self.active_file().map_or(0, |f| f.symbols.len());
        if sym_len == 0 {
            self.symbol_index = 0;
            if self.view_mode != ViewMode::FullFileDiff {
                self.view_mode = ViewMode::FullFileDiff;
            }
        } else if self.symbol_index >= sym_len {
            self.symbol_index = sym_len - 1;
        }

        let row_len = self.diff_rows().len();
        if row_len > 0 && self.diff_cursor >= row_len {
            self.diff_cursor = row_len - 1;
        }

        if harvested > 0 {
            self.status_message = Some(format!(
                "Reloaded diffs & harvested {harvested} fallback reply(ies)."
            ));
        } else if harvest_replies {
            self.status_message = Some("Reloaded diffs and review state.".into());
        }
    }
}

pub fn apply_harvested_replies(
    state: &mut ReviewState,
    diffs: &[FileDiff],
    captured: &str,
) -> usize {
    let parsed = agent::parse_scrollback_replies(captured);
    let mut applied = 0usize;
    for reply in parsed {
        let Some(thread) = state
            .threads
            .iter()
            .find(|t| t.id.as_str() == reply.thread_id)
        else {
            continue;
        };
        if thread.status == ThreadStatus::Resolved {
            continue;
        }
        let already_recorded = thread
            .replies
            .iter()
            .any(|r| r.author == ReplyAuthor::Agent && r.body.trim() == reply.message.trim());
        if already_recorded {
            continue;
        }
        let file_sha = diffs
            .iter()
            .find(|d| d.path == thread.anchor.file)
            .map(|d| d.file_sha.clone());
        if store::apply_agent_reply(
            state,
            &reply.thread_id,
            reply.status,
            reply.message,
            file_sha,
        )
        .is_ok()
        {
            applied += 1;
        }
    }
    applied
}

fn hunk_overlaps_symbol(hunk: &DiffHunk, sym: &SymbolNode) -> bool {
    let new_start = hunk.new_start;
    let new_end = hunk
        .new_start
        .saturating_add(hunk.new_count.saturating_sub(1));
    if hunk.new_count > 0 && new_start <= sym.end_line && new_end >= sym.start_line {
        return true;
    }
    let old_start = hunk.old_start;
    let old_end = hunk
        .old_start
        .saturating_add(hunk.old_count.saturating_sub(1));
    hunk.old_count > 0 && old_start <= sym.end_line && old_end >= sym.start_line
}

fn find_containing_symbol(file: &FileDiff, line: u32) -> Option<&SymbolNode> {
    file.symbols
        .iter()
        .filter(|s| line >= s.start_line && line <= s.end_line)
        .max_by_key(|s| s.depth)
}

fn push_thread_rows(rows: &mut Vec<DiffRow>, thread: &ReviewThread) {
    rows.push(DiffRow::ThreadHeader {
        thread_id: thread.id.as_str().to_string(),
    });
    for line in thread.body.lines() {
        rows.push(DiffRow::ThreadBody {
            thread_id: thread.id.as_str().to_string(),
            text: line.to_string(),
        });
    }
    if let Some(suggestion) = &thread.suggestion
        && !suggestion.trim().is_empty()
    {
        for line in suggestion.lines() {
            rows.push(DiffRow::ThreadSuggestion {
                thread_id: thread.id.as_str().to_string(),
                text: line.to_string(),
            });
        }
    }
    for reply in &thread.replies {
        rows.push(DiffRow::ThreadReply {
            thread_id: thread.id.as_str().to_string(),
            author: reply.author,
            round: reply.round,
            text: reply.body.clone(),
        });
    }
}

fn apply_delta(current: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let next = current as isize + delta;
    next.clamp(0, (len - 1) as isize) as usize
}

fn should_ignore_watch_path(path: &Path) -> bool {
    for comp in path.components() {
        let name = comp.as_os_str().to_string_lossy();
        if matches!(
            name.as_ref(),
            ".git" | ".jj" | "target" | "node_modules" | ".DS_Store"
        ) {
            return true;
        }
    }
    if let Some(name) = path.file_name().and_then(|n| n.to_str())
        && (name.ends_with(".lock") || name.starts_with(".tmp-") || name.starts_with(".rex-scope-"))
    {
        return true;
    }
    false
}

fn start_fs_watcher(
    repo_root: &Path,
    state_dir: Option<&Path>,
) -> Option<(RecommendedWatcher, mpsc::Receiver<()>)> {
    let (raw_tx, raw_rx) = mpsc::channel::<()>();
    let (ui_tx, ui_rx) = mpsc::channel::<()>();

    let mut watcher = RecommendedWatcher::new(
        move |res: notify::Result<NotifyEvent>| {
            if let Ok(event) = res {
                let relevant = event
                    .paths
                    .iter()
                    .any(|p| !should_ignore_watch_path(p));
                if relevant {
                    let _ = raw_tx.send(());
                }
            }
        },
        NotifyConfig::default(),
    )
    .ok()?;

    let _ = watcher.watch(repo_root, RecursiveMode::Recursive);
    if let Some(dir) = state_dir
        && dir.exists()
    {
        let _ = watcher.watch(dir, RecursiveMode::Recursive);
    }

    std::thread::spawn(move || {
        while raw_rx.recv().is_ok() {
            while raw_rx.recv_timeout(Duration::from_millis(250)).is_ok() {}
            if ui_tx.send(()).is_err() {
                break;
            }
        }
    });

    Some((watcher, ui_rx))
}

fn emit_raw_osc(seq: &str) {
    let mut stdout = io::stdout();
    let _ = stdout.write_all(seq.as_bytes());
    let _ = stdout.flush();
}

pub fn run_tui(
    repo: RepoContext,
    store: Store,
    mut state: ReviewState,
    launch: LaunchOptions,
) -> Result<()> {
    let rex = crate::rex::detect();

    let mut state_dirty = false;
    if let Some(scope) = launch.scope {
        state.scope = scope;
        state_dirty = true;
    }
    if let Some(agent_block) = launch.agent_block.clone() {
        state.rex.agent_block_id = Some(agent_block);
        state_dirty = true;
    }
    if let Some(ref rex_client) = rex
        && let Some(ref cur) = rex_client.current_block
        && state.rex.review_block_id.as_deref() != Some(cur.as_str())
    {
        state.rex.review_block_id = Some(cur.clone());
        state_dirty = true;
    }
    if state_dirty {
        let _ = store.save(&state);
    }

    let snapshot_ref = state.latest_snapshot().map(|s| s.ref_id.as_str());
    let mut diffs = vcs::load_diffs(&repo, state.scope, state.base_ref.as_deref(), snapshot_ref)?;
    let mut fallback_notice: Option<String> = None;

    if launch.scope.is_none() && state.scope == DiffScope::Uncommitted && diffs.is_empty() {
        let branch_diffs =
            vcs::load_diffs(&repo, DiffScope::Branch, state.base_ref.as_deref(), None)?;
        if !branch_diffs.is_empty() {
            state.scope = DiffScope::Branch;
            diffs = branch_diffs;
            fallback_notice = Some(
                "Working tree clean — showing branch diff (press v to switch scope)".to_string(),
            );
        } else {
            let commit_diffs = vcs::load_diffs(&repo, DiffScope::LastCommit, None, None)?;
            if !commit_diffs.is_empty() {
                state.scope = DiffScope::LastCommit;
                diffs = commit_diffs;
                fallback_notice = Some(
                    "Working tree clean — showing last commit (press v to switch scope)".to_string(),
                );
            }
        }
    }

    let (init_cols, _) = crossterm::terminal::size().unwrap_or((100, 30));
    let mut app = App::new(repo.clone(), store, state, diffs, rex, init_cols, &launch);
    if let Some(msg) = fallback_notice {
        app.status_message = Some(msg);
    }

    let osc7577_token = std::env::var("OSC7577_TOKEN")
        .ok()
        .filter(|s| !s.is_empty());

    let state_dir = Store::default_dir().ok();
    let _watcher_guard = start_fs_watcher(&repo.root, state_dir.as_deref());
    let watcher_rx = _watcher_guard.as_ref().map(|(_, rx)| rx);

    enable_raw_mode().context("failed to enable raw terminal mode")?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen).context("failed to enter alternate screen")?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).context("failed to initialize ratatui terminal")?;

    let mut last_osc7501 = String::new();
    let mut last_resume_file: Option<String> = None;

    let run_result = (|| -> Result<()> {
        if let Some(ref token) = osc7577_token {
            let argv = app.build_osc7577_argv();
            if let Ok(seq) = encode_osc7577_resume(
                std::process::id(),
                unix_now(),
                &argv,
                Some(&app.state.repo_root),
                token,
            ) {
                emit_raw_osc(&seq);
                last_resume_file = app.active_file().map(|f| f.path.clone());
            }
        }

        loop {
            let osc7501 = encode_osc7501(&app.build_osc7501_report());
            if osc7501 != last_osc7501 {
                emit_raw_osc(&osc7501);
                last_osc7501 = osc7501;
            }

            let cur_file = app.active_file().map(|f| f.path.clone());
            if cur_file != last_resume_file
                && let Some(ref token) = osc7577_token
            {
                let argv = app.build_osc7577_argv();
                if let Ok(seq) = encode_osc7577_resume(
                    std::process::id(),
                    unix_now(),
                    &argv,
                    Some(&app.state.repo_root),
                    token,
                ) {
                    emit_raw_osc(&seq);
                }
                last_resume_file = cur_file;
            }

            terminal.draw(|frame| {
                render::draw(frame, &app);
            })?;

            if app.should_quit {
                break;
            }

            if let Some(rx) = watcher_rx {
                let mut changed = false;
                while rx.try_recv().is_ok() {
                    changed = true;
                }
                if changed {
                    app.reload_all(false);
                    continue;
                }
            }

            if event::poll(Duration::from_millis(120))? {
                match event::read()? {
                    Event::Key(key) => app.handle_key(key),
                    Event::Resize(cols, _rows) => app.on_resize(cols),
                    _ => {}
                }
            }
        }
        Ok(())
    })();

    let _ = disable_raw_mode();
    let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
    let _ = terminal.show_cursor();

    // Emit OSC 7577 clear ONLY on explicit `q` quit, never on SIGTERM/SIGHUP/errors.
    if app.explicit_quit {
        if let Some(ref token) = osc7577_token {
            let clear_seq = encode_osc7577_clear(std::process::id(), unix_now(), token);
            emit_raw_osc(&clear_seq);
        }
        let clear_status = encode_osc7501(&ProgramStatusReport {
            state: Osc7501State::Clear,
            ..Default::default()
        });
        emit_raw_osc(&clear_status);
    }

    run_result
}

/// Interactive fallback repository picker used when `rex-scope view` is started in a
/// workspace directory above repositories (for example `~/Projects`).
pub fn run_repo_picker(
    base_dir: &Path,
    repos: Vec<crate::vcs::DiscoveredRepo>,
) -> Result<Option<std::path::PathBuf>> {
    use ratatui::layout::{Constraint, Direction, Layout};
    use ratatui::style::{Color, Modifier, Style};
    use ratatui::text::{Line, Span};
    use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph};

    let mut filter = String::new();
    let mut selected: usize = 0;

    enable_raw_mode().context("failed to enable raw terminal mode")?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen).context("failed to enter alternate screen")?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).context("failed to initialize ratatui terminal")?;

    let pick_result = (|| -> Result<Option<std::path::PathBuf>> {
        loop {
            let needle = filter.to_lowercase();
            let filtered: Vec<&crate::vcs::DiscoveredRepo> = repos
                .iter()
                .filter(|r| {
                    needle.is_empty()
                        || r.rel_path.to_lowercase().contains(&needle)
                        || r.name.to_lowercase().contains(&needle)
                })
                .collect();

            if selected >= filtered.len() {
                selected = filtered.len().saturating_sub(1);
            }

            terminal.draw(|frame| {
                let chunks = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(3),
                        Constraint::Min(3),
                        Constraint::Length(1),
                    ])
                    .split(frame.area());

                let header = Paragraph::new(Line::from(vec![
                    Span::styled("Filter: ", Style::default().fg(Color::Cyan)),
                    Span::raw(if filter.is_empty() {
                        "(type to filter repositories)"
                    } else {
                        filter.as_str()
                    }),
                ]))
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(format!(" rex-scope — pick repository in {} ", base_dir.display())),
                );
                frame.render_widget(header, chunks[0]);

                let items: Vec<ListItem> = filtered
                    .iter()
                    .map(|repo| {
                        let status = if repo.dirty_count > 0 {
                            Span::styled(
                                format!("  {} changed", repo.dirty_count),
                                Style::default()
                                    .fg(Color::Yellow)
                                    .add_modifier(Modifier::BOLD),
                            )
                        } else {
                            Span::styled("  clean", Style::default().fg(Color::DarkGray))
                        };
                        ListItem::new(Line::from(vec![
                            Span::styled(
                                format!("[{}] ", repo.vcs),
                                Style::default().fg(Color::Blue),
                            ),
                            Span::raw(repo.rel_path.clone()),
                            status,
                        ]))
                    })
                    .collect();

                let mut list_state = ListState::default();
                if !filtered.is_empty() {
                    list_state.select(Some(selected));
                }
                let list = List::new(items)
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .title(format!(" Repositories ({}) ", filtered.len())),
                    )
                    .highlight_style(
                        Style::default()
                            .bg(Color::DarkGray)
                            .fg(Color::White)
                            .add_modifier(Modifier::BOLD),
                    )
                    .highlight_symbol("> ");
                frame.render_stateful_widget(list, chunks[1], &mut list_state);

                let footer = Paragraph::new(
                    "j/k or arrows: move  Enter: open repo  type: filter  Esc/q: quit",
                )
                .style(Style::default().fg(Color::DarkGray));
                frame.render_widget(footer, chunks[2]);
            })?;

            if event::poll(Duration::from_millis(120))?
                && let Event::Key(key) = event::read()?
            {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                match key.code {
                    KeyCode::Esc => return Ok(None),
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        return Ok(None);
                    }
                    KeyCode::Char('q') if filter.is_empty() => return Ok(None),
                    KeyCode::Down => {
                        if !filtered.is_empty() {
                            selected = (selected + 1).min(filtered.len() - 1);
                        }
                    }
                    KeyCode::Up => {
                        selected = selected.saturating_sub(1);
                    }
                    KeyCode::Char('j') if filter.is_empty() => {
                        if !filtered.is_empty() {
                            selected = (selected + 1).min(filtered.len() - 1);
                        }
                    }
                    KeyCode::Char('k') if filter.is_empty() => {
                        selected = selected.saturating_sub(1);
                    }
                    KeyCode::Enter => {
                        if let Some(repo) = filtered.get(selected) {
                            return Ok(Some(std::path::PathBuf::from(&repo.path)));
                        }
                    }
                    KeyCode::Backspace => {
                        filter.pop();
                        selected = 0;
                    }
                    KeyCode::Char(ch)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        filter.push(ch);
                        selected = 0;
                    }
                    _ => {}
                }
            }
        }
    })();

    let _ = disable_raw_mode();
    let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
    let _ = terminal.show_cursor();
    pick_result
}
