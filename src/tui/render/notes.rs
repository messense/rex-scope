use super::*;
use crate::model::{AgentNote, AnchorKind};

#[derive(Default)]
pub(super) struct Notes(HashMap<usize, (String, Vec<Line<'static>>)>);

pub(super) trait AnchorRow {
    fn matches_note(&self, file: &FileDiff, note: &AgentNote) -> bool;
}

fn matches_line(file: &FileDiff, note: &AgentNote, old: Option<u32>, new: Option<u32>) -> bool {
    let anchor = &note.anchor;
    anchor.kind == AnchorKind::Lines
        && (new == Some(anchor.end_line)
            || (new.is_none()
                && old == Some(anchor.end_line)
                && file
                    .hunks
                    .iter()
                    .any(|h| h.hash == anchor.hunk_hash && h.new_count == 0)))
}

impl AnchorRow for SymbolTreeRow {
    fn matches_note(&self, file: &FileDiff, note: &AgentNote) -> bool {
        let anchor = &note.anchor;
        match self {
            Self::SymbolHeader { sym_idx, expanded } => {
                let sym = &file.symbols[*sym_idx];
                anchor.symbol_path.as_ref() == Some(&sym.id)
                    && (!expanded || sym.span_hash == anchor.hunk_hash)
            }
            Self::CodeLine {
                new_line, old_line, ..
            } => matches_line(file, note, *old_line, *new_line),
            _ => false,
        }
    }
}

impl AnchorRow for DiffRow {
    fn matches_note(&self, file: &FileDiff, note: &AgentNote) -> bool {
        let anchor = &note.anchor;
        match self {
            Self::HunkHeader { hunk_idx, .. } => file
                .hunks
                .get(*hunk_idx)
                .is_some_and(|h| h.hash == anchor.hunk_hash && anchor.kind == AnchorKind::Hunk),
            Self::Line {
                new_line, old_line, ..
            } => matches_line(file, note, *old_line, *new_line),
            _ => false,
        }
    }
}

impl AnchorRow for SplitRow {
    fn matches_note(&self, file: &FileDiff, note: &AgentNote) -> bool {
        match self {
            Self::Full(row) => row.matches_note(file, note),
            Self::Pair { left, right } => matches_line(
                file,
                note,
                left.as_ref().and_then(|s| s.line_no),
                right.as_ref().and_then(|s| s.line_no),
            ),
        }
    }
}

impl Notes {
    pub(super) fn prepare(
        app: &App,
        rows: &[impl AnchorRow],
        first: usize,
        cursor: Option<usize>,
        area: Rect,
        heights: &mut [usize],
    ) -> Self {
        let mut out = Self::default();
        let Some(file) = app.active_file() else {
            return out;
        };
        if !app.guidance.visible
            || app.composer.is_some()
            || app.selection_anchor.is_some()
            || cursor.is_none()
            || rows.is_empty()
            || area.height < 4
        {
            return out;
        }
        let t = &app.theme;
        for note in app
            .state
            .agent_notes
            .iter()
            .filter(|n| !n.dismissed && n.anchor.file == file.path)
        {
            let stale = note.is_stale(file);
            let index = if stale || note.anchor.kind == AnchorKind::File {
                if first != 0 {
                    continue;
                }
                0
            } else {
                let Some(i) = rows.iter().position(|r| r.matches_note(file, note)) else {
                    continue;
                };
                i
            };
            let selected = cursor == Some(index + first);
            if out.0.contains_key(&index) && Some(&note.id) != app.guidance.selected.as_ref() {
                continue;
            }
            let width = usize::from(area.width.saturating_sub(4));
            let limit = usize::from(area.height / 2).saturating_sub(1).max(1);
            let body = wrap_display_text(&note.body, width, width);
            let max = body.len().saturating_sub(limit);
            let offset = if selected && Some(&note.id) == app.guidance.selected.as_ref() {
                app.guidance.scroll.min(max)
            } else {
                0
            };
            let label = if stale { "Outdated" } else { note.kind.label() };
            let accent = if stale { t.changed_fg } else { t.thread_fg };
            let mut title = format!(" │ Agent · {label}");
            if note.anchor.kind == AnchorKind::File {
                title.push_str(" · File");
            } else if stale {
                title.push_str(&format!(" · L{}", note.anchor.start_line));
            }
            if max > 0 {
                title.push_str(&format!("   {}/{}", offset + 1, max + 1));
            }
            let mut lines = vec![Line::styled(
                title,
                Style::default().fg(accent).add_modifier(Modifier::BOLD),
            )];
            lines.extend(body.into_iter().skip(offset).take(limit).map(|s| {
                Line::from(vec![
                    Span::styled(" │ ", Style::default().fg(accent)),
                    Span::styled(
                        s,
                        Style::default().fg(if stale { t.text_muted } else { t.text }),
                    ),
                ])
            }));
            if selected {
                let mut hits = app.hit_map.borrow_mut();
                hits.active_note = Some(note.id.clone());
                hits.note_outdated = stale;
                hits.note_max_scroll = max;
            }
            out.0.insert(index, (note.id.clone(), lines));
        }
        for (i, (_, lines)) in &out.0 {
            heights[*i] += lines.len();
        }
        out
    }

    pub(super) fn append(
        &mut self,
        app: &App,
        idx: usize,
        area: Rect,
        row: &mut usize,
        items: &mut Vec<ListItem<'_>>,
    ) {
        let Some((id, lines)) = self.0.remove(&idx) else {
            return;
        };
        let height = lines
            .len()
            .min(usize::from(area.height).saturating_sub(*row));
        app.hit_map.borrow_mut().push(
            Rect::new(area.x, area.y + *row as u16, area.width, height as u16),
            ClickTarget::AgentNote(id),
        );
        items.extend(
            lines
                .into_iter()
                .take(height)
                .map(|l| ListItem::new(l).style(modal_block_style(&app.theme))),
        );
        *row += height;
    }
}
