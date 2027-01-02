//! Interactive Ratatui TUI and multiplexer launcher for `rex-scope plan`.

use super::input::{self, TextInput};
use crate::config::Config;
use crate::host::Host;
use crate::kitty::{self, CellPixelSize, KittySession, PreparedPng};
use crate::mermaid::{self, MermaidTheme};
use crate::model::ReviewVerdict;
use crate::plan::{
    PlanBlock, PlanBlockDiff, PlanBlockKind, PlanEdit, PlanNote, PlanReviewState,
    advance_round_after_send, diff_plan_blocks, format_plan_review, load_plan_state,
    parse_plan_blocks, save_plan_state,
};
use crate::rex::RexClient;
use crate::theme::{self, Theme};
use anyhow::{Context, Result, bail};
use crossterm::cursor::SetCursorStyle;
use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{
    BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
    disable_raw_mode, enable_raw_mode,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone)]
pub struct PlanLaunchOptions {
    pub file: PathBuf,
    pub title: Option<String>,
    pub wait: bool,
    pub print: bool,
    pub reply_to: Option<String>,
    pub result: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EditorTarget {
    Comment(usize), // 1-based block_index
    Replace(usize), // 1-based block_index
    Global,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PlanOverlay {
    None,
    Editor {
        target: EditorTarget,
        input: TextInput,
    },
    Verdict,
    Help,
    ConfirmQuit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum UndoEntry {
    Note(PlanNote),
    Global(String),
}

enum MermaidRenderState {
    Pending,
    Ready { png: PreparedPng, hash: [u8; 32] },
    Failed(String),
}

struct MermaidJobResult {
    block_index: usize,
    result: std::result::Result<(PreparedPng, [u8; 32]), String>,
}

/// Interactive state for reviewing a Markdown plan file.
pub struct PlanApp {
    pub title: String,
    pub file_label: String,
    pub source: String,
    pub blocks: Vec<PlanBlock>,
    pub diffs: Vec<PlanBlockDiff>,
    pub state: PlanReviewState,
    pub focused: usize, // 0-based index into `blocks`
    pub scroll: usize,
    pub render_mermaid: bool,
    overlay: PlanOverlay,
    undo: Option<UndoEntry>,
    pub status: Option<String>,
    pub should_quit: bool,
    pub submitted: Option<(ReviewVerdict, String)>,
    pub theme: Theme,
    pub kitty: KittySession,
    mermaid_cache: HashMap<usize, MermaidRenderState>,
    block_row_starts: Vec<usize>,
    viewport_height: usize,
}

impl PlanApp {
    pub fn new(
        title: String,
        file_label: String,
        source: String,
        state: PlanReviewState,
        theme: Theme,
        kitty: KittySession,
    ) -> Self {
        let blocks = parse_plan_blocks(&source);
        let diffs = diff_plan_blocks(state.previous_source.as_deref(), &blocks);
        let render_mermaid = kitty.is_supported();
        Self {
            title,
            file_label,
            source,
            blocks,
            diffs,
            state,
            focused: 0,
            scroll: 0,
            render_mermaid,
            overlay: PlanOverlay::None,
            undo: None,
            status: None,
            should_quit: false,
            submitted: None,
            theme,
            kitty,
            mermaid_cache: HashMap::new(),
            block_row_starts: Vec::new(),
            viewport_height: 20,
        }
    }

    pub fn has_unsent_feedback(&self) -> bool {
        !self.state.notes.is_empty()
            || self
                .state
                .global_note
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }

    pub fn has_mermaid(&self) -> bool {
        self.blocks.iter().any(|b| !b.mermaid_fences.is_empty())
    }

    pub fn note_for_block(&self, block_index: usize) -> Option<&PlanNote> {
        self.state.notes.iter().find(|n| n.block_index == block_index)
    }

    fn set_note(&mut self, note: PlanNote) {
        if let Some(existing) = self
            .state
            .notes
            .iter_mut()
            .find(|n| n.block_index == note.block_index)
        {
            *existing = note;
        } else {
            self.state.notes.push(note);
            self.state.notes.sort_by_key(|n| n.block_index);
        }
    }

    fn remove_note_for_block(&mut self, block_index: usize) -> Option<PlanNote> {
        let pos = self
            .state
            .notes
            .iter()
            .position(|n| n.block_index == block_index)?;
        Some(self.state.notes.remove(pos))
    }

    /// Handles a key event. Returns `true` when `state` was mutated and should be persisted.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        match std::mem::replace(&mut self.overlay, PlanOverlay::None) {
            PlanOverlay::Editor { target, mut input } => {
                return self.handle_editor_key(key, target, &mut input);
            }
            PlanOverlay::Verdict => {
                return self.handle_verdict_key(key);
            }
            PlanOverlay::Help => {
                if !matches!(key.code, KeyCode::Esc | KeyCode::Char('?' | 'q')) {
                    self.overlay = PlanOverlay::Help;
                }
                return false;
            }
            PlanOverlay::ConfirmQuit => {
                match key.code {
                    KeyCode::Char('q' | 'y' | 'Y') | KeyCode::Enter => {
                        self.should_quit = true;
                    }
                    KeyCode::Esc | KeyCode::Char('n' | 'N') => {
                        self.status = Some("Kept review open.".into());
                    }
                    _ => {
                        self.overlay = PlanOverlay::ConfirmQuit;
                    }
                }
                return false;
            }
            PlanOverlay::None => {}
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c') if ctrl => {
                self.request_quit();
                false
            }
            KeyCode::Char('q') | KeyCode::Esc => {
                self.request_quit();
                false
            }
            KeyCode::Char('?') => {
                self.overlay = PlanOverlay::Help;
                false
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if !self.blocks.is_empty() && self.focused + 1 < self.blocks.len() {
                    self.focused += 1;
                    self.ensure_focused_visible();
                }
                false
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if self.focused > 0 {
                    self.focused -= 1;
                    self.ensure_focused_visible();
                }
                false
            }
            KeyCode::PageDown => {
                let step = self.viewport_height.saturating_sub(2).max(1);
                self.scroll = self.scroll.saturating_add(step);
                false
            }
            KeyCode::PageUp => {
                let step = self.viewport_height.saturating_sub(2).max(1);
                self.scroll = self.scroll.saturating_sub(step);
                false
            }
            KeyCode::Char('d') if ctrl => {
                let step = (self.viewport_height / 2).max(1);
                self.scroll = self.scroll.saturating_add(step);
                false
            }
            KeyCode::Char('u') if ctrl => {
                let step = (self.viewport_height / 2).max(1);
                self.scroll = self.scroll.saturating_sub(step);
                false
            }
            KeyCode::Char('d') => {
                self.jump_changed(true);
                false
            }
            KeyCode::Char('D') => {
                self.jump_changed(false);
                false
            }
            KeyCode::Char('n') => {
                self.jump_note(true);
                false
            }
            KeyCode::Char('N') => {
                self.jump_note(false);
                false
            }
            KeyCode::Char('c') => {
                if let Some(block) = self.blocks.get(self.focused) {
                    let initial = match self.note_for_block(block.index).map(|n| &n.edit) {
                        Some(PlanEdit::Comment(body)) => body.clone(),
                        _ => String::new(),
                    };
                    self.overlay = PlanOverlay::Editor {
                        target: EditorTarget::Comment(block.index),
                        input: TextInput::from(initial),
                    };
                }
                false
            }
            KeyCode::Char('r') => {
                if let Some(block) = self.blocks.get(self.focused) {
                    let initial = match self.note_for_block(block.index).map(|n| &n.edit) {
                        Some(PlanEdit::Replace(body)) => body.clone(),
                        _ => block.text.clone(),
                    };
                    self.overlay = PlanOverlay::Editor {
                        target: EditorTarget::Replace(block.index),
                        input: TextInput::from(initial),
                    };
                }
                false
            }
            KeyCode::Char('x') => self.toggle_remove_on_focused(),
            KeyCode::Char('g') => {
                let initial = self.state.global_note.clone().unwrap_or_default();
                self.overlay = PlanOverlay::Editor {
                    target: EditorTarget::Global,
                    input: TextInput::from(initial),
                };
                false
            }
            KeyCode::Char('U') => self.recover_undo(),
            KeyCode::Char('m') => {
                if self.has_mermaid() {
                    self.render_mermaid = !self.render_mermaid;
                    self.status = Some(if self.render_mermaid {
                        "Mermaid diagrams: rendered (m toggles source)".into()
                    } else {
                        "Mermaid diagrams: source (m toggles rendered)".into()
                    });
                } else {
                    self.status = Some("No Mermaid diagrams in this plan.".into());
                }
                false
            }
            KeyCode::Char('S') => {
                self.overlay = PlanOverlay::Verdict;
                false
            }
            _ => false,
        }
    }

