mod source;
pub(crate) use source::ReviewFiles;

use crate::languages::supports_symbols;
use crate::model::{
    DiffHunk, DiffLine, DiffLineKind, DiffScope, FileDiff, FileImportance, FileStatus, ReviewState,
    VcsKind, review_key,
};
use crate::symbols::{classify_file, extract_symbols};
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
const MAX_REPO_FILES: usize = 20_000;

/// Lists repository files (tracked + untracked non-ignored), deduplicated, sorted, and capped.
pub fn list_repo_files(repo: &RepoContext) -> Result<Vec<String>> {
    let mut files = list_worktree_files(repo)?;
    files.truncate(MAX_REPO_FILES);
    Ok(files)
}

pub fn read_review_file_bytes(repo: &RepoContext, state: &ReviewState, path: &str) -> Result<Vec<u8>> {
    ReviewFiles::for_state(repo, state).bytes(path)
}

pub(crate) fn list_worktree_files(repo: &RepoContext) -> Result<Vec<String>> {
    let mut files: Vec<String> = match repo.vcs {
        VcsKind::Git => {
            let raw = run_cmd_raw(
                "git",
                &["ls-files", "--cached", "--others", "--exclude-standard", "-z"],
                &repo.root,
            )?;
            raw.split(|b| *b == 0)
                .filter(|entry| !entry.is_empty())
                .map(|entry| String::from_utf8_lossy(entry).into_owned())
                .collect()
        }
        VcsKind::Jj => {
            let raw = run_cmd_capture("jj", &["file", "list"], &repo.root, &[])?;
            raw.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        }
    };
    files.sort();
    files.dedup();
    Ok(files)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoContext {
    pub root: PathBuf,
    pub vcs: VcsKind,
    pub default_branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DiscoveredRepo {
    pub path: String,
    pub name: String,
    pub rel_path: String,
    pub vcs: VcsKind,
    pub dirty_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct BranchInfo {
    pub name: String,
    pub is_current: bool,
    pub is_remote: bool,
    pub subject: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CommitInfo {
    pub sha: String,
    pub short_sha: String,
    pub subject: String,
    pub author: String,
    pub relative_time: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedPrRefs {
    pub local_base_ref: String,
    pub local_head_ref: String,
    pub base_sha: String,
    pub head_sha: String,
}

fn validate_git_ref_name(label: &str, value: &str) -> Result<()> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed != value
        || value.starts_with('-')
        || value.contains("..")
        || value.contains("@{")
        || value.bytes().any(|b| {
            b == 0
                || b < 0x20
                || b == 0x7f
                || b.is_ascii_whitespace()
                || matches!(b, b'~' | b'^' | b':' | b'?' | b'*' | b'[' | b'\\')
        })
    {
        bail!("invalid {label}: {value:?}");
    }
    Ok(())
}

pub fn default_git_remote(repo: &RepoContext) -> String {
    if let Ok(raw) = run_cmd_capture("git", &["remote"], &repo.root, &[]) {
        let remotes: Vec<&str> = raw.lines().map(str::trim).filter(|s| !s.is_empty()).collect();
        if remotes.contains(&"origin") {
            return "origin".to_string();
        }
        if let Some(first) = remotes.first() {
            return (*first).to_string();
        }
    }
    "origin".to_string()
}

fn pr_local_refs(pr_number: u64) -> (String, String) {
    (
        format!("refs/rex-scope/pull/{pr_number}/base"),
        format!("refs/rex-scope/pull/{pr_number}/head"),
    )
}

fn resolve_git_commit_ref(root: &Path, reference: &str) -> Result<String> {
    let rev = format!("{reference}^{{commit}}");
    let raw = run_cmd_capture(
        "git",
        &["rev-parse", "--verify", "--end-of-options", &rev],
        root,
        &[],
    )?;
    let sha = raw.trim().to_string();
    if sha.is_empty() {
        bail!("failed to resolve commit for {reference:?}");
    }
    Ok(sha)
}

fn resolve_pr_shas(root: &Path, local_base_ref: &str, local_head_ref: &str) -> Result<(String, String)> {
    let head_sha = resolve_git_commit_ref(root, local_head_ref)?;
    let base_sha = run_cmd_capture(
        "git",
        &["merge-base", local_base_ref, local_head_ref],
        root,
        &[],
    )
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty())
    .map(Ok)
    .unwrap_or_else(|| resolve_git_commit_ref(root, local_base_ref))?;
    Ok((base_sha, head_sha))
}

/// Returns cached PR refs under `refs/rex-scope/pull/<n>/{base,head}` without hitting the network.
pub fn cached_pr_refs(repo: &RepoContext, pr_number: u64) -> Option<FetchedPrRefs> {
    if pr_number == 0 {
        return None;
    }
    if repo.vcs != VcsKind::Git && !repo.root.join(".git").exists() {
        return None;
    }
    let (local_base_ref, local_head_ref) = pr_local_refs(pr_number);
    let (base_sha, head_sha) = resolve_pr_shas(&repo.root, &local_base_ref, &local_head_ref).ok()?;
    Some(FetchedPrRefs {
        local_base_ref,
        local_head_ref,
        base_sha,
        head_sha,
    })
}

/// Fetches a GitHub pull request into `refs/rex-scope/pull/<n>/{head,base}` without touching
/// `HEAD`, the Git index, or the working tree.
pub fn fetch_pr_refs(
    repo: &RepoContext,
    pr_number: u64,
    base_branch: &str,
    remote: &str,
) -> Result<FetchedPrRefs> {
    if pr_number == 0 {
        bail!("pull request number must be positive");
    }
    if repo.vcs != VcsKind::Git && !repo.root.join(".git").exists() {
        bail!("fetching pull request refs requires a Git repository");
    }
    validate_git_ref_name("remote", remote)?;
    validate_git_ref_name("base branch", base_branch)?;

    let (local_base_ref, local_head_ref) = pr_local_refs(pr_number);
    let head_spec = format!("+refs/pull/{pr_number}/head:{local_head_ref}");
    let base_spec = format!("+refs/heads/{base_branch}:{local_base_ref}");

    if run_cmd_capture(
        "git",
        &["fetch", "--no-tags", remote, &head_spec, &base_spec],
        &repo.root,
        &[],
    )
    .is_err()
    {
        run_cmd_capture("git", &["fetch", "--no-tags", remote, &head_spec], &repo.root, &[])?;
        let base_candidates = [
            format!("refs/remotes/{remote}/{base_branch}"),
            format!("refs/heads/{base_branch}"),
            base_branch.to_string(),
        ];
        let base_commit = base_candidates
            .iter()
            .find_map(|cand| resolve_git_commit_ref(&repo.root, cand).ok())
            .with_context(|| {
                format!(
                    "fetched PR #{pr_number} head, but could not resolve base branch `{base_branch}`"
                )
            })?;
        run_cmd_capture(
            "git",
            &["update-ref", &local_base_ref, &base_commit],
            &repo.root,
            &[],
        )?;
    }

    let (base_sha, head_sha) = resolve_pr_shas(&repo.root, &local_base_ref, &local_head_ref)?;
    Ok(FetchedPrRefs {
        local_base_ref,
        local_head_ref,
        base_sha,
        head_sha,
    })
}

/// Identify the checkout even for detached Git heads and unbookmarked jj changes.
pub fn checkout_branch(repo: &RepoContext) -> Result<String> {
    let raw = match repo.vcs {
        VcsKind::Git => run_cmd_capture(
            "git",
            &["symbolic-ref", "--quiet", "--short", "HEAD"],
            &repo.root,
            &[],
        )
        .or_else(|_| resolve_commit(repo, "HEAD").map(|id| format!("HEAD@{id}")))?,
        VcsKind::Jj => run_cmd_capture(
            "jj",
            &[
                "log",
                "--no-graph",
                "-r",
                "@",
                "-T",
                "if(local_bookmarks, local_bookmarks, change_id)",
            ],
            &repo.root,
            &[],
        )?,
    };
    Ok(raw.trim().to_owned())
}

/// Pin both trees of a Git comparison, preserving the caller's direction.
pub fn resolve_review_commit(repo: &RepoContext, reference: &str) -> Result<String> {
    if repo.vcs == VcsKind::Git && let Some((base, head)) = reference.split_once("..") {
        if base.is_empty() || head.is_empty() || head.starts_with('.') || head.contains("..") {
            bail!("expected two Git revisions separated by '..'");
        }
        let base = resolve_commit(repo, base)?;
        let head = resolve_commit(repo, head)?;
        return Ok(format!("{base}..{head}"));
    }
    resolve_commit(repo, reference)
}

pub fn resolve_commit(repo: &RepoContext, reference: &str) -> Result<String> {
    if reference.trim().is_empty() || reference.starts_with('-') {
        bail!("invalid revision: {reference:?}");
    }
    let raw = match repo.vcs {
        VcsKind::Git => run_cmd_capture(
            "git",
            &[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{reference}^{{commit}}"),
            ],
            &repo.root,
            &[],
        )?,
        VcsKind::Jj => run_cmd_capture(
            "jj",
            &[
                "log",
                "--no-graph",
                "-r",
                reference,
                "-T",
                r#"commit_id ++ "\n""#,
            ],
            &repo.root,
            &[],
        )?,
    };
    if raw.trim().lines().count() != 1 {
        bail!("expected exactly one commit for {reference:?}");
    }
    Ok(raw.trim().to_owned())
}

/// Lists local and remote branches (or Jujutsu bookmarks) for the repository.
pub fn list_branches(repo: &RepoContext) -> Result<Vec<BranchInfo>> {
    match repo.vcs {
        VcsKind::Git => {
            let raw = run_cmd_capture(
                "git",
                &[
                    "for-each-ref",
                    "--sort=-committerdate",
                    "--format=%(HEAD)\t%(refname:short)\t%(refname)\t%(contents:subject)",
                    "refs/heads",
                    "refs/remotes",
                ],
                &repo.root,
                &[],
            )
            .unwrap_or_default();
            let mut branches = Vec::new();
            let mut seen = HashSet::new();
            for line in raw.lines() {
                let mut parts = line.splitn(4, '\t');
                let head = parts.next().unwrap_or("").trim();
                let short = parts.next().unwrap_or("").trim();
                let full = parts.next().unwrap_or("").trim();
                let subject = parts.next().unwrap_or("").trim();
                if short.is_empty() || short.ends_with("/HEAD") || !seen.insert(short.to_string()) {
                    continue;
                }
                branches.push(BranchInfo {
                    name: short.to_string(),
                    is_current: head == "*",
                    is_remote: full.starts_with("refs/remotes/"),
                    subject: subject.to_string(),
                });
            }
            Ok(branches)
        }
        VcsKind::Jj => {
            let raw = run_cmd_capture(
                "jj",
                &[
                    "bookmark",
                    "list",
                    "-T",
                    "name ++ \"\t\" ++ if(present, \"local\", \"remote\") ++ \"\n\"",
                ],
                &repo.root,
                &[],
            )
            .unwrap_or_default();
            let mut branches = Vec::new();
            for line in raw.lines() {
                let mut parts = line.splitn(2, '\t');
                let name = parts.next().unwrap_or("").trim();
                if name.is_empty() {
                    continue;
                }
                let kind = parts.next().unwrap_or("").trim();
                branches.push(BranchInfo {
                    name: name.to_string(),
                    is_current: false,
                    is_remote: kind == "remote",
                    subject: String::new(),
                });
            }
            Ok(branches)
        }
    }
}

/// Lists up to `limit` recent commits (or Jujutsu revisions) newest-first.
pub fn list_recent_commits(repo: &RepoContext, limit: usize) -> Result<Vec<CommitInfo>> {
    let n_arg = limit.max(1).to_string();
    match repo.vcs {
        VcsKind::Git => {
            if !git_has_head(&repo.root) {
                return Ok(Vec::new());
            }
            let raw = run_cmd_capture(
                "git",
                &[
                    "log",
                    "--topo-order",
                    "-n",
                    &n_arg,
                    "--format=%H\t%h\t%s\t%an\t%cr",
                ],
                &repo.root,
                &[],
            )
            .unwrap_or_default();
            let mut out = Vec::new();
            for line in raw.lines() {
                let mut parts = line.splitn(5, '\t');
                let sha = parts.next().unwrap_or("").trim();
                if sha.is_empty() {
                    continue;
                }
                let short_sha = parts.next().unwrap_or("").trim();
                let subject = parts.next().unwrap_or("").trim();
                let author = parts.next().unwrap_or("").trim();
                let relative_time = parts.next().unwrap_or("").trim();
                out.push(CommitInfo {
                    sha: sha.to_string(),
                    short_sha: short_sha.to_string(),
                    subject: subject.to_string(),
                    author: author.to_string(),
                    relative_time: relative_time.to_string(),
                });
            }
            Ok(out)
        }
        VcsKind::Jj => {
            let raw = run_cmd_capture(
                "jj",
                &[
                    "log",
                    "--no-graph",
                    "-n",
                    &n_arg,
                    "-T",
                    "commit_id ++ \"\t\" ++ change_id.short(8) ++ \"\t\" ++ description.first_line() ++ \"\t\" ++ author.name() ++ \"\n\"",
                ],
                &repo.root,
                &[],
            )
            .unwrap_or_default();
            let mut out = Vec::new();
            for line in raw.lines() {
                let mut parts = line.splitn(4, '\t');
                let sha = parts.next().unwrap_or("").trim();
                if sha.is_empty() {
                    continue;
                }
                let short_sha = parts.next().unwrap_or("").trim();
                let subject = parts.next().unwrap_or("").trim();
                let author = parts.next().unwrap_or("").trim();
                out.push(CommitInfo {
                    sha: sha.to_string(),
                    short_sha: short_sha.to_string(),
                    subject: if subject.is_empty() {
                        "(no description)".to_string()
                    } else {
                        subject.to_string()
                    },
                    author: author.to_string(),
                    relative_time: String::new(),
                });
            }
            Ok(out)
        }
    }
}

fn should_skip_scan_dir(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "target" | "node_modules" | "dist" | "build" | "vendor" | "__pycache__" | "venv"
        )
}

fn collect_repo_candidates(
    base: &Path,
    dir: &Path,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<(PathBuf, String, VcsKind)>,
) {
    if depth > max_depth || out.len() >= 200 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if should_skip_scan_dir(&name) {
            continue;
        }
        if path.join(".jj").is_dir() {
            let rel = path
                .strip_prefix(base)
                .unwrap_or(&path)
                .to_string_lossy()
                .into_owned();
            out.push((path, rel, VcsKind::Jj));
            continue;
        }
        if path.join(".git").exists() {
            let rel = path
                .strip_prefix(base)
                .unwrap_or(&path)
                .to_string_lossy()
                .into_owned();
            out.push((path, rel, VcsKind::Git));
            continue;
        }
        if depth < max_depth {
            collect_repo_candidates(base, &path, depth + 1, max_depth, out);
        }
    }
}

fn count_repo_dirty_files(root: &Path, vcs: VcsKind) -> usize {
    match vcs {
        VcsKind::Git => run_cmd_capture("git", &["status", "--porcelain"], root, &[])
            .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
            .unwrap_or(0),
        VcsKind::Jj => run_cmd_capture("jj", &["diff", "--summary"], root, &[])
            .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
            .unwrap_or(0),
    }
}

/// Scans subdirectories of `start_dir` (up to `max_depth`) for Git or Jujutsu repositories,
/// checks dirty counts in parallel, and sorts dirty repositories first.
pub fn discover_repos(start_dir: &Path, max_depth: usize) -> Result<Vec<DiscoveredRepo>> {
    let base = fs::canonicalize(start_dir).unwrap_or_else(|_| start_dir.to_path_buf());
    let mut candidates = Vec::new();
    collect_repo_candidates(&base, &base, 1, max_depth, &mut candidates);

    let chunk_size = (candidates.len() / 8).max(1);
    let mut discovered: Vec<DiscoveredRepo> = std::thread::scope(|scope| {
        let handles: Vec<_> = candidates
            .chunks(chunk_size)
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|(path, rel, vcs)| {
                            let dirty_count = count_repo_dirty_files(path, *vcs);
                            let name = path
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or(rel.as_str())
                                .to_string();
                            DiscoveredRepo {
                                path: path.to_string_lossy().into_owned(),
                                name,
                                rel_path: rel.clone(),
                                vcs: *vcs,
                                dirty_count,
                            }
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut all = Vec::with_capacity(candidates.len());
        for handle in handles {
            if let Ok(mut part) = handle.join() {
                all.append(&mut part);
            }
        }
        all
    });

    discovered.sort_by(|a, b| {
        (a.dirty_count == 0)
            .cmp(&(b.dirty_count == 0))
            .then_with(|| b.dirty_count.cmp(&a.dirty_count))
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    Ok(discovered)
}

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn create(prefix: &str) -> Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("{prefix}-{pid}-{nanos}-{seq}"));
        fs::create_dir_all(&path)
            .with_context(|| format!("failed to create temp dir {}", path.display()))?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn compute_hunk_hash(header: &str, lines: &[DiffLine]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(header.as_bytes());
    hasher.update(b"\n");
    for line in lines {
        let prefix = match line.kind {
            DiffLineKind::Context => b" ",
            DiffLineKind::Add => b"+",
            DiffLineKind::Delete => b"-",
        };
        hasher.update(prefix);
        hasher.update(line.text.as_bytes());
        hasher.update(b"\n");
    }
    hex::encode(hasher.finalize())
}

fn run_cmd_capture(program: &str, args: &[&str], cwd: &Path, envs: &[(&str, &Path)]) -> Result<String> {
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(cwd);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let output = cmd
        .output()
        .with_context(|| format!("failed to execute `{program} {}`", args.join(" ")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "`{program} {}` exited with {}: {}",
            args.join(" "),
            output.status,
            stderr.trim()
        );
    }
    Ok(String::from_utf8(output.stdout)
        .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned()))
}

pub(crate) fn run_cmd_raw(program: &str, args: &[&str], cwd: &Path) -> Result<Vec<u8>> {
    let output = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .output()
        .with_context(|| format!("failed to execute `{program} {}`", args.join(" ")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "`{program} {}` exited with {}: {}",
            args.join(" "),
            output.status,
            stderr.trim()
        );
    }
    Ok(output.stdout)
}

fn git_has_head(root: &Path) -> bool {
    Command::new("git")
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .current_dir(root)
        .output()
        .is_ok_and(|o| o.status.success())
}

fn detect_git_default_branch(root: &Path) -> Option<String> {
    if let Ok(sym) = run_cmd_capture(
        "git",
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
        root,
        &[],
    ) {
        let trimmed = sym.trim();
        let branch = trimmed.strip_prefix("origin/").unwrap_or(trimmed);
        if !branch.is_empty() {
            return Some(branch.to_string());
        }
    }

    for candidate in ["main", "master"] {
        let ref_name = format!("refs/heads/{candidate}");
        if Command::new("git")
            .args(["show-ref", "--verify", "--quiet", &ref_name])
            .current_dir(root)
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return Some(candidate.to_string());
        }
    }

    None
}

/// Detects the repository root, VCS kind (`jj` preferred over `git`), and default branch.
pub fn detect_repo(start_dir: &Path) -> Result<RepoContext> {
    let start = if start_dir.is_file() {
        start_dir.parent().unwrap_or(start_dir)
    } else {
        start_dir
    };
    let canonical_start = fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());

    // 1. Check for Jujutsu (`.jj` in ancestors or `jj root`)
    for ancestor in canonical_start.ancestors() {
        if ancestor.join(".jj").is_dir() {
            let root = run_cmd_capture("jj", &["root"], &canonical_start, &[])
                .ok()
                .map(|s| PathBuf::from(s.trim()))
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| ancestor.to_path_buf());
            let default_branch = if root.join(".git").exists() {
                detect_git_default_branch(&root)
            } else {
                None
            };
            return Ok(RepoContext {
                root,
                vcs: VcsKind::Jj,
                default_branch,
            });
        }
    }

    if let Ok(jj_root) = run_cmd_capture("jj", &["root"], &canonical_start, &[]) {
        let trimmed = jj_root.trim();
        if !trimmed.is_empty() {
            let root = PathBuf::from(trimmed);
            let default_branch = if root.join(".git").exists() {
                detect_git_default_branch(&root)
            } else {
                None
            };
            return Ok(RepoContext {
                root,
                vcs: VcsKind::Jj,
                default_branch,
            });
        }
    }

    // 2. Fallback to Git
    let git_root = run_cmd_capture("git", &["rev-parse", "--show-toplevel"], &canonical_start, &[])
        .with_context(|| {
            format!(
                "no jj or git repository found at {}",
                canonical_start.display()
            )
        })?;
    let root = PathBuf::from(git_root.trim());
    let root = fs::canonicalize(&root).unwrap_or(root);
    let default_branch = detect_git_default_branch(&root);

    Ok(RepoContext {
        root,
        vcs: VcsKind::Git,
        default_branch,
    })
}

