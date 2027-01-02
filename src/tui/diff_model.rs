//! Headless diff-row and fold model shared across unified/split views,
//! navigation, folding, and rendering.

use crate::highlight;
use crate::model::{
    AnchorKind, DiffHunk, DiffLineKind, FileDiff, FileStatus, ReplyAuthor, ReviewThread,
    SymbolChange, SymbolNode, ThreadIntent, ThreadStatus,
};
use crate::syntax_diff::{self, LineOrigin};
use crate::tui::inline_threads::InlineThreads;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::ops::Range;

pub(super) const INSTANT_EXPLAIN_PROMPT: &str =
    "Explain this code concisely without editing files.";

/// Minimum line count for a newly added function body to fold under `SkimLevel::SignaturesOnly`.
const MIN_SKIM_BODY_LINES: u32 = 5;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkimLevel {
    #[default]
    Everything,
    HideTests,
    SignaturesOnly,
}

impl SkimLevel {
    pub const fn cycle(self) -> Self {
        match self {
            Self::Everything => Self::HideTests,
            Self::HideTests => Self::SignaturesOnly,
            Self::SignaturesOnly => Self::Everything,
        }
    }

    pub const fn cycle_prev(self) -> Self {
        match self {
            Self::Everything => Self::SignaturesOnly,
            Self::HideTests => Self::Everything,
            Self::SignaturesOnly => Self::HideTests,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Everything => "everything",
            Self::HideTests => "hide inline tests",
            Self::SignaturesOnly => "new signatures only",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Everything => "everything",
            Self::HideTests => "skim: tests",
            Self::SignaturesOnly => "skim: sigs",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkimFoldKind {
    InlineTests,
    NewBody,
    StepOther,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffRow {
    HunkHeader {
        hunk_idx: usize,
        text: String,
    },
    ContextGap {
        gap_id: String,
        new_start: u32,
        old_start: u32,
        line_count: usize,
    },
    SkimFold {
        fold_id: String,
        kind: SkimFoldKind,
        line_count: usize,
        label: String,
    },
    Line {
        hunk_idx: Option<usize>,
        hunk_hash: String,
        kind: DiffLineKind,
        origin: LineOrigin,
        old_line: Option<u32>,
        new_line: Option<u32>,
        text: String,
        emphasis: Vec<Range<usize>>,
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
        created_at: u64,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitSide {
    pub kind: DiffLineKind,
    pub origin: LineOrigin,
    pub line_no: Option<u32>,
    pub text: String,
    pub hunk_hash: String,
    pub emphasis: Vec<Range<usize>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SplitRow {
    Full(DiffRow),
    Pair {
        left: Option<SplitSide>,
        right: Option<SplitSide>,
    },
}

impl SplitRow {
    pub fn thread_id(&self) -> Option<&str> {
        match self {
            Self::Full(row) => row.thread_id(),
            Self::Pair { .. } => None,
        }
    }
}

pub(super) struct BuiltCodeLine {
    pub(super) kind: DiffLineKind,
    pub(super) old_line: Option<u32>,
    pub(super) new_line: Option<u32>,
    pub(super) text: String,
    pub(super) hunk_hash: String,
    pub(super) emphasis: Vec<Range<usize>>,
}

/// Owns per-file hunk folds, expanded unchanged-context gaps, skimming level, and step lens.
#[derive(Debug, Default, Clone)]
pub struct FoldState {
    folded_hunks: BTreeMap<String, BTreeSet<String>>,
    expanded_gaps: BTreeMap<String, usize>,
    pub expand_all_context: bool,
    pub skim_level: SkimLevel,
    pub step_lens: bool,
    opened_skim_folds: BTreeSet<String>,
}

impl FoldState {
    pub fn is_hunk_folded(&self, path: &str, hunk_hash: &str) -> bool {
        self.folded_hunks
            .get(path)
            .is_some_and(|hashes| hashes.contains(hunk_hash))
    }

    pub fn has_folded_hunks(&self, path: &str) -> bool {
        self.folded_hunks.contains_key(path)
    }

    pub fn set_hunk_folded(&mut self, path: &str, hunk_hash: &str, folded: bool) {
        if folded {
            self.folded_hunks
                .entry(path.to_owned())
                .or_default()
                .insert(hunk_hash.to_owned());
        } else if let Some(hashes) = self.folded_hunks.get_mut(path) {
            hashes.remove(hunk_hash);
        }
    }

    pub fn is_skim_open(&self, path: &str, fold_id: &str) -> bool {
        self.opened_skim_folds
            .contains(&format!("{path}::{fold_id}"))
    }

    pub fn toggle_skim_fold(&mut self, path: &str, fold_id: &str) -> bool {
        let key = format!("{path}::{fold_id}");
        if self.opened_skim_folds.remove(&key) {
            false
        } else {
            self.opened_skim_folds.insert(key);
            true
        }
    }

    pub fn cycle_skim_level(&mut self) -> SkimLevel {
        self.skim_level = self.skim_level.cycle();
        self.opened_skim_folds.clear();
        self.skim_level
    }

    pub fn cycle_skim_level_prev(&mut self) -> SkimLevel {
        self.skim_level = self.skim_level.cycle_prev();
        self.opened_skim_folds.clear();
        self.skim_level
    }

    pub fn toggle_step_lens(&mut self) -> bool {
        self.step_lens = !self.step_lens;
        self.opened_skim_folds.clear();
        self.step_lens
    }

    pub fn gap_visible(&self, path: &str, gap_id: &str, total: usize) -> usize {
        if self.expand_all_context {
            total
        } else {
            let full_key = format!("{path}::{gap_id}");
            self.expanded_gaps
                .get(&full_key)
                .copied()
                .unwrap_or(0)
                .min(total)
        }
    }

    pub fn expand_gap(&mut self, path: &str, gap_id: &str, amount: usize) {
        let key = format!("{path}::{gap_id}");
        let visible = self.expanded_gaps.entry(key).or_default();
        *visible = visible.saturating_add(amount);
    }

    pub fn expand_gap_full(&mut self, path: &str, gap_id: &str) {
        self.expanded_gaps
            .insert(format!("{path}::{gap_id}"), usize::MAX);
    }

    pub fn hash_for_file(&self, path: &str, state: &mut impl Hasher) {
        self.expand_all_context.hash(state);
        self.skim_level.hash(state);
        self.step_lens.hash(state);
        if let Some(folded) = self.folded_hunks.get(path) {
            folded.len().hash(state);
            for hash in folded {
                hash.hash(state);
            }
        }
        let prefix = format!("{path}::");
        for (k, v) in self.expanded_gaps.range(prefix.clone()..) {
            if !k.starts_with(&prefix) {
                break;
            }
            k.hash(state);
            v.hash(state);
        }
        for k in self.opened_skim_folds.range(prefix.clone()..) {
            if !k.starts_with(&prefix) {
                break;
            }
            k.hash(state);
        }
    }
}

/// Read-only view over either unified or split diff rows for shared navigation queries.
pub(super) enum DiffRows<'a> {
    Unified(&'a [DiffRow]),
    Split(&'a [SplitRow]),
}

impl<'a> DiffRows<'a> {
    pub(super) fn line_at(&self, cursor: usize) -> Option<u32> {
        match self {
            Self::Split(rows) => match rows.get(cursor)? {
                SplitRow::Pair { left, right } => right
                    .as_ref()
                    .and_then(|s| s.line_no)
                    .or_else(|| left.as_ref().and_then(|s| s.line_no)),
                SplitRow::Full(_) => None,
            },
            Self::Unified(rows) => match rows.get(cursor)? {
                DiffRow::Line {
                    old_line, new_line, ..
                } => (*new_line).or(*old_line),
                _ => None,
            },
        }
    }

    pub(super) fn find_line(&self, target_line: u32) -> Option<usize> {
        match self {
            Self::Split(rows) => rows
                .iter()
                .position(|r| {
                    matches!(r, SplitRow::Pair { right: Some(s), .. } if s.line_no == Some(target_line))
                })
                .or_else(|| {
                    rows.iter().position(|r| {
                        matches!(r, SplitRow::Pair { left: Some(s), .. } if s.line_no == Some(target_line))
                    })
                }),
            Self::Unified(rows) => rows
                .iter()
                .position(|r| matches!(r, DiffRow::Line { new_line, .. } if *new_line == Some(target_line)))
                .or_else(|| {
                    rows.iter().position(|r| {
                        matches!(r, DiffRow::Line { old_line, .. } if *old_line == Some(target_line))
                    })
                }),
        }
    }

    pub(super) fn find_old_line(&self, target: u32) -> Option<usize> {
        match self {
            Self::Split(rows) => rows.iter().position(|r| {
                matches!(r, SplitRow::Pair { left: Some(s), .. } if s.line_no == Some(target))
            }),
            Self::Unified(rows) => rows
                .iter()
                .position(|r| matches!(r, DiffRow::Line { old_line, .. } if *old_line == Some(target))),
        }
    }

    pub(super) fn find_gap(&self, gap_id: &str) -> Option<usize> {
        match self {
            Self::Split(rows) => rows.iter().position(|row| {
                matches!(row, SplitRow::Full(DiffRow::ContextGap { gap_id: id, .. }) if id == gap_id)
            }),
            Self::Unified(rows) => rows.iter().position(|row| {
                matches!(row, DiffRow::ContextGap { gap_id: id, .. } if id == gap_id)
            }),
        }
    }

    pub(super) fn gap_at(&self, cursor: usize) -> Option<String> {
        match self {
            Self::Split(rows) => match rows.get(cursor) {
                Some(SplitRow::Full(DiffRow::ContextGap { gap_id, .. })) => Some(gap_id.clone()),
                _ => None,
            },
            Self::Unified(rows) => match rows.get(cursor) {
                Some(DiffRow::ContextGap { gap_id, .. }) => Some(gap_id.clone()),
                _ => None,
            },
        }
    }

    pub(super) fn skim_fold_at(&self, cursor: usize) -> Option<String> {
        match self {
            Self::Split(rows) => match rows.get(cursor) {
                Some(SplitRow::Full(DiffRow::SkimFold { fold_id, .. })) => Some(fold_id.clone()),
                _ => None,
            },
            Self::Unified(rows) => match rows.get(cursor) {
                Some(DiffRow::SkimFold { fold_id, .. }) => Some(fold_id.clone()),
                _ => None,
            },
        }
    }

    pub(super) fn hunk_headers(&self) -> Vec<(usize, usize)> {
        let header = |i, row: &DiffRow| match row {
            DiffRow::HunkHeader { hunk_idx, .. } => Some((i, *hunk_idx)),
            _ => None,
        };
        match self {
            Self::Split(rows) => rows
                .iter()
                .enumerate()
                .filter_map(|(i, r)| match r {
                    SplitRow::Full(row) => header(i, row),
                    _ => None,
                })
                .collect(),
            Self::Unified(rows) => rows
                .iter()
                .enumerate()
                .filter_map(|(i, r)| header(i, r))
                .collect(),
        }
    }
}

pub(super) struct DiffRowInput<'a> {
    pub(super) file: &'a FileDiff,
    pub(super) cached_lines: Option<&'a [String]>,
    pub(super) symbol_filter: Option<&'a SymbolNode>,
    pub(super) active_step_symbol: Option<&'a SymbolNode>,
    pub(super) matching_threads: &'a [&'a ReviewThread],
    pub(super) inline_threads: &'a InlineThreads,
    pub(super) folds: &'a FoldState,
    pub(super) respect_hunk_folds: bool,
    pub(super) aligned_blocks: &'a highlight::AlignedBlocks,
    pub(super) compute_emphasis: bool,
}

struct SkimRegion {
    fold_id: String,
    kind: SkimFoldKind,
    start: u32,
    end: u32,
    label: String,
}

fn collect_skim_regions(
    file: &FileDiff,
    folds: &FoldState,
    active_step_symbol: Option<&SymbolNode>,
) -> Vec<SkimRegion> {
    let mut regions = Vec::new();
    if folds.step_lens
        && let Some(step_sym) = active_step_symbol
        && !step_sym.is_removed()
    {
        if step_sym.start_line > 1 {
            let fold_id = format!("step-before:{}", step_sym.id);
            if !folds.is_skim_open(&file.path, &fold_id) {
                regions.push(SkimRegion {
                    fold_id,
                    kind: SkimFoldKind::StepOther,
                    start: 1,
                    end: step_sym.start_line - 1,
                    label: format!("before step `{}`", step_sym.name),
                });
            }
        }
        let fold_id = format!("step-after:{}", step_sym.id);
        if !folds.is_skim_open(&file.path, &fold_id) {
            regions.push(SkimRegion {
                fold_id,
                kind: SkimFoldKind::StepOther,
                start: step_sym.end_line.saturating_add(1),
                end: u32::MAX,
                label: format!("after step `{}`", step_sym.name),
            });
        }
    }
    if folds.skim_level == SkimLevel::Everything {
        return regions;
    }
    for sym in &file.symbols {
        if sym.is_removed() {
            continue;
        }
        if sym.is_test {
            let fold_id = format!("skim-test:{}", sym.id);
            if !folds.is_skim_open(&file.path, &fold_id) {
                regions.push(SkimRegion {
                    fold_id,
                    kind: SkimFoldKind::InlineTests,
                    start: sym.start_line,
                    end: sym.end_line,
                    label: format!("test `{}`", sym.name),
                });
            }
            continue;
        }
        if folds.skim_level == SkimLevel::SignaturesOnly
            && sym.change == SymbolChange::Added
            && let Some((bs, be)) = sym.body_range
            && be.saturating_sub(bs) + 1 >= MIN_SKIM_BODY_LINES
        {
            let fold_id = format!("skim-body:{}", sym.id);
            if !folds.is_skim_open(&file.path, &fold_id) {
                regions.push(SkimRegion {
                    fold_id,
                    kind: SkimFoldKind::NewBody,
                    start: bs,
                    end: be,
                    label: format!("new body `{}`", sym.name),
                });
            }
        }
    }
    regions
}

pub(super) fn build_diff_rows(input: &DiffRowInput<'_>) -> Vec<DiffRow> {
    let file = input.file;
    let symbol_filter = input.symbol_filter;
    let matching_threads = input.matching_threads;

    if file.binary {
        let mut rows = vec![DiffRow::EmptyNotice(format!(
            "Binary file `{}` ({}).",
            file.path,
            file.status.code()
        ))];
        for thread in matching_threads {
            push_thread_rows(input.inline_threads, &mut rows, thread);
        }
        return rows;
    }

    let cached_lines = if file.status == FileStatus::Deleted {
        None
    } else {
        input.cached_lines
    };

    let line_origins = syntax_diff::classify_file_hunks(&file.path, &file.hunks);
    let skim_regions = if symbol_filter.is_none() && input.respect_hunk_folds {
        collect_skim_regions(file, input.folds, input.active_step_symbol)
    } else {
        Vec::new()
    };

    let mut placed_thread_ids: Vec<&str> = Vec::new();
    let mut rows = Vec::new();

    let mut cursor_new: u32 = 1;
    let mut cursor_old: u32 = 1;
    let mut prev_sym_new_end: Option<u32> = None;
    let mut prev_sym_old_end: Option<u32> = None;

    for (hunk_idx, hunk) in file.hunks.iter().enumerate() {
        if let Some(sym) = symbol_filter
            && !hunk_overlaps_symbol(hunk, sym)
        {
            continue;
        }

        // Brief step lens: fold hunks unrelated to the active walkthrough step's symbol.
        if symbol_filter.is_none()
            && input.respect_hunk_folds
            && input.folds.step_lens
            && let Some(step_sym) = input.active_step_symbol
            && !hunk_overlaps_symbol(hunk, step_sym)
        {
            let fold_id = format!("step-other:{hunk_idx}");
            if !input.folds.is_skim_open(&file.path, &fold_id) {
                let changed = hunk
                    .lines
                    .iter()
                    .filter(|l| matches!(l.kind, DiffLineKind::Add | DiffLineKind::Delete))
                    .count()
                    .max(1);
                rows.push(DiffRow::SkimFold {
                    fold_id,
                    kind: SkimFoldKind::StepOther,
                    line_count: changed,
                    label: format!("outside step `{}`", step_sym.name),
                });
                for thread in matching_threads {
                    if !placed_thread_ids.contains(&thread.id.as_str())
                        && ((thread.anchor.kind == AnchorKind::Hunk
                            && thread.anchor.hunk_hash == hunk.hash)
                            || (thread.anchor.kind == AnchorKind::Lines
                                && hunk.lines.iter().any(|l| {
                                    l.new_line.or(l.old_line) == Some(thread.anchor.end_line)
                                })))
                    {
                        placed_thread_ids.push(thread.id.as_str());
                        push_thread_rows(input.inline_threads, &mut rows, thread);
                    }
                }
                cursor_new = if hunk.new_count == 0 {
                    hunk.new_start.saturating_add(1)
                } else {
                    hunk.new_start.saturating_add(hunk.new_count)
                };
                cursor_old = if hunk.old_count == 0 {
                    hunk.old_start.saturating_add(1)
                } else {
                    hunk.old_start.saturating_add(hunk.old_count)
                };
                continue;
            }
        }

        if symbol_filter.is_none() {
            if let Some(file_lines) = cached_lines {
                let h_new_start = if hunk.new_count == 0 {
                    hunk.new_start.saturating_add(1)
                } else {
                    hunk.new_start.max(1)
                };

                if h_new_start > cursor_new {
                    let gap_count = (h_new_start - cursor_new) as usize;
                    let gap_id = format!("before-hunk-{hunk_idx}");
                    emit_context_gap_or_lines(
                        input,
                        file_lines,
                        &gap_id,
                        cursor_new,
                        cursor_old,
                        gap_count,
                        &mut placed_thread_ids,
                        &mut rows,
                    );
                }
            }
        } else if let (Some(sym), Some(file_lines), Some(prev_new), Some(prev_old)) = (
            symbol_filter,
            cached_lines,
            prev_sym_new_end,
            prev_sym_old_end,
        ) {
            let first_new = hunk.lines.iter().filter_map(|l| l.new_line).find(|&n| {
                n >= sym.start_line.saturating_sub(2) && n <= sym.end_line.saturating_add(2)
            });
            if let Some(next_new) = first_new
                && !sym.is_removed()
                && next_new > prev_new + 1
            {
                let gap_count = (next_new - prev_new - 1) as usize;
                let gap_id = format!("sym-{}-before-hunk-{hunk_idx}", sym.id);
                emit_context_gap_or_lines(
                    input,
                    file_lines,
                    &gap_id,
                    prev_new + 1,
                    prev_old + 1,
                    gap_count,
                    &mut placed_thread_ids,
                    &mut rows,
                );
            }
        }

        rows.push(DiffRow::HunkHeader {
            hunk_idx,
            text: hunk.header.clone(),
        });

        for thread in matching_threads {
            if thread.anchor.kind == AnchorKind::Hunk && thread.anchor.hunk_hash == hunk.hash {
                placed_thread_ids.push(thread.id.as_str());
                push_thread_rows(input.inline_threads, &mut rows, thread);
            }
        }

        if symbol_filter.is_none() {
            cursor_new = if hunk.new_count == 0 {
                hunk.new_start.saturating_add(1)
            } else {
                hunk.new_start.saturating_add(hunk.new_count)
            };
            cursor_old = if hunk.old_count == 0 {
                hunk.old_start.saturating_add(1)
            } else {
                hunk.old_start.saturating_add(hunk.old_count)
            };
        }

        if input.respect_hunk_folds && input.folds.is_hunk_folded(&file.path, &hunk.hash) {
            // Keep conversations reachable while the patch itself is hidden.
            for thread in matching_threads {
                if thread.anchor.kind == AnchorKind::Lines
                    && !placed_thread_ids.contains(&thread.id.as_str())
                    && hunk.lines.iter().any(|line| {
                        line.new_line.or(line.old_line) == Some(thread.anchor.end_line)
                    })
                {
                    placed_thread_ids.push(thread.id.as_str());
                    push_thread_rows(input.inline_threads, &mut rows, thread);
                }
            }
            if symbol_filter.is_some() {
                prev_sym_new_end = hunk.lines.iter().rev().find_map(|l| l.new_line);
                prev_sym_old_end = hunk.lines.iter().rev().find_map(|l| l.old_line);
            }
            continue;
        }

        // Compute intra-line emphasis on hunk lines before filtering / interleaving threads.
        let hunk_emphases = input.compute_emphasis.then(|| {
            line_emphasis(
                input.aligned_blocks,
                hunk.lines.iter().map(|l| (l.kind, l.text.as_str())),
            )
        });
        let hunk_new_lines: BTreeSet<u32> = if matching_threads.is_empty() {
            BTreeSet::new()
        } else {
            hunk.lines.iter().filter_map(|l| l.new_line).collect()
        };

        let mut next_new = hunk_initial_new_line(hunk);
        let mut active_skim_fold: Option<usize> = None;
        for (line_idx, line) in hunk.lines.iter().enumerate() {
            let sym_line = symbol_filter.and_then(|sym| {
                if sym.is_removed() {
                    line.old_line
                } else {
                    Some(line.new_line.unwrap_or(next_new))
                }
            });
            let cur_new = line.new_line.unwrap_or(next_new);
            if let Some(n) = line.new_line {
                next_new = n + 1;
            }
            if let Some(sym) = symbol_filter {
                let margin = 2u32;
                let lo = sym.start_line.saturating_sub(margin);
                let hi = sym.end_line.saturating_add(margin);
                if !sym_line.is_some_and(|n| (lo..=hi).contains(&n)) {
                    continue;
                }
                if let Some(n) = line.new_line {
                    prev_sym_new_end = Some(n);
                }
                if let Some(o) = line.old_line {
                    prev_sym_old_end = Some(o);
                }
            }

            let match_ln = match line.new_line {
                _ if symbol_filter.is_some_and(SymbolNode::is_removed) => line.old_line,
                Some(n) => Some(n),
                None => line.old_line.filter(|o| !hunk_new_lines.contains(o)),
            };

            if !skim_regions.is_empty()
                && let Some((r_idx, region)) = skim_regions
                    .iter()
                    .enumerate()
                    .find(|(_, r)| (r.start..=r.end).contains(&cur_new))
            {
                if active_skim_fold == Some(r_idx) {
                    if let Some(DiffRow::SkimFold { line_count, .. }) = rows.last_mut() {
                        *line_count += 1;
                    }
                } else {
                    active_skim_fold = Some(r_idx);
                    rows.push(DiffRow::SkimFold {
                        fold_id: region.fold_id.clone(),
                        kind: region.kind,
                        line_count: 1,
                        label: region.label.clone(),
                    });
                }
                if let Some(ln) = match_ln {
                    for thread in matching_threads {
                        if !placed_thread_ids.contains(&thread.id.as_str())
                            && thread.anchor.kind == AnchorKind::Lines
                            && thread.anchor.end_line == ln
                        {
                            placed_thread_ids.push(thread.id.as_str());
                            push_thread_rows(input.inline_threads, &mut rows, thread);
                            active_skim_fold = None;
                        }
                    }
                }
                continue;
            }
            active_skim_fold = None;

            let origin = line_origins.get(hunk_idx, line_idx);
            let emphasis = if origin == LineOrigin::Changed {
                hunk_emphases
                    .as_ref()
                    .map_or_else(Vec::new, |e| e[line_idx].clone())
            } else {
                Vec::new()
            };
            rows.push(DiffRow::Line {
                hunk_idx: Some(hunk_idx),
                hunk_hash: hunk.hash.clone(),
                kind: line.kind,
                origin,
                old_line: line.old_line,
                new_line: line.new_line,
                text: line.text.clone(),
                emphasis,
            });

            if let Some(ln) = match_ln {
                for thread in matching_threads {
                    if !placed_thread_ids.contains(&thread.id.as_str())
                        && thread.anchor.kind == AnchorKind::Lines
                        && thread.anchor.end_line == ln
                    {
                        placed_thread_ids.push(thread.id.as_str());
                        push_thread_rows(input.inline_threads, &mut rows, thread);
                    }
                }
            }
        }
    }

    // Trailing unchanged context gap after the last hunk in FullFileDiff.
    if symbol_filter.is_none()
        && !file.hunks.is_empty()
        && let Some(file_lines) = cached_lines
    {
        let total_lines = file_lines.len() as u32;
        if cursor_new <= total_lines {
            let gap_count = (total_lines - cursor_new + 1) as usize;
            emit_context_gap_or_lines(
                input,
                file_lines,
                "after-last-hunk",
                cursor_new,
                cursor_old,
                gap_count,
                &mut placed_thread_ids,
                &mut rows,
            );
        }
    }

    if rows.is_empty() {
        if symbol_filter.is_none()
            && file.hunks.is_empty()
            && let Some(file_lines) = cached_lines
            && !file_lines.is_empty()
        {
            for (idx, line_text) in file_lines.iter().enumerate() {
                let ln = (idx + 1) as u32;
                rows.push(DiffRow::Line {
                    hunk_idx: None,
                    hunk_hash: file.file_sha.clone(),
                    kind: DiffLineKind::Context,
                    origin: LineOrigin::Changed,
                    old_line: Some(ln),
                    new_line: Some(ln),
                    text: line_text.clone(),
                    emphasis: Vec::new(),
                });
                for thread in matching_threads {
                    if !placed_thread_ids.contains(&thread.id.as_str())
                        && thread.anchor.kind == AnchorKind::Lines
                        && thread.anchor.end_line == ln
                    {
                        placed_thread_ids.push(thread.id.as_str());
                        push_thread_rows(input.inline_threads, &mut rows, thread);
                    }
                }
            }
        } else if let Some(sym) = symbol_filter {
            rows.push(DiffRow::EmptyNotice(format!(
                "No changes inside `{}`, lines {}–{}. Esc goes back to the symbols, 3 opens the file diff.",
                sym.id, sym.start_line, sym.end_line
            )));
        } else {
            rows.push(DiffRow::EmptyNotice(format!(
                "No diff hunks in `{}`.",
                file.path
            )));
        }
    }

    let mut file_threads = Vec::new();
    for thread in matching_threads {
        if thread.anchor.kind == AnchorKind::File {
            push_thread_rows(input.inline_threads, &mut file_threads, thread);
        } else if !placed_thread_ids.contains(&thread.id.as_str()) {
            placed_thread_ids.push(thread.id.as_str());
            push_thread_rows(input.inline_threads, &mut rows, thread);
        }
    }

    rows.splice(..0, file_threads);
    rows
}

#[allow(clippy::too_many_arguments)]
fn emit_context_gap_or_lines<'a>(
    input: &DiffRowInput<'a>,
    file_lines: &[String],
    gap_id: &str,
    new_start: u32,
    old_start: u32,
    line_count: usize,
    placed_thread_ids: &mut Vec<&'a str>,
    rows: &mut Vec<DiffRow>,
) {
    if line_count == 0 {
        return;
    }
    let file = input.file;
    let visible = input.folds.gap_visible(&file.path, gap_id, line_count);
    let remaining = line_count - visible;
    // Reveal leading context upwards from the first patch, other gaps downwards.
    let leading = gap_id == "before-hunk-0";
    let start = if leading { remaining } else { 0 };
    let gap = |offset: usize| DiffRow::ContextGap {
        gap_id: gap_id.to_owned(),
        new_start: new_start + offset as u32,
        old_start: old_start + offset as u32,
        line_count: remaining,
    };
    if leading && remaining > 0 {
        rows.push(gap(0));
    }
    let is_new_file = matches!(file.status, FileStatus::Added | FileStatus::Untracked);
    for offset in start..start + visible {
        let new_ln = new_start + offset as u32;
        let old_ln = if is_new_file {
            None
        } else {
            Some(old_start + offset as u32)
        };
        let text = file_lines
            .get((new_ln.saturating_sub(1)) as usize)
            .cloned()
            .unwrap_or_default();
        rows.push(DiffRow::Line {
            hunk_idx: None,
            hunk_hash: file.file_sha.clone(),
            kind: DiffLineKind::Context,
            origin: LineOrigin::Changed,
            old_line: old_ln,
            new_line: Some(new_ln),
            text,
            emphasis: Vec::new(),
        });
        for thread in input.matching_threads {
            if !placed_thread_ids.contains(&thread.id.as_str())
                && thread.anchor.kind == AnchorKind::Lines
                && thread.anchor.end_line == new_ln
            {
                placed_thread_ids.push(thread.id.as_str());
                push_thread_rows(input.inline_threads, rows, thread);
            }
        }
    }
    if !leading && remaining > 0 {
        rows.push(gap(visible));
    }
}

pub(super) fn emphasize_built_lines(
    blocks: &highlight::AlignedBlocks,
    lines: &mut [BuiltCodeLine],
) {
    let emphasis = line_emphasis(blocks, lines.iter().map(|l| (l.kind, l.text.as_str())));
    for (line, emphasis) in lines.iter_mut().zip(emphasis) {
        line.emphasis = emphasis;
    }
}

pub(super) fn build_expanded_symbol_lines(
    blocks: &highlight::AlignedBlocks,
    file: &FileDiff,
    sym: &SymbolNode,
    cached_lines: Option<&[String]>,
) -> Vec<BuiltCodeLine> {
    let mut out: Vec<BuiltCodeLine> = Vec::new();

    if sym.is_removed() || cached_lines.is_none() {
        for hunk in &file.hunks {
            if !hunk_overlaps_symbol(hunk, sym) {
                continue;
            }
            let mut next_new = hunk_initial_new_line(hunk);
            for line in &hunk.lines {
                let sym_line = if sym.is_removed() {
                    line.old_line
                } else {
                    Some(line.new_line.unwrap_or(next_new))
                };
                if let Some(n) = line.new_line {
                    next_new = n + 1;
                }
                if !sym_line.is_some_and(|n| (sym.start_line..=sym.end_line).contains(&n)) {
                    continue;
                }
                out.push(BuiltCodeLine {
                    kind: line.kind,
                    old_line: line.old_line,
                    new_line: line.new_line,
                    text: line.text.clone(),
                    hunk_hash: hunk.hash.clone(),
                    emphasis: Vec::new(),
                });
            }
        }
        emphasize_built_lines(blocks, &mut out);
        return out;
    }

    let file_lines = cached_lines.unwrap_or(&[]);
    let mut hunk_new_lines: BTreeMap<u32, (DiffLineKind, Option<u32>, String, String)> =
        BTreeMap::new();
    let mut deletes_before_new: BTreeMap<u32, Vec<(Option<u32>, String, String)>> = BTreeMap::new();

    for hunk in &file.hunks {
        if !hunk_overlaps_symbol(hunk, sym) {
            continue;
        }
        let mut next_new = hunk.new_start.max(1);
        let mut pending_dels: Vec<(Option<u32>, String, String)> = Vec::new();
        let mut last_line_in_sym_edited = false;

        for line in &hunk.lines {
            match line.kind {
                DiffLineKind::Delete => {
                    pending_dels.push((line.old_line, line.text.clone(), hunk.hash.clone()));
                }
                DiffLineKind::Add | DiffLineKind::Context => {
                    let new_ln = line.new_line.unwrap_or(next_new);
                    if !pending_dels.is_empty() {
                        let include = if new_ln > sym.start_line && new_ln <= sym.end_line {
                            true
                        } else if new_ln == sym.start_line {
                            line.kind == DiffLineKind::Add || sym.start_line == sym.end_line
                        } else if new_ln == sym.end_line + 1 {
                            last_line_in_sym_edited
                        } else {
                            false
                        };
                        if include {
                            deletes_before_new
                                .entry(new_ln)
                                .or_default()
                                .append(&mut pending_dels);
                        } else {
                            pending_dels.clear();
                        }
                    }

                    if new_ln >= sym.start_line && new_ln <= sym.end_line {
                        hunk_new_lines.insert(
                            new_ln,
                            (line.kind, line.old_line, line.text.clone(), hunk.hash.clone()),
                        );
                        last_line_in_sym_edited =
                            new_ln == sym.end_line && line.kind != DiffLineKind::Context;
                    } else {
                        last_line_in_sym_edited = false;
                    }
                    next_new = new_ln + 1;
                }
            }
        }

        if !pending_dels.is_empty()
            && ((next_new > sym.start_line && next_new <= sym.end_line)
                || (next_new == sym.end_line + 1 && last_line_in_sym_edited))
        {
            deletes_before_new
                .entry(next_new)
                .or_default()
                .append(&mut pending_dels);
        }
    }

    for ln in sym.start_line..=sym.end_line {
        if let Some(dels) = deletes_before_new.remove(&ln) {
            for (old_line, text, hunk_hash) in dels {
                out.push(BuiltCodeLine {
                    kind: DiffLineKind::Delete,
                    old_line,
                    new_line: None,
                    text,
                    hunk_hash,
                    emphasis: Vec::new(),
                });
            }
        }

        if let Some((kind, old_line, text, hunk_hash)) = hunk_new_lines.remove(&ln) {
            out.push(BuiltCodeLine {
                kind,
                old_line,
                new_line: Some(ln),
                text,
                hunk_hash,
                emphasis: Vec::new(),
            });
        } else if let Some(src_line) = file_lines.get((ln.saturating_sub(1)) as usize) {
            out.push(BuiltCodeLine {
                kind: DiffLineKind::Context,
                old_line: estimate_old_line(file, ln),
                new_line: Some(ln),
                text: src_line.clone(),
                hunk_hash: sym.span_hash.clone(),
                emphasis: Vec::new(),
            });
        }
    }

    if let Some(dels) = deletes_before_new.remove(&(sym.end_line + 1)) {
        for (old_line, text, hunk_hash) in dels {
            out.push(BuiltCodeLine {
                kind: DiffLineKind::Delete,
                old_line,
                new_line: None,
                text,
                hunk_hash,
                emphasis: Vec::new(),
            });
        }
    }

    emphasize_built_lines(blocks, &mut out);
    out
}

pub(super) fn estimate_old_line(file: &FileDiff, new_line: u32) -> Option<u32> {
    if matches!(file.status, FileStatus::Added | FileStatus::Untracked) {
        return None;
    }
    let mut offset: isize = 0;
    for h in &file.hunks {
        let h_new_end = if h.new_count == 0 {
            h.new_start
        } else {
            h.new_start + h.new_count - 1
        };
        if h_new_end < new_line {
            offset += h.old_count as isize - h.new_count as isize;
        }
    }
    let candidate = new_line as isize + offset;
    u32::try_from(candidate).ok().filter(|&v| v > 0)
}

/// Word-level emphasis for each line, comparing every block of deletions with the additions after it.
pub(super) fn line_emphasis<'a>(
    blocks: &highlight::AlignedBlocks,
    lines: impl Iterator<Item = (DiffLineKind, &'a str)>,
) -> Vec<Vec<Range<usize>>> {
    let lines: Vec<_> = lines.collect();
    let mut out = vec![Vec::new(); lines.len()];
    let run_end = |start: usize, kind| {
        start + lines[start..].iter().take_while(|(k, _)| *k == kind).count()
    };
    let mut i = 0;
    while i < lines.len() {
        let adds = run_end(i, DiffLineKind::Delete);
        let end = run_end(adds, DiffLineKind::Add);
        if adds == i || end == adds {
            i = end.max(i + 1);
            continue;
        }
        let text = |range: Range<usize>| lines[range].iter().map(|(_, t)| *t).collect::<Vec<_>>();
        for pair in blocks.align(&text(i..adds), &text(adds..end)).iter() {
            if let Some(old) = pair.old {
                out[i + old] = pair.old_changes.clone();
            }
            if let Some(new) = pair.new {
                out[adds + new] = pair.new_changes.clone();
            }
        }
        i = end;
    }
    out
}

pub(super) fn is_thread_diff_row(row: &DiffRow) -> bool {
    matches!(
        row,
        DiffRow::ThreadHeader { .. }
            | DiffRow::ThreadBody { .. }
            | DiffRow::ThreadSuggestion { .. }
            | DiffRow::ThreadReply { .. }
    )
}

pub(super) fn build_split_rows(
    blocks: &highlight::AlignedBlocks,
    unified: &[DiffRow],
) -> Vec<SplitRow> {
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < unified.len() {
        match &unified[i] {
            DiffRow::Line {
                kind: DiffLineKind::Context,
                origin,
                old_line,
                new_line,
                text,
                hunk_hash,
                ..
            } => {
                out.push(SplitRow::Pair {
                    left: Some(SplitSide {
                        kind: DiffLineKind::Context,
                        origin: *origin,
                        line_no: *old_line,
                        text: text.clone(),
                        hunk_hash: hunk_hash.clone(),
                        emphasis: Vec::new(),
                    }),
                    right: Some(SplitSide {
                        kind: DiffLineKind::Context,
                        origin: *origin,
                        line_no: *new_line,
                        text: text.clone(),
                        hunk_hash: hunk_hash.clone(),
                        emphasis: Vec::new(),
                    }),
                });
                i += 1;
            }
            DiffRow::Line {
                kind: DiffLineKind::Delete | DiffLineKind::Add,
                ..
            } => {
                // Collect contiguous Delete run (with any attached thread rows) followed by Add run.
                let mut dels: Vec<(SplitSide, Vec<DiffRow>)> = Vec::new();
                while i < unified.len() {
                    if let DiffRow::Line {
                        kind: DiffLineKind::Delete,
                        origin,
                        old_line,
                        text,
                        hunk_hash,
                        ..
                    } = &unified[i]
                    {
                        let side = SplitSide {
                            kind: DiffLineKind::Delete,
                            origin: *origin,
                            line_no: *old_line,
                            text: text.clone(),
                            hunk_hash: hunk_hash.clone(),
                            emphasis: Vec::new(),
                        };
                        i += 1;
                        let mut attached = Vec::new();
                        while i < unified.len() && is_thread_diff_row(&unified[i]) {
                            attached.push(unified[i].clone());
                            i += 1;
                        }
                        dels.push((side, attached));
                    } else {
                        break;
                    }
                }

                let mut adds: Vec<(SplitSide, Vec<DiffRow>)> = Vec::new();
                while i < unified.len() {
                    if let DiffRow::Line {
                        kind: DiffLineKind::Add,
                        origin,
                        new_line,
                        text,
                        hunk_hash,
                        ..
                    } = &unified[i]
                    {
                        let side = SplitSide {
                            kind: DiffLineKind::Add,
                            origin: *origin,
                            line_no: *new_line,
                            text: text.clone(),
                            hunk_hash: hunk_hash.clone(),
                            emphasis: Vec::new(),
                        };
                        i += 1;
                        let mut attached = Vec::new();
                        while i < unified.len() && is_thread_diff_row(&unified[i]) {
                            attached.push(unified[i].clone());
                            i += 1;
                        }
                        adds.push((side, attached));
                    } else {
                        break;
                    }
                }

                fn texts(sides: &[(SplitSide, Vec<DiffRow>)]) -> Vec<&str> {
                    sides.iter().map(|(side, _)| side.text.as_str()).collect()
                }
                for pair in blocks.align(&texts(&dels), &texts(&adds)).iter() {
                    let old = pair.old.map(|idx| &dels[idx]);
                    let new = pair.new.map(|idx| &adds[idx]);
                    let side =
                        |from: Option<&(SplitSide, Vec<DiffRow>)>, changes: &[Range<usize>]| {
                            from.map(|(side, _)| SplitSide {
                                emphasis: if side.origin == LineOrigin::Changed {
                                    changes.to_vec()
                                } else {
                                    Vec::new()
                                },
                                ..side.clone()
                            })
                        };
                    let left = side(old, &pair.old_changes);
                    let right = side(new, &pair.new_changes);
                    out.push(SplitRow::Pair { left, right });
                    for (_, threads) in old.into_iter().chain(new) {
                        out.extend(threads.iter().cloned().map(SplitRow::Full));
                    }
                }
            }
            other => {
                out.push(SplitRow::Full(other.clone()));
                i += 1;
            }
        }
    }

    out
}

pub(super) fn hunk_initial_new_line(hunk: &DiffHunk) -> u32 {
    if hunk.new_count == 0 {
        hunk.new_start.saturating_add(1)
    } else {
        hunk.new_start.max(1)
    }
}

pub(super) fn hunk_overlaps_symbol(hunk: &DiffHunk, sym: &SymbolNode) -> bool {
    if sym.is_removed() {
        if hunk.lines.is_empty() {
            let old_end = hunk
                .old_start
                .saturating_add(hunk.old_count.saturating_sub(1));
            return hunk.old_count > 0
                && hunk.old_start <= sym.end_line
                && old_end >= sym.start_line;
        }
        return hunk.lines.iter().any(|line| {
            line.kind == DiffLineKind::Delete
                && line
                    .old_line
                    .is_some_and(|o| (sym.start_line..=sym.end_line).contains(&o))
        });
    }

    if hunk.lines.is_empty() {
        let new_end = hunk
            .new_start
            .saturating_add(hunk.new_count.saturating_sub(1));
        return hunk.new_count > 0
            && hunk.new_start <= sym.end_line
            && new_end >= sym.start_line;
    }

    let mut next_new = hunk_initial_new_line(hunk);
    for line in &hunk.lines {
        match line.kind {
            DiffLineKind::Add => {
                let new_ln = line.new_line.unwrap_or(next_new);
                if (sym.start_line..=sym.end_line).contains(&new_ln) {
                    return true;
                }
                next_new = new_ln + 1;
            }
            DiffLineKind::Delete => {
                if sym.start_line < next_new && next_new <= sym.end_line {
                    return true;
                }
            }
            DiffLineKind::Context => {
                if let Some(new_ln) = line.new_line {
                    next_new = new_ln + 1;
                }
            }
        }
    }
    false
}

pub(super) fn find_containing_symbol(
    file: &FileDiff,
    line: u32,
    kind: DiffLineKind,
) -> Option<&SymbolNode> {
    file.symbols
        .iter()
        .filter(|s| !s.is_removed() || kind == DiffLineKind::Delete)
        .filter(|s| line >= s.start_line && line <= s.end_line)
        .max_by_key(|s| (s.is_removed(), s.depth))
}

pub(super) fn push_thread_rows(
    inline: &InlineThreads,
    rows: &mut Vec<DiffRow>,
    thread: &ReviewThread,
) {
    rows.push(DiffRow::ThreadHeader {
        thread_id: thread.id.as_str().to_string(),
    });
    if inline.folded(thread) {
        return;
    }
    let is_instant_explain =
        thread.intent == ThreadIntent::Explain && thread.body.trim() == INSTANT_EXPLAIN_PROMPT;
    if is_instant_explain && thread.replies.is_empty() {
        let thinking = if thread.status == ThreadStatus::Queued {
            "Thinking… (queued — waiting for agent explanation)"
        } else {
            "Thinking… (waiting for agent explanation)"
        };
        rows.push(DiffRow::ThreadBody {
            thread_id: thread.id.as_str().to_string(),
            text: thinking.to_string(),
        });
    } else if !is_instant_explain {
        for line in thread.body.lines() {
            rows.push(DiffRow::ThreadBody {
                thread_id: thread.id.as_str().to_string(),
                text: line.to_string(),
            });
        }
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
            created_at: reply.created_at,
            text: reply.body.clone(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DiffLine, FileImportance, ThreadAnchor, ThreadId, ThreadVisibility};

    fn sample_file() -> (FileDiff, Vec<String>) {
        let lines: Vec<String> = (1..=12).map(|i| format!("line {i}")).collect();
        let file = FileDiff {
            path: "src/lib.rs".into(),
            old_path: None,
            status: FileStatus::Modified,
            importance: FileImportance::Core,
            muted: false,
            binary: false,
            added: 1,
            deleted: 1,
            file_sha: "sha-lib".into(),
            hunks: vec![DiffHunk {
                header: "@@ -5,3 +5,3 @@ fn demo".into(),
                old_start: 5,
                old_count: 3,
                new_start: 5,
                new_count: 3,
                hash: "hunk-1".into(),
                lines: vec![
                    DiffLine {
                        kind: DiffLineKind::Context,
                        old_line: Some(5),
                        new_line: Some(5),
                        text: "line 5".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Delete,
                        old_line: Some(6),
                        new_line: None,
                        text: "old 6".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Add,
                        old_line: None,
                        new_line: Some(6),
                        text: "line 6".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Context,
                        old_line: Some(7),
                        new_line: Some(7),
                        text: "line 7".into(),
                    },
                ],
            }],
            symbols: Vec::new(),
        };
        (file, lines)
    }

    fn sample_thread(id: &str, kind: AnchorKind, line: u32) -> ReviewThread {
        ReviewThread {
            id: ThreadId(id.into()),
            intent: ThreadIntent::Fix,
            status: ThreadStatus::Draft,
            anchor: ThreadAnchor {
                kind,
                file: "src/lib.rs".into(),
                symbol_path: None,
                start_line: line,
                end_line: line,
                hunk_hash: "hunk-1".into(),
                snippet: "line 6".into(),
                context_before: Vec::new(),
                context_after: Vec::new(),
                file_sha: Some("sha-lib".into()),
            },
            body: "Check this".into(),
            suggestion: None,
            drift: None,
            auto_submit: false,
            review_note: None,
            round: 1,
            created_at: 0,
            replies: Vec::new(),
            visibility: ThreadVisibility::Private,
            host_ref: None,
        }
    }

    #[test]
    fn unified_and_split_rows_preserve_gaps_folds_and_threads() {
        let (file, lines) = sample_file();
        let thread = sample_thread("T1", AnchorKind::Lines, 6);
        let threads = [&thread];
        let inline = InlineThreads::default();
        let mut folds = FoldState::default();
        let blocks = highlight::AlignedBlocks::default();

        let unified = build_diff_rows(&DiffRowInput {
            file: &file,
            cached_lines: Some(&lines),
            symbol_filter: None,
            active_step_symbol: None,
            matching_threads: &threads,
            inline_threads: &inline,
            folds: &folds,
            respect_hunk_folds: true,
            aligned_blocks: &blocks,
            compute_emphasis: true,
        });
        assert!(matches!(
            unified.first(),
            Some(DiffRow::ContextGap {
                gap_id,
                line_count: 4,
                ..
            }) if gap_id == "before-hunk-0"
        ));
        assert!(matches!(
            unified.last(),
            Some(DiffRow::ContextGap {
                gap_id,
                line_count: 5,
                ..
            }) if gap_id == "after-last-hunk"
        ));

        let split = build_split_rows(&blocks, &unified);
        let u_view = DiffRows::Unified(&unified);
        let s_view = DiffRows::Split(&split);

        assert_eq!(u_view.hunk_headers().len(), 1);
        assert_eq!(s_view.hunk_headers().len(), 1);
        let u_pos = u_view.find_line(6).expect("unified line 6");
        let s_pos = s_view.find_line(6).expect("split line 6");
        assert_eq!(u_view.line_at(u_pos), Some(6));
        assert_eq!(s_view.line_at(s_pos), Some(6));
        assert!(s_view.find_old_line(6).is_some());
        assert_eq!(
            u_view.gap_at(u_view.find_gap("before-hunk-0").unwrap()),
            Some("before-hunk-0".into())
        );

        // Folding the hunk keeps the line-anchored thread reachable.
        folds.set_hunk_folded(&file.path, "hunk-1", true);
        let folded_rows = build_diff_rows(&DiffRowInput {
            file: &file,
            cached_lines: Some(&lines),
            symbol_filter: None,
            active_step_symbol: None,
            matching_threads: &threads,
            inline_threads: &inline,
            folds: &folds,
            respect_hunk_folds: true,
            aligned_blocks: &blocks,
            compute_emphasis: false,
        });
        assert!(
            folded_rows
                .iter()
                .any(|r| matches!(r, DiffRow::ThreadHeader { thread_id } if thread_id == "T1"))
        );
        assert!(
            !folded_rows
                .iter()
                .any(|r| matches!(r, DiffRow::Line { hunk_idx: Some(0), .. }))
        );
    }

    #[test]
    fn leading_gap_reveals_upwards_and_trailing_reveals_downwards() {
        let (file, lines) = sample_file();
        let inline = InlineThreads::default();
        let mut folds = FoldState::default();
        let blocks = highlight::AlignedBlocks::default();
        folds.expand_gap(&file.path, "before-hunk-0", 2);
        folds.expand_gap(&file.path, "after-last-hunk", 2);

        let rows = build_diff_rows(&DiffRowInput {
            file: &file,
            cached_lines: Some(&lines),
            symbol_filter: None,
            active_step_symbol: None,
            matching_threads: &[],
            inline_threads: &inline,
            folds: &folds,
            respect_hunk_folds: true,
            aligned_blocks: &blocks,
            compute_emphasis: false,
        });
        assert!(matches!(
            rows[0],
            DiffRow::ContextGap {
                line_count: 2,
                new_start: 1,
                ..
            }
        ));
        assert!(matches!(rows[1], DiffRow::Line { new_line: Some(3), .. }));
        assert!(matches!(rows[2], DiffRow::Line { new_line: Some(4), .. }));
        assert!(matches!(
            rows.last(),
            Some(DiffRow::ContextGap {
                line_count: 3,
                new_start: 10,
                ..
            })
        ));
    }

    #[test]
    fn skim_folds_inline_tests_and_new_bodies_and_step_lens_folds_other_hunks() {
        let src = "\
pub fn edited(x: i32) -> i32 {
    x + 1
}

pub fn new_helper() -> i32 {
    let a = 1;
    let b = 2;
    let c = 3;
    let d = 4;
    a + b + c + d
}

#[test]
fn inline_test() {
    assert_eq!(edited(1), 2);
}
";
        let lines: Vec<String> = src.lines().map(ToOwned::to_owned).collect();
        let hunk_lines: Vec<DiffLine> = lines
            .iter()
            .enumerate()
            .map(|(i, text)| DiffLine {
                kind: DiffLineKind::Add,
                old_line: None,
                new_line: Some(i as u32 + 1),
                text: text.clone(),
            })
            .collect();
        let hunks = vec![DiffHunk {
            header: "@@ -0,0 +1,16 @@".into(),
            old_start: 0,
            old_count: 0,
            new_start: 1,
            new_count: 16,
            hash: "h-all".into(),
            lines: hunk_lines,
        }];
        let symbols = crate::symbols::extract_symbols("src/demo.rs", src, &hunks);
        assert!(symbols.iter().any(|s| s.name == "inline_test" && s.is_test));
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "new_helper" && s.body_range.is_some())
        );

        let file = FileDiff {
            path: "src/demo.rs".into(),
            old_path: None,
            status: FileStatus::Added,
            importance: FileImportance::Core,
            muted: false,
            binary: false,
            added: 16,
            deleted: 0,
            file_sha: "sha-demo".into(),
            hunks,
            symbols,
        };
        let inline = InlineThreads::default();
        let blocks = highlight::AlignedBlocks::default();
        let mut folds = FoldState::default();

        // HideTests folds inline_test only.
        assert_eq!(folds.cycle_skim_level(), SkimLevel::HideTests);
        let rows = build_diff_rows(&DiffRowInput {
            file: &file,
            cached_lines: Some(&lines),
            symbol_filter: None,
            active_step_symbol: None,
            matching_threads: &[],
            inline_threads: &inline,
            folds: &folds,
            respect_hunk_folds: true,
            aligned_blocks: &blocks,
            compute_emphasis: false,
        });
        assert!(rows.iter().any(|r| matches!(
            r,
            DiffRow::SkimFold {
                kind: SkimFoldKind::InlineTests,
                ..
            }
        )));
        assert!(!rows.iter().any(|r| matches!(
            r,
            DiffRow::SkimFold {
                kind: SkimFoldKind::NewBody,
                ..
            }
        )));

        // SignaturesOnly also folds new_helper's 5-line body while keeping its signature visible.
        assert_eq!(folds.cycle_skim_level(), SkimLevel::SignaturesOnly);
        let rows = build_diff_rows(&DiffRowInput {
            file: &file,
            cached_lines: Some(&lines),
            symbol_filter: None,
            active_step_symbol: None,
            matching_threads: &[],
            inline_threads: &inline,
            folds: &folds,
            respect_hunk_folds: true,
            aligned_blocks: &blocks,
            compute_emphasis: false,
        });
        assert!(rows.iter().any(|r| matches!(
            r,
            DiffRow::Line { text, .. } if text.contains("pub fn new_helper()")
        )));
        let body_fold_id = rows.iter().find_map(|r| match r {
            DiffRow::SkimFold {
                fold_id,
                kind: SkimFoldKind::NewBody,
                ..
            } => Some(fold_id.clone()),
            _ => None,
        });
        let fold_id = body_fold_id.expect("new_helper body should fold");
        assert!(folds.toggle_skim_fold(&file.path, &fold_id));
        let opened_rows = build_diff_rows(&DiffRowInput {
            file: &file,
            cached_lines: Some(&lines),
            symbol_filter: None,
            active_step_symbol: None,
            matching_threads: &[],
            inline_threads: &inline,
            folds: &folds,
            respect_hunk_folds: true,
            aligned_blocks: &blocks,
            compute_emphasis: false,
        });
        assert!(opened_rows.iter().any(|r| matches!(
            r,
            DiffRow::Line { text, .. } if text.contains("a + b + c + d")
        )));
    }
}
