//! In-process Tree-sitter go-to-definition and hover fallback.
//!
//! Covers scopes and languages where an external LSP server cannot answer:
//! - Non-working-tree scopes (`DiffScope::PullRequest`, `Commit`, `LastCommit`)
//! - Deleted (`old`-side) lines and removed symbols
//! - Languages without an installed LSP server

use crate::languages::{LangKind, detect_lang, supports_symbols};
use crate::lsp::{DefinitionResult, HoverInfo, LspLocation};
use crate::model::{ReviewState, SymbolNode, VcsKind};
use crate::symbols::extract_symbols;
use crate::vcs::{self, RepoContext, ReviewFiles};
use anyhow::Result;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

const MAX_CANDIDATE_FILES: usize = 80;
const MAX_PARSE_BYTES: usize = 512 * 1024;
const MAX_CACHE_ENTRIES: usize = 512;
const MAX_REFERENCES: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavSide {
    New,
    Old,
}

#[derive(Debug, Clone)]
struct CachedSymbol {
    symbol: SymbolNode,
    decl_line: u32,
    docs: String,
}

#[derive(Debug, Default)]
pub struct NavCache {
    /// Cached parsed symbols and doc prefixes keyed by `(revision_key, path)`.
    entries: HashMap<(String, String), Vec<CachedSymbol>>,
}