// Seed only the disposable index. A one-tree merge against HEAD discards
// staged changes while retaining stat data for unchanged files. Preserve the
// index timestamp so Git still detects same-tick writes (racy Git).
fn seed_snapshot_index(root: &Path, temp: &Path) -> Result<()> {
    let index = run_cmd_capture("git", &["rev-parse", "--git-path", "index"], root, &[])?;
    let mut source = fs::File::open(root.join(index.trim_end()))?;
    let modified = source.metadata()?.modified()?;
    let mut copy = fs::File::create_new(temp)?;
    io::copy(&mut source, &mut copy)?;
    copy.set_modified(modified)?;
    drop(copy);
    run_cmd_capture("git", &["read-tree", "-i", "-m", "HEAD"], root, &[("GIT_INDEX_FILE", temp)])?;
    Ok(())
}

/// Captures an immutable snapshot of the current workspace state without modifying the
/// real `.git/index` or working tree.
///
/// - Git: uses a private temporary `GIT_INDEX_FILE` (`read-tree HEAD` if HEAD exists,
///   `add -A`, `write-tree`) and returns the resulting tree SHA.
/// - Jujutsu: returns the current operation ID via `jj op log --no-graph -n 1 -T 'id'`.
pub fn capture_snapshot(repo: &RepoContext) -> Result<String> {
    match repo.vcs {
        VcsKind::Git => {
            let tmp_dir = TempDirGuard::create("rex-scope-index")?;
            let tmp_index = tmp_dir.path().join("index");
            let envs = [("GIT_INDEX_FILE", tmp_index.as_path())];

            if git_has_head(&repo.root) && seed_snapshot_index(&repo.root, &tmp_index).is_err() {
                let _ = fs::remove_file(&tmp_index);
                run_cmd_capture("git", &["read-tree", "HEAD"], &repo.root, &envs)?;
            }
            run_cmd_capture("git", &["add", "-A"], &repo.root, &envs)?;
            let tree_sha = run_cmd_capture("git", &["write-tree"], &repo.root, &envs)?;
            Ok(tree_sha.trim().to_string())
        }
        VcsKind::Jj => {
            let op_id = run_cmd_capture(
                "jj",
                &["op", "log", "--no-graph", "-n", "1", "-T", "id"],
                &repo.root,
                &[],
            )?;
            let trimmed = op_id.trim().to_string();
            if trimmed.is_empty() {
                bail!("jj op log returned an empty operation id");
            }
            Ok(trimmed)
        }
    }
}

