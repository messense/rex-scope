//! Budgeted syntax-aware line classification (`~` reformatted, `»` moved).
//!
//! Keeps the underlying line diff hunks intact (preserving exact line numbers
//! and thread anchors) while annotating lines whose tokens did not change or
//! were moved verbatim to another hunk in the same file.

use crate::languages::{detect_lang, ts_language};
use crate::model::{DiffHunk, DiffLineKind};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tree_sitter::Parser;

const MAX_HUNK_LINES: usize = 400;
const TIME_BUDGET: Duration = Duration::from_millis(40);
const MIN_MOVED_NON_WS_CHARS: usize = 8;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineOrigin {
    #[default]
    Changed,
    /// Identical token stream to its counterpart (formatting / whitespace / wrapping only).
    Reformatted,
    /// Non-trivial line moved verbatim between hunks in the same file.
    Moved,
}

impl LineOrigin {
    pub const fn badge(self) -> Option<&'static str> {
        match self {
            Self::Changed => None,
            Self::Reformatted => Some("~"),
            Self::Moved => Some("»"),
        }
    }
}

/// Per-hunk, per-line origins aligned with `file.hunks[hunk_idx].lines[line_idx]`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FileLineOrigins {
    pub hunks: Vec<Vec<LineOrigin>>,
}

impl FileLineOrigins {
    pub fn get(&self, hunk_idx: usize, line_idx: usize) -> LineOrigin {
        self.hunks
            .get(hunk_idx)
            .and_then(|h| h.get(line_idx))
            .copied()
            .unwrap_or(LineOrigin::Changed)
    }

    /// True when every added/deleted line in the file is purely reformatted.
    pub fn is_formatting_only(&self, hunks: &[DiffHunk]) -> bool {
        let mut saw_change = false;
        for (h_idx, hunk) in hunks.iter().enumerate() {
            for (l_idx, line) in hunk.lines.iter().enumerate() {
                if matches!(line.kind, DiffLineKind::Add | DiffLineKind::Delete) {
                    saw_change = true;
                    if self.get(h_idx, l_idx) != LineOrigin::Reformatted {
                        return false;
                    }
                }
            }
        }
        saw_change
    }
}

/// Tokenizes a snippet into its sequence of non-whitespace syntax tokens using
/// Tree-sitter when a grammar exists for `path`, falling back to lexical
/// tokenization otherwise.
fn syntax_tokens(path: &str, text: &str) -> Vec<String> {
    if let Some(kind) = detect_lang(path)
        && let Some(lang) = ts_language(kind)
    {
        let mut parser = Parser::new();
        if parser.set_language(&lang).is_ok()
            && let Some(tree) = parser.parse(text, None)
        {
            let mut out = Vec::new();
            let bytes = text.as_bytes();
            let mut cursor = tree.walk();
            collect_leaf_tokens(&mut cursor, bytes, &mut out);
            if !out.is_empty() {
                return out;
            }
        }
    }
    fallback_tokens(text)
}

fn collect_leaf_tokens(cursor: &mut tree_sitter::TreeCursor<'_>, src: &[u8], out: &mut Vec<String>) {
    loop {
        let node = cursor.node();
        if node.child_count() == 0 {
            if let Ok(tok) = node.utf8_text(src) {
                let trimmed = tok.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_owned());
                }
            }
        } else if cursor.goto_first_child() {
            collect_leaf_tokens(cursor, src, out);
            cursor.goto_parent();
        }
        if !cursor.goto_next_sibling() {
            break;
        }
    }
}

