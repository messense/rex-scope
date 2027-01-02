//! Deterministic walkthrough coverage accounting (`Not covered`).
//!
//! Computes which non-muted changed files and symbols are omitted by an
//! agent's `ReviewBrief`, separating out files whose only changes are blank
//! or import-only lines.

use crate::model::{DiffLineKind, FileDiff, FileStatus, ReviewBrief, SymbolChange};
use crate::symbols::LOOSE_KIND;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UncoveredFile {
    pub path: String,
    pub symbols: Vec<String>,
    pub changed_lines: usize,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BriefCoverage {
    pub uncovered: Vec<UncoveredFile>,
    pub import_only_files: usize,
}

impl BriefCoverage {
    pub fn is_fully_covered(&self) -> bool {
        self.uncovered.is_empty()
    }
}

fn is_blank_or_import_line(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return true;
    }
    t.starts_with("use ")
        || t.starts_with("pub use ")
        || t.starts_with("pub(crate) use ")
        || t.starts_with("pub(super) use ")
        || t.starts_with("import ")
        || t.starts_with("from ")
        || t.starts_with("#include")
        || t.starts_with("extern crate ")
        || t.starts_with("using ")
        || t.starts_with("require ")
        || t.starts_with("require(")
        || (t.starts_with("const ") && t.contains("require("))
}

fn file_is_import_or_blank_only(file: &FileDiff) -> bool {
    let mut saw_change = false;
    for hunk in &file.hunks {
        for line in &hunk.lines {
            if matches!(line.kind, DiffLineKind::Add | DiffLineKind::Delete) {
                saw_change = true;
                if !is_blank_or_import_line(&line.text) {
                    return false;
                }
            }
        }
    }
    saw_change
}