/// Reads a repository-relative file from the working tree as UTF-8 text.
pub fn read_working_file(repo: &RepoContext, rel_path: &str) -> Result<String> {
    let full = repo.root.join(rel_path);
    fs::read_to_string(&full)
        .with_context(|| format!("failed to read working file {}", full.display()))
}

/// Reads raw bytes of a repository-relative file from the working tree.
pub fn read_working_file_bytes(repo: &RepoContext, rel_path: &str) -> Result<Vec<u8>> {
    let full = repo.root.join(rel_path);
    fs::read(&full)
        .with_context(|| format!("failed to read working file {}", full.display()))
}

/// Loads unified diffs for `scope`, enriches them with SHA-256 hashes, file importance,
/// and Tree-sitter symbol trees, and sorts them by `(importance, muted, path)`.
pub fn load_diffs(
    repo: &RepoContext,
    scope: DiffScope,
    base_ref: Option<&str>,
    snapshot_ref: Option<&str>,
) -> Result<Vec<FileDiff>> {
    reload_diffs(repo, scope, base_ref, snapshot_ref, &mut [])
}

/// On success, move reusable symbol trees out of the previous review.
pub(crate) fn reload_diffs(
    repo: &RepoContext,
    scope: DiffScope,
    base_ref: Option<&str>,
    snapshot_ref: Option<&str>,
    previous: &mut [FileDiff],
) -> Result<Vec<FileDiff>> {
    Ok(load_for_review(repo, scope, base_ref, snapshot_ref, previous, None)?.files)
}

#[derive(Default)]
pub(crate) struct ViewDiffs {
    pub files: Vec<FileDiff>,
    pub pending_hashes: HashSet<String>,
}

pub(crate) fn load_view_diffs(
    repo: &RepoContext,
    state: &ReviewState,
    scope: DiffScope,
    previous: &mut [FileDiff],
) -> Result<ViewDiffs> {
    let active_ref = state.active_ref();
    load_for_review(
        repo,
        scope,
        active_ref.as_deref(),
        state.snapshot_ref(scope),
        previous,
        Some(state),
    )
}

fn load_for_review(
    repo: &RepoContext,
    scope: DiffScope,
    base_ref: Option<&str>,
    snapshot_ref: Option<&str>,
    previous: &mut [FileDiff],
    view: Option<&ReviewState>,
) -> Result<ViewDiffs> {
    let mut diffs = match repo.vcs {
        VcsKind::Git => load_git_diffs(repo, scope, base_ref, snapshot_ref)?,
        VcsKind::Jj => load_jj_diffs(repo, scope, base_ref, snapshot_ref)?,
    };

    // Unopened files without symbols count as one item. Until a mark or
    // thread needs the working hash, retain the patch digest as a fallback.
    let mut pending_hashes = HashSet::new();
    if let Some(state) = view {
        let anchored: HashSet<_> = state
            .threads
            .iter()
            .map(|t| t.anchor.file.as_str())
            .chain(state.agent_notes.iter().map(|n| n.anchor.file.as_str()))
            .collect();
        for file in &diffs {
            if !matches!(file.status, FileStatus::Deleted | FileStatus::Untracked)
                && (file.binary || !supports_symbols(&file.path))
                && !anchored.contains(file.path.as_str())
                && !file
                    .old_path
                    .as_deref()
                    .is_some_and(|p| anchored.contains(p))
                && (state.reviewed_hashes.is_empty()
                    || !state
                        .reviewed_hashes
                        .contains_key(&review_key(&file.path, None)))
            {
                pending_hashes.insert(file.path.clone());
            }
        }
    }
    let source = ReviewFiles::new(repo, scope, base_ref);
    let enrich = |file: &mut FileDiff, prior: Option<&mut FileDiff>| {
        if !pending_hashes.contains(&file.path) {
            enrich_diff(repo, &source, file, prior);
        }
    };
    let mut by_path: HashMap<_, _> = previous
        .iter_mut()
        .map(|file| (file.path.clone(), file))
        .collect();
    // Bound simultaneous parse trees and keep small reviews on the caller thread.
    let workers = (diffs.len() / 4)
        .min(8)
        .min(std::thread::available_parallelism().map_or(1, usize::from));
    if workers <= 1 {
        for diff in &mut diffs {
            enrich(diff, by_path.remove(&diff.path));
        }
    } else {
        let chunk_size = diffs.len().div_ceil(workers);
        std::thread::scope(|scope| {
            for chunk in diffs.chunks_mut(chunk_size) {
                let prior: Vec<_> = chunk.iter().map(|d| by_path.remove(&d.path)).collect();
                // Recursive syntax walks need the same stack as the main thread on macOS.
                std::thread::Builder::new()
                    .stack_size(8 * 1024 * 1024)
                    .spawn_scoped(scope, move || {
                        for (diff, old) in chunk.iter_mut().zip(prior) {
                            enrich(diff, old);
                        }
                    })
                    .expect("failed to spawn symbol extraction worker");
            }
        });
    }

    // An untracked path can disappear between ls-files and the worker opening it.
    diffs.retain(|d| d.status != FileStatus::Untracked || !d.file_sha.is_empty());
    diffs.sort_by(|a, b| {
        a.importance
            .cmp(&b.importance)
            .then_with(|| a.muted.cmp(&b.muted))
            .then_with(|| a.path.cmp(&b.path))
    });

    Ok(ViewDiffs { files: diffs, pending_hashes })
}

fn enrich_diff(
    repo: &RepoContext,
    source: &ReviewFiles<'_>,
    diff: &mut FileDiff,
    previous: Option<&mut FileDiff>,
) {
    let parse = !diff.binary && supports_symbols(&diff.path);
    let path = repo.root.join(&diff.path);
    let text = if diff.status == FileStatus::Deleted {
        if diff.binary {
            return;
        }
        let lines = diff
            .hunks
            .iter()
            .flat_map(|h| &h.lines)
            .filter(|l| matches!(l.kind, DiffLineKind::Delete | DiffLineKind::Context))
            .map(|l| l.text.as_str());
        if !parse {
            let mut hash = Sha256::new();
            for (i, line) in lines.enumerate() {
                if i > 0 {
                    hash.update(b"\n");
                }
                hash.update(line);
            }
            diff.file_sha = hex::encode(hash.finalize());
            return;
        }
        let text = lines.collect::<Vec<_>>().join("\n");
        diff.file_sha = sha256_bytes(text.as_bytes());
        text
    } else if diff.status == FileStatus::Untracked {
        let Ok(Some(text)) = read_untracked(&path, diff) else {
            return;
        };
        if !parse {
            return;
        }
        text
    } else if !parse {
        source.resolve_hash(diff);
        return;
    } else {
        let Ok((sha, maybe_bytes)) =
            source.hash_and_read_if_small(&diff.path, crate::highlight::MAX_HIGHLIGHT_FILE_BYTES)
        else {
            return;
        };
        diff.file_sha = sha;
        let Some(bytes) = maybe_bytes else {
            return;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            return;
        };
        text
    };
    // A new base can change symbol review ranges without changing file contents.
    if let Some(old) = previous
        && old.status == diff.status
        && old.binary == diff.binary
        && old.file_sha == diff.file_sha
        && old.hunks == diff.hunks
    {
        diff.symbols = std::mem::take(&mut old.symbols);
    } else {
        diff.symbols = extract_symbols(&diff.path, &text, &diff.hunks);
    }
}

fn hash_file(mut file: impl Read) -> io::Result<String> {
    let mut hash = Sha256::new();
    let mut buf = [0; 64 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hash.update(&buf[..n]),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(hex::encode(hash.finalize()))
}

fn git_branch_base(repo: &RepoContext, base_ref: Option<&str>) -> String {
    let target = base_ref
        .or(repo.default_branch.as_deref())
        .unwrap_or("HEAD");
    if git_has_head(&repo.root) {
        run_cmd_capture("git", &["merge-base", target, "HEAD"], &repo.root, &[])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| target.to_string())
    } else {
        target.to_string()
    }
}