    pub fn handle_paste(&mut self, raw: &str) {
        if let PlanOverlay::Editor { input, .. } = &mut self.overlay {
            let cleaned = input::clean_paste(raw, true);
            input.insert(&cleaned);
        }
    }

    fn request_quit(&mut self) {
        if self.has_unsent_feedback() {
            self.overlay = PlanOverlay::ConfirmQuit;
        } else {
            self.should_quit = true;
        }
    }

    fn handle_editor_key(
        &mut self,
        key: KeyEvent,
        target: EditorTarget,
        input: &mut TextInput,
    ) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => {
                self.save_cancelled_undo(&target, input);
                self.status = Some("Cancelled edit (U to recover).".into());
                false
            }
            KeyCode::Char('c') if ctrl => {
                self.save_cancelled_undo(&target, input);
                self.status = Some("Cancelled edit (U to recover).".into());
                false
            }
            KeyCode::Enter if !input::inserts_newline(key) => {
                let text = input.trim().to_string();
                match target {
                    EditorTarget::Global => {
                        if text.is_empty() {
                            if let Some(prev) = self.state.global_note.take() {
                                self.undo = Some(UndoEntry::Global(prev));
                                self.status = Some("Cleared global note (U to recover).".into());
                            }
                        } else {
                            self.state.global_note = Some(text);
                            self.status = Some("Saved global plan note.".into());
                        }
                        true
                    }
                    EditorTarget::Comment(block_index) => {
                        if text.is_empty() {
                            if let Some(prev) = self.remove_note_for_block(block_index) {
                                self.undo = Some(UndoEntry::Note(prev));
                                self.status = Some(format!(
                                    "Removed note on block #{block_index} (U to recover)."
                                ));
                                return true;
                            }
                            return false;
                        }
                        if let Some(block) = self.blocks.iter().find(|b| b.index == block_index) {
                            let lines = block.lines;
                            let heading = block.heading.clone();
                            self.set_note(PlanNote {
                                block_index,
                                lines,
                                heading,
                                edit: PlanEdit::Comment(text),
                            });
                            self.status = Some(format!(
                                "Commented on block #{block_index} (L{}-L{}).",
                                lines.0, lines.1
                            ));
                            return true;
                        }
                        false
                    }
                    EditorTarget::Replace(block_index) => {
                        if text.is_empty() {
                            if let Some(prev) = self.remove_note_for_block(block_index) {
                                self.undo = Some(UndoEntry::Note(prev));
                                self.status = Some(format!(
                                    "Cleared replacement on block #{block_index} (U to recover)."
                                ));
                                return true;
                            }
                            return false;
                        }
                        if let Some(block) = self.blocks.iter().find(|b| b.index == block_index) {
                            let lines = block.lines;
                            let heading = block.heading.clone();
                            self.set_note(PlanNote {
                                block_index,
                                lines,
                                heading,
                                edit: PlanEdit::Replace(text),
                            });
                            self.status =
                                Some(format!("Proposed replacement for block #{block_index}."));
                            return true;
                        }
                        false
                    }
                }
            }
            _ => {
                if input::inserts_newline(key) {
                    input.insert("\n");
                } else {
                    input.edit(key);
                }
                self.overlay = PlanOverlay::Editor {
                    target,
                    input: input.clone(),
                };
                false
            }
        }
    }

    fn save_cancelled_undo(&mut self, target: &EditorTarget, raw: &str) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        match target {
            EditorTarget::Global => {
                self.undo = Some(UndoEntry::Global(trimmed.to_string()));
            }
            EditorTarget::Comment(block_index) => {
                if let Some(block) = self.blocks.iter().find(|b| b.index == *block_index) {
                    self.undo = Some(UndoEntry::Note(PlanNote {
                        block_index: *block_index,
                        lines: block.lines,
                        heading: block.heading.clone(),
                        edit: PlanEdit::Comment(trimmed.to_string()),
                    }));
                }
            }
            EditorTarget::Replace(block_index) => {
                if let Some(block) = self.blocks.iter().find(|b| b.index == *block_index) {
                    self.undo = Some(UndoEntry::Note(PlanNote {
                        block_index: *block_index,
                        lines: block.lines,
                        heading: block.heading.clone(),
                        edit: PlanEdit::Replace(trimmed.to_string()),
                    }));
                }
            }
        }
    }

    fn toggle_remove_on_focused(&mut self) -> bool {
        let Some(block) = self.blocks.get(self.focused) else {
            return false;
        };
        let block_index = block.index;
        let lines = block.lines;
        let heading = block.heading.clone();

        if matches!(
            self.note_for_block(block_index).map(|n| &n.edit),
            Some(PlanEdit::Remove)
        ) {
            if let Some(prev) = self.remove_note_for_block(block_index) {
                self.undo = Some(UndoEntry::Note(prev));
            }
            self.status = Some(format!("Unmarked block #{block_index} for removal."));
        } else {
            self.set_note(PlanNote {
                block_index,
                lines,
                heading,
                edit: PlanEdit::Remove,
            });
            self.status = Some(format!("Marked block #{block_index} for removal."));
        }
        true
    }

    fn recover_undo(&mut self) -> bool {
        let Some(entry) = self.undo.take() else {
            self.status = Some("Nothing to recover.".into());
            return false;
        };
        match entry {
            UndoEntry::Global(text) => {
                self.state.global_note = Some(text);
                self.status = Some("Recovered global note.".into());
            }
            UndoEntry::Note(note) => {
                let idx = note.block_index;
                self.set_note(note);
                if let Some(pos) = self.blocks.iter().position(|b| b.index == idx) {
                    self.focused = pos;
                    self.ensure_focused_visible();
                }
                self.status = Some(format!("Recovered note on block #{idx}."));
            }
        }
        true
    }

    fn handle_verdict_key(&mut self, key: KeyEvent) -> bool {
        let verdict = match key.code {
            KeyCode::Char('1') => Some(ReviewVerdict::Approve),
            KeyCode::Char('2') => Some(ReviewVerdict::ApproveWithNotes),
            KeyCode::Char('3') => Some(ReviewVerdict::RequestChanges),
            KeyCode::Esc | KeyCode::Char('q') => return false,
            _ => {
                self.overlay = PlanOverlay::Verdict;
                return false;
            }
        };
        if let Some(v) = verdict {
            let formatted = format_plan_review(
                &self.title,
                self.state.round,
                v,
                self.state.global_note.as_deref(),
                &self.state.notes,
            );
            advance_round_after_send(&mut self.state, &self.source);
            self.submitted = Some((v, formatted));
            self.should_quit = true;
            return true;
        }
        false
    }

    fn jump_changed(&mut self, forward: bool) {
        let changed: Vec<usize> = self
            .diffs
            .iter()
            .enumerate()
            .filter_map(|(i, d)| (*d != PlanBlockDiff::Unchanged).then_some(i))
            .collect();
        if changed.is_empty() {
            self.status = Some("No changed blocks in this round.".into());
            return;
        }
        let target = if forward {
            changed
                .iter()
                .copied()
                .find(|&i| i > self.focused)
                .unwrap_or(changed[0])
        } else {
            changed
                .iter()
                .rev()
                .copied()
                .find(|&i| i < self.focused)
                .unwrap_or(*changed.last().unwrap())
        };
        self.focused = target;
        self.ensure_focused_visible();
    }

    fn jump_note(&mut self, forward: bool) {
        if self.state.notes.is_empty() {
            self.status = Some("No block notes yet.".into());
            return;
        }
        let annotated: Vec<usize> = self
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(i, b)| self.note_for_block(b.index).map(|_| i))
            .collect();
        if annotated.is_empty() {
            self.status = Some("No matching annotated blocks.".into());
            return;
        }
        let target = if forward {
            annotated
                .iter()
                .copied()
                .find(|&i| i > self.focused)
                .unwrap_or(annotated[0])
        } else {
            annotated
                .iter()
                .rev()
                .copied()
                .find(|&i| i < self.focused)
                .unwrap_or(*annotated.last().unwrap())
        };
        self.focused = target;
        self.ensure_focused_visible();
    }

    fn ensure_focused_visible(&mut self) {
        if let Some(&row) = self.block_row_starts.get(self.focused) {
            if row < self.scroll {
                self.scroll = row;
            } else if self.viewport_height > 2
                && row >= self.scroll + self.viewport_height.saturating_sub(2)
            {
                self.scroll = row.saturating_sub(self.viewport_height / 3);
            }
        }
    }

    pub fn draw(&mut self, frame: &mut Frame<'_>) {
        let area = frame.area();
        if area.width < 30 || area.height < 8 {
            frame.render_widget(
                Paragraph::new("Terminal too small for plan review.").wrap(Wrap { trim: true }),
                area,
            );
            return;
        }

        let [header_area, body_area, footer_area] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(area);

        self.viewport_height = usize::from(body_area.height);
        self.draw_header(frame, header_area);
        self.draw_body(frame, body_area);
        self.draw_footer(frame, footer_area);

        match &self.overlay {
            PlanOverlay::None => {}
            PlanOverlay::Editor { target, input } => {
                self.draw_editor_modal(frame, area, target, input);
            }
            PlanOverlay::Verdict => self.draw_verdict_modal(frame, area),
            PlanOverlay::Help => self.draw_help_modal(frame, area),
            PlanOverlay::ConfirmQuit => self.draw_confirm_quit_modal(frame, area),
        }
    }

    fn draw_header(&self, frame: &mut Frame<'_>, area: Rect) {
        let t = &self.theme;
        let bg = Style::default().bg(t.surface_bg).fg(t.text);
        let dim = Style::default().bg(t.surface_bg).fg(t.text_dim);
        let accent = Style::default()
            .bg(t.surface_bg)
            .fg(t.accent)
            .add_modifier(Modifier::BOLD);

        let changed_count = self
            .diffs
            .iter()
            .filter(|d| **d != PlanBlockDiff::Unchanged)
            .count();
        let notes_count = self.state.notes.len()
            + usize::from(
                self.state
                    .global_note
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()),
            );

        let mut spans = vec![
            Span::styled(format!(" {} ", self.title), accent),
            Span::styled(format!("· Round {} ", self.state.round), dim),
            Span::styled(format!("· {} ", self.file_label), dim),
        ];
        if changed_count > 0 {
            spans.push(Span::styled(
                format!("· {changed_count} changed "),
                Style::default().bg(t.surface_bg).fg(t.changed_fg),
            ));
        }
        if notes_count > 0 {
            spans.push(Span::styled(
                format!("· {notes_count} note{} ", if notes_count == 1 { "" } else { "s" }),
                Style::default().bg(t.surface_bg).fg(t.you_fg),
            ));
        }
        if self.has_mermaid() {
            let mode = if self.render_mermaid { "diagram" } else { "source" };
            spans.push(Span::styled(format!("· mermaid:{mode} "), dim));
        }
        frame.render_widget(Paragraph::new(Line::from(spans)).style(bg), area);
    }

    fn draw_body(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let t = &self.theme;
        let mut lines: Vec<Line<'static>> = Vec::new();
        self.block_row_starts.clear();

        if let Some(global) = self
            .state
            .global_note
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            lines.push(Line::from(vec![
                Span::styled(
                    " [Global note] ",
                    Style::default()
                        .fg(t.you_fg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(global.to_string(), Style::default().fg(t.text)),
            ]));
            lines.push(Line::default());
        }

        let gutter_digits = self.blocks.len().max(1).to_string().len().max(2);
        let max_diagram_cols = area
            .width
            .saturating_sub((gutter_digits + 6) as u16)
            .clamp(16, 100);

        for (idx, block) in self.blocks.iter().enumerate() {
            self.block_row_starts.push(lines.len());
            let active = idx == self.focused;
            let diff = self
                .diffs
                .get(idx)
                .copied()
                .unwrap_or(PlanBlockDiff::Unchanged);
            let note = self.note_for_block(block.index);
            let is_removed = matches!(note.map(|n| &n.edit), Some(PlanEdit::Remove));

            let (diff_glyph, diff_color) = match diff {
                PlanBlockDiff::Added => ("+", t.added_fg),
                PlanBlockDiff::Modified => ("~", t.changed_fg),
                PlanBlockDiff::Unchanged => (" ", t.text_dim),
            };
            let bar_color = if active { t.accent } else { t.border_inactive };
            let num_style = if active {
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(t.text_dim)
            };
            let row_bg = if active {
                Style::default().bg(t.selected_bg)
            } else {
                Style::default()
            };

            let render_diagram = self.render_mermaid
                && !block.mermaid_fences.is_empty()
                && self.kitty.is_supported();

            if render_diagram {
                let first_prefix = vec![
                    Span::styled(format!("{:>width$} ", block.index, width = gutter_digits), num_style),
                    Span::styled(diff_glyph.to_string(), Style::default().fg(diff_color)),
                    Span::styled("▏ ", Style::default().fg(bar_color)),
                ];
                match self.mermaid_cache.get(&block.index) {
                    Some(MermaidRenderState::Ready { png, hash }) => {
                        let (cols, rows) = kitty::fit_image_cells(
                            png.source_width,
                            png.source_height,
                            max_diagram_cols,
                            18,
                            self.kitty.cell_pixel_size(),
                        );
                        if let Some(placement) = self.kitty.prepare_preencoded_png_hashed(
                            &png.png_bytes,
                            *hash,
                            png.source_width,
                            png.source_height,
                            cols,
                            rows,
                        ) {
                            let mut hdr = first_prefix;
                            hdr.push(Span::styled(
                                format!(
                                    "[Mermaid diagram · L{}-L{} · m source · c comment]",
                                    block.lines.0, block.lines.1
                                ),
                                Style::default().fg(t.accent),
                            ));
                            lines.push(Line::from(hdr).style(row_bg));
                            let indent = " ".repeat(gutter_digits + 2);
                            for pl_line in placement.placeholder_lines() {
                                let mut spans = vec![
                                    Span::raw(indent.clone()),
                                    Span::styled("▏ ", Style::default().fg(bar_color)),
                                ];
                                spans.extend(pl_line.spans);
                                lines.push(Line::from(spans));
                            }
                        } else {
                            self.push_block_text_lines(
                                &mut lines,
                                block,
                                gutter_digits,
                                num_style,
                                diff_glyph,
                                diff_color,
                                bar_color,
                                row_bg,
                                is_removed,
                            );
                        }
                    }
                    Some(MermaidRenderState::Pending) => {
                        let mut hdr = first_prefix;
                        hdr.push(Span::styled(
                            format!(
                                "[Rendering Mermaid diagram… L{}-L{} · m source]",
                                block.lines.0, block.lines.1
                            ),
                            Style::default().fg(t.text_dim),
                        ));
                        lines.push(Line::from(hdr).style(row_bg));
                    }
                    Some(MermaidRenderState::Failed(err)) => {
                        let mut hdr = first_prefix;
                        hdr.push(Span::styled(
                            format!("[Mermaid fallback: {err}]"),
                            Style::default().fg(t.changed_fg),
                        ));
                        lines.push(Line::from(hdr).style(row_bg));
                        self.push_block_text_lines(
                            &mut lines,
                            block,
                            gutter_digits,
                            num_style,
                            diff_glyph,
                            diff_color,
                            bar_color,
                            row_bg,
                            is_removed,
                        );
                    }
                    None => {
                        self.push_block_text_lines(
                            &mut lines,
                            block,
                            gutter_digits,
                            num_style,
                            diff_glyph,
                            diff_color,
                            bar_color,
                            row_bg,
                            is_removed,
                        );
                    }
                }
            } else {
                self.push_block_text_lines(
                    &mut lines,
                    block,
                    gutter_digits,
                    num_style,
                    diff_glyph,
                    diff_color,
                    bar_color,
                    row_bg,
                    is_removed,
                );
            }

            // Inline note card directly under annotated blocks
            if let Some(note) = note {
                let pad = " ".repeat(gutter_digits + 2);
                match &note.edit {
                    PlanEdit::Comment(body) => {
                        for (i, ln) in body.lines().enumerate() {
                            let tag = if i == 0 { "💬 comment: " } else { "           " };
                            lines.push(Line::from(vec![
                                Span::raw(pad.clone()),
                                Span::styled("│ ", Style::default().fg(t.you_fg)),
                                Span::styled(
                                    tag.to_string(),
                                    Style::default()
                                        .fg(t.you_fg)
                                        .add_modifier(Modifier::BOLD),
                                ),
                                Span::styled(ln.to_string(), Style::default().fg(t.text)),
                            ]));
                        }
                    }
                    PlanEdit::Remove => {
                        lines.push(Line::from(vec![
                            Span::raw(pad),
                            Span::styled("│ ", Style::default().fg(t.deleted_fg)),
                            Span::styled(
                                "[REMOVE] marked for deletion",
                                Style::default()
                                    .fg(t.deleted_fg)
                                    .add_modifier(Modifier::BOLD),
                            ),
                        ]));
                    }
                    PlanEdit::Replace(body) => {
                        lines.push(Line::from(vec![
                            Span::raw(pad.clone()),
                            Span::styled("│ ", Style::default().fg(t.added_fg)),
                            Span::styled(
                                "[REPLACE]",
                                Style::default()
                                    .fg(t.added_fg)
                                    .add_modifier(Modifier::BOLD),
                            ),
                        ]));
                        for ln in body.lines() {
                            lines.push(Line::from(vec![
                                Span::raw(pad.clone()),
                                Span::styled("│ ", Style::default().fg(t.added_fg)),
                                Span::styled(format!("+ {ln}"), Style::default().fg(t.added_fg)),
                            ]));
                        }
                    }
                }
            }

            lines.push(Line::default());
        }

        let max_scroll = lines.len().saturating_sub(usize::from(area.height));
        self.scroll = self.scroll.min(max_scroll);

        for (line, row) in lines.into_iter().skip(self.scroll).zip(area.rows()) {
            frame.render_widget(line, row);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_block_text_lines(
        &self,
        lines: &mut Vec<Line<'static>>,
        block: &PlanBlock,
        gutter_digits: usize,
        num_style: Style,
        diff_glyph: &str,
        diff_color: ratatui::style::Color,
        bar_color: ratatui::style::Color,
        row_bg: Style,
        is_removed: bool,
    ) {
        let t = &self.theme;
        let text_style = if is_removed {
            Style::default()
                .fg(t.deleted_fg)
                .add_modifier(Modifier::CROSSED_OUT)
        } else {
            match block.kind {
                PlanBlockKind::Section => Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
                PlanBlockKind::Code => Style::default().fg(t.text_muted),
                PlanBlockKind::Quote => Style::default().fg(t.text_dim),
                PlanBlockKind::Table => Style::default().fg(t.text),
                PlanBlockKind::Item | PlanBlockKind::Paragraph => Style::default().fg(t.text),
            }
        };

        for (line_idx, text_line) in block.text.lines().enumerate() {
            let gutter_num = if line_idx == 0 {
                format!("{:>width$} ", block.index, width = gutter_digits)
            } else {
                " ".repeat(gutter_digits + 1)
            };
            let diff_str = if line_idx == 0 { diff_glyph } else { " " };
            lines.push(
                Line::from(vec![
                    Span::styled(gutter_num, num_style),
                    Span::styled(diff_str.to_string(), Style::default().fg(diff_color)),
                    Span::styled("▏ ", Style::default().fg(bar_color)),
                    Span::styled(text_line.to_string(), text_style),
                ])
                .style(row_bg),
            );
        }
    }

    fn draw_footer(&self, frame: &mut Frame<'_>, area: Rect) {
        let t = &self.theme;
        let bg = Style::default().bg(t.surface_bg).fg(t.text_dim);
        let hints =
            " j/k block  c comment  x remove  r replace  g global  n/N notes  d/D diff  S verdict  ? help  q quit";
        let status = self.status.as_deref().unwrap_or("");
        let width = usize::from(area.width);
        let line = if status.is_empty() {
            Line::styled(hints.chars().take(width).collect::<String>(), bg)
        } else {
            let status_w = status.width() + 2;
            let left_w = width.saturating_sub(status_w);
            let left: String = hints.chars().take(left_w).collect();
            let pad = width.saturating_sub(left.width() + status.width() + 1);
            Line::from(vec![
                Span::styled(left, bg),
                Span::styled(" ".repeat(pad), bg),
                Span::styled(
                    format!("{status} "),
                    Style::default().bg(t.surface_bg).fg(t.accent),
                ),
            ])
        };
        frame.render_widget(Paragraph::new(line).style(bg), area);
    }

    fn draw_editor_modal(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        target: &EditorTarget,
        input: &TextInput,
    ) {
        let modal = centered_rect(area, 76, 12);
        frame.render_widget(Clear, modal);
        let t = &self.theme;
        let title = match target {
            EditorTarget::Comment(idx) => format!(" Comment on block #{idx} "),
            EditorTarget::Replace(idx) => format!(" Propose replacement for block #{idx} "),
            EditorTarget::Global => " Global plan note ".to_string(),
        };
        let block = Block::default()
            .title(title)
            .title_bottom(" Enter save · Shift+Enter newline · Esc cancel ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(t.border_active))
            .style(Style::default().bg(t.surface_bg).fg(t.text));
        let inner = block.inner(modal);
        frame.render_widget(block, modal);

        let width = usize::from(inner.width).max(1);
        let rows = input.rows(width, 0);
        let (cursor_row, cursor_col) = input.cursor_in(&rows, width, 0);
        let start = (cursor_row + 1).saturating_sub(usize::from(inner.height));
        for (row_range, rect_row) in rows.into_iter().skip(start).zip(inner.rows()) {
            frame.render_widget(
                Line::styled(input[row_range].to_owned(), Style::default().fg(t.text)),
                rect_row,
            );
        }
        if (start..start + usize::from(inner.height)).contains(&cursor_row) {
            input::set_hardware_cursor(
                frame,
                inner,
                inner.x.saturating_add(cursor_col as u16),
                inner.y.saturating_add((cursor_row - start) as u16),
            );
        }
    }

    fn draw_verdict_modal(&self, frame: &mut Frame<'_>, area: Rect) {
        let modal = centered_rect(area, 58, 9);
        frame.render_widget(Clear, modal);
        let t = &self.theme;
        let block = Block::default()
            .title(" Submit Plan Review Verdict ")
            .title_bottom(" 1 / 2 / 3 choose · Esc cancel ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(t.border_active))
            .style(Style::default().bg(t.surface_bg).fg(t.text));
        let inner = block.inner(modal);
        frame.render_widget(block, modal);

        let notes_summary = format!(
            "{} block note(s){}",
            self.state.notes.len(),
            if self
                .state
                .global_note
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            {
                " + global note"
            } else {
                ""
            }
        );
        let lines = vec![
            Line::styled(format!("Round {} · {notes_summary}", self.state.round), Style::default().fg(t.text_dim)),
            Line::default(),
            Line::from(vec![
                Span::styled("  1  ", Style::default().fg(t.added_fg).add_modifier(Modifier::BOLD)),
                Span::styled("Approve", Style::default().fg(t.text)),
            ]),
            Line::from(vec![
                Span::styled("  2  ", Style::default().fg(t.accent).add_modifier(Modifier::BOLD)),
                Span::styled("Approve with notes", Style::default().fg(t.text)),
            ]),
            Line::from(vec![
                Span::styled("  3  ", Style::default().fg(t.changed_fg).add_modifier(Modifier::BOLD)),
                Span::styled("Request changes", Style::default().fg(t.text)),
            ]),
        ];
        frame.render_widget(Paragraph::new(lines), inner);
    }

    fn draw_help_modal(&self, frame: &mut Frame<'_>, area: Rect) {
        let modal = centered_rect(area, 64, 17);
        frame.render_widget(Clear, modal);
        let t = &self.theme;
        let block = Block::default()
            .title(" Plan Review Shortcuts ")
            .title_bottom(" ? or Esc close ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(t.border_active))
            .style(Style::default().bg(t.surface_bg).fg(t.text));
        let inner = block.inner(modal);
        frame.render_widget(block, modal);

        let rows = [
            ("j / k / Up / Down", "Move between numbered plan blocks"),
            ("PgUp / PgDn / Ctrl+U / Ctrl+D", "Scroll viewport"),
            ("d / D", "Next / previous changed block (round 2+)"),
            ("n / N", "Next / previous annotated block"),
            ("c", "Comment on focused block (or Mermaid diagram)"),
            ("x", "Toggle remove mark on focused block"),
            ("r", "Propose replacement text for focused block"),
            ("g", "Add or edit global plan note"),
            ("U", "Recover cancelled or deleted note"),
            ("m", "Toggle Mermaid rendered diagram vs source"),
            ("S", "Open verdict dialog (1 Approve, 2 Notes, 3 Changes)"),
            ("q / Esc", "Quit (drafts persist across reopens)"),
        ];
        let lines: Vec<Line<'static>> = rows
            .into_iter()
            .map(|(k, desc)| {
                Line::from(vec![
                    Span::styled(format!(" {k:<30}"), Style::default().fg(t.accent)),
                    Span::styled(desc.to_string(), Style::default().fg(t.text)),
                ])
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), inner);
    }

    fn draw_confirm_quit_modal(&self, frame: &mut Frame<'_>, area: Rect) {
        let modal = centered_rect(area, 56, 6);
        frame.render_widget(Clear, modal);
        let t = &self.theme;
        let block = Block::default()
            .title(" Unsent Plan Notes ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(t.changed_fg))
            .style(Style::default().bg(t.surface_bg).fg(t.text));
        let inner = block.inner(modal);
        frame.render_widget(block, modal);
        let lines = vec![
            Line::styled(
                "Your unsent notes are saved as drafts for next time.",
                Style::default().fg(t.text),
            ),
            Line::default(),
            Line::styled(
                "Press q or Enter to quit without submitting, Esc to stay.",
                Style::default().fg(t.text_dim),
            ),
        ];
        frame.render_widget(Paragraph::new(lines), inner);
    }
}

fn centered_rect(area: Rect, max_w: u16, max_h: u16) -> Rect {
    let w = max_w.min(area.width.saturating_sub(2)).max(20.min(area.width));
    let h = max_h.min(area.height.saturating_sub(2)).max(5.min(area.height));
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

fn cancelled_sentinel(result_path: &Path) -> PathBuf {
    let mut os = result_path.as_os_str().to_os_string();
    os.push(".cancelled");
    PathBuf::from(os)
}

fn write_file_atomic(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, content)
        .with_context(|| format!("failed to write temporary file {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("failed to write {}", path.display()))?;
    Ok(())
}

/// Entry point for `rex-scope plan`.
pub fn run_plan_command(opts: PlanLaunchOptions) -> Result<()> {
    if !opts.file.is_file() {
        bail!("plan file does not exist: {}", opts.file.display());
    }
    let source = fs::read_to_string(&opts.file)
        .with_context(|| format!("failed to read plan file {}", opts.file.display()))?;

    if !io::stdin().is_terminal() {
        return launch_plan_in_host(opts);
    }

    run_interactive_plan_tui(opts, source)
}

fn launch_plan_in_host(opts: PlanLaunchOptions) -> Result<()> {
    let Some(host) = Host::detect() else {
        bail!(
            "rex-scope plan requires an interactive TTY or a supported terminal multiplexer (Rex, Herdr, or tmux) to open a sibling review pane."
        );
    };
    let canonical_file = fs::canonicalize(&opts.file).unwrap_or_else(|_| opts.file.clone());
    let cwd = env::current_dir().unwrap_or_else(|_| {
        canonical_file
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    });
    let exe = env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "rex-scope".to_string());
    let own_pane = host.own_pane();

    let mut argv = vec![
        exe,
        "plan".to_string(),
        canonical_file.to_string_lossy().into_owned(),
    ];
    if let Some(title) = &opts.title {
        argv.push("--title".to_string());
        argv.push(title.clone());
    }

    let label = opts.title.clone().unwrap_or_else(|| {
        canonical_file
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| format!("plan: {n}"))
            .unwrap_or_else(|| "plan".to_string())
    });

    if opts.wait {
        let _temp_dir;
        let result_path = if let Some(path) = opts.result.clone() {
            _temp_dir = None;
            path
        } else {
            let dir = tempfile::tempdir().context("failed to create temp dir for --wait")?;
            let path = dir.path().join("plan-review.md");
            _temp_dir = Some(dir);
            path
        };
        let cancel_path = cancelled_sentinel(&result_path);
        let _ = fs::remove_file(&result_path);
        let _ = fs::remove_file(&cancel_path);

        argv.push("--result".to_string());
        argv.push(result_path.to_string_lossy().into_owned());

        let _pane_id = host.split_beside(own_pane.as_deref(), &cwd, &label, &argv)?;
        loop {
            if result_path.exists() {
                let text = fs::read_to_string(&result_path)
                    .with_context(|| format!("failed to read {}", result_path.display()))?;
                let mut out = io::stdout().lock();
                out.write_all(text.as_bytes())?;
                out.flush()?;
                return Ok(());
            }
            if cancel_path.exists() {
                let _ = fs::remove_file(&cancel_path);
                bail!("Plan review was closed without submitting a verdict.");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    if let Some(target) = opts.reply_to.clone().or_else(|| own_pane.clone()) {
        argv.push("--reply-to".to_string());
        argv.push(target);
    }
    if let Some(res) = &opts.result {
        argv.push("--result".to_string());
        argv.push(res.to_string_lossy().into_owned());
    }

    let pane_id = host.split_beside(own_pane.as_deref(), &cwd, &label, &argv)?;
    let mut out = io::stdout().lock();
    writeln!(out, "Opened plan review in {} pane {pane_id}.", host.label())?;
    out.flush()?;
    Ok(())
}

fn run_interactive_plan_tui(opts: PlanLaunchOptions, source: String) -> Result<()> {
    let title = opts.title.clone().unwrap_or_else(|| {
        opts.file
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Plan")
            .to_string()
    });
    let file_label = opts
        .file
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("plan.md")
        .to_string();

    let state = load_plan_state(&opts.file);
    let config = Config::load().unwrap_or_default();
    let custom_mermaid_cmd = config.markdown.mermaid_command.clone();

    // Enter raw mode before probing /dev/tty so OSC/Kitty/DA1 replies are never echoed
    // to the screen or buffered as canonical stdin keystrokes.
    enable_raw_mode()?;
    let (theme, kitty_supported, cell_px) = if theme::no_color_requested() {
        (Theme::no_color(), false, CellPixelSize::DEFAULT)
    } else {
        let light_hint = theme::detect_colorfgbg_light();
        let rex = crate::rex::detect();
        let block_id = rex
            .as_ref()
            .and_then(|r| r.current_block.as_deref())
            .filter(|s| !s.trim().is_empty());
        let local_theme = rex
            .as_ref()
            .filter(|r| r.is_local_rex_session())
            .and_then(|_| theme::load_local_rex_macos_theme());
        let caps = if local_theme.is_some() {
            theme::probe_pty_graphics_capabilities(Duration::from_millis(200))
        } else {
            theme::probe_pty_capabilities(Duration::from_millis(200))
        };
        let theme = if let Some(t) = local_theme {
            t
        } else if let Some(mut pal) = caps.palette {
            if let (Some(rex), Some(block_id)) = (rex.as_ref(), block_id)
                && let Ok(vt) = rex.query_terminal_palette(block_id)
            {
                let rex_pal = theme::parse_osc_palette_stream(&vt);
                for (slot, candidate) in pal.ansi.iter_mut().zip(rex_pal.ansi.iter()) {
                    if slot.is_none() {
                        *slot = *candidate;
                    }
                }
            }
            Theme::from_palette_with_hint(pal, light_hint)
        } else if let (Some(rex), Some(block_id)) = (rex.as_ref(), block_id)
            && let Ok(vt) = rex.query_terminal_palette(block_id)
            && let Some(t) = Theme::from_rex_vt_palette(&vt, light_hint)
        {
            t
        } else {
            Theme::ansi_fallback_with_light(light_hint.unwrap_or(false))
        };
        let rex_block_px = rex.as_ref().and_then(|r| {
            r.current_block
                .as_deref()
                .and_then(|b| r.query_block_size(b).ok().flatten())
        });
        let px = kitty::resolve_cell_pixel_size(
            None,
            caps.csi16t_cell_px,
            rex_block_px,
        );
        let px = kitty::query_tiocgwinsz_cell_px().unwrap_or(px);
        (theme, caps.kitty_graphics, px)
    };

    let kitty = KittySession::new(kitty_supported, cell_px);
    let mut app = PlanApp::new(title, file_label, source, state, theme, kitty);

    // Spawn background Mermaid rendering for any Mermaid fences when Kitty is enabled.
    let mermaid_rx = if app.kitty.is_supported() && app.has_mermaid() {
        let (tx, rx) = mpsc::channel::<MermaidJobResult>();
        let mermaid_theme = MermaidTheme::from_theme(&app.theme);
        let mut jobs = Vec::new();
        for block in &app.blocks {
            if let Some((_, _, src)) = block.mermaid_fences.first() {
                app.mermaid_cache
                    .insert(block.index, MermaidRenderState::Pending);
                jobs.push((block.index, src.clone()));
            }
        }
        std::thread::spawn(move || {
            for (block_index, src) in jobs {
                let res = mermaid::render_mermaid_to_png(
                    &src,
                    &mermaid_theme,
                    (1200, 900),
                    custom_mermaid_cmd.as_deref(),
                )
                .map(|png| {
                    let hash = kitty::hash_bytes(&png.png_bytes);
                    (png, hash)
                })
                .map_err(|e| e.to_string());
                if tx.send(MermaidJobResult { block_index, result: res }).is_err() {
                    break;
                }
            }
        });
        Some(rx)
    } else {
        None
    };

    let mut stdout = io::stdout();
    if let Err(err) = execute!(stdout, EnterAlternateScreen, EnableBracketedPaste) {
        let _ = disable_raw_mode();
        return Err(err.into());
    }
    let _ = input::enable_input_modes(&mut stdout);
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = match Terminal::new(backend) {
        Ok(t) => t,
        Err(err) => {
            let mut out = io::stdout();
            let _ = execute!(out, DisableBracketedPaste, LeaveAlternateScreen);
            let _ = disable_raw_mode();
            return Err(err.into());
        }
    };

    let run_res = (|| -> Result<()> {
        loop {
            if let Some(rx) = &mermaid_rx {
                while let Ok(job) = rx.try_recv() {
                    match job.result {
                        Ok((png, hash)) => {
                            app.mermaid_cache
                                .insert(job.block_index, MermaidRenderState::Ready { png, hash });
                        }
                        Err(msg) => {
                            app.mermaid_cache
                                .insert(job.block_index, MermaidRenderState::Failed(msg));
                        }
                    }
                }
            }

            let _ = execute!(terminal.backend_mut(), BeginSynchronizedUpdate);
            terminal.draw(|frame| app.draw(frame))?;
            let _ = app.kitty.flush_to(terminal.backend_mut());
            let _ = execute!(terminal.backend_mut(), EndSynchronizedUpdate);

            if app.should_quit {
                break;
            }

            if event::poll(Duration::from_millis(50))? {
                match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        let dirty = app.handle_key(key);
                        if dirty {
                            let _ = save_plan_state(&opts.file, &app.state);
                        }
                    }
                    Event::Paste(text) => app.handle_paste(&text),
                    _ => {}
                }
            }
        }
        Ok(())
    })();

    // Restore terminal cleanly before any stdout printing or error reporting.
    if app.kitty.is_supported() {
        let _ = terminal
            .backend_mut()
            .write_all(input::KITTY_CLEAR_ALL_SEQ.as_bytes());
    }
    let _ = input::disable_input_modes(terminal.backend_mut());
    let _ = execute!(
        terminal.backend_mut(),
        SetCursorStyle::DefaultUserShape,
        DisableBracketedPaste,
        LeaveAlternateScreen
    );
    let _ = disable_raw_mode();
    let _ = terminal.show_cursor();

    run_res?;

    if let Some((_verdict, formatted)) = app.submitted {
        if let Some(res_path) = &opts.result {
            write_file_atomic(res_path, &formatted)?;
        }
        if let Some(target_pane) = opts.reply_to.as_deref() {
            let host = Host::for_pane(target_pane)
                .or_else(Host::detect)
                .context("no multiplexer host available to deliver --reply-to")?;
            host.send_text(target_pane, &formatted, true)?;
        }
        if opts.print {
            let mut out = io::stdout().lock();
            out.write_all(formatted.as_bytes())?;
            out.flush()?;
        } else if opts.result.is_none() && opts.reply_to.is_none() {
            match RexClient::copy_to_clipboard(&formatted) {
                Ok(()) => {
                    let mut out = io::stdout().lock();
                    writeln!(out, "Copied plan review to clipboard.")?;
                    out.flush()?;
                }
                Err(_) => {
                    let mut out = io::stdout().lock();
                    out.write_all(formatted.as_bytes())?;
                    out.flush()?;
                }
            }
        }
    } else if let Some(res_path) = &opts.result {
        let _ = write_file_atomic(&cancelled_sentinel(res_path), "cancelled\n");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn plan_app_supports_navigation_comments_remove_replace_undo_diff_and_verdict() {
        let round1 = "# Plan\n\nOriginal intro.\n\n```mermaid\nflowchart LR\nA-->B\n```\n";
        let round2 = "# Plan\n\nUpdated intro.\n\n```mermaid\nflowchart LR\nA-->B\n```\n\nAdded step.\n";
        let state = PlanReviewState {
            round: 2,
            previous_source: Some(round1.to_string()),
            global_note: None,
            notes: Vec::new(),
        };
        let mut app = PlanApp::new(
            "Test Plan".into(),
            "PLAN.md".into(),
            round2.to_string(),
            state,
            Theme::ansi_fallback(),
            KittySession::disabled(),
        );

        assert_eq!(app.blocks.len(), 4);
        assert!(app.has_mermaid());

        // Jump to next changed block (block index 1 -> Modified "Updated intro.")
        app.handle_key(key(KeyCode::Char('d')));
        assert_eq!(app.focused, 1);

        // Comment on focused block
        app.handle_key(key(KeyCode::Char('c')));
        for ch in "Clarify scope".chars() {
            app.handle_key(key(KeyCode::Char(ch)));
        }
        assert!(app.handle_key(key(KeyCode::Enter)));
        assert_eq!(app.state.notes.len(), 1);
        assert_eq!(app.state.notes[0].block_index, 2);

        // Move to Mermaid block (index 2 -> block #3) and anchor comment to its source lines
        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.focused, 2);
        app.handle_key(key(KeyCode::Char('c')));
        for ch in "Fix arrow".chars() {
            app.handle_key(key(KeyCode::Char(ch)));
        }
        assert!(app.handle_key(key(KeyCode::Enter)));
        let mermaid_note = app.note_for_block(3).unwrap();
        assert_eq!(mermaid_note.lines, (5, 8));

        // Toggle remove on block #4, then undo cancel test
        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.focused, 3);
        assert!(app.handle_key(key(KeyCode::Char('x'))));
        assert!(matches!(app.note_for_block(4).unwrap().edit, PlanEdit::Remove));
        // Unmark remove -> saved in undo buffer, then U recovers it
        assert!(app.handle_key(key(KeyCode::Char('x'))));
        assert!(app.note_for_block(4).is_none());
        assert!(app.handle_key(key(KeyCode::Char('U'))));
        assert!(matches!(app.note_for_block(4).unwrap().edit, PlanEdit::Remove));

        // Render one frame to verify layout doesn't panic
        let backend = TestBackend::new(90, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();

        // Submit with verdict 3 (RequestChanges)
        app.handle_key(key(KeyCode::Char('S')));
        assert!(app.handle_key(key(KeyCode::Char('3'))));
        assert!(app.should_quit);
        let (verdict, formatted) = app.submitted.take().unwrap();
        assert_eq!(verdict, ReviewVerdict::RequestChanges);
        assert!(formatted.contains("Round 2"));
        assert!(formatted.contains("Clarify scope"));
        assert!(formatted.contains("Fix arrow"));
        assert!(formatted.contains("[remove] Block #4"));
        assert_eq!(app.state.round, 3);
        assert!(app.state.notes.is_empty());
    }
}