/// Computes changed non-muted files/symbols omitted by `brief`.
///
/// A file or symbol counts as covered if any `brief.steps` entry or
/// `brief.annotations` entry references the whole file (`symbol: None`) or
/// that specific symbol.
pub fn compute_brief_coverage(diffs: &[FileDiff], brief: &ReviewBrief) -> BriefCoverage {
    let mut whole_file_covered: HashSet<&str> = HashSet::new();
    let mut covered_symbols: HashMap<&str, HashSet<&str>> = HashMap::new();

    for step in &brief.steps {
        match step.symbol.as_deref().filter(|s| !s.is_empty()) {
            Some(sym) => {
                covered_symbols
                    .entry(step.file.as_str())
                    .or_default()
                    .insert(sym);
            }
            None => {
                whole_file_covered.insert(step.file.as_str());
            }
        }
    }
    for ann in &brief.annotations {
        match ann.symbol.as_deref().filter(|s| !s.is_empty()) {
            Some(sym) => {
                covered_symbols
                    .entry(ann.file.as_str())
                    .or_default()
                    .insert(sym);
            }
            None => {
                whole_file_covered.insert(ann.file.as_str());
            }
        }
    }

    let mut out = BriefCoverage::default();

    for file in diffs {
        if file.muted || file.hunks.is_empty() {
            continue;
        }
        if whole_file_covered.contains(file.path.as_str()) {
            continue;
        }
        if file_is_import_or_blank_only(file) {
            out.import_only_files += 1;
            continue;
        }

        let covered_syms = covered_symbols.get(file.path.as_str());
        // A newly added file introduced by a walkthrough step (even targeting its primary entry
        // point) is already represented in the brief; listing every sibling helper type inside it
        // creates noise.
        if matches!(file.status, FileStatus::Added | FileStatus::Untracked)
            && covered_syms.is_some_and(|set| !set.is_empty())
        {
            continue;
        }

        let changed_syms: Vec<_> = file
            .symbols
            .iter()
            .filter(|s| s.change != SymbolChange::Unchanged && s.kind != LOOSE_KIND && !s.is_test)
            .collect();

        if changed_syms.is_empty() {
            // Only flag if the file isn't already covered by a symbol step and has non-test changes.
            let any_changed_non_test = file
                .symbols
                .iter()
                .all(|s| !s.is_test || s.change == SymbolChange::Unchanged);
            if any_changed_non_test && covered_syms.is_none() {
                out.uncovered.push(UncoveredFile {
                    path: file.path.clone(),
                    symbols: Vec::new(),
                    changed_lines: file.added + file.deleted,
                });
            }
            continue;
        }

        let covered_spans: Vec<(u32, u32)> = changed_syms
            .iter()
            .filter(|s| {
                covered_syms.is_some_and(|set| {
                    set.contains(s.id.as_str()) || set.contains(s.name.as_str())
                })
            })
            .map(|s| (s.start_line, s.end_line))
            .collect();

        let missing_syms: Vec<String> = changed_syms
            .iter()
            .filter(|s| {
                let directly_covered = covered_syms.is_some_and(|set| {
                    set.contains(s.id.as_str()) || set.contains(s.name.as_str())
                });
                if directly_covered {
                    return false;
                }
                // Don't flag an enclosing `impl`/`mod`/`class` container if any symbol inside it
                // is already covered by the brief.
                let is_container =
                    matches!(s.kind.as_str(), "impl" | "mod" | "module" | "class" | "trait");
                !(is_container
                    && covered_spans
                        .iter()
                        .any(|&(cs, ce)| cs >= s.start_line && ce <= s.end_line))
            })
            .map(|s| s.id.clone())
            .collect();

        if !missing_syms.is_empty() {
            out.uncovered.push(UncoveredFile {
                path: file.path.clone(),
                symbols: missing_syms,
                changed_lines: file.added + file.deleted,
            });
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        BriefAnnotation, BriefStep, DiffHunk, DiffLine, FileImportance, FileStatus,
        ReviewSalience, SymbolNode,
    };

    fn make_file(path: &str, text: &str, sym_names: &[&str]) -> FileDiff {
        FileDiff {
            path: path.into(),
            old_path: None,
            status: FileStatus::Modified,
            importance: FileImportance::Core,
            muted: false,
            binary: false,
            added: 1,
            deleted: 0,
            file_sha: "sha".into(),
            hunks: vec![DiffHunk {
                header: "@@ -1,0 +1,1 @@".into(),
                old_start: 1,
                old_count: 0,
                new_start: 1,
                new_count: 1,
                hash: "h".into(),
                lines: vec![DiffLine {
                    kind: DiffLineKind::Add,
                    old_line: None,
                    new_line: Some(1),
                    text: text.into(),
                }],
            }],
            symbols: sym_names
                .iter()
                .map(|name| SymbolNode {
                    id: (*name).into(),
                    kind: "fn".into(),
                    name: (*name).into(),
                    signature: format!("fn {name}()"),
                    start_line: 1,
                    end_line: 5,
                    depth: 0,
                    change: SymbolChange::Changed,
                    added: 1,
                    deleted: 0,
                    span_hash: "s".into(),
                    declaration_changed: false,
                    is_test: false,
                    body_range: None,
                })
                .collect(),
        }
    }

    #[test]
    fn reports_uncovered_symbols_and_separates_import_only_files() {
        let f1 = make_file("src/auth.rs", "verify_token();", &["verify", "refresh"]);
        let f2 = make_file("src/imports.rs", "use crate::auth::verify;", &[]);
        let f3 = make_file("src/billing.rs", "charge_card();", &["charge"]);
        let brief = ReviewBrief {
            summary: "Auth updates".into(),
            steps: vec![BriefStep {
                group: None,
                file: "src/auth.rs".into(),
                symbol: Some("verify".into()),
                note: "Check verification".into(),
            }],
            annotations: vec![BriefAnnotation {
                file: "src/covered.rs".into(),
                symbol: None,
                priority: ReviewSalience::Focus,
                reason: "Focus".into(),
            }],
            risks: Vec::new(),
            checks_run: Vec::new(),
            updated_at: 0,
        };

        let cov = compute_brief_coverage(&[f1, f2, f3], &brief);
        assert_eq!(cov.import_only_files, 1);
        assert_eq!(cov.uncovered.len(), 2);
        assert_eq!(cov.uncovered[0].path, "src/auth.rs");
        assert_eq!(cov.uncovered[0].symbols, vec!["refresh"]);
        assert_eq!(cov.uncovered[1].path, "src/billing.rs");
        assert_eq!(cov.uncovered[1].symbols, vec!["charge"]);
    }
}