fn jj_snapshot_rev(repo: &RepoContext, snap: &str) -> String {
    // Resolve `@`'s commit ID at the captured operation ID when `snap` is an op ID.
    run_cmd_capture(
        "jj",
        &[
            "--at-op",
            snap,
            "log",
            "--no-graph",
            "-r",
            "@",
            "-T",
            "commit_id",
        ],
        &repo.root,
        &[],
    )
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty())
    .unwrap_or_else(|| snap.to_string())
}

pub(crate) fn snapshot_revision(repo: &RepoContext, snap: &str) -> String {
    match repo.vcs {
        VcsKind::Git => snap.to_owned(),
        VcsKind::Jj => jj_snapshot_rev(repo, snap),
    }
}

pub(crate) fn read_revision(repo: &RepoContext, rev: &str, path: &str) -> Result<Vec<u8>> {
    match repo.vcs {
        VcsKind::Git => run_cmd_raw("git", &["cat-file", "blob", &format!("{rev}:{path}")], &repo.root),
        VcsKind::Jj => run_cmd_raw(
            "jj",
            &["--ignore-working-copy", "file", "show", "-r", rev, "--", path],
            &repo.root,
        ),
    }
}

/// Resolves the `(before, after)` revisions for a review scope.
/// A `None` right side means the live working tree.
pub(crate) fn review_revisions(repo: &RepoContext, state: &ReviewState) -> (String, Option<String>) {
    let active_ref = state.active_ref();
    let target = match state.scope {
        DiffScope::Commit | DiffScope::Branch | DiffScope::PullRequest => active_ref.as_deref(),
        _ => None,
    };
    let snapshot = state.snapshot_ref(state.scope);
    match (repo.vcs, state.scope) {
        (VcsKind::Git, DiffScope::Commit | DiffScope::LastCommit | DiffScope::PullRequest) => {
            let rev = target.unwrap_or("HEAD");
            match rev.split_once("..") {
                Some((a, b)) => (a.to_owned(), Some(b.to_owned())),
                None => (format!("{rev}^"), Some(rev.to_owned())),
            }
        }
        (VcsKind::Git, DiffScope::Branch) => (git_branch_base(repo, target), None),
        (VcsKind::Git, DiffScope::LastTurn | DiffScope::Interdiff) => {
            (snapshot.unwrap_or("HEAD").to_owned(), None)
        }
        (VcsKind::Git, DiffScope::Uncommitted) => ("HEAD".into(), None),
        (VcsKind::Jj, DiffScope::Commit | DiffScope::LastCommit) => {
            let rev = target.unwrap_or(if state.scope == DiffScope::Commit { "@" } else { "@-" });
            (format!("({rev})-"), Some(rev.to_owned()))
        }
        (VcsKind::Jj, DiffScope::PullRequest) => {
            let rev = target.unwrap_or("@");
            match rev.split_once("..") {
                Some((a, b)) => (a.to_owned(), Some(b.to_owned())),
                None => (format!("({rev})-"), Some(rev.to_owned())),
            }
        }
        (VcsKind::Jj, DiffScope::Branch) => (
            target.or(repo.default_branch.as_deref()).unwrap_or("@-").into(),
            None,
        ),
        (VcsKind::Jj, DiffScope::LastTurn | DiffScope::Interdiff) => (
            snapshot
                .map(|op| snapshot_revision(repo, op))
                .unwrap_or_else(|| "@-".into()),
            None,
        ),
        (VcsKind::Jj, DiffScope::Uncommitted) => ("@-".into(), None),
    }
}

/// A missing right snapshot means the editor should open the live working file.
pub(crate) fn diff_sources(
    repo: &RepoContext,
    state: &ReviewState,
    file: &FileDiff,
) -> Result<(Vec<u8>, Option<Vec<u8>>)> {
    let old_path = file.old_path.as_deref().unwrap_or(&file.path);
    let (before, after) = review_revisions(repo, state);
    let old = if matches!(file.status, FileStatus::Added | FileStatus::Untracked) {
        Vec::new()
    } else {
        read_revision(repo, &before, old_path)?
    };
    let new = if file.status == FileStatus::Deleted {
        Some(Vec::new())
    } else {
        after.map(|rev| read_revision(repo, &rev, &file.path)).transpose()?
    };
    Ok((old, new))
}

/// Runs a Git patch command with the output format the parser expects, whatever the user configured.
fn git_patch(root: &Path, command: &str, args: &[&str]) -> Result<String> {
    let mut full = vec![
        command,
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--submodule=short",
        "--find-renames",
        "-U3",
    ];
    full.extend_from_slice(args);
    run_cmd_capture("git", &full, root, &[])
}

fn load_git_diffs(
    repo: &RepoContext,
    scope: DiffScope,
    base_ref: Option<&str>,
    snapshot_ref: Option<&str>,
) -> Result<Vec<FileDiff>> {
    match scope {
        DiffScope::Uncommitted => {
            let target = if git_has_head(&repo.root) { "HEAD" } else { "--cached" };
            let raw = git_patch(&repo.root, "diff", &[target])?;
            let mut diffs = parse_unified_diff(&raw);
            append_git_untracked(repo, &mut diffs)?;
            Ok(diffs)
        }
        DiffScope::Branch => {
            let compare_ref = git_branch_base(repo, base_ref);
            let raw = git_patch(&repo.root, "diff", &[&compare_ref])?;
            let mut diffs = parse_unified_diff(&raw);
            append_git_untracked(repo, &mut diffs)?;
            Ok(diffs)
        }
        DiffScope::LastCommit => {
            if !git_has_head(&repo.root) {
                return Ok(Vec::new());
            }
            let raw = git_patch(&repo.root, "show", &["--format=", "HEAD"])?;
            Ok(parse_unified_diff(&raw))
        }
        DiffScope::Commit => {
            if !git_has_head(&repo.root) {
                return Ok(Vec::new());
            }
            let target = base_ref.unwrap_or("HEAD");
            let raw = if target.contains("..") {
                git_patch(&repo.root, "diff", &["--end-of-options", target, "--"])?
            } else {
                git_patch(&repo.root, "show", &["--format=", "--end-of-options", target, "--"])?
            };
            Ok(parse_unified_diff(&raw))
        }
        DiffScope::LastTurn | DiffScope::Interdiff => {
            let Some(snap) = snapshot_ref else {
                return if scope == DiffScope::Interdiff {
                    Ok(Vec::new())
                } else {
                    load_git_diffs(repo, DiffScope::Uncommitted, base_ref, None)
                };
            };
            let current_tree = capture_snapshot(repo)?;
            let raw = git_patch(&repo.root, "diff", &[snap, &current_tree])?;
            Ok(parse_unified_diff(&raw))
        }
        DiffScope::PullRequest => {
            let Some(range) = base_ref.filter(|r| r.contains("..")) else {
                return Ok(Vec::new());
            };
            let raw = git_patch(&repo.root, "diff", &["--end-of-options", range, "--"])?;
            Ok(parse_unified_diff(&raw))
        }
    }
}

fn append_git_untracked(repo: &RepoContext, diffs: &mut Vec<FileDiff>) -> Result<()> {
    let existing: HashSet<String> = diffs.iter().map(|d| d.path.clone()).collect();
    let raw = run_cmd_raw(
        "git",
        &["ls-files", "--others", "--exclude-standard", "-z"],
        &repo.root,
    )?;

    for entry in raw.split(|b| *b == 0) {
        if entry.is_empty() {
            continue;
        }
        let rel = String::from_utf8_lossy(entry).into_owned();
        if existing.contains(&rel) {
            continue;
        }
        let (importance, muted) = classify_file(&rel);
        diffs.push(FileDiff {
            path: rel,
            old_path: None,
            status: FileStatus::Untracked,
            importance,
            muted,
            binary: false,
            added: 0,
            deleted: 0,
            file_sha: String::new(),
            hunks: Vec::new(),
            symbols: Vec::new(),
        });
    }

    Ok(())
}

fn read_untracked(path: &Path, diff: &mut FileDiff) -> io::Result<Option<String>> {
    let mut file = fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.by_ref().take(8192).read_to_end(&mut bytes)?;
    if bytes.contains(&0) {
        diff.file_sha = hash_file(bytes.as_slice().chain(file))?;
        diff.binary = true;
        return Ok(None);
    }
    file.read_to_end(&mut bytes)?;
    diff.file_sha = sha256_bytes(&bytes);
    let Ok(text) = String::from_utf8(bytes) else {
        diff.binary = true;
        return Ok(None);
    };
    let lines: Vec<DiffLine> = text
        .lines()
        .enumerate()
        .map(|(i, line)| DiffLine {
            kind: DiffLineKind::Add,
            old_line: None,
            new_line: Some(i as u32 + 1),
            text: line.to_string(),
        })
        .collect();
    diff.added = lines.len();
    if !lines.is_empty() {
        let header = format!("@@ -0,0 +1,{} @@", lines.len());
        let hash = compute_hunk_hash(&header, &lines);
        diff.hunks.push(DiffHunk {
            header,
            old_start: 0,
            old_count: 0,
            new_start: 1,
            new_count: lines.len() as u32,
            hash,
            lines,
        });
    }
    Ok(Some(text))
}

fn load_jj_diffs(
    repo: &RepoContext,
    scope: DiffScope,
    base_ref: Option<&str>,
    snapshot_ref: Option<&str>,
) -> Result<Vec<FileDiff>> {
    let raw = match scope {
        DiffScope::Uncommitted => run_cmd_capture("jj", &["diff", "--git"], &repo.root, &[])?,
        DiffScope::Branch => {
            if let Some(target) = base_ref.or(repo.default_branch.as_deref()) {
                run_cmd_capture(
                    "jj",
                    &["diff", "--git", "--from", target, "--to", "@"],
                    &repo.root,
                    &[],
                )?
            } else {
                run_cmd_capture("jj", &["diff", "--git"], &repo.root, &[])?
            }
        }
        DiffScope::LastCommit => {
            run_cmd_capture("jj", &["diff", "--git", "-r", "@-"], &repo.root, &[])?
        }
        DiffScope::Commit => {
            let rev = base_ref.unwrap_or("@");
            run_cmd_capture("jj", &["diff", "--git", "-r", rev], &repo.root, &[])?
        }
        DiffScope::LastTurn | DiffScope::Interdiff => {
            let Some(snap) = snapshot_ref else {
                return if scope == DiffScope::Interdiff {
                    Ok(Vec::new())
                } else {
                    load_jj_diffs(repo, DiffScope::Uncommitted, base_ref, None)
                };
            };
            let from_rev = jj_snapshot_rev(repo, snap);
            run_cmd_capture(
                "jj",
                &["diff", "--git", "--from", &from_rev, "--to", "@"],
                &repo.root,
                &[],
            )?
        }
        DiffScope::PullRequest => {
            let Some((base, head)) = base_ref.and_then(|r| r.split_once("..")) else {
                return Ok(Vec::new());
            };
            run_cmd_capture(
                "jj",
                &["diff", "--git", "--from", base, "--to", head],
                &repo.root,
                &[],
            )?
        }
    };

    Ok(parse_unified_diff(&raw))
}

