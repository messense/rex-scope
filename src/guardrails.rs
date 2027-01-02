//! Deterministic, strictly non-linter review guardrails.
//!
//! Assumes code changes already passed linters, typecheckers, and secret
//! scanners. Only flags changes that pass lint & CI green while silently
//! weakening guarantees:
//! - Test erosion (deleted/skipped/focused tests, net assertion removal)
//! - Guardrail & CI bypasses (linter/typechecker suppressions, weakened CI)
//! - Irreversible schema migrations & manifest dependency changes

use crate::model::{DiffLineKind, FileDiff, FileImportance, SymbolChange};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardrailKind {
    TestRemoved,
    TestSkipped,
    AssertionRemoved,
    LintSuppressed,
    CiWeakened,
    DestructiveMigration,
    DependencyChanged,
}

impl GuardrailKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::TestRemoved => "test removed",
            Self::TestSkipped => "test skipped/focused",
            Self::AssertionRemoved => "assertion removed",
            Self::LintSuppressed => "lint/type suppressed",
            Self::CiWeakened => "CI check weakened",
            Self::DestructiveMigration => "destructive migration",
            Self::DependencyChanged => "dependency changed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GuardrailSignal {
    pub kind: GuardrailKind,
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    pub detail: String,
}

fn is_ci_or_lint_config(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.starts_with(".github/workflows/")
        || lower == ".gitlab-ci.yml"
        || lower.ends_with("/.gitlab-ci.yml")
        || lower.ends_with("clippy.toml")
        || lower.ends_with("ruff.toml")
        || lower.contains("eslint")
        || lower.ends_with("tsconfig.json")
        || lower.ends_with("biome.json")
}

fn is_migration_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".sql") || lower.contains("migration")
}

fn is_dependency_manifest(path: &str) -> bool {
    let name = std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    matches!(
        name,
        "Cargo.toml"
            | "package.json"
            | "pyproject.toml"
            | "go.mod"
            | "Gemfile"
            | "requirements.txt"
            | "requirements-dev.txt"
    )
}

fn is_test_skip_or_focus(line: &str) -> bool {
    let t = line.trim();
    t.starts_with("#[ignore")
        || t.starts_with("test.skip(")
        || t.starts_with("it.skip(")
        || t.starts_with("describe.skip(")
        || t.starts_with("context.skip(")
        || t.starts_with("suite.skip(")
        || t.starts_with("test.only(")
        || t.starts_with("it.only(")
        || t.starts_with("describe.only(")
        || t.starts_with("context.only(")
        || t.starts_with("suite.only(")
        || t.starts_with("xit(")
        || t.starts_with("xdescribe(")
        || t.starts_with("fit(")
        || t.starts_with("fdescribe(")
        || t.starts_with("t.Skip(")
        || t.starts_with("t.SkipNow(")
        || t.starts_with("t.Skipf(")
        || t.starts_with("@pytest.mark.skip")
        || t.starts_with("@unittest.skip")
        || t.starts_with("@Disabled")
        || t.starts_with("@Ignore")
        || t.starts_with("[Skip")
}

fn is_assertion_line(line: &str) -> bool {
    let t = line.trim();
    t.starts_with("assert!")
        || t.starts_with("assert_eq!")
        || t.starts_with("assert_ne!")
        || t.starts_with("debug_assert")
        || t.starts_with("assert ")
        || t.starts_with("assert(")
        || t.contains("expect(")
        || t.contains("self.assert")
        || t.contains("assert.")
        || t.contains("require.")
        || t.contains("t.Error")
        || t.contains("t.Fatal")
}

fn comment_portion(trimmed: &str) -> Option<&str> {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let bytes = trimmed.as_bytes();
    for i in 0..bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            continue;
        }
        if (in_single || in_double) && b == b'\\' {
            escaped = true;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            continue;
        }
        if !in_single && !in_double {
            if b == b'#' {
                return Some(&trimmed[i..]);
            }
            if b == b'/' && bytes.get(i + 1).is_some_and(|&n| n == b'/' || n == b'*') {
                return Some(&trimmed[i..]);
            }
        }
    }
    None
}

fn is_lint_suppression(line: &str) -> bool {
    let t = line.trim();
    if t.starts_with("#[allow(") || t.starts_with("#![allow(") {
        return true;
    }
    let Some(comment) = comment_portion(t) else {
        return false;
    };
    comment.contains("eslint-disable")
        || comment.contains("@ts-ignore")
        || comment.contains("@ts-expect-error")
        || comment.contains("@ts-nocheck")
        || comment.contains("# type: ignore")
        || comment.contains("# noqa")
        || comment.contains("// nolint")
        || comment.contains("//nolint")
        || comment.contains("biome-ignore")
        || comment.contains("oxlint-disable")
        || comment.contains("pragma: no cover")
}

fn is_destructive_sql(line: &str) -> bool {
    let upper = line.to_ascii_uppercase();
    upper.contains("DROP TABLE")
        || upper.contains("DROP COLUMN")
        || upper.contains("TRUNCATE TABLE")
        || (upper.contains("ALTER TABLE") && upper.contains(" DROP "))
}