impl NavCache {
    fn get_or_parse(
        &mut self,
        rev_key: &str,
        path: &str,
        load: impl FnOnce() -> Option<String>,
    ) -> &[CachedSymbol] {
        let key = (rev_key.to_owned(), path.to_owned());
        if !self.entries.contains_key(&key) {
            if self.entries.len() >= MAX_CACHE_ENTRIES {
                self.entries.clear();
            }
            let syms = load()
                .map(|text| {
                    extract_symbols(path, &text, &[])
                        .into_iter()
                        .map(|symbol| {
                            let (decl_line, docs) = extract_decl_and_docs(&text, &symbol);
                            CachedSymbol {
                                symbol,
                                decl_line,
                                docs,
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            self.entries.insert(key.clone(), syms);
        }
        self.entries.get(&key).map_or(&[], Vec::as_slice)
    }
}

fn lang_family(kind: LangKind) -> u8 {
    use LangKind::*;
    match kind {
        TypeScript | Tsx | JavaScript => 1,
        C | Cpp | Cuda => 2,
        Rust => 3,
        Python => 4,
        Go => 5,
        Lua => 6,
        Java => 7,
        CSharp => 8,
        Swift => 9,
        Kotlin => 10,
        Ruby => 11,
        Php => 12,
        Bash => 13,
        Zig => 14,
        Hcl => 15,
        Markdown => 16,
        Toml => 17,
        Yaml => 18,
        Json => 19,
    }
}

fn same_language_family(a: &str, b: &str) -> bool {
    match (detect_lang(a), detect_lang(b)) {
        (Some(ka), Some(kb)) => lang_family(ka) == lang_family(kb),
        _ => false,
    }
}

fn target_revision(repo: &RepoContext, state: &ReviewState, side: NavSide) -> Option<String> {
    let (before, after) = vcs::review_revisions(repo, state);
    match side {
        NavSide::Old => Some(before),
        NavSide::New => after,
    }
}

fn server_label(side: NavSide) -> String {
    match side {
        NavSide::Old => "tree-sitter (old)".into(),
        NavSide::New => "tree-sitter".into(),
    }
}

/// Extracts probable imported file stems/segments from an origin file so
/// definitions in imported modules rank ahead of unrelated matches.
fn extract_import_hints(content: &str) -> HashSet<String> {
    let mut hints = HashSet::new();
    for raw in content.lines().take(200) {
        let line = raw.trim();
        let is_import = line.starts_with("use ")
            || line.starts_with("pub use ")
            || line.starts_with("mod ")
            || line.starts_with("pub mod ")
            || line.starts_with("import ")
            || line.starts_with("from ")
            || line.starts_with("#include")
            || line.starts_with("require")
            || line.contains("require(")
            || line.contains(" from ");
        if !is_import {
            continue;
        }
        for token in line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
            if token.len() >= 2
                && !matches!(
                    token,
                    "use"
                        | "pub"
                        | "mod"
                        | "crate"
                        | "super"
                        | "self"
                        | "import"
                        | "from"
                        | "as"
                        | "include"
                        | "require"
                        | "const"
                        | "let"
                        | "var"
                        | "type"
                        | "default"
                )
            {
                hints.insert(token.to_ascii_lowercase());
            }
        }
    }
    hints
}

fn path_matches_imports(path: &str, hints: &HashSet<String>) -> bool {
    if hints.is_empty() {
        return false;
    }
    let p = Path::new(path);
    if let Some(stem) = p.file_stem().and_then(|s| s.to_str())
        && hints.contains(&stem.to_ascii_lowercase())
    {
        return true;
    }
    p.parent()
        .and_then(|parent| parent.file_name())
        .and_then(|n| n.to_str())
        .is_some_and(|dir| hints.contains(&dir.to_ascii_lowercase()))
}

fn contains_whole_word(haystack: &str, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let wlen = word.len();
    let mut start = 0usize;
    while let Some(rel) = haystack[start..].find(word) {
        let idx = start + rel;
        let before_ok = idx == 0
            || !(bytes[idx - 1].is_ascii_alphanumeric() || bytes[idx - 1] == b'_');
        let after_idx = idx + wlen;
        let after_ok = after_idx >= bytes.len()
            || !(bytes[after_idx].is_ascii_alphanumeric() || bytes[after_idx] == b'_');
        if before_ok && after_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

/// Lists candidate repository files that mention `name` at `revision`.
fn candidate_files_with_word(
    repo: &RepoContext,
    revision: Option<&str>,
    origin_path: &str,
    name: &str,
    cancelled: &AtomicBool,
) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    if repo.vcs == VcsKind::Git {
        let mut cmd = Command::new("git");
        cmd.current_dir(&repo.root)
            .args(["grep", "-l", "-F", "-w", "-z"]);
        if let Some(rev) = revision {
            cmd.args(["-e", name, rev, "--"]);
        } else {
            cmd.args(["-e", name, "--"]);
        }
        if let Ok(output) = cmd.output()
            && output.status.success()
        {
            let prefix = revision.map(|r| format!("{r}:"));
            for raw in output.stdout.split(|b| *b == 0) {
                if raw.is_empty() {
                    continue;
                }
                let s = String::from_utf8_lossy(raw);
                let rel = prefix
                    .as_deref()
                    .and_then(|p| s.strip_prefix(p))
                    .unwrap_or(&s);
                if rel != origin_path
                    && supports_symbols(rel)
                    && same_language_family(origin_path, rel)
                    && seen.insert(rel.to_owned())
                {
                    files.push(rel.to_owned());
                    if files.len() >= MAX_CANDIDATE_FILES {
                        break;
                    }
                }
            }
        }
        // Also scan untracked files when inspecting the live working tree.
        if revision.is_none()
            && files.len() < MAX_CANDIDATE_FILES
            && let Ok(output) = Command::new("git")
                .current_dir(&repo.root)
                .args(["ls-files", "--others", "--exclude-standard", "-z"])
                .output()
            && output.status.success()
        {
            for raw in output.stdout.split(|b| *b == 0) {
                if cancelled.load(Ordering::Relaxed) || files.len() >= MAX_CANDIDATE_FILES {
                    break;
                }
                if raw.is_empty() {
                    continue;
                }
                let rel = String::from_utf8_lossy(raw).into_owned();
                if rel == origin_path
                    || !supports_symbols(&rel)
                    || !same_language_family(origin_path, &rel)
                {
                    continue;
                }
                if let Ok(bytes) = std::fs::read(repo.root.join(&rel))
                    && bytes.len() <= MAX_PARSE_BYTES
                    && let Ok(text) = std::str::from_utf8(&bytes)
                    && contains_whole_word(text, name)
                    && seen.insert(rel.clone())
                {
                    files.push(rel);
                }
            }
        }
        return files;
    }

    // Jujutsu fallback: stream matching files from the repository list.
    if let Ok(all) = vcs::list_repo_files(repo) {
        let reader = ReviewFiles::for_revision(repo, revision.map(ToOwned::to_owned));
        for rel in all {
            if cancelled.load(Ordering::Relaxed) || files.len() >= MAX_CANDIDATE_FILES {
                break;
            }
            if rel == origin_path
                || !supports_symbols(&rel)
                || !same_language_family(origin_path, &rel)
            {
                continue;
            }
            if let Ok(Some(bytes)) = reader.bytes_capped(&rel, MAX_PARSE_BYTES)
                && let Ok(text) = std::str::from_utf8(&bytes)
                && contains_whole_word(text, name)
                && seen.insert(rel.clone())
            {
                files.push(rel);
            }
        }
    }
    files
}

fn symbol_matches(sym: &SymbolNode, name: &str) -> Option<bool> {
    if sym.name == name {
        Some(true)
    } else if sym.id.ends_with(&format!("::{name}")) || sym.id.ends_with(&format!(".{name}")) {
        Some(false)
    } else {
        None
    }
}

fn col_of_symbol(line_text: &str, name: &str) -> u32 {
    line_text
        .find(name)
        .map(|idx| line_text[..idx].encode_utf16().count() as u32)
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
struct RankedDef {
    rank: u8,
    exact_name: bool,
    location: LspLocation,
    signature: String,
    docs: String,
}

fn is_doc_or_comment_line(trimmed: &str) -> bool {
    trimmed.starts_with("///")
        || trimmed.starts_with("//!")
        || trimmed.starts_with("//")
        || trimmed.starts_with('#') && !trimmed.starts_with("#[")
        || trimmed.starts_with("--")
        || trimmed.starts_with('*')
        || trimmed.starts_with("/*")
        || trimmed.starts_with("*/")
}

fn extract_decl_and_docs(content: &str, sym: &SymbolNode) -> (u32, String) {
    let lines: Vec<&str> = content.lines().collect();
    let start_idx = sym.start_line.saturating_sub(1) as usize;
    let end_idx = (sym.end_line.saturating_sub(1) as usize).min(lines.len().saturating_sub(1));
    let mut docs = Vec::new();
    let mut decl_idx = start_idx;
    while decl_idx <= end_idx {
        let trimmed = lines.get(decl_idx).copied().unwrap_or("").trim();
        if trimmed.is_empty() || trimmed.starts_with("#[") || trimmed.starts_with('@') {
            decl_idx += 1;
        } else if is_doc_or_comment_line(trimmed) {
            if docs.len() < 12 {
                docs.push(trimmed);
            }
            decl_idx += 1;
        } else {
            break;
        }
    }
    if docs.is_empty() {
        let mut cur = start_idx;
        while cur > 0 {
            cur -= 1;
            let trimmed = lines.get(cur).copied().unwrap_or("").trim();
            if is_doc_or_comment_line(trimmed) {
                docs.push(trimmed);
                if docs.len() >= 12 {
                    break;
                }
            } else {
                break;
            }
        }
        docs.reverse();
    }
    let decl_line = if decl_idx <= end_idx {
        decl_idx as u32 + 1
    } else {
        sym.start_line
    };
    (decl_line, docs.join("\n"))
}

#[allow(clippy::too_many_arguments)]
fn find_ranked_definitions(
    repo: &RepoContext,
    state: &ReviewState,
    origin_path: &str,
    origin_content: &str,
    side: NavSide,
    origin_line: u32,
    name: &str,
    cache: &mut NavCache,
    cancelled: &AtomicBool,
) -> Vec<RankedDef> {
    if name.is_empty() {
        return Vec::new();
    }
    let revision = target_revision(repo, state, side);
    let rev_key = revision.as_deref().unwrap_or("<worktree>").to_owned();
    let hints = extract_import_hints(origin_content);
    let origin_dir = Path::new(origin_path).parent();
    let mut found: Vec<RankedDef> = Vec::new();

    // 1. Check the origin file first (using its already-loaded content).
    let origin_syms = extract_symbols(origin_path, origin_content, &[]);
    for sym in &origin_syms {
        if let Some(exact) = symbol_matches(sym, name) {
            let (decl_line, docs) = extract_decl_and_docs(origin_content, sym);
            let line_text = origin_content
                .lines()
                .nth(decl_line.saturating_sub(1) as usize)
                .unwrap_or(&sym.signature);
            found.push(RankedDef {
                rank: 0,
                exact_name: exact,
                location: LspLocation {
                    file: origin_path.to_owned(),
                    line: decl_line,
                    col: col_of_symbol(line_text, name),
                },
                signature: sym.signature.clone(),
                docs,
            });
        }
    }

    // 2. Check matching repository files in the target revision.
    let candidates =
        candidate_files_with_word(repo, revision.as_deref(), origin_path, name, cancelled);
    let reader = ReviewFiles::for_revision(repo, revision);

    for rel in candidates {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        let syms = cache.get_or_parse(&rev_key, &rel, || {
            let bytes = reader.bytes_capped(&rel, MAX_PARSE_BYTES).ok()??;
            String::from_utf8(bytes).ok()
        });
        let rank = if path_matches_imports(&rel, &hints) {
            1
        } else if Path::new(&rel).parent() == origin_dir {
            2
        } else {
            3
        };
        for entry in syms {
            let sym = &entry.symbol;
            if let Some(exact) = symbol_matches(sym, name) {
                found.push(RankedDef {
                    rank,
                    exact_name: exact,
                    location: LspLocation {
                        file: rel.clone(),
                        line: entry.decl_line,
                        col: col_of_symbol(&sym.signature, name),
                    },
                    signature: sym.signature.clone(),
                    docs: entry.docs.clone(),
                });
            }
        }
    }

    found.sort_by(|a, b| {
        a.rank
            .cmp(&b.rank)
            .then_with(|| b.exact_name.cmp(&a.exact_name))
            .then_with(|| a.location.file.cmp(&b.location.file))
            .then_with(|| a.location.line.cmp(&b.location.line))
    });

    // Prefer definitions away from the cursor line when any exist.
    let has_elsewhere = found
        .iter()
        .any(|d| !(d.location.file == origin_path && d.location.line == origin_line));
    if has_elsewhere {
        found.retain(|d| !(d.location.file == origin_path && d.location.line == origin_line));
    }
    found
}

fn scan_references_in_text(
    refs: &mut Vec<LspLocation>,
    path: &str,
    text: &str,
    name: &str,
) {
    for (idx, line) in text.lines().enumerate() {
        if refs.len() >= MAX_REFERENCES {
            break;
        }
        if contains_whole_word(line, name) {
            refs.push(LspLocation {
                file: path.to_owned(),
                line: idx as u32 + 1,
                col: col_of_symbol(line, name),
            });
        }
    }
}

fn find_references_in_revision(
    repo: &RepoContext,
    revision: Option<&str>,
    origin_path: &str,
    origin_content: &str,
    name: &str,
    cancelled: &AtomicBool,
) -> Vec<LspLocation> {
    let mut refs = Vec::new();
    scan_references_in_text(&mut refs, origin_path, origin_content, name);
    if refs.len() >= MAX_REFERENCES {
        return refs;
    }

    let candidates = candidate_files_with_word(repo, revision, origin_path, name, cancelled);
    let reader = ReviewFiles::for_revision(repo, revision.map(ToOwned::to_owned));
    for rel in candidates {
        if cancelled.load(Ordering::Relaxed) || refs.len() >= MAX_REFERENCES {
            break;
        }
        if let Ok(Some(bytes)) = reader.bytes_capped(&rel, MAX_PARSE_BYTES)
            && let Ok(text) = String::from_utf8(bytes)
        {
            scan_references_in_text(&mut refs, &rel, &text, name);
        }
    }
    refs
}

#[allow(clippy::too_many_arguments)]
pub fn lookup_definition(
    repo: &RepoContext,
    state: &ReviewState,
    origin_path: &str,
    origin_content: &str,
    side: NavSide,
    line: u32,
    candidates: &[(String, u32)],
    cache: &mut NavCache,
    cancelled: &AtomicBool,
) -> Result<(String, DefinitionResult)> {
    for (name, _) in candidates.iter().take(6) {
        if cancelled.load(Ordering::Relaxed) {
            anyhow::bail!("cancelled");
        }
        if name.is_empty() {
            continue;
        }
        let defs = find_ranked_definitions(
            repo,
            state,
            origin_path,
            origin_content,
            side,
            line,
            name,
            cache,
            cancelled,
        );
        if !defs.is_empty() {
            let locations = defs.into_iter().map(|d| d.location).collect();
            return Ok((
                name.clone(),
                DefinitionResult {
                    server_name: server_label(side),
                    locations,
                },
            ));
        }
    }
    Ok((
        String::new(),
        DefinitionResult {
            server_name: server_label(side),
            locations: Vec::new(),
        },
    ))
}

#[allow(clippy::too_many_arguments)]
pub fn lookup_hover(
    repo: &RepoContext,
    state: &ReviewState,
    origin_path: &str,
    origin_content: &str,
    side: NavSide,
    line: u32,
    candidates: &[(String, u32)],
    cache: &mut NavCache,
    cancelled: &AtomicBool,
) -> Result<HoverInfo> {
    let revision = target_revision(repo, state, side);
    for (name, _) in candidates.iter().take(6) {
        if cancelled.load(Ordering::Relaxed) {
            anyhow::bail!("cancelled");
        }
        if name.is_empty() {
            continue;
        }
        let defs = find_ranked_definitions(
            repo,
            state,
            origin_path,
            origin_content,
            side,
            line,
            name,
            cache,
            cancelled,
        );
        let references = find_references_in_revision(
            repo,
            revision.as_deref(),
            origin_path,
            origin_content,
            name,
            cancelled,
        );
        if !defs.is_empty() || !references.is_empty() {
            let mut summary = String::new();
            if let Some(first) = defs.first() {
                if !first.docs.is_empty() {
                    summary.push_str(&first.docs);
                    summary.push('\n');
                }
                summary.push_str(&first.signature);
                summary.push_str(&format!(
                    "\n({}:{})",
                    first.location.file, first.location.line
                ));
            }
            return Ok(HoverInfo {
                server_name: server_label(side),
                signature_and_docs: summary,
                references,
            });
        }
    }
    Ok(HoverInfo {
        server_name: server_label(side),
        signature_and_docs: String::new(),
        references: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DiffScope, PrScopeRef};
    use crate::store::Store;

    fn git(root: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    #[test]
    fn finds_definitions_on_unchecked_out_pr_and_old_side() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-b", "main"]);
        git(root, &["config", "user.email", "dev@example.com"]);
        git(root, &["config", "user.name", "Dev"]);

        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/helper.rs"),
            "/// Old helper doc.\npub fn legacy_helper() -> i32 { 1 }\n",
        )
        .unwrap();
        std::fs::write(
            root.join("src/main.rs"),
            "mod helper;\nuse helper::legacy_helper;\nfn main() { let _ = legacy_helper(); }\n",
        )
        .unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "base"]);
        let base_sha = git(root, &["rev-parse", "HEAD"]);

        // Create a PR commit on a separate branch, then switch back to main so PR code is NOT in working tree.
        git(root, &["checkout", "-b", "pr-branch"]);
        std::fs::write(
            root.join("src/helper.rs"),
            "/// New PR helper doc.\npub fn pr_only_helper() -> i32 { 2 }\n",
        )
        .unwrap();
        std::fs::write(
            root.join("src/main.rs"),
            "mod helper;\nuse helper::pr_only_helper;\nfn main() { let _ = pr_only_helper(); }\n",
        )
        .unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "pr"]);
        let head_sha = git(root, &["rev-parse", "HEAD"]);
        git(root, &["checkout", "main"]);

        let repo = RepoContext {
            root: root.to_path_buf(),
            vcs: VcsKind::Git,
            default_branch: Some("main".into()),
        };
        let mut state = Store::fresh(
            &root.to_string_lossy(),
            VcsKind::Git,
            DiffScope::PullRequest,
            Some("main".into()),
        );
        state.pr_scope = Some(PrScopeRef {
            number: 7,
            title: "PR 7".into(),
            url: "https://github.com/org/repo/pull/7".into(),
            base_ref: "main".into(),
            head_ref: "pr-branch".into(),
            base_sha: base_sha.clone(),
            head_sha: head_sha.clone(),
            local_base_ref: "refs/rex-scope/pull/7/base".into(),
            local_head_ref: "refs/rex-scope/pull/7/head".into(),
            last_reviewed_head_sha: None,
            last_reviewed_base_sha: None,
        });

        let mut cache = NavCache::default();
        let cancel = AtomicBool::new(false);

        // New side: finds `pr_only_helper` even though main is checked out.
        let pr_main = "mod helper;\nuse helper::pr_only_helper;\nfn main() { let _ = pr_only_helper(); }\n";
        let (sym, def) = lookup_definition(
            &repo,
            &state,
            "src/main.rs",
            pr_main,
            NavSide::New,
            3,
            &[("pr_only_helper".into(), 20)],
            &mut cache,
            &cancel,
        )
        .unwrap();
        assert_eq!(sym, "pr_only_helper");
        assert_eq!(def.server_name, "tree-sitter");
        assert_eq!(def.locations.len(), 1);
        assert_eq!(def.locations[0].file, "src/helper.rs");
        assert_eq!(def.locations[0].line, 2);

        // Hover on the unchecked-out PR ref extracts docs + references.
        let hover = lookup_hover(
            &repo,
            &state,
            "src/main.rs",
            pr_main,
            NavSide::New,
            3,
            &[("pr_only_helper".into(), 20)],
            &mut cache,
            &cancel,
        )
        .unwrap();
        assert!(hover.signature_and_docs.contains("New PR helper doc."));
        assert!(hover.signature_and_docs.contains("pub fn pr_only_helper"));
        assert!(!hover.references.is_empty());

        // Old side: finds `legacy_helper` on the base commit.
        let old_main = "mod helper;\nuse helper::legacy_helper;\nfn main() { let _ = legacy_helper(); }\n";
        let (old_sym, old_def) = lookup_definition(
            &repo,
            &state,
            "src/main.rs",
            old_main,
            NavSide::Old,
            3,
            &[("legacy_helper".into(), 20)],
            &mut cache,
            &cancel,
        )
        .unwrap();
        assert_eq!(old_sym, "legacy_helper");
        assert_eq!(old_def.server_name, "tree-sitter (old)");
        assert_eq!(old_def.locations[0].file, "src/helper.rs");
        assert_eq!(old_def.locations[0].line, 2);
    }

    #[test]
    fn ranks_imported_module_ahead_of_unrelated_match() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-b", "main"]);
        git(root, &["config", "user.email", "dev@example.com"]);
        git(root, &["config", "user.name", "Dev"]);

        std::fs::create_dir_all(root.join("src/a")).unwrap();
        std::fs::create_dir_all(root.join("src/z")).unwrap();
        std::fs::write(root.join("src/a/other.rs"), "pub fn compute() {}\n").unwrap();
        std::fs::write(root.join("src/z/target.rs"), "pub fn compute() {}\n").unwrap();
        let main_src = "use crate::z::target::compute;\nfn main() { compute(); }\n";
        std::fs::write(root.join("src/main.rs"), main_src).unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "init"]);

        let repo = RepoContext {
            root: root.to_path_buf(),
            vcs: VcsKind::Git,
            default_branch: Some("main".into()),
        };
        let state = Store::fresh(
            &root.to_string_lossy(),
            VcsKind::Git,
            DiffScope::Uncommitted,
            Some("main".into()),
        );
        let mut cache = NavCache::default();
        let cancel = AtomicBool::new(false);
        let (_, def) = lookup_definition(
            &repo,
            &state,
            "src/main.rs",
            main_src,
            NavSide::New,
            2,
            &[("compute".into(), 12)],
            &mut cache,
            &cancel,
        )
        .unwrap();
        assert_eq!(def.locations.len(), 2);
        assert_eq!(def.locations[0].file, "src/z/target.rs");
    }
}