fn parse_diff_git_header(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("diff --git ")?;
    // Git quotes each side on its own, so either one or both can be quoted.
    let quoted = if rest.starts_with('"') {
        unquote_git_path(rest).map(|(_, tail)| (&rest[..rest.len() - tail.len()], tail))
    } else {
        rest.find(" \"").map(|i| rest.split_at(i))
    };
    if let Some((old, new)) = quoted {
        return Some((strip_diff_path_prefix(old), strip_diff_path_prefix(new)));
    }

    if let Some((left, right)) = rest.split_once(" b/") {
        let old = left.strip_prefix("a/").unwrap_or(left).to_string();
        return Some((old, right.to_string()));
    }

    let mut split = rest.split_whitespace();
    let a = split.next()?;
    let b = split.next()?;
    let old = a.strip_prefix("a/").unwrap_or(a).to_string();
    let new = b.strip_prefix("b/").unwrap_or(b).to_string();
    Some((old, new))
}

fn parse_hunk_range(token: &str) -> Option<(u32, u32)> {
    let body = token.strip_prefix('-').or_else(|| token.strip_prefix('+'))?;
    if let Some((start, count)) = body.split_once(',') {
        Some((start.parse().ok()?, count.parse().ok()?))
    } else {
        Some((body.parse().ok()?, 1))
    }
}

fn parse_hunk_header(line: &str) -> Option<(u32, u32, u32, u32)> {
    let rest = line.strip_prefix("@@ ")?;
    let end = rest.find(" @@")?;
    let ranges = &rest[..end];
    let mut parts = ranges.split_whitespace();
    let old_tok = parts.next()?;
    let new_tok = parts.next()?;
    let (old_start, old_count) = parse_hunk_range(old_tok)?;
    let (new_start, new_count) = parse_hunk_range(new_tok)?;
    Some((old_start, old_count, new_start, new_count))
}

/// Decodes the C-style quoted path at the start of `raw`, returning it with the text after it.
fn unquote_git_path(raw: &str) -> Option<(String, &str)> {
    let body = raw.strip_prefix('"')?;
    let bytes = body.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    loop {
        let byte = *bytes.get(i)?;
        i += 1;
        match byte {
            b'"' => return Some((String::from_utf8_lossy(&out).into_owned(), &body[i..])),
            b'\\' => {
                let escape = *bytes.get(i)?;
                i += 1;
                out.push(match escape {
                    b'a' => 7,
                    b'b' => 8,
                    b't' => b'\t',
                    b'n' => b'\n',
                    b'v' => 11,
                    b'f' => 12,
                    b'r' => b'\r',
                    b'0'..=b'3' => {
                        let digits = body.get(i - 1..i + 2)?;
                        i += 2;
                        u8::from_str_radix(digits, 8).ok()?
                    }
                    other => other,
                });
            }
            other => out.push(other),
        }
    }
}

fn git_path(raw: &str) -> String {
    let trimmed = raw.trim();
    unquote_git_path(trimmed).map_or_else(|| trimmed.to_string(), |(path, _)| path)
}

fn strip_diff_path_prefix(raw: &str) -> String {
    let path = git_path(raw);
    match path.strip_prefix("a/").or_else(|| path.strip_prefix("b/")) {
        Some(stripped) => stripped.to_string(),
        None => path,
    }
}

struct PendingHunk {
    header: String,
    old_start: u32,
    old_count: u32,
    new_start: u32,
    new_count: u32,
    old_cur: u32,
    new_cur: u32,
    old_rem: u32,
    new_rem: u32,
    lines: Vec<DiffLine>,
}

impl PendingHunk {
    fn finish(self) -> DiffHunk {
        let hash = compute_hunk_hash(&self.header, &self.lines);
        DiffHunk {
            header: self.header,
            old_start: self.old_start,
            old_count: self.old_count,
            new_start: self.new_start,
            new_count: self.new_count,
            hash,
            lines: self.lines,
        }
    }
}

/// Pure unified diff parser supporting git / jj `--git` output.
pub fn parse_unified_diff(raw: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    let mut current: Option<FileDiff> = None;
    let mut current_hunk: Option<PendingHunk> = None;
    // Keep the normalized patch digest as a fallback for unavailable working files.
    let mut patch_hash = Sha256::new();

    let flush_hunk = |file: &mut Option<FileDiff>, hunk: &mut Option<PendingHunk>| {
        if let (Some(f), Some(h)) = (file.as_mut(), hunk.take()) {
            f.hunks.push(h.finish());
        }
    };

    let flush_file = |files: &mut Vec<FileDiff>,
                      file: &mut Option<FileDiff>,
                      hunk: &mut Option<PendingHunk>,
                      hash: &mut Sha256| {
        flush_hunk(file, hunk);
        if let Some(mut f) = file.take() {
            let (importance, muted) = classify_file(&f.path);
            f.importance = importance;
            f.muted = muted;
            f.file_sha = hex::encode(hash.finalize_reset());
            files.push(f);
        } else {
            hash.reset();
        }
    };

    for line in raw.lines() {
        if line.starts_with("diff --git ") {
            flush_file(&mut files, &mut current, &mut current_hunk, &mut patch_hash);
            if let Some((old_p, new_p)) = parse_diff_git_header(line) {
                let (importance, muted) = classify_file(&new_p);
                let old_path = if old_p != new_p { Some(old_p) } else { None };
                current = Some(FileDiff {
                    path: new_p,
                    old_path,
                    status: FileStatus::Modified,
                    importance,
                    muted,
                    binary: false,
                    added: 0,
                    deleted: 0,
                    file_sha: String::new(),
                    hunks: Vec::new(),
                    symbols: Vec::new(),
                });
            }
            patch_hash.update(line);
            patch_hash.update(b"\n");
            continue;
        }

        // Support headerless `---`/`+++` unified diffs without a `diff --git` prelude.
        if current.is_none() && line.starts_with("--- ") {
            let old_p = strip_diff_path_prefix(&line[4..]);
            let status = if old_p == "/dev/null" {
                FileStatus::Added
            } else {
                FileStatus::Modified
            };
            current = Some(FileDiff {
                path: old_p.clone(),
                old_path: if old_p == "/dev/null" { None } else { Some(old_p) },
                status,
                importance: FileImportance::Source,
                muted: false,
                binary: false,
                added: 0,
                deleted: 0,
                file_sha: String::new(),
                hunks: Vec::new(),
                symbols: Vec::new(),
            });
            patch_hash.update(line);
            patch_hash.update(b"\n");
            continue;
        }

        let Some(file) = current.as_mut() else {
            continue;
        };

        patch_hash.update(line);
        patch_hash.update(b"\n");

        if let Some(hunk) = current_hunk.as_mut() {
            if line.starts_with("@@ ") {
                flush_hunk(&mut current, &mut current_hunk);
                if let Some((os, oc, ns, nc)) = parse_hunk_header(line) {
                    current_hunk = Some(PendingHunk {
                        header: line.to_string(),
                        old_start: os,
                        old_count: oc,
                        new_start: ns,
                        new_count: nc,
                        old_cur: os,
                        new_cur: ns,
                        old_rem: oc,
                        new_rem: nc,
                        lines: Vec::new(),
                    });
                }
                continue;
            }
            if line.starts_with("\\ No newline at end of file") {
                continue;
            }
            if let Some(rest) = line.strip_prefix('+') {
                if hunk.new_rem > 0 {
                    hunk.lines.push(DiffLine {
                        kind: DiffLineKind::Add,
                        old_line: None,
                        new_line: Some(hunk.new_cur),
                        text: rest.to_string(),
                    });
                    hunk.new_cur += 1;
                    hunk.new_rem = hunk.new_rem.saturating_sub(1);
                    file.added += 1;
                    continue;
                }
            } else if let Some(rest) = line.strip_prefix('-') {
                if hunk.old_rem > 0 {
                    hunk.lines.push(DiffLine {
                        kind: DiffLineKind::Delete,
                        old_line: Some(hunk.old_cur),
                        new_line: None,
                        text: rest.to_string(),
                    });
                    hunk.old_cur += 1;
                    hunk.old_rem = hunk.old_rem.saturating_sub(1);
                    file.deleted += 1;
                    continue;
                }
            } else if let Some(rest) = line.strip_prefix(' ') {
                hunk.lines.push(DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(hunk.old_cur),
                    new_line: Some(hunk.new_cur),
                    text: rest.to_string(),
                });
                hunk.old_cur += 1;
                hunk.new_cur += 1;
                hunk.old_rem = hunk.old_rem.saturating_sub(1);
                hunk.new_rem = hunk.new_rem.saturating_sub(1);
                continue;
            } else if line.is_empty() && (hunk.old_rem > 0 || hunk.new_rem > 0) {
                hunk.lines.push(DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(hunk.old_cur),
                    new_line: Some(hunk.new_cur),
                    text: String::new(),
                });
                hunk.old_cur += 1;
                hunk.new_cur += 1;
                hunk.old_rem = hunk.old_rem.saturating_sub(1);
                hunk.new_rem = hunk.new_rem.saturating_sub(1);
                continue;
            }
            // Otherwise fall through to header parsing after flushing finished hunk.
            flush_hunk(&mut current, &mut current_hunk);
            let Some(file) = current.as_mut() else {
                continue;
            };
            apply_file_header_line(file, line, &mut current_hunk);
            continue;
        }

        apply_file_header_line(file, line, &mut current_hunk);
    }

    flush_file(&mut files, &mut current, &mut current_hunk, &mut patch_hash);
    files
}