fn fallback_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else if ch.is_ascii_alphanumeric() || ch == '_' {
            cur.push(ch);
        } else {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            out.push(ch.to_string());
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn normalized_move_key(path: &str, text: &str) -> Option<String> {
    let trimmed = text.trim();
    let non_ws_len: usize = trimmed.chars().filter(|c| !c.is_whitespace()).count();
    if non_ws_len < MIN_MOVED_NON_WS_CHARS || !trimmed.chars().any(char::is_alphanumeric) {
        return None;
    }
    let tokens = syntax_tokens(path, trimmed);
    if tokens.is_empty() {
        return None;
    }
    Some(tokens.join("\u{1f}"))
}

/// Classifies each line in `hunks` as `Changed`, `Reformatted` (`~`), or `Moved` (`»`)
/// within a strict wall-clock budget.
pub fn classify_file_hunks(path: &str, hunks: &[DiffHunk]) -> FileLineOrigins {
    let started = Instant::now();
    let mut result = FileLineOrigins {
        hunks: hunks
            .iter()
            .map(|h| vec![LineOrigin::Changed; h.lines.len()])
            .collect(),
    };

    // Pass 1: Detect intra-hunk reformatting (single-line and multi-line block token equivalence).
    for (h_idx, hunk) in hunks.iter().enumerate() {
        if started.elapsed() > TIME_BUDGET {
            return result;
        }
        if hunk.lines.len() > MAX_HUNK_LINES {
            continue;
        }
        let mut i = 0usize;
        while i < hunk.lines.len() {
            let del_start = i;
            while i < hunk.lines.len() && hunk.lines[i].kind == DiffLineKind::Delete {
                i += 1;
            }
            let del_end = i;
            let add_start = i;
            while i < hunk.lines.len() && hunk.lines[i].kind == DiffLineKind::Add {
                i += 1;
            }
            let add_end = i;
            if del_start == del_end || add_start == add_end {
                i = add_end.max(del_start + 1);
                continue;
            }
            if started.elapsed() > TIME_BUDGET {
                return result;
            }

            let del_block: String = hunk.lines[del_start..del_end]
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let add_block: String = hunk.lines[add_start..add_end]
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");

            if syntax_tokens(path, &del_block) == syntax_tokens(path, &add_block) {
                for slot in &mut result.hunks[h_idx][del_start..add_end] {
                    *slot = LineOrigin::Reformatted;
                }
                continue;
            }

            // Otherwise check 1-to-1 aligned lines for whitespace-only edits.
            if del_end - del_start == add_end - add_start {
                for offset in 0..(del_end - del_start) {
                    let old_t = &hunk.lines[del_start + offset].text;
                    let new_t = &hunk.lines[add_start + offset].text;
                    if syntax_tokens(path, old_t) == syntax_tokens(path, new_t) {
                        result.hunks[h_idx][del_start + offset] = LineOrigin::Reformatted;
                        result.hunks[h_idx][add_start + offset] = LineOrigin::Reformatted;
                    }
                }
            }
        }
    }

    if hunks.len() < 2 || started.elapsed() > TIME_BUDGET {
        return result;
    }

    // Pass 2: Detect non-trivial lines moved verbatim across hunks in the same file.
    let mut del_buckets: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
    let mut add_buckets: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
    for (h_idx, hunk) in hunks.iter().enumerate() {
        if started.elapsed() > TIME_BUDGET {
            return result;
        }
        if hunk.lines.len() > MAX_HUNK_LINES {
            continue;
        }
        for (l_idx, line) in hunk.lines.iter().enumerate() {
            if result.hunks[h_idx][l_idx] != LineOrigin::Changed {
                continue;
            }
            match line.kind {
                DiffLineKind::Delete => {
                    if let Some(key) = normalized_move_key(path, &line.text) {
                        del_buckets.entry(key).or_default().push((h_idx, l_idx));
                    }
                }
                DiffLineKind::Add => {
                    if let Some(key) = normalized_move_key(path, &line.text) {
                        add_buckets.entry(key).or_default().push((h_idx, l_idx));
                    }
                }
                DiffLineKind::Context => {}
            }
        }
    }

    for (key, dels) in del_buckets {
        let Some(adds) = add_buckets.get(&key) else {
            continue;
        };
        let mut used_adds = vec![false; adds.len()];
        for &(dh, dl) in &dels {
            if let Some((pos, &(ah, al))) = adds
                .iter()
                .enumerate()
                .find(|(idx, (ah, _))| !used_adds[*idx] && *ah != dh)
            {
                used_adds[pos] = true;
                result.hunks[dh][dl] = LineOrigin::Moved;
                result.hunks[ah][al] = LineOrigin::Moved;
            }
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DiffLine;

    fn line(kind: DiffLineKind, text: &str) -> DiffLine {
        DiffLine {
            kind,
            old_line: (kind != DiffLineKind::Add).then_some(1),
            new_line: (kind != DiffLineKind::Delete).then_some(1),
            text: text.into(),
        }
    }

    #[test]
    fn detects_single_and_multiline_reformatting() {
        let hunk = DiffHunk {
            header: "@@ -1,1 +1,3 @@".into(),
            old_start: 1,
            old_count: 1,
            new_start: 1,
            new_count: 3,
            hash: "h1".into(),
            lines: vec![
                line(DiffLineKind::Delete, "let x = call(alpha, beta);"),
                line(DiffLineKind::Add, "let x = call("),
                line(DiffLineKind::Add, "    alpha,"),
                line(DiffLineKind::Add, "    beta,"),
                line(DiffLineKind::Add, ");"),
            ],
        };
        // Note trailing comma is a real token difference; without trailing comma it's pure reformat:
        let pure = DiffHunk {
            lines: vec![
                line(DiffLineKind::Delete, "let x = call(alpha, beta);"),
                line(DiffLineKind::Add, "let x = call("),
                line(DiffLineKind::Add, "    alpha, beta"),
                line(DiffLineKind::Add, ");"),
            ],
            ..hunk.clone()
        };
        let origins = classify_file_hunks("src/lib.rs", std::slice::from_ref(&pure));
        assert!(origins.is_formatting_only(std::slice::from_ref(&pure)));
        assert_eq!(origins.get(0, 0), LineOrigin::Reformatted);
        assert_eq!(origins.get(0, 3), LineOrigin::Reformatted);

        // With an actual semantic change it stays Changed.
        let edited = DiffHunk {
            lines: vec![
                line(DiffLineKind::Delete, "let x = call(alpha, beta);"),
                line(DiffLineKind::Add, "let x = call(alpha, gamma);"),
            ],
            ..hunk
        };
        let origins = classify_file_hunks("src/lib.rs", std::slice::from_ref(&edited));
        assert!(!origins.is_formatting_only(std::slice::from_ref(&edited)));
        assert_eq!(origins.get(0, 0), LineOrigin::Changed);
        assert_eq!(origins.get(0, 1), LineOrigin::Changed);
    }

    #[test]
    fn detects_moved_lines_across_hunks() {
        let h1 = DiffHunk {
            header: "@@ -1,1 +1,0 @@".into(),
            old_start: 1,
            old_count: 1,
            new_start: 1,
            new_count: 0,
            hash: "h1".into(),
            lines: vec![line(
                DiffLineKind::Delete,
                "let result = compute_total(items, tax_rate);",
            )],
        };
        let h2 = DiffHunk {
            header: "@@ -20,0 +19,1 @@".into(),
            old_start: 20,
            old_count: 0,
            new_start: 19,
            new_count: 1,
            hash: "h2".into(),
            lines: vec![line(
                DiffLineKind::Add,
                "    let result = compute_total(items, tax_rate);",
            )],
        };
        let origins = classify_file_hunks("src/lib.rs", &[h1, h2]);
        assert_eq!(origins.get(0, 0), LineOrigin::Moved);
        assert_eq!(origins.get(1, 0), LineOrigin::Moved);
    }
}