fn is_manifest_dep_line(path: &str, line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') || t.starts_with("//") || t.starts_with('[') {
        return false;
    }
    let name = std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    match name {
        "Cargo.toml" => {
            t.contains(" = \"")
                || (t.contains(" = {")
                    && (t.contains("version") || t.contains("git") || t.contains("path")))
        }
        "package.json" => {
            t.starts_with('"')
                && t.contains("\": \"")
                && !t.starts_with("\"version\"")
                && !t.starts_with("\"name\"")
                && !t.starts_with("\"description\"")
                && !t.starts_with("\"license\"")
                && !t.starts_with("\"main\"")
                && !t.starts_with("\"module\"")
                && !t.starts_with("\"types\"")
        }
        "go.mod" => t.contains(" v0.") || t.contains(" v1.") || t.contains(" v2."),
        "Gemfile" => t.starts_with("gem "),
        "requirements.txt" | "requirements-dev.txt" => {
            t.chars().next().is_some_and(char::is_alphabetic)
        }
        "pyproject.toml" => t.starts_with('"') && (t.contains(">=") || t.contains("==")),
        _ => false,
    }
}

/// Scans `diffs` for deterministic non-linter review guardrails.
pub fn scan_guardrails(diffs: &[FileDiff]) -> Vec<GuardrailSignal> {
    let mut signals = Vec::new();

    for file in diffs {
        if file.muted || file.binary {
            continue;
        }

        // 1. Deleted test symbols.
        for sym in &file.symbols {
            if sym.is_test && sym.change == SymbolChange::Removed {
                signals.push(GuardrailSignal {
                    kind: GuardrailKind::TestRemoved,
                    file: file.path.clone(),
                    line: Some(sym.start_line),
                    detail: format!("removed test `{}`", sym.id),
                });
            }
        }

        let is_test_file = file.importance == FileImportance::Tests;
        let is_ci = is_ci_or_lint_config(&file.path);
        let is_migration = is_migration_file(&file.path);
        let is_manifest = is_dependency_manifest(&file.path);

        let line_in_kept_test = |line: Option<u32>| -> bool {
            if is_test_file {
                return true;
            }
            let Some(ln) = line else { return false };
            file.symbols.iter().any(|s| {
                s.is_test
                    && s.change != SymbolChange::Removed
                    && (s.start_line..=s.end_line).contains(&ln)
            })
        };

        let mut dep_changes = 0usize;
        let mut first_dep_line = None;

        for hunk in &file.hunks {
            let mut del_asserts = 0usize;
            let mut add_asserts = 0usize;
            let mut first_del_assert_line = None;

            for line in &hunk.lines {
                match line.kind {
                    DiffLineKind::Add => {
                        if is_test_skip_or_focus(&line.text) {
                            signals.push(GuardrailSignal {
                                kind: GuardrailKind::TestSkipped,
                                file: file.path.clone(),
                                line: line.new_line,
                                detail: line.text.trim().chars().take(80).collect(),
                            });
                        }
                        if is_lint_suppression(&line.text) {
                            signals.push(GuardrailSignal {
                                kind: GuardrailKind::LintSuppressed,
                                file: file.path.clone(),
                                line: line.new_line,
                                detail: line.text.trim().chars().take(80).collect(),
                            });
                        }
                        if is_ci && line.text.to_ascii_lowercase().contains("continue-on-error: true")
                        {
                            signals.push(GuardrailSignal {
                                kind: GuardrailKind::CiWeakened,
                                file: file.path.clone(),
                                line: line.new_line,
                                detail: "added `continue-on-error: true`".into(),
                            });
                        }
                        if is_migration && is_destructive_sql(&line.text) {
                            signals.push(GuardrailSignal {
                                kind: GuardrailKind::DestructiveMigration,
                                file: file.path.clone(),
                                line: line.new_line,
                                detail: line.text.trim().chars().take(80).collect(),
                            });
                        }
                        if is_manifest && is_manifest_dep_line(&file.path, &line.text) {
                            dep_changes += 1;
                            first_dep_line.get_or_insert(line.new_line);
                        }
                        if line_in_kept_test(line.new_line) && is_assertion_line(&line.text) {
                            add_asserts += 1;
                        }
                    }
                    DiffLineKind::Delete => {
                        if is_ci && line.text.trim_start().starts_with("- name:") {
                            signals.push(GuardrailSignal {
                                kind: GuardrailKind::CiWeakened,
                                file: file.path.clone(),
                                line: line.old_line,
                                detail: format!("removed CI step `{}`", line.text.trim()),
                            });
                        }
                        if is_manifest && is_manifest_dep_line(&file.path, &line.text) {
                            dep_changes += 1;
                            first_dep_line.get_or_insert(line.old_line);
                        }
                        if line_in_kept_test(line.old_line) && is_assertion_line(&line.text) {
                            del_asserts += 1;
                            first_del_assert_line.get_or_insert(line.old_line);
                        }
                    }
                    DiffLineKind::Context => {}
                }
            }

            if del_asserts > add_asserts {
                let net = del_asserts - add_asserts;
                signals.push(GuardrailSignal {
                    kind: GuardrailKind::AssertionRemoved,
                    file: file.path.clone(),
                    line: first_del_assert_line.flatten(),
                    detail: format!(
                        "removed {} in kept test",
                        if net == 1 {
                            "1 assertion".to_owned()
                        } else {
                            format!("{net} assertions")
                        }
                    ),
                });
            }
        }

        if dep_changes > 0 {
            signals.push(GuardrailSignal {
                kind: GuardrailKind::DependencyChanged,
                file: file.path.clone(),
                line: first_dep_line.flatten(),
                detail: format!(
                    "{dep_changes} dependency {} modified",
                    if dep_changes == 1 { "entry" } else { "entries" }
                ),
            });
        }
    }

    signals.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
    });
    signals
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DiffHunk, DiffLine, FileStatus, SymbolNode};

    fn diff_with_lines(
        path: &str,
        importance: FileImportance,
        lines: Vec<(DiffLineKind, u32, &str)>,
        symbols: Vec<SymbolNode>,
    ) -> FileDiff {
        FileDiff {
            path: path.into(),
            old_path: None,
            status: FileStatus::Modified,
            importance,
            muted: false,
            binary: false,
            added: 1,
            deleted: 1,
            file_sha: "sha".into(),
            hunks: vec![DiffHunk {
                header: "@@ -1,3 +1,3 @@".into(),
                old_start: 1,
                old_count: 3,
                new_start: 1,
                new_count: 3,
                hash: "h".into(),
                lines: lines
                    .into_iter()
                    .map(|(kind, ln, text)| DiffLine {
                        kind,
                        old_line: (kind != DiffLineKind::Add).then_some(ln),
                        new_line: (kind != DiffLineKind::Delete).then_some(ln),
                        text: text.into(),
                    })
                    .collect(),
            }],
            symbols,
        }
    }

    #[test]
    fn flags_test_erosion_lint_suppression_ci_weakening_migrations_and_deps() {
        let removed_test = SymbolNode {
            id: "tests::checks_refund".into(),
            kind: "fn".into(),
            name: "checks_refund".into(),
            signature: "fn checks_refund()".into(),
            start_line: 10,
            end_line: 15,
            depth: 1,
            change: SymbolChange::Removed,
            added: 0,
            deleted: 6,
            span_hash: "s".into(),
            declaration_changed: false,
            is_test: true,
            body_range: None,
        };
        let f_test = diff_with_lines(
            "tests/refund.rs",
            FileImportance::Tests,
            vec![
                (DiffLineKind::Add, 2, "#[ignore]"),
                (DiffLineKind::Delete, 5, "    assert_eq!(refund, 100);"),
            ],
            vec![removed_test],
        );
        let f_code = diff_with_lines(
            "src/auth.rs",
            FileImportance::Core,
            vec![(DiffLineKind::Add, 4, "#[allow(clippy::unwrap_used)]")],
            Vec::new(),
        );
        let f_ci = diff_with_lines(
            ".github/workflows/ci.yml",
            FileImportance::Config,
            vec![
                (DiffLineKind::Add, 12, "        continue-on-error: true"),
                (DiffLineKind::Delete, 15, "      - name: Run integration tests"),
            ],
            Vec::new(),
        );
        let f_sql = diff_with_lines(
            "migrations/004_drop.sql",
            FileImportance::Source,
            vec![(DiffLineKind::Add, 1, "ALTER TABLE users DROP COLUMN legacy_id;")],
            Vec::new(),
        );
        let f_dep = diff_with_lines(
            "Cargo.toml",
            FileImportance::Config,
            vec![(DiffLineKind::Add, 14, "new-crate = \"1.2.3\"")],
            Vec::new(),
        );

        let signals = scan_guardrails(&[f_test, f_code, f_ci, f_sql, f_dep]);
        let kinds: Vec<GuardrailKind> = signals.iter().map(|s| s.kind).collect();
        assert!(kinds.contains(&GuardrailKind::TestRemoved));
        assert!(kinds.contains(&GuardrailKind::TestSkipped));
        assert!(kinds.contains(&GuardrailKind::AssertionRemoved));
        assert!(kinds.contains(&GuardrailKind::LintSuppressed));
        assert!(kinds.contains(&GuardrailKind::CiWeakened));
        assert!(kinds.contains(&GuardrailKind::DestructiveMigration));
        assert!(kinds.contains(&GuardrailKind::DependencyChanged));
    }

    #[test]
    fn ignores_clean_production_edits() {
        let f = diff_with_lines(
            "src/lib.rs",
            FileImportance::Core,
            vec![
                (DiffLineKind::Delete, 3, "    let x = 1;"),
                (DiffLineKind::Add, 3, "    let x = 2;"),
                (DiffLineKind::Add, 4, "    for x in items.iter().skip(start_idx) {}"),
                (DiffLineKind::Add, 5, "    let marker = \"eslint-disable\";"),
            ],
            Vec::new(),
        );
        assert!(scan_guardrails(&[f]).is_empty());
    }
}