fn apply_file_header_line(file: &mut FileDiff, line: &str, current_hunk: &mut Option<PendingHunk>) {
    if line.starts_with("new file mode ") {
        file.status = FileStatus::Added;
    } else if line.starts_with("deleted file mode ") {
        file.status = FileStatus::Deleted;
    } else if let Some(from) = line.strip_prefix("rename from ") {
        file.status = FileStatus::Renamed;
        file.old_path = Some(git_path(from));
    } else if let Some(to) = line.strip_prefix("rename to ") {
        file.status = FileStatus::Renamed;
        file.path = git_path(to);
    } else if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
        file.binary = true;
    } else if let Some(old_raw) = line.strip_prefix("--- ") {
        let old_p = strip_diff_path_prefix(old_raw);
        if old_p == "/dev/null" {
            file.status = FileStatus::Added;
        }
    } else if let Some(new_raw) = line.strip_prefix("+++ ") {
        let new_p = strip_diff_path_prefix(new_raw);
        if new_p == "/dev/null" {
            file.status = FileStatus::Deleted;
        } else {
            if file.path.is_empty() || file.path == "/dev/null" || file.old_path.as_deref() == Some(file.path.as_str()) {
                file.path = new_p;
            }
            if file.old_path.as_deref() == Some(file.path.as_str()) {
                file.old_path = None;
            }
        }
    } else if line.starts_with("@@ ")
        && let Some((os, oc, ns, nc)) = parse_hunk_header(line)
    {
        *current_hunk = Some(PendingHunk {
            header: line.to_string(),
            old_start: os,
            old_count: oc,
            new_start: ns,
            new_count: nc,
            old_cur: os,
            new_cur: ns,
            old_rem: oc,
            new_rem: nc,
            lines: Vec::new(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SymbolChange;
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
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[test]
    fn parse_unified_diff_multi_file_rename_delete_binary() {
        let raw = r#"diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,4 @@
 pub fn alpha() {
-    old();
+    new_one();
+    new_two();
 }
diff --git a/old_name.rs b/src/new_name.rs
similarity index 90%
rename from old_name.rs
rename to src/new_name.rs
--- a/old_name.rs
+++ b/src/new_name.rs
@@ -1 +1 @@
-fn a() {}
+fn b() {}
diff --git a/assets/logo.png b/assets/logo.png
new file mode 100644
Binary files /dev/null and b/assets/logo.png differ
diff --git a/dead.rs b/dead.rs
deleted file mode 100644
--- a/dead.rs
+++ /dev/null
@@ -1,2 +0,0 @@
-fn gone() {}
-fn gone2() {}
"#;

        let files = parse_unified_diff(raw);
        assert_eq!(files.len(), 4);

        assert_eq!(files[0].path, "src/lib.rs");
        assert_eq!(files[0].status, FileStatus::Modified);
        assert_eq!(files[0].added, 2);
        assert_eq!(files[0].deleted, 1);
        assert_eq!(files[0].hunks.len(), 1);
        assert_eq!(files[0].hunks[0].hash.len(), 64);
        assert_eq!(files[0].hunks[0].lines[1].old_line, Some(2));
        assert_eq!(files[0].hunks[0].lines[2].new_line, Some(2));

        assert_eq!(files[1].path, "src/new_name.rs");
        assert_eq!(files[1].old_path.as_deref(), Some("old_name.rs"));
        assert_eq!(files[1].status, FileStatus::Renamed);

        assert_eq!(files[2].path, "assets/logo.png");
        assert_eq!(files[2].status, FileStatus::Added);
        assert!(files[2].binary);

        assert_eq!(files[3].path, "dead.rs");
        assert_eq!(files[3].status, FileStatus::Deleted);
        assert_eq!(files[3].deleted, 2);
    }

    #[test]
    fn external_diff_separates_history_from_working_changes() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        git(root, &["init", "-b", "main"]);
        let path = root.join("a b.rs");
        fs::write(&path, "old").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "base"]);
        fs::write(&path, "committed").unwrap();
        git(root, &["commit", "-am", "second"]);
        fs::write(&path, "working").unwrap();
        let repo = detect_repo(root).unwrap();
        let storage = TempDir::new().unwrap();
        let mut state = crate::store::Store::with_root(storage.path().into())
            .load_or_create(&root.to_string_lossy(), VcsKind::Git, None, Some(DiffScope::LastCommit))
            .unwrap();
        let file = &load_diffs(&repo, state.scope, None, None).unwrap()[0];
        let (req, _files) = crate::editor::diff::prepare(&repo, &state, file, "code").unwrap();
        assert_eq!(req.args[0], "--diff");
        assert_eq!(fs::read_to_string(&req.args[1]).unwrap(), "old");
        assert_eq!(fs::read_to_string(&req.args[2]).unwrap(), "committed");
        state.scope = DiffScope::Uncommitted;
        let (req, _files) = crate::editor::diff::prepare(&repo, &state, file, "nvim").unwrap();
        assert_eq!(req.args[0], "-d");
        assert_eq!(fs::read_to_string(&req.args[1]).unwrap(), "committed");
        assert_eq!(req.abs_path, path.canonicalize().unwrap());
    }

    #[test]
    fn view_defers_unmarked_notebooks_in_every_scope_and_preserves_hashes() {
        use crate::model::RoundSnapshot;
        use crate::store::Store;

        let dir = TempDir::new().unwrap();
        let root = dir.path();
        git(root, &["init", "-b", "main"]);
        let path = "demo.ipynb";
        fs::write(root.join(path), "base\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "base"]);
        let repo = detect_repo(root).unwrap();
        let snap = capture_snapshot(&repo).unwrap();
        git(root, &["switch", "-c", "topic"]);
        fs::write(root.join(path), "committed\n").unwrap();
        git(root, &["commit", "-am", "notebook"]);
        fs::write(root.join(path), "working\n").unwrap();
        let storage = TempDir::new().unwrap();
        let mut state = Store::with_root(storage.path().into())
            .load_or_create(
                &root.to_string_lossy(),
                VcsKind::Git,
                None,
                Some(DiffScope::Uncommitted),
            )
            .unwrap();
        state.snapshots.push(RoundSnapshot { round: 1, ref_id: snap.clone(), created_at: 1, baseline: None });
        state.base_ref = Some("main".into());
        state.commit_ref = Some("HEAD".into());
        for scope in [
            DiffScope::Uncommitted,
            DiffScope::Branch,
            DiffScope::LastCommit,
            DiffScope::Commit,
            DiffScope::LastTurn,
            DiffScope::Interdiff,
        ] {
            state.scope = scope;
            let active_ref = state.active_ref();
            let expected = load_diffs(&repo, scope, active_ref.as_deref(), Some(&snap)).unwrap();
            assert_eq!(expected.len(), 1);
            let mut view = load_view_diffs(&repo, &state, scope, &mut []).unwrap();
            assert!(view.pending_hashes.contains(path), "{scope:?}");
            ReviewFiles::for_state(&repo, &state).resolve_hash(&mut view.files[0]);
            assert_eq!(view.files, expected);
            let key = review_key(path, None);
            state.mark_reviewed(&key, &expected[0].file_sha);
            let reviewed = load_view_diffs(&repo, &state, scope, &mut view.files).unwrap();
            assert!(reviewed.pending_hashes.is_empty());
            assert_eq!(reviewed.files, expected);
            state.unmark_reviewed(&key);
        }
    }

    #[test]
    fn opaque_and_untracked_diffs_preserve_review_hashes_and_lines() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        git(root, &["init", "-b", "main"]);
        fs::write(root.join("tracked.ipynb"), "old\n").unwrap();
        fs::write(root.join("gone.txt"), "first\nsecond\n").unwrap();
        fs::write(root.join("image.rs"), b"\0old").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "initial"]);
        let repo = detect_repo(root).unwrap();
        let notebook = format!("{}\r\nend", "λ".repeat(100_000));
        let binary = vec![0; 200_000];
        for path in ["tracked.ipynb", "untracked.ipynb"] {
            fs::write(root.join(path), &notebook).unwrap();
        }
        for path in ["image.rs", "new.bin"] {
            fs::write(root.join(path), &binary).unwrap();
        }
        fs::remove_file(root.join("gone.txt")).unwrap();
        fs::write(root.join("empty.txt"), "").unwrap();
        fs::write(root.join("bad.txt"), b"invalid \xff").unwrap();
        let mut previous = load_diffs(&repo, DiffScope::Uncommitted, None, None).unwrap();
        let current =
            reload_diffs(&repo, DiffScope::Uncommitted, None, None, &mut previous).unwrap();
        assert_eq!(current, previous);
        assert_eq!(current.len(), 7);
        let find = |path: &str| current.iter().find(|d| d.path == path).unwrap();
        for path in ["tracked.ipynb", "untracked.ipynb"] {
            let file = find(path);
            assert_eq!(file.file_sha, sha256_bytes(notebook.as_bytes()));
            assert!(!file.binary);
            assert_eq!(file.added, 2);
            assert_eq!(file.hunks[0].lines.last().unwrap().text, "end");
        }
        for path in ["image.rs", "new.bin"] {
            let file = find(path);
            assert_eq!(file.file_sha, sha256_bytes(&binary));
            assert!(file.binary);
            assert!(file.hunks.is_empty());
        }
        assert!(find("bad.txt").binary);
        assert_eq!(find("empty.txt").file_sha, sha256_bytes(b""));
        assert_eq!(find("gone.txt").file_sha, sha256_bytes(b"first\nsecond"));
        assert!(current.iter().all(|d| d.symbols.is_empty()));
    }

    #[test]
    fn fallback_patch_hash_normalizes_line_endings_and_resets_per_file() {
        let first = "diff --git a/a.bin b/a.bin\nBinary files a/a.bin and b/a.bin differ\n";
        let next = "diff --git a/b.txt b/b.txt\n@@ -0,0 +1 @@\n+hello\n";
        let raw = format!("{first}{}", next.trim_end()).replace('\n', "\r\n");
        let diffs = parse_unified_diff(&raw);
        assert_eq!(diffs[0].file_sha, sha256_bytes(first.as_bytes()));
        assert_eq!(diffs[1].file_sha, sha256_bytes(next.as_bytes()));
    }

    #[test]
    fn user_git_config_and_quoted_paths_do_not_change_the_review() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        git(root, &["init", "-b", "main"]);
        let source = "fn keep() {\n    one();\n    two();\n    three();\n}\n";
        for name in ["中文.rs", "plain.rs", "say \"hi\".rs"] {
            fs::write(root.join(name), source).unwrap();
        }
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "base"]);
        git(root, &["mv", "plain.rs", "é b.rs"]);
        for name in ["中文.rs", "é b.rs", "say \"hi\".rs"] {
            fs::write(root.join(name), source.replace("two", "2")).unwrap();
        }
        fs::write(root.join(".git/info/attributes"), "*.rs diff=upper\n").unwrap();
        let repo = detect_repo(root).unwrap();
        let scopes = [DiffScope::Uncommitted, DiffScope::Branch, DiffScope::LastCommit, DiffScope::Commit];
        let load = |scope| {
            let reference = (scope == DiffScope::Commit).then_some("HEAD^..HEAD");
            load_diffs(&repo, scope, reference, None).unwrap()
        };
        let summary: Vec<_> = load(DiffScope::Uncommitted)
            .iter()
            .map(|f| (f.path.clone(), f.old_path.clone(), f.symbols.len()))
            .collect();
        assert_eq!(
            summary,
            [
                ("say \"hi\".rs".into(), None, 1),
                ("é b.rs".into(), Some("plain.rs".into()), 1),
                ("中文.rs".into(), None, 1),
            ]
        );
        for commit in [false, true] {
            if commit {
                git(root, &["commit", "-am", "edit"]);
            }
            let scopes = if commit { &scopes[2..] } else { &scopes[..2] };
            for &scope in scopes {
                let expected = load(scope);
                assert_eq!(expected.len(), 3, "{scope:?}");
                for (key, value) in [
                    ("diff.mnemonicPrefix", "true"),
                    ("diff.noprefix", "true"),
                    ("diff.external", "true"),
                    ("diff.upper.textconv", "tr a-z A-Z <"),
                    ("core.quotePath", "false"),
                ] {
                    git(root, &["config", key, value]);
                    assert_eq!(load(scope), expected, "{scope:?} with {key}");
                    git(root, &["config", "--unset", key]);
                }
            }
        }
    }

    #[test]
    fn symbols_removed_from_a_surviving_file_are_listed_where_they_were() {
        let body = |name: &str| format!("fn {name}() {{\n    {name}_1();\n    {name}_2();\n    {name}_3();\n}}\n");
        let (a, b, c) = (body("a"), body("b"), body("c"));
        let method = |name: &str| format!("    fn {name}(&self) {{\n        {name}_1();\n        {name}_2();\n    }}\n");
        let (x, y) = (method("x"), method("y"));
        let dup = |n: u32| format!("#[cfg(v{n})]\nfn d() {{\n    v{n}_1();\n    v{n}_2();\n}}\n");
        let (added, changed, removed) = (SymbolChange::Added, SymbolChange::Changed, SymbolChange::Removed);
        let cases = [
            ("deleted", format!("{a}\n{b}\n{c}"), format!("{a}\n{c}"), vec![("b", removed, 7)]),
            ("deleted at the end", format!("{a}\n{b}"), a.clone(), vec![("b", removed, 7)]),
            ("emptied", a.clone(), String::new(), vec![("a", removed, 1)]),
            (
                "method",
                format!("struct S;\nimpl S {{\n{x}\n{y}}}\n{a}"),
                format!("struct S;\nimpl S {{\n{x}}}\n{a}"),
                vec![("impl S", changed, 2), ("impl S::y", removed, 8)],
            ),
            ("renamed", format!("{a}\n{b}"), format!("{a}\n{}", b.replacen("fn b", "fn z", 1)), vec![("z", changed, 7)]),
            // Both old lines land on the first function, so the second only looks added.
            (
                "adjacent rewrites",
                "fn a() { 1 }\nfn b() { 2 }\n".into(),
                "fn a() { 3 }\nfn b() { 4 }\n".into(),
                vec![("a", changed, 1), ("b", added, 2)],
            ),
            ("edited", format!("{a}\n{b}"), format!("{a}\n{}", b.replace("b_2", "other")), vec![("b", changed, 7)]),
            // The remaining `d` keeps its ID, so the deleted one needs another.
            ("first of two", format!("{}\n{}", dup(1), dup(2)), dup(2), vec![("d#2", removed, 1)]),
            // The deletion is in another hunk than the added copy.
            (
                "moved",
                format!("{b}\n{a}\n{c}"),
                format!("{a}\n{c}\n{b}"),
                vec![("b#2", removed, 1), ("b", added, 13)],
            ),
        ];
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        git(root, &["init", "-b", "main"]);
        let repo = detect_repo(root).unwrap();
        for (name, old, new, expected) in cases {
            fs::write(root.join("s.rs"), &old).unwrap();
            git(root, &["add", "."]);
            git(root, &["commit", "--allow-empty", "-m", "old"]);
            fs::write(root.join("s.rs"), &new).unwrap();
            let files = load_diffs(&repo, DiffScope::Uncommitted, None, None).unwrap();
            let symbols: Vec<_> = files[0]
                .symbols
                .iter()
                .filter(|s| s.change != SymbolChange::Unchanged)
                .map(|s| (s.id.as_str(), s.change, s.start_line))
                .collect();
            assert_eq!(symbols, expected, "{name}");

            // Hunks that no longer match the file cannot say what it used to hold.
            let stale = extract_symbols("s.rs", &format!("// new\n{new}"), &files[0].hunks);
            assert!(stale.iter().all(|s| !s.is_removed() || s.kind == crate::symbols::LOOSE_KIND), "{name}");
        }
    }

    #[test]
    fn pinned_range_reads_historical_symbols_hashes_and_context_after_checkout_edits() {
        use crate::store::Store;
        use crate::tui::{App, LaunchOptions, QuickSearchState, SearchMode};

        let dir = TempDir::new().unwrap();
        let root = dir.path();
        git(root, &["init", "-b", "main"]);
        git(root, &["commit", "--allow-empty", "-m", "base"]);
        let source = "fn original() {}\n";
        fs::write(root.join("a.rs"), source).unwrap();
        fs::write(root.join("b.txt"), "pinned text\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "review"]);
        let repo = detect_repo(root).unwrap();
        let range = resolve_review_commit(&repo, "HEAD^..HEAD").unwrap();
        fs::write(root.join("a.rs"), "fn newer() {}\n").unwrap();
        fs::remove_file(root.join("b.txt")).unwrap();
        git(root, &["commit", "-am", "later"]);
        fs::write(root.join("a.rs"), "fn working() {}\n").unwrap();
        fs::write(root.join("local.rs"), "fn local() {}\n").unwrap();

        let storage = TempDir::new().unwrap();
        let store = Store::with_root(storage.path().into());
        let mut state = store.load_or_create(
            &root.to_string_lossy(), VcsKind::Git, None, Some(DiffScope::Commit),
        ).unwrap();
        state.commit_ref = Some(range);
        let active_ref = state.active_ref();
        let files = load_diffs(&repo, state.scope, active_ref.as_deref(), None).unwrap();
        let file = files.iter().find(|f| f.path == "a.rs").unwrap();
        assert_eq!(file.file_sha, sha256_bytes(source.as_bytes()));
        assert_eq!(file.symbols[0].name, "original");
        let mut app = App::new(repo, store, state, files, None, 100,
            &LaunchOptions { file: Some("a.rs".into()), ..Default::default() });
        assert_eq!(app.file_lines_cache["a.rs"], ["fn original() {}"]);
        let hits = app.content_search_matches(&QuickSearchState {
            mode: SearchMode::Content, query: "pinned text".into(), selected: 0,
            case_sensitive: true, changed_only: false,
        });
        assert_eq!(hits[0].file, "b.txt");
        app.open_repo_file("b.txt", None);
        assert_eq!(app.file_lines_cache["b.txt"], ["pinned text"]);
        app.open_repo_file("local.rs", None);
        assert_eq!(app.file_lines_cache["local.rs"], ["fn local() {}"]);
    }

    #[test]
    fn reload_moves_only_symbols_with_matching_content_and_hunks() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        git(root, &["init", "-b", "main"]);
        for i in 0..11 {
            fs::write(root.join(format!("{i}.rs")), format!("fn f{i}() {{}}\n")).unwrap();
        }
        fs::write(root.join("0.generated.rs"), "fn generated() {}\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "initial"]);
        let repo = detect_repo(root).unwrap();
        let scope = DiffScope::LastCommit;
        let mut previous = load_diffs(&repo, scope, None, None).unwrap();
        assert_eq!(previous.len(), 12);
        assert_eq!(previous[0].path, "0.rs");
        assert_eq!(previous[11].path, "0.generated.rs");
        assert_eq!(previous[11].importance, FileImportance::Muted);
        assert!(previous[11].muted);
        let expected = previous.clone();
        let bad_ref = Some("missing-commit");
        assert!(reload_diffs(&repo, DiffScope::Commit, bad_ref, None, &mut previous).is_err());
        assert_eq!(previous, expected);

        // LastCommit keeps its hunks and symbols even if the working file changes.
        fs::write(root.join("0.rs"), "fn renamed() {}\n").unwrap();
        previous[1].hunks.clear();
        previous[1].symbols[0].change = SymbolChange::Unchanged;
        previous.reverse();
        let updated = reload_diffs(&repo, scope, None, None, &mut previous).unwrap();
        assert_eq!(updated, expected);
        for file in previous {
            assert_eq!(file.symbols.is_empty(), file.path != "1.rs");
        }
    }

    #[test]
    fn real_git_repo_untracked_private_snapshot_and_interdiff() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();

        git(root, &["init", "-b", "main"]);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/lib.rs"),
            "pub fn greet() -> &'static str {\n    \"hello\"\n}\n",
        )
        .unwrap();
        fs::write(root.join("Cargo.lock"), "# lockfile\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "initial"]);

        let repo = detect_repo(&root.join("src")).unwrap();
        assert_eq!(repo.vcs, VcsKind::Git);
        assert_eq!(repo.default_branch.as_deref(), Some("main"));
        assert_eq!(repo.root, fs::canonicalize(root).unwrap());

        fs::write(root.join("src/lib.rs"), "staged version").unwrap();
        git(root, &["add", "src/lib.rs"]);
        // Modify tracked file + add untracked file + modify muted lockfile
        fs::write(
            root.join("src/lib.rs"),
            "pub fn greet() -> &'static str {\n    \"hello world\"\n}\n",
        )
        .unwrap();
        fs::write(root.join("src/extra.rs"), "pub fn extra() -> i32 {\n    7\n}\n").unwrap();
        fs::write(root.join("Cargo.lock"), "# lockfile v2\n").unwrap();

        let status_before = git(root, &["status", "--porcelain"]);
        let original_index = fs::read(root.join(".git/index")).unwrap();
        let snap1 = capture_snapshot(&repo).unwrap();
        assert_eq!(snap1.len(), 40);
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), original_index);
        assert_eq!(git(root, &["show", &format!("{snap1}:src/lib.rs")]).trim(),
                   fs::read_to_string(root.join("src/lib.rs")).unwrap().trim());
        let status_after = git(root, &["status", "--porcelain"]);
        assert_eq!(
            status_before, status_after,
            "capture_snapshot must not dirty git index or status"
        );

        let uncommitted = load_diffs(&repo, DiffScope::Uncommitted, None, None).unwrap();
        assert_eq!(uncommitted.len(), 3);
        // Core files sorted before muted lockfile
        assert_eq!(uncommitted[0].path, "src/extra.rs");
        assert_eq!(uncommitted[0].status, FileStatus::Untracked);
        assert_eq!(uncommitted[0].importance, FileImportance::Core);
        assert_eq!(uncommitted[0].symbols.len(), 1);
        assert_eq!(uncommitted[0].symbols[0].name, "extra");
        assert_eq!(uncommitted[0].symbols[0].change, SymbolChange::Added);

        assert_eq!(uncommitted[1].path, "src/lib.rs");
        assert_eq!(uncommitted[1].status, FileStatus::Modified);
        assert_eq!(uncommitted[1].symbols[0].change, SymbolChange::Changed);

        assert_eq!(uncommitted[2].path, "Cargo.lock");
        assert_eq!(uncommitted[2].importance, FileImportance::Muted);
        assert!(uncommitted[2].muted);

        // Now simulate an agent turn: edit src/extra.rs and create a new untracked file src/turn2.rs
        fs::write(root.join("src/extra.rs"), "pub fn extra() -> i32 {\n    42\n}\n").unwrap();
        fs::write(root.join("src/turn2.rs"), "pub fn second() {}\n").unwrap();

        let interdiff = load_diffs(&repo, DiffScope::Interdiff, None, Some(&snap1)).unwrap();
        let paths: Vec<&str> = interdiff.iter().map(|d| d.path.as_str()).collect();
        assert_eq!(paths, vec!["src/extra.rs", "src/turn2.rs"]);
        assert_eq!(interdiff[0].added, 1);
        assert_eq!(interdiff[0].deleted, 1);
        assert_eq!(interdiff[1].added, 1);

        // Working tree status still shows src/extra.rs and src/turn2.rs as untracked (never staged!)
        let final_status = git(root, &["status", "--porcelain"]);
        assert!(final_status.contains("?? src/extra.rs"));
        assert!(final_status.contains("?? src/turn2.rs"));

        let content = read_working_file(&repo, "src/turn2.rs").unwrap();
        assert_eq!(content, "pub fn second() {}\n");

        // Test Branch scope and Deleted file symbol extraction
        git(root, &["checkout", "-b", "feat/demo"]);
        fs::remove_file(root.join("src/lib.rs")).unwrap();
        git(root, &["add", "src/lib.rs", "src/extra.rs"]);
        git(root, &["commit", "-m", "branch changes"]);

        let branch_diffs = load_diffs(&repo, DiffScope::Branch, Some("main"), None).unwrap();
        let deleted = branch_diffs
            .iter()
            .find(|d| d.path == "src/lib.rs")
            .expect("deleted file in branch diff");
        assert_eq!(deleted.status, FileStatus::Deleted);
        assert_eq!(deleted.symbols.len(), 1);
        assert_eq!(deleted.symbols[0].name, "greet");
        assert_eq!(deleted.symbols[0].change, SymbolChange::Removed);
    }

    #[test]
    fn discover_repos_sorts_dirty_first() {
        let workspace = tempfile::tempdir().unwrap();
        let clean = workspace.path().join("alpha-clean");
        let dirty = workspace.path().join("zeta-dirty");
        fs::create_dir_all(&clean).unwrap();
        fs::create_dir_all(&dirty).unwrap();

        for repo in [&clean, &dirty] {
            git(repo, &["init", "-b", "main"]);
            git(repo, &["config", "user.email", "test@example.com"]);
            git(repo, &["config", "user.name", "Test"]);
            fs::write(repo.join("README.md"), "hi\n").unwrap();
            git(repo, &["add", "-A"]);
            git(repo, &["commit", "-m", "init"]);
        }

        fs::write(dirty.join("new.txt"), "changed\n").unwrap();

        let found = discover_repos(workspace.path(), 2).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].name, "zeta-dirty");
        assert_eq!(found[0].dirty_count, 1);
        assert_eq!(found[1].name, "alpha-clean");
        assert_eq!(found[1].dirty_count, 0);
    }

    #[test]
    fn list_repo_files_includes_tracked_and_untracked_and_skips_ignored() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();

        git(root, &["init", "-b", "main"]);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("ignored_dir")).unwrap();
        fs::write(root.join(".gitignore"), "*.log\nignored_dir/\n").unwrap();
        fs::write(root.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
        git(root, &["add", ".gitignore", "src/lib.rs"]);
        git(root, &["commit", "-m", "initial"]);

        // Untracked non-ignored file
        fs::write(root.join("src/untracked.rs"), "pub fn b() {}\n").unwrap();
        // Ignored files
        fs::write(root.join("debug.log"), "secret log\n").unwrap();
        fs::write(root.join("ignored_dir/skipped.txt"), "skip me\n").unwrap();

        let repo = detect_repo(root).unwrap();
        let files = list_repo_files(&repo).unwrap();
        assert_eq!(
            files,
            vec![
                ".gitignore".to_string(),
                "src/lib.rs".to_string(),
                "src/untracked.rs".to_string(),
            ]
        );
    }

    #[test]
    fn fetch_pr_refs_and_load_pr_diff_without_touching_dirty_worktree() {
        let workspace = TempDir::new().unwrap();
        let remote_dir = workspace.path().join("remote.git");
        let author_dir = workspace.path().join("author");
        let reviewer_dir = workspace.path().join("reviewer");
        fs::create_dir_all(&remote_dir).unwrap();
        fs::create_dir_all(&author_dir).unwrap();

        git(&remote_dir, &["init", "--bare", "-b", "main"]);
        git(&author_dir, &["init", "-b", "main"]);
        git(
            &author_dir,
            &["remote", "add", "origin", remote_dir.to_str().unwrap()],
        );
        fs::create_dir_all(author_dir.join("src")).unwrap();
        fs::write(
            author_dir.join("src/lib.rs"),
            "pub fn greet() -> &'static str {\n    \"hello\"\n}\n",
        )
        .unwrap();
        git(&author_dir, &["add", "."]);
        git(&author_dir, &["commit", "-m", "initial"]);
        let main_sha = git(&author_dir, &["rev-parse", "HEAD"]).trim().to_string();
        git(&author_dir, &["push", "origin", "main"]);

        // Author creates a PR branch and pushes it as GitHub's refs/pull/42/head.
        git(&author_dir, &["checkout", "-b", "feat/pr-42"]);
        fs::write(
            author_dir.join("src/lib.rs"),
            "pub fn greet() -> &'static str {\n    \"hello from pr 42\"\n}\n\npub fn added_in_pr() -> usize {\n    42\n}\n",
        )
        .unwrap();
        git(&author_dir, &["commit", "-am", "implement pr 42"]);
        let pr_head_sha = git(&author_dir, &["rev-parse", "HEAD"]).trim().to_string();
        git(
            &author_dir,
            &["push", "origin", "HEAD:refs/pull/42/head"],
        );

        // Reviewer clones origin, checks out a different branch, and has staged + unstaged + untracked changes.
        git(
            workspace.path(),
            &[
                "clone",
                remote_dir.to_str().unwrap(),
                reviewer_dir.to_str().unwrap(),
            ],
        );
        git(&reviewer_dir, &["checkout", "-b", "wip/unrelated"]);
        fs::write(
            reviewer_dir.join("src/lib.rs"),
            "pub fn greet() -> &'static str {\n    \"dirty local wip\"\n}\n",
        )
        .unwrap();
        fs::write(reviewer_dir.join("staged.txt"), "staged work\n").unwrap();
        git(&reviewer_dir, &["add", "staged.txt"]);
        fs::write(reviewer_dir.join("untracked.txt"), "untracked work\n").unwrap();

        let head_before = git(&reviewer_dir, &["symbolic-ref", "--short", "HEAD"]);
        let status_before = git(&reviewer_dir, &["status", "--porcelain"]);
        let worktree_lib_before = fs::read_to_string(reviewer_dir.join("src/lib.rs")).unwrap();

        let repo = detect_repo(&reviewer_dir).unwrap();
        assert!(cached_pr_refs(&repo, 42).is_none());
        assert!(fetch_pr_refs(&repo, 0, "main", "origin").is_err());
        assert!(fetch_pr_refs(&repo, 42, "--bad", "origin").is_err());
        assert!(fetch_pr_refs(&repo, 42, "main", "-origin").is_err());

        let fetched = fetch_pr_refs(&repo, 42, "main", "origin").unwrap();
        assert_eq!(fetched.local_base_ref, "refs/rex-scope/pull/42/base");
        assert_eq!(fetched.local_head_ref, "refs/rex-scope/pull/42/head");
        assert_eq!(fetched.base_sha, main_sha);
        assert_eq!(fetched.head_sha, pr_head_sha);

        // Cached lookup resolves immediately without network.
        assert_eq!(cached_pr_refs(&repo, 42), Some(fetched.clone()));

        // Load PR diff in DiffScope::PullRequest.
        let mut state = crate::store::Store::fresh(
            &repo.root.to_string_lossy(),
            repo.vcs,
            DiffScope::PullRequest,
            Some("wip/unrelated".into()),
        );
        state.pr_scope = Some(crate::model::PrScopeRef {
            number: 42,
            title: "PR 42".into(),
            url: "https://github.com/org/repo/pull/42".into(),
            base_ref: "main".into(),
            head_ref: "feat/pr-42".into(),
            base_sha: fetched.base_sha.clone(),
            head_sha: fetched.head_sha.clone(),
            local_base_ref: fetched.local_base_ref.clone(),
            local_head_ref: fetched.local_head_ref.clone(),
            last_reviewed_head_sha: None,
            last_reviewed_base_sha: None,
        });
        assert_eq!(
            state.active_ref().as_deref(),
            Some(format!("{main_sha}..{pr_head_sha}").as_str())
        );

        let view = load_view_diffs(&repo, &state, DiffScope::PullRequest, &mut []).unwrap();
        assert_eq!(view.files.len(), 1);
        let file = &view.files[0];
        assert_eq!(file.path, "src/lib.rs");
        assert!(file.symbols.iter().any(|s| s.name == "added_in_pr"));
        let pr_bytes = read_review_file_bytes(&repo, &state, "src/lib.rs").unwrap();
        let pr_text = String::from_utf8(pr_bytes).unwrap();
        assert!(pr_text.contains("hello from pr 42"));
        assert!(!pr_text.contains("dirty local wip"));

        // Verify HEAD, index, and dirty working tree were completely untouched.
        assert_eq!(
            git(&reviewer_dir, &["symbolic-ref", "--short", "HEAD"]),
            head_before
        );
        assert_eq!(git(&reviewer_dir, &["status", "--porcelain"]), status_before);
        assert_eq!(
            fs::read_to_string(reviewer_dir.join("src/lib.rs")).unwrap(),
            worktree_lib_before
        );
    }
}
