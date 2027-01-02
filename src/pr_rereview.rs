//! Multi-round PR re-review ("Since your last review") analysis.
//!
//! Compares a pull request's previously reviewed `(base_sha, head_sha)` against its
//! current `(base_sha, head_sha)` entirely from fetched Git objects without touching
//! the working tree.

use crate::forge::Comment;
use crate::model::{
    AnchorKind, DiffHunk, DiffScope, FileDiff, FileImportance, FileStatus, PrScopeRef, ReviewState,
    ReviewThread, ThreadStatus,
};
use crate::symbols::classify_file;
use crate::vcs::{self, RepoContext};
use anyhow::{Context, Result, bail};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryChange {
    FastForward {
        commits: Vec<String>,
    },
    ForcePushed {
        old_head: String,
        new_head: String,
        commits: Vec<String>,
    },
    RebasedOntoBase {
        old_base: String,
        new_base: String,
        commits: Vec<String>,
    },
}

impl HistoryChange {
    pub fn badge(&self) -> String {
        match self {
            Self::FastForward { commits } => format!(
                "Fast-forward · {} commit{}",
                commits.len(),
                if commits.len() == 1 { "" } else { "s" }
            ),
            Self::ForcePushed {
                old_head,
                new_head,
                commits,
            } => format!(
                "Force-pushed · {} → {} · {} commit{}",
                short_sha(old_head),
                short_sha(new_head),
                commits.len(),
                if commits.len() == 1 { "" } else { "s" }
            ),
            Self::RebasedOntoBase {
                old_base,
                new_base,
                commits,
            } => format!(
                "Rebased onto base · {} → {} · {} commit{}",
                short_sha(old_base),
                short_sha(new_base),
                commits.len(),
                if commits.len() == 1 { "" } else { "s" }
            ),
        }
    }

    pub fn is_rewritten(&self) -> bool {
        !matches!(self, Self::FastForward { .. })
    }

