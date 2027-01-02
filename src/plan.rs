//! Pure domain logic for Markdown plan parsing, round diffs, draft persistence, and review formatting.

use crate::model::ReviewVerdict;
use crate::store::Store;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanBlockKind {
    Section,
    Item,
    Code,
    Table,
    Quote,
    Paragraph,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanBlock {
    /// 1-based sequential block index.
    pub index: usize,
    /// 1-based inclusive source line range `(start_line, end_line)`.
    pub lines: (usize, usize),
    /// Active heading breadcrumb stack at this block.
    pub heading: Vec<String>,
    pub kind: PlanBlockKind,
    pub text: String,
    /// Fenced Mermaid diagrams inside this block: `(start_line, end_line, source)`.
    pub mermaid_fences: Vec<(usize, usize, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanBlockDiff {
    Unchanged,
    Added,
    Modified,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", content = "text", rename_all = "snake_case")]
pub enum PlanEdit {
    Comment(String),
    Remove,
    Replace(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanNote {
    pub block_index: usize,
    pub lines: (usize, usize),
    #[serde(default)]
    pub heading: Vec<String>,
    pub edit: PlanEdit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanReviewState {
    pub round: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_note: Option<String>,
    #[serde(default)]
    pub notes: Vec<PlanNote>,
}

impl Default for PlanReviewState {
    fn default() -> Self {
        Self {
            round: 1,
            previous_source: None,
            global_note: None,
            notes: Vec::new(),
        }
    }
}

/// Parses Markdown source into numbered [`PlanBlock`]s with 1-based inclusive line spans,
/// heading breadcrumbs, and extracted Mermaid code fences.
pub fn parse_plan_blocks(source: &str) -> Vec<PlanBlock> {
    let raw_lines: Vec<&str> = source.lines().collect();
    let total = raw_lines.len();
    let mut blocks = Vec::new();
    let mut headings: Vec<(usize, String)> = Vec::new();
    let mut i = 0usize;

    while i < total {
        let line = raw_lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // 1. ATX Heading
        if let Some((level, title)) = parse_atx_heading(trimmed) {
            while headings.last().is_some_and(|(lvl, _)| *lvl >= level) {
                headings.pop();
            }
            headings.push((level, title));
            let heading_path: Vec<String> = headings.iter().map(|(_, t)| t.clone()).collect();
            blocks.push(PlanBlock {
                index: blocks.len() + 1,
                lines: (i + 1, i + 1),
                heading: heading_path,
                kind: PlanBlockKind::Section,
                text: line.to_string(),
                mermaid_fences: Vec::new(),
            });
            i += 1;
            continue;
        }

        let heading_path: Vec<String> = headings.iter().map(|(_, t)| t.clone()).collect();

        // 2. Fenced code block (``` or ~~~)
        if let Some((fence_char, fence_len, info)) = parse_fence_open(trimmed) {
            let start = i;
            i += 1;
            let mut inner_lines = Vec::new();
            while i < total {
                if is_fence_close(raw_lines[i].trim(), fence_char, fence_len) {
                    i += 1;
                    break;
                }
                inner_lines.push(raw_lines[i]);
                i += 1;
            }
            let end = i; // exclusive 0-based == inclusive 1-based
            let text = raw_lines[start..end].join("\n");
            let lang = info
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            let mut mermaid_fences = Vec::new();
            if lang == "mermaid" {
                mermaid_fences.push((start + 1, end, inner_lines.join("\n")));
            }
            blocks.push(PlanBlock {
                index: blocks.len() + 1,
                lines: (start + 1, end),
                heading: heading_path,
                kind: PlanBlockKind::Code,
                text,
                mermaid_fences,
            });
            continue;
        }

        // 3. Markdown Table (header row + delimiter row)
        if i + 1 < total && looks_like_table_row(line) && is_table_delimiter(raw_lines[i + 1]) {
            let start = i;
            i += 2;
            while i < total {
                let cur = raw_lines[i];
                if cur.trim().is_empty() || !looks_like_table_row(cur) {
                    break;
                }
                i += 1;
            }
            blocks.push(PlanBlock {
                index: blocks.len() + 1,
                lines: (start + 1, i),
                heading: heading_path,
                kind: PlanBlockKind::Table,
                text: raw_lines[start..i].join("\n"),
                mermaid_fences: Vec::new(),
            });
            continue;
        }

        // 4. Blockquote
        if trimmed.starts_with('>') {
            let start = i;
            i += 1;
            while i < total && raw_lines[i].trim().starts_with('>') {
                i += 1;
            }
            blocks.push(PlanBlock {
                index: blocks.len() + 1,
                lines: (start + 1, i),
                heading: heading_path,
                kind: PlanBlockKind::Quote,
                text: raw_lines[start..i].join("\n"),
                mermaid_fences: Vec::new(),
            });
            continue;
        }

        // 5. List item (with indented continuation lines)
        if let Some(item_indent) = parse_list_item_indent(line) {
            let start = i;
            i += 1;
            while i < total {
                let cur = raw_lines[i];
                let cur_trim = cur.trim();
                if cur_trim.is_empty()
                    || parse_atx_heading(cur_trim).is_some()
                    || parse_fence_open(cur_trim).is_some()
                    || cur_trim.starts_with('>')
                    || parse_list_item_indent(cur).is_some()
                {
                    break;
                }
                let indent = leading_indent(cur);
                if indent <= item_indent && cur_trim.starts_with("---") {
                    break;
                }
                i += 1;
            }
            blocks.push(PlanBlock {
                index: blocks.len() + 1,
                lines: (start + 1, i),
                heading: heading_path,
                kind: PlanBlockKind::Item,
                text: raw_lines[start..i].join("\n"),
                mermaid_fences: Vec::new(),
            });
            continue;
        }

        // 6. Paragraph (contiguous non-blank lines until next block construct)
        let start = i;
        i += 1;
        while i < total {
            let cur = raw_lines[i];
            let cur_trim = cur.trim();
            if cur_trim.is_empty()
                || parse_atx_heading(cur_trim).is_some()
                || parse_fence_open(cur_trim).is_some()
                || cur_trim.starts_with('>')
                || parse_list_item_indent(cur).is_some()
                || (i + 1 < total
                    && looks_like_table_row(cur)
                    && is_table_delimiter(raw_lines[i + 1]))
            {
                break;
            }
            i += 1;
        }
        blocks.push(PlanBlock {
            index: blocks.len() + 1,
            lines: (start + 1, i),
            heading: heading_path,
            kind: PlanBlockKind::Paragraph,
            text: raw_lines[start..i].join("\n"),
            mermaid_fences: Vec::new(),
        });
    }

    blocks
}

fn leading_indent(line: &str) -> usize {
    line.chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

fn parse_atx_heading(trimmed: &str) -> Option<(usize, String)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let title = rest.trim().trim_end_matches('#').trim();
    if title.is_empty() {
        return None;
    }
    Some((hashes, title.to_string()))
}

fn parse_fence_open(trimmed: &str) -> Option<(char, usize, &str)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    let info = trimmed[count..].trim();
    // Backtick fences cannot contain backticks in the info string per CommonMark.
    if first == '`' && info.contains('`') {
        return None;
    }
    Some((first, count, info))
}

fn is_fence_close(trimmed: &str, fence_char: char, fence_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == fence_char).count();
    count >= fence_len && trimmed[count..].trim().is_empty()
}

fn looks_like_table_row(line: &str) -> bool {
    line.contains('|')
}

fn is_table_delimiter(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.contains('-') || !trimmed.contains('|') {
        return false;
    }
    trimmed
        .trim_matches('|')
        .split('|')
        .all(|cell| {
            let c = cell.trim();
            !c.is_empty()
                && c.chars().all(|ch| ch == '-' || ch == ':')
                && c.contains('-')
        })
}

fn parse_list_item_indent(line: &str) -> Option<usize> {
    let indent = leading_indent(line);
    let trimmed = line.trim_start();
    if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ ") {
        return Some(indent);
    }
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 {
        let rest = &trimmed[digits..];
        if rest.starts_with(". ") || rest.starts_with(") ") {
            return Some(indent);
        }
    }
    None
}

/// Computes per-block diff classifications against `previous_source` using an LCS alignment.
pub fn diff_plan_blocks(
    previous_source: Option<&str>,
    current_blocks: &[PlanBlock],
) -> Vec<PlanBlockDiff> {
    let Some(prev_src) = previous_source else {
        return vec![PlanBlockDiff::Unchanged; current_blocks.len()];
    };
    let prev_blocks = parse_plan_blocks(prev_src);
    let m = prev_blocks.len();
    let n = current_blocks.len();
    if n == 0 {
        return Vec::new();
    }
    if m == 0 {
        return vec![PlanBlockDiff::Added; n];
    }

    // Standard LCS DP table on (kind, text) equality.
    let mut dp = vec![vec![0usize; n + 1]; m + 1];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i][j] = if prev_blocks[i].kind == current_blocks[j].kind
                && prev_blocks[i].text == current_blocks[j].text
            {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }

    // Reconstruct matched index pairs (prev_idx, curr_idx).
    let mut matches: Vec<(usize, usize)> = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < m && j < n {
        if prev_blocks[i].kind == current_blocks[j].kind
            && prev_blocks[i].text == current_blocks[j].text
        {
            matches.push((i, j));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }

    let mut result = vec![PlanBlockDiff::Added; n];
    let mut prev_cursor = 0usize;
    let mut curr_cursor = 0usize;

    for (pm, cm) in matches.iter().copied().chain(std::iter::once((m, n))) {
        let prev_gap = pm - prev_cursor;
        let curr_gap = cm - curr_cursor;
        // Blocks in a gap where old blocks were also removed/replaced are Modified up to min(prev_gap, curr_gap),
        // or when kinds match; pure insertions without removed old blocks stay Added.
        let modified_count = prev_gap.min(curr_gap);
        for offset in 0..curr_gap {
            result[curr_cursor + offset] = if offset < modified_count {
                PlanBlockDiff::Modified
            } else {
                PlanBlockDiff::Added
            };
        }
        if cm < n {
            result[cm] = PlanBlockDiff::Unchanged;
        }
        prev_cursor = pm + 1;
        curr_cursor = cm + 1;
    }

    result
}

/// Returns the state persistence path: `$XDG_STATE_HOME/rex-scope/plans/<sha256(canonical_path)>.json`.
pub fn plan_state_path(plan_path: &Path) -> Result<PathBuf> {
    let dir = Store::default_dir()?.join("plans");
    Ok(plan_state_path_in(&dir, plan_path))
}

pub fn plan_state_path_in(plans_dir: &Path, plan_path: &Path) -> PathBuf {
    let canonical = fs::canonicalize(plan_path).unwrap_or_else(|_| plan_path.to_path_buf());
    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string_lossy().as_bytes());
    let digest = hex::encode(hasher.finalize());
    plans_dir.join(format!("{digest}.json"))
}

pub fn load_plan_state(plan_path: &Path) -> PlanReviewState {
    plan_state_path(plan_path)
        .ok()
        .map(|p| load_plan_state_at(&p))
        .unwrap_or_default()
}

pub fn load_plan_state_at(state_path: &Path) -> PlanReviewState {
    fs::read_to_string(state_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<PlanReviewState>(&raw).ok())
        .unwrap_or_default()
}

pub fn save_plan_state(plan_path: &Path, state: &PlanReviewState) -> Result<()> {
    let path = plan_state_path(plan_path)?;
    save_plan_state_at(&path, state)
}

pub fn save_plan_state_at(state_path: &Path, state: &PlanReviewState) -> Result<()> {
    if let Some(parent) = state_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create plan state dir {}", parent.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let payload = serde_json::to_string_pretty(state).context("failed to serialize plan state")?;
    let tmp = state_path.with_extension(format!("json.tmp.{}", std::process::id()));
    fs::write(&tmp, payload)
        .with_context(|| format!("failed to write temporary plan state {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, state_path)
        .with_context(|| format!("failed to persist plan state {}", state_path.display()))?;
    Ok(())
}

/// Advances `state` to the next round after a review is submitted, snapshot-saving `current_source`
/// and clearing sent notes/global note.
pub fn advance_round_after_send(state: &mut PlanReviewState, current_source: &str) {
    state.round = state.round.saturating_add(1);
    state.previous_source = Some(current_source.to_string());
    state.global_note = None;
    state.notes.clear();
}

/// Formats one numbered plan review message with verdict, headings, source line spans, and actions.
pub fn format_plan_review(
    title: &str,
    round: u32,
    verdict: ReviewVerdict,
    global_note: Option<&str>,
    notes: &[PlanNote],
) -> String {
    let mut out = String::new();
    let heading_title = if title.trim().is_empty() {
        "Plan"
    } else {
        title.trim()
    };
    out.push_str(&format!("# Plan Review: {heading_title} (Round {round})\n\n"));
    out.push_str(verdict.sentence());
    out.push('\n');

    if let Some(note) = global_note.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str("\n## Overall note\n");
        out.push_str(note);
        out.push('\n');
    }

    if !notes.is_empty() {
        out.push_str("\n## Feedback\n");
        for (idx, note) in notes.iter().enumerate() {
            let line_span = if note.lines.0 == note.lines.1 {
                format!("L{}", note.lines.0)
            } else {
                format!("L{}-L{}", note.lines.0, note.lines.1)
            };
            let section = if note.heading.is_empty() {
                String::new()
            } else {
                format!(" · {}", note.heading.join(" > "))
            };
            let action = match &note.edit {
                PlanEdit::Comment(_) => "comment",
                PlanEdit::Remove => "remove",
                PlanEdit::Replace(_) => "replace",
            };
            out.push_str(&format!(
                "{}. [{}] Block #{} ({}{})\n",
                idx + 1,
                action,
                note.block_index,
                line_span,
                section
            ));
            match &note.edit {
                PlanEdit::Comment(body) => {
                    for line in body.trim().lines() {
                        out.push_str(&format!("   {line}\n"));
                    }
                }
                PlanEdit::Remove => {
                    out.push_str("   Remove this block.\n");
                }
                PlanEdit::Replace(replacement) => {
                    out.push_str("   Replace with:\n   ```\n");
                    for line in replacement.trim_end().lines() {
                        out.push_str(&format!("   {line}\n"));
                    }
                    out.push_str("   ```\n");
                }
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_markdown_blocks_with_line_spans_headings_and_mermaid() {
        let md = "\
# Rollout Plan

Intro paragraph
spans two lines.

## Architecture

- Step one
  with detail
- Step two

```mermaid
flowchart LR
  A --> B
```

| Col A | Col B |
| --- | --- |
| 1 | 2 |

> Keep backwards compatibility.
";

        let blocks = parse_plan_blocks(md);
        assert_eq!(blocks.len(), 8);

        assert_eq!(blocks[0].kind, PlanBlockKind::Section);
        assert_eq!(blocks[0].lines, (1, 1));
        assert_eq!(blocks[0].heading, vec!["Rollout Plan"]);

        assert_eq!(blocks[1].kind, PlanBlockKind::Paragraph);
        assert_eq!(blocks[1].lines, (3, 4));
        assert_eq!(blocks[1].heading, vec!["Rollout Plan"]);

        assert_eq!(blocks[2].kind, PlanBlockKind::Section);
        assert_eq!(blocks[2].heading, vec!["Rollout Plan", "Architecture"]);

        assert_eq!(blocks[3].kind, PlanBlockKind::Item);
        assert_eq!(blocks[3].lines, (8, 9));
        assert_eq!(blocks[4].kind, PlanBlockKind::Item);
        assert_eq!(blocks[4].lines, (10, 10));

        assert_eq!(blocks[5].kind, PlanBlockKind::Code);
        assert_eq!(blocks[5].lines, (12, 15));
        assert_eq!(blocks[5].mermaid_fences.len(), 1);
        assert_eq!(blocks[5].mermaid_fences[0].0, 12);
        assert_eq!(blocks[5].mermaid_fences[0].1, 15);
        assert!(blocks[5].mermaid_fences[0].2.contains("flowchart LR"));

        assert_eq!(blocks[6].kind, PlanBlockKind::Table);
        assert_eq!(blocks[6].lines, (17, 19));

        assert_eq!(blocks[7].kind, PlanBlockKind::Quote);
        assert_eq!(blocks[7].lines, (21, 21));
    }

    #[test]
    fn round_diff_highlights_modified_and_added_blocks() {
        let round1 = "# Plan\n\nAlpha paragraph.\n\nBeta paragraph.\n";
        let round2 = "# Plan\n\nAlpha updated.\n\nBeta paragraph.\n\nGamma added.\n";
        let blocks = parse_plan_blocks(round2);
        let diffs = diff_plan_blocks(Some(round1), &blocks);
        assert_eq!(
            diffs,
            vec![
                PlanBlockDiff::Unchanged,
                PlanBlockDiff::Modified,
                PlanBlockDiff::Unchanged,
                PlanBlockDiff::Added,
            ]
        );
    }

    #[test]
    fn plan_state_persists_drafts_and_advances_rounds() {
        let dir = tempfile::tempdir().unwrap();
        let plan_file = dir.path().join("PLAN.md");
        fs::write(&plan_file, "# Plan\n\nStep 1.\n").unwrap();
        let state_path = plan_state_path_in(&dir.path().join("plans"), &plan_file);

        let mut state = load_plan_state_at(&state_path);
        assert_eq!(state.round, 1);
        state.global_note = Some("Looks mostly solid.".into());
        state.notes.push(PlanNote {
            block_index: 2,
            lines: (3, 3),
            heading: vec!["Plan".into()],
            edit: PlanEdit::Comment("Clarify rollback.".into()),
        });
        save_plan_state_at(&state_path, &state).unwrap();

        let reloaded = load_plan_state_at(&state_path);
        assert_eq!(reloaded, state);

        advance_round_after_send(&mut state, "# Plan\n\nStep 1.\n");
        assert_eq!(state.round, 2);
        assert!(state.notes.is_empty());
        assert!(state.global_note.is_none());
        assert_eq!(state.previous_source.as_deref(), Some("# Plan\n\nStep 1.\n"));
    }

    #[test]
    fn formats_plan_review_with_verdict_headings_lines_and_actions() {
        let notes = vec![
            PlanNote {
                block_index: 2,
                lines: (4, 6),
                heading: vec!["Plan".into(), "API".into()],
                edit: PlanEdit::Comment("Add rate limit.".into()),
            },
            PlanNote {
                block_index: 4,
                lines: (10, 10),
                heading: vec!["Plan".into(), "Legacy".into()],
                edit: PlanEdit::Remove,
            },
            PlanNote {
                block_index: 5,
                lines: (12, 14),
                heading: vec!["Plan".into(), "Rollout".into()],
                edit: PlanEdit::Replace("Phase 1: canary\nPhase 2: full".into()),
            },
        ];

        let rendered = format_plan_review(
            "Auth Migration",
            2,
            ReviewVerdict::RequestChanges,
            Some("Tighten rollout steps."),
            &notes,
        );
        assert!(rendered.contains("# Plan Review: Auth Migration (Round 2)"));
        assert!(rendered.contains(ReviewVerdict::RequestChanges.sentence()));
        assert!(rendered.contains("## Overall note\nTighten rollout steps."));
        assert!(rendered.contains("1. [comment] Block #2 (L4-L6 · Plan > API)"));
        assert!(rendered.contains("   Add rate limit."));
        assert!(rendered.contains("2. [remove] Block #4 (L10 · Plan > Legacy)"));
        assert!(rendered.contains("   Remove this block."));
        assert!(rendered.contains("3. [replace] Block #5 (L12-L14 · Plan > Rollout)"));
        assert!(rendered.contains("   Phase 1: canary"));
    }
}