    pub fn commits(&self) -> &[String] {
        match self {
            Self::FastForward { commits }
            | Self::ForcePushed { commits, .. }
            | Self::RebasedOntoBase { commits, .. } => commits,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrCommentDisposition {
    Resolved,
    CodeChangedCheckIt,
    NotFoundCheckIt,
    RepliedCodeUnchanged,
    NoAnswer,
}

impl PrCommentDisposition {
    pub fn label(self) -> &'static str {
        match self {
            Self::Resolved => "resolved",
            Self::CodeChangedCheckIt => "code changed, check it",
            Self::NotFoundCheckIt => "not found, check it",
            Self::RepliedCodeUnchanged => "replied, code unchanged",
            Self::NoAnswer => "no answer",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrCommentReviewRow {
    pub id: String,
    pub location: String,
    pub summary: String,
    pub disposition: PrCommentDisposition,
    pub file: String,
    pub line: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrDeltaReport {
    pub pr_number: u64,
    pub history: HistoryChange,
    pub total_changed_lines: usize,
    pub substantive_lines: usize,
    pub excluded_muted_files: usize,
    pub formatting_only_files: usize,
    pub open_before: usize,
    pub open_after: usize,
    pub invalidated_reviewed: Vec<(String, Option<String>)>,
    pub comments: Vec<PrCommentReviewRow>,
}

fn short_sha(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

fn validate_rev(label: &str, rev: &str) -> Result<()> {
    let trimmed = rev.trim();
    if trimmed.is_empty()
        || trimmed != rev
        || rev.starts_with('-')
        || rev.bytes().any(|b| b == 0 || b.is_ascii_whitespace())
    {
        bail!("invalid {label} revision: {rev:?}");
    }
    Ok(())
}

fn run_git_capture(repo_root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo_root)
        .output()
        .with_context(|| format!("failed to execute `git {}`", args.join(" ")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "`git {}` exited with {}: {}",
            args.join(" "),
            output.status,
            stderr.trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn resolve_sha(repo_root: &Path, rev: &str) -> Option<String> {
    run_git_capture(
        repo_root,
        &["rev-parse", "--verify", "--end-of-options", &format!("{rev}^{{commit}}")],
    )
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty())
}

fn is_ancestor(repo_root: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
    let output = Command::new("git")
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .current_dir(repo_root)
        .output()
        .context("failed to run `git merge-base --is-ancestor`")?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "`git merge-base --is-ancestor {ancestor} {descendant}` failed: {}",
                stderr.trim()
            );
        }
    }
}

fn log_oneline(repo_root: &Path, range: &str) -> Result<Vec<String>> {
    let raw = run_git_capture(repo_root, &["log", "--oneline", "--end-of-options", range])?;
    Ok(raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

/// Classifies how a pull request's commits evolved between reviews:
/// fast-forward, force-pushed on the same base, or rebased onto a newer base.
pub fn detect_history_change(
    repo_root: &Path,
    old_base: &str,
    new_base: &str,
    old_head: &str,
    new_head: &str,
) -> Result<HistoryChange> {
    validate_rev("old_base", old_base)?;
    validate_rev("new_base", new_base)?;
    validate_rev("old_head", old_head)?;
    validate_rev("new_head", new_head)?;

    let resolved_old_base = resolve_sha(repo_root, old_base).unwrap_or_else(|| old_base.to_owned());
    let resolved_new_base = resolve_sha(repo_root, new_base).unwrap_or_else(|| new_base.to_owned());
    let ff = is_ancestor(repo_root, old_head, new_head)?;

    if ff {
        let commits = log_oneline(repo_root, &format!("{old_head}..{new_head}"))?;
        return Ok(HistoryChange::FastForward { commits });
    }

    let commits = log_oneline(repo_root, &format!("{new_base}..{new_head}"))?;
    if resolved_old_base != resolved_new_base {
        Ok(HistoryChange::RebasedOntoBase {
            old_base: old_base.to_owned(),
            new_base: new_base.to_owned(),
            commits,
        })
    } else {
        Ok(HistoryChange::ForcePushed {
            old_head: old_head.to_owned(),
            new_head: new_head.to_owned(),
            commits,
        })
    }
}

fn git_diff_range(repo_root: &Path, from: &str, to: &str, ignore_whitespace: bool) -> Result<Vec<FileDiff>> {
    let mut args = vec![
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--submodule=short",
        "--find-renames",
        "-U3",
    ];
    if ignore_whitespace {
        args.push("-w");
    }
    let range = format!("{from}..{to}");
    args.push("--end-of-options");
    args.push(&range);
    args.push("--");
    let raw = run_git_capture(repo_root, &args)?;
    Ok(vcs::parse_unified_diff(&raw))
}

fn hunk_overlaps_range(hunk: &DiffHunk, start: u32, end: u32) -> bool {
    let old_overlaps = hunk.old_count > 0 && {
        let old_end = hunk.old_start.saturating_add(hunk.old_count - 1);
        hunk.old_start <= end && old_end >= start
    };
    let new_overlaps = hunk.new_count > 0 && {
        let new_end = hunk.new_start.saturating_add(hunk.new_count - 1);
        hunk.new_start <= end && new_end >= start
    };
    old_overlaps || new_overlaps
}

fn read_head_blob_text(repo: &RepoContext, rev: &str, path: &str) -> Option<String> {
    let bytes = vcs::read_revision(repo, rev, path).ok()?;
    String::from_utf8(bytes).ok()
}

fn snippet_first_nonempty_line(snippet: &str) -> Option<&str> {
    snippet
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("@@"))
}

fn classify_thread_disposition(
    repo: &RepoContext,
    thread: &ReviewThread,
    new_head: &str,
    delta_by_path: &HashMap<&str, &FileDiff>,
    pr_files_by_path: &HashMap<&str, &FileDiff>,
) -> PrCommentDisposition {
    if thread.status == ThreadStatus::Resolved {
        return PrCommentDisposition::Resolved;
    }

    let anchor = &thread.anchor;
    let delta_file = delta_by_path.get(anchor.file.as_str()).copied();
    let pr_file = pr_files_by_path.get(anchor.file.as_str()).copied();
    let head_text = read_head_blob_text(repo, new_head, &anchor.file);

    // 1. Check whether the anchored file/symbol/location still exists in `new_head`.
    if delta_file.is_some_and(|f| f.status == FileStatus::Deleted) || head_text.is_none() {
        return PrCommentDisposition::NotFoundCheckIt;
    }
    let head_text = head_text.unwrap();
    let line_count = head_text.lines().count() as u32;

    if let Some(sym_id) = anchor.symbol_path.as_deref()
        && let Some(file) = pr_file
        && !file.symbols.is_empty()
        && !file.symbols.iter().any(|s| s.id == sym_id && !s.is_removed())
    {
        return PrCommentDisposition::NotFoundCheckIt;
    }

    if anchor.kind != AnchorKind::File && anchor.start_line > 0 {
        let out_of_bounds = anchor.start_line > line_count;
        if out_of_bounds {
            let found_snippet = snippet_first_nonempty_line(&anchor.snippet)
                .is_some_and(|needle| head_text.contains(needle));
            if !found_snippet {
                return PrCommentDisposition::NotFoundCheckIt;
            }
        }
    }

    // 2. Check whether the code at or around the anchor changed in `old_head..new_head`.
    if let Some(df) = delta_file {
        let changed = match anchor.kind {
            AnchorKind::File => df.added > 0 || df.deleted > 0 || df.binary,
            AnchorKind::Hunk | AnchorKind::Lines => {
                let start = anchor.start_line.max(1);
                let end = anchor.end_line.max(start);
                df.hunks.iter().any(|h| hunk_overlaps_range(h, start, end))
            }
        };
        if changed {
            return PrCommentDisposition::CodeChangedCheckIt;
        }
    }

    // 3. Code at the anchor is unchanged — distinguish replied vs unanswered.
    let has_reply = !thread.replies.is_empty()
        || matches!(
            thread.status,
            ThreadStatus::Addressed | ThreadStatus::Explained | ThreadStatus::NeedsHuman
        );
    if has_reply {
        PrCommentDisposition::RepliedCodeUnchanged
    } else {
        PrCommentDisposition::NoAnswer
    }
}

fn classify_pr_comment_group(
    repo: &RepoContext,
    file: &str,
    line: Option<u32>,
    outdated: bool,
    reply_count: usize,
    new_head: &str,
    delta_by_path: &HashMap<&str, &FileDiff>,
) -> PrCommentDisposition {
    let delta_file = delta_by_path.get(file).copied();
    let head_text = read_head_blob_text(repo, new_head, file);

    if delta_file.is_some_and(|f| f.status == FileStatus::Deleted) || head_text.is_none() {
        return PrCommentDisposition::NotFoundCheckIt;
    }
    let head_text = head_text.unwrap();
    let line_count = head_text.lines().count() as u32;

    if let Some(ln) = line {
        if ln > line_count {
            return PrCommentDisposition::NotFoundCheckIt;
        }
        if let Some(df) = delta_file
            && df.hunks.iter().any(|h| hunk_overlaps_range(h, ln, ln))
        {
            return PrCommentDisposition::CodeChangedCheckIt;
        }
    } else if delta_file.is_some_and(|df| df.added > 0 || df.deleted > 0 || df.binary) {
        return PrCommentDisposition::CodeChangedCheckIt;
    }

    if outdated {
        return PrCommentDisposition::NotFoundCheckIt;
    }

    if reply_count > 1 {
        PrCommentDisposition::RepliedCodeUnchanged
    } else {
        PrCommentDisposition::NoAnswer
    }
}

/// Computes the multi-round "Since your last review" PR delta report from local fetched refs.
///
/// When `pr.last_reviewed_head_sha` is `None`, gracefully falls back to comparing `pr.base_sha..pr.head_sha`.
pub fn compute_pr_delta_report(
    repo: &RepoContext,
    state: &ReviewState,
    pr: &PrScopeRef,
    pr_comments: &[Comment],
) -> Result<PrDeltaReport> {
    let old_head = pr
        .last_reviewed_head_sha
        .as_deref()
        .unwrap_or(&pr.base_sha);
    let old_base = pr
        .last_reviewed_base_sha
        .as_deref()
        .unwrap_or(&pr.base_sha);
    let new_base = pr.base_sha.as_str();
    let new_head = pr.head_sha.as_str();

    let history = detect_history_change(&repo.root, old_base, new_base, old_head, new_head)?;

    let delta_files = git_diff_range(&repo.root, old_head, new_head, false)?;
    let delta_files_w = git_diff_range(&repo.root, old_head, new_head, true)?;

    let substantive_by_path: HashMap<&str, usize> = delta_files_w
        .iter()
        .map(|f| (f.path.as_str(), f.added + f.deleted))
        .collect();

    let mut total_changed_lines = 0usize;
    let mut substantive_lines = 0usize;
    let mut excluded_muted_files = 0usize;
    let mut formatting_only_files = 0usize;

    for file in &delta_files {
        let changed_lines = file.added + file.deleted;
        total_changed_lines += changed_lines;
        let (importance, muted) = classify_file(&file.path);
        if importance == FileImportance::Muted || muted {
            excluded_muted_files += 1;
            continue;
        }
        let non_ws_lines = substantive_by_path
            .get(file.path.as_str())
            .copied()
            .unwrap_or(0);
        if changed_lines > 0 && non_ws_lines == 0 {
            formatting_only_files += 1;
        } else {
            substantive_lines += non_ws_lines;
        }
    }

    let pr_range = format!("{new_base}..{new_head}");
    let pr_diffs = vcs::load_diffs(repo, DiffScope::PullRequest, Some(&pr_range), None)?;
    let pr_files_by_path: HashMap<&str, &FileDiff> =
        pr_diffs.iter().map(|f| (f.path.as_str(), f)).collect();
    let delta_by_path: HashMap<&str, &FileDiff> =
        delta_files.iter().map(|f| (f.path.as_str(), f)).collect();

    let mut invalidated_set: BTreeSet<(String, Option<String>)> = BTreeSet::new();
    for (key, saved_hash) in &state.reviewed_hashes {
        let Some((file_path, sym_part)) = key.split_once("::") else {
            continue;
        };
        let sym_opt = (sym_part != "__file__").then(|| sym_part.to_owned());
        match (&sym_opt, pr_files_by_path.get(file_path)) {
            (Some(sym_id), Some(file)) => {
                let matches_current = file
                    .symbols
                    .iter()
                    .find(|s| s.id == *sym_id && !s.is_removed())
                    .is_some_and(|s| s.span_hash == *saved_hash);
                if !matches_current {
                    invalidated_set.insert((file_path.to_owned(), Some(sym_id.clone())));
                }
            }
            (None, Some(file)) => {
                if file.file_sha != *saved_hash {
                    invalidated_set.insert((file_path.to_owned(), None));
                }
            }
            (_, None) => {
                if delta_by_path.contains_key(file_path) {
                    invalidated_set.insert((file_path.to_owned(), sym_opt));
                }
            }
        }
    }
    let invalidated_reviewed: Vec<(String, Option<String>)> = invalidated_set.into_iter().collect();

    let mut comments = Vec::new();
    for thread in &state.threads {
        let disposition = classify_thread_disposition(
            repo,
            thread,
            new_head,
            &delta_by_path,
            &pr_files_by_path,
        );
        let summary = thread
            .body
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("(empty)")
            .trim()
            .to_owned();
        let line = (thread.anchor.kind != AnchorKind::File && thread.anchor.start_line > 0)
            .then_some(thread.anchor.start_line);
        comments.push(PrCommentReviewRow {
            id: thread.id.as_str().to_owned(),
            location: thread.anchor.location(),
            summary,
            disposition,
            file: thread.anchor.file.clone(),
            line,
        });
    }

    // Group loaded GitHub inline PR comments by (path, line) to detect replies.
    let mut pr_groups: Vec<(String, Option<u32>, bool, String, usize)> = Vec::new();
    for comment in pr_comments {
        let Some(loc) = &comment.location else {
            continue;
        };
        if let Some(existing) = pr_groups
            .iter_mut()
            .find(|(p, l, ..)| p == &loc.path && *l == loc.line)
        {
            existing.4 += 1;
            existing.2 = existing.2 && loc.outdated;
        } else {
            let summary = comment
                .body
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("(empty)")
                .trim()
                .to_owned();
            pr_groups.push((
                loc.path.clone(),
                loc.line,
                loc.outdated,
                format!("@{}: {}", comment.author, summary),
                1,
            ));
        }
    }

    for (idx, (file, line, outdated, summary, count)) in pr_groups.into_iter().enumerate() {
        let disposition = classify_pr_comment_group(
            repo,
            &file,
            line,
            outdated,
            count,
            new_head,
            &delta_by_path,
        );
        let location = match line {
            Some(ln) => format!("{file}:{ln}"),
            None => file.clone(),
        };
        comments.push(PrCommentReviewRow {
            id: format!("PR#{}", idx + 1),
            location,
            summary,
            disposition,
            file,
            line,
        });
    }

    let open_before = comments.len();
    let open_after = comments
        .iter()
        .filter(|c| c.disposition != PrCommentDisposition::Resolved)
        .count();

    Ok(PrDeltaReport {
        pr_number: pr.number,
        history,
        total_changed_lines,
        substantive_lines,
        excluded_muted_files,
        formatting_only_files,
        open_before,
        open_after,
        invalidated_reviewed,
        comments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::Location;
    use crate::model::{
        ReplyAuthor, ThreadAnchor, ThreadId, ThreadIntent, ThreadReply, review_key,
    };
    use crate::store::Store;
    use std::fs;
    use tempfile::TempDir;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("git command");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn init_repo() -> TempDir {
        let dir = TempDir::new().unwrap();
        git(dir.path(), &["init", "-b", "main"]);
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("src/lib.rs"),
            "pub fn alpha() -> i32 {\n    1\n}\n\npub fn beta() -> i32 {\n    2\n}\n",
        )
        .unwrap();
        fs::write(dir.path().join("src/fmt.rs"), "pub fn fmt_only() -> i32 {\n    10\n}\n")
            .unwrap();
        fs::write(dir.path().join("src/deleted.rs"), "pub fn gone() {}\n").unwrap();
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-m", "base"]);
        dir
    }

    #[test]
    fn detect_history_change_distinguishes_fast_forward_force_push_and_rebase() {
        let dir = init_repo();
        let root = dir.path();
        let base_v1 = git(root, &["rev-parse", "HEAD"]);

        // PR round 1
        git(root, &["checkout", "-b", "pr"]);
        fs::write(root.join("src/lib.rs"), "pub fn alpha() -> i32 {\n    10\n}\n").unwrap();
        git(root, &["commit", "-am", "round 1"]);
        let head_r1 = git(root, &["rev-parse", "HEAD"]);

        // 1. Fast-forward commit
        fs::write(root.join("src/lib.rs"), "pub fn alpha() -> i32 {\n    20\n}\n").unwrap();
        git(root, &["commit", "-am", "round 2 ff"]);
        let head_ff = git(root, &["rev-parse", "HEAD"]);

        let ff = detect_history_change(root, &base_v1, &base_v1, &head_r1, &head_ff).unwrap();
        match ff {
            HistoryChange::FastForward { commits } => {
                assert_eq!(commits.len(), 1);
                assert!(commits[0].contains("round 2 ff"));
            }
            other => panic!("expected FastForward, got {other:?}"),
        }

        // 2. Force-push (amended commit on same base)
        git(root, &["checkout", "-q", &head_r1]);
        git(root, &["checkout", "-b", "pr-force"]);
        fs::write(root.join("src/lib.rs"), "pub fn alpha() -> i32 {\n    99\n}\n").unwrap();
        git(root, &["commit", "--amend", "-am", "round 1 amended"]);
        let head_force = git(root, &["rev-parse", "HEAD"]);

        let fp = detect_history_change(root, &base_v1, &base_v1, &head_r1, &head_force).unwrap();
        match fp {
            HistoryChange::ForcePushed {
                old_head,
                new_head,
                commits,
            } => {
                assert_eq!(old_head, head_r1);
                assert_eq!(new_head, head_force);
                assert_eq!(commits.len(), 1);
                assert!(commits[0].contains("round 1 amended"));
            }
            other => panic!("expected ForcePushed, got {other:?}"),
        }

        // 3. Rebase onto updated base
        git(root, &["checkout", "main"]);
        fs::write(root.join("README.md"), "main moved\n").unwrap();
        git(root, &["add", "README.md"]);
        git(root, &["commit", "-m", "advance main"]);
        let base_v2 = git(root, &["rev-parse", "HEAD"]);

        git(root, &["checkout", "-b", "pr-rebased"]);
        fs::write(root.join("src/lib.rs"), "pub fn alpha() -> i32 {\n    42\n}\n").unwrap();
        git(root, &["commit", "-am", "rebased pr work"]);
        let head_rebased = git(root, &["rev-parse", "HEAD"]);

        let rb = detect_history_change(root, &base_v1, &base_v2, &head_r1, &head_rebased).unwrap();
        match rb {
            HistoryChange::RebasedOntoBase {
                old_base,
                new_base,
                commits,
            } => {
                assert_eq!(old_base, base_v1);
                assert_eq!(new_base, base_v2);
                assert_eq!(commits.len(), 1);
                assert!(commits[0].contains("rebased pr work"));
            }
            other => panic!("expected RebasedOntoBase, got {other:?}"),
        }
    }

    #[test]
    fn delta_report_excludes_muted_and_formatting_invalidates_marks_and_classifies_all_dispositions() {
        let dir = init_repo();
        let root = dir.path();
        let base_sha = git(root, &["rev-parse", "HEAD"]);

        // Round 1 of PR
        git(root, &["checkout", "-b", "feat/pr"]);
        fs::write(
            root.join("src/lib.rs"),
            "pub fn alpha() -> i32 {\n    11\n}\n\npub fn beta() -> i32 {\n    22\n}\n\npub fn gamma() -> i32 {\n    33\n}\n",
        )
        .unwrap();
        git(root, &["commit", "-am", "pr round 1"]);
        let r1_head = git(root, &["rev-parse", "HEAD"]);

        let repo = vcs::detect_repo(root).unwrap();
        let r1_diffs = vcs::load_diffs(
            &repo,
            DiffScope::PullRequest,
            Some(&format!("{base_sha}..{r1_head}")),
            None,
        )
        .unwrap();
        let lib_r1 = r1_diffs.iter().find(|f| f.path == "src/lib.rs").unwrap();
        let alpha_sym = lib_r1.symbols.iter().find(|s| s.name == "alpha").unwrap();
        let beta_sym = lib_r1.symbols.iter().find(|s| s.name == "beta").unwrap();

        // Round 2 of PR:
        // - alpha() changes substantively
        // - beta() and gamma() stay unchanged
        // - src/fmt.rs gets whitespace-only reformatting
        // - Cargo.lock (muted) gets many lines
        // - src/deleted.rs is deleted
        fs::write(
            root.join("src/lib.rs"),
            "pub fn alpha() -> i32 {\n    111\n}\n\npub fn beta() -> i32 {\n    22\n}\n\npub fn gamma() -> i32 {\n    33\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("src/fmt.rs"),
            "pub fn fmt_only() -> i32 {\n        10\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("Cargo.lock"),
            "# lockfile\nversion = 4\nname = \"demo\"\nchecksum = \"abc\"\n",
        )
        .unwrap();
        fs::remove_file(root.join("src/deleted.rs")).unwrap();
        git(root, &["add", "-A"]);
        git(root, &["commit", "-m", "pr round 2"]);
        let r2_head = git(root, &["rev-parse", "HEAD"]);

        let pr_scope = PrScopeRef {
            number: 42,
            title: "Multi-round PR".into(),
            url: "https://github.com/org/repo/pull/42".into(),
            base_ref: "main".into(),
            head_ref: "feat/pr".into(),
            base_sha: base_sha.clone(),
            head_sha: r2_head.clone(),
            local_base_ref: "refs/rex-scope/pull/42/base".into(),
            local_head_ref: "refs/rex-scope/pull/42/head".into(),
            last_reviewed_head_sha: Some(r1_head.clone()),
            last_reviewed_base_sha: Some(base_sha.clone()),
        };

        let mut state = Store::fresh(
            &root.to_string_lossy(),
            repo.vcs,
            DiffScope::PullRequest,
            Some("feat/pr".into()),
        );
        state.pr_scope = Some(pr_scope.clone());
        // Mark both alpha and beta reviewed in round 1; only alpha should invalidate in round 2!
        state.mark_reviewed(
            review_key("src/lib.rs", Some(&alpha_sym.id)),
            alpha_sym.span_hash.clone(),
        );
        state.mark_reviewed(
            review_key("src/lib.rs", Some(&beta_sym.id)),
            beta_sym.span_hash.clone(),
        );

        let mk_thread = |idx: u32,
                         file: &str,
                         sym: Option<&str>,
                         line: u32,
                         status: ThreadStatus,
                         body: &str,
                         replies: Vec<ThreadReply>| ReviewThread {
            review_note: None,
            id: ThreadId::from_index(idx),
            anchor: ThreadAnchor {
                kind: AnchorKind::Lines,
                file: file.into(),
                symbol_path: sym.map(ToOwned::to_owned),
                start_line: line,
                end_line: line,
                hunk_hash: String::new(),
                snippet: String::new(),
                file_sha: None,
                context_before: Vec::new(),
                context_after: Vec::new(),
            },
            intent: ThreadIntent::Fix,
            status,
            visibility: crate::model::ThreadVisibility::Private,
            host_ref: None,
            body: body.into(),
            suggestion: None,
            drift: None,
            auto_submit: false,
            round: 1,
            created_at: 1,
            replies,
        };

        state.threads = vec![
            // 1. Resolved
            mk_thread(1, "src/lib.rs", Some(&beta_sym.id), 6, ThreadStatus::Resolved, "Already done", vec![]),
            // 2. CodeChangedCheckIt (alpha line 2 changed from 11 -> 111)
            mk_thread(2, "src/lib.rs", Some(&alpha_sym.id), 2, ThreadStatus::Sent, "Check alpha value", vec![]),
            // 3. NotFoundCheckIt (src/deleted.rs deleted)
            mk_thread(3, "src/deleted.rs", None, 1, ThreadStatus::Sent, "Check deleted file", vec![]),
            // 4. RepliedCodeUnchanged (beta unchanged, has reply)
            mk_thread(
                4,
                "src/lib.rs",
                Some(&beta_sym.id),
                6,
                ThreadStatus::Explained,
                "Why 22?",
                vec![ThreadReply {
                    author: ReplyAuthor::Agent,
                    body: "Intentional constant".into(),
                    round: 1,
                    created_at: 2,
                    file_sha: None,
                }],
            ),
            // 5. NoAnswer (gamma unchanged, no reply)
            mk_thread(5, "src/lib.rs", None, 10, ThreadStatus::Sent, "Any reason for 33?", vec![]),
        ];

        // Also include an inline PR comment to verify PR comment merging.
        let pr_comments = vec![Comment {
            comment_id: None,
            thread_node_id: None,
            resolved: None,
            author: "reviewer".into(),
            body: "Check line 2".into(),
            review_state: None,
            location: Some(Location {
                path: "src/lib.rs".into(),
                line: Some(2),
                old_side: false,
                outdated: false,
            }),
        }];

        let report = compute_pr_delta_report(&repo, &state, &pr_scope, &pr_comments).unwrap();
        assert_eq!(report.pr_number, 42);
        assert!(matches!(report.history, HistoryChange::FastForward { .. }));
        assert_eq!(report.excluded_muted_files, 1);
        assert_eq!(report.formatting_only_files, 1);
        // Total includes src/lib.rs (2), src/fmt.rs (2), Cargo.lock (4), src/deleted.rs (1) = 9
        assert!(report.total_changed_lines > report.substantive_lines);
        // Substantive excludes Cargo.lock (muted) and src/fmt.rs (whitespace-only): src/lib.rs (2) + src/deleted.rs (1) = 3
        assert_eq!(report.substantive_lines, 3);

        // Only alpha was invalidated; beta stayed valid.
        assert_eq!(
            report.invalidated_reviewed,
            vec![("src/lib.rs".to_string(), Some(alpha_sym.id.clone()))]
        );

        // Verify all 5 dispositions and open-comment trend (6 total -> 5 still open).
        assert_eq!(report.open_before, 6);
        assert_eq!(report.open_after, 5);
        assert_eq!(report.comments[0].disposition, PrCommentDisposition::Resolved);
        assert_eq!(report.comments[0].disposition.label(), "resolved");
        assert_eq!(
            report.comments[1].disposition,
            PrCommentDisposition::CodeChangedCheckIt
        );
        assert_eq!(
            report.comments[1].disposition.label(),
            "code changed, check it"
        );
        assert_eq!(
            report.comments[2].disposition,
            PrCommentDisposition::NotFoundCheckIt
        );
        assert_eq!(
            report.comments[2].disposition.label(),
            "not found, check it"
        );
        assert_eq!(
            report.comments[3].disposition,
            PrCommentDisposition::RepliedCodeUnchanged
        );
        assert_eq!(
            report.comments[3].disposition.label(),
            "replied, code unchanged"
        );
        assert_eq!(report.comments[4].disposition, PrCommentDisposition::NoAnswer);
        assert_eq!(report.comments[4].disposition.label(), "no answer");
        assert_eq!(
            report.comments[5].disposition,
            PrCommentDisposition::CodeChangedCheckIt
        );
    }
}
