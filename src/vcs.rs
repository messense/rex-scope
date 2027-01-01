use crate::model::{
    DiffHunk, DiffLine, DiffLineKind, DiffScope, FileDiff, FileImportance, FileStatus, VcsKind,
};
use crate::symbols::{classify_file, extract_symbols};
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
const MAX_REPO_FILES: usize = 20_000;

/// Lists repository files (tracked + untracked non-ignored), deduplicated, sorted, and capped.
pub fn list_repo_files(repo: &RepoContext) -> Result<Vec<String>> {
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
    files.truncate(MAX_REPO_FILES);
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
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn run_cmd_raw(program: &str, args: &[&str], cwd: &Path) -> Result<Vec<u8>> {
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

            if git_has_head(&repo.root) {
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

/// Loads unified diffs for `scope`, enriches them with SHA-256 hashes, file importance,
/// and Tree-sitter symbol trees, and sorts them by `(importance, muted, path)`.
pub fn load_diffs(
    repo: &RepoContext,
    scope: DiffScope,
    base_ref: Option<&str>,
    snapshot_ref: Option<&str>,
) -> Result<Vec<FileDiff>> {
    let mut diffs = match repo.vcs {
        VcsKind::Git => load_git_diffs(repo, scope, base_ref, snapshot_ref)?,
        VcsKind::Jj => load_jj_diffs(repo, scope, base_ref, snapshot_ref)?,
    };

    for diff in &mut diffs {
        let (importance, muted) = classify_file(&diff.path);
        diff.importance = importance;
        diff.muted = muted;

        if diff.status == FileStatus::Deleted {
            if !diff.binary {
                let old_content = reconstruct_deleted_content(&diff.hunks);
                diff.file_sha = sha256_bytes(old_content.as_bytes());
                diff.symbols = extract_symbols(&diff.path, &old_content, &diff.hunks);
            }
        } else {
            let full_path = repo.root.join(&diff.path);
            if let Ok(bytes) = fs::read(&full_path) {
                diff.file_sha = sha256_bytes(&bytes);
                if !diff.binary
                    && let Ok(text) = String::from_utf8(bytes)
                {
                    diff.symbols = extract_symbols(&diff.path, &text, &diff.hunks);
                }
            }
        }
    }

    diffs.sort_by(|a, b| {
        a.importance
            .cmp(&b.importance)
            .then_with(|| a.muted.cmp(&b.muted))
            .then_with(|| a.path.cmp(&b.path))
    });

    Ok(diffs)
}

fn reconstruct_deleted_content(hunks: &[DiffHunk]) -> String {
    let mut lines = Vec::new();
    for hunk in hunks {
        for line in &hunk.lines {
            if matches!(line.kind, DiffLineKind::Delete | DiffLineKind::Context) {
                lines.push(line.text.as_str());
            }
        }
    }
    lines.join("\n")
}

fn load_git_diffs(
    repo: &RepoContext,
    scope: DiffScope,
    base_ref: Option<&str>,
    snapshot_ref: Option<&str>,
) -> Result<Vec<FileDiff>> {
    match scope {
        DiffScope::Uncommitted => {
            let raw = if git_has_head(&repo.root) {
                run_cmd_capture(
                    "git",
                    &["diff", "--find-renames", "--no-color", "-U3", "HEAD"],
                    &repo.root,
                    &[],
                )?
            } else {
                run_cmd_capture(
                    "git",
                    &["diff", "--cached", "--find-renames", "--no-color", "-U3"],
                    &repo.root,
                    &[],
                )?
            };
            let mut diffs = parse_unified_diff(&raw);
            append_git_untracked(repo, &mut diffs)?;
            Ok(diffs)
        }
        DiffScope::Branch => {
            let target = base_ref
                .or(repo.default_branch.as_deref())
                .unwrap_or("HEAD");
            let compare_ref = if git_has_head(&repo.root) {
                run_cmd_capture("git", &["merge-base", target, "HEAD"], &repo.root, &[])
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| target.to_string())
            } else {
                target.to_string()
            };
            let raw = run_cmd_capture(
                "git",
                &[
                    "diff",
                    "--find-renames",
                    "--no-color",
                    "-U3",
                    compare_ref.as_str(),
                ],
                &repo.root,
                &[],
            )?;
            let mut diffs = parse_unified_diff(&raw);
            append_git_untracked(repo, &mut diffs)?;
            Ok(diffs)
        }
        DiffScope::LastCommit => {
            if !git_has_head(&repo.root) {
                return Ok(Vec::new());
            }
            let raw = run_cmd_capture(
                "git",
                &[
                    "show",
                    "--format=",
                    "--find-renames",
                    "--no-color",
                    "-U3",
                    "HEAD",
                ],
                &repo.root,
                &[],
            )?;
            Ok(parse_unified_diff(&raw))
        }
        DiffScope::Commit => {
            if !git_has_head(&repo.root) {
                return Ok(Vec::new());
            }
            let target = base_ref.unwrap_or("HEAD");
            let raw = run_cmd_capture(
                "git",
                &[
                    "show",
                    "--format=",
                    "--find-renames",
                    "--no-color",
                    "-U3",
                    target,
                ],
                &repo.root,
                &[],
            )?;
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
            let raw = run_cmd_capture(
                "git",
                &[
                    "diff",
                    "--find-renames",
                    "--no-color",
                    "-U3",
                    snap,
                    &current_tree,
                ],
                &repo.root,
                &[],
            )?;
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
        let full = repo.root.join(&rel);
        let Ok(bytes) = fs::read(&full) else {
            continue;
        };
        let (importance, muted) = classify_file(&rel);
        let file_sha = sha256_bytes(&bytes);
        let check_len = bytes.len().min(8192);
        let is_binary = bytes[..check_len].contains(&0) || std::str::from_utf8(&bytes).is_err();

        if is_binary {
            diffs.push(FileDiff {
                path: rel,
                old_path: None,
                status: FileStatus::Untracked,
                importance,
                muted,
                binary: true,
                added: 0,
                deleted: 0,
                file_sha,
                hunks: Vec::new(),
                symbols: Vec::new(),
            });
            continue;
        }

        let text = String::from_utf8(bytes).expect("validated UTF-8");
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
        let added = lines.len();
        let hunks = if added > 0 {
            let header = format!("@@ -0,0 +1,{added} @@");
            let hash = compute_hunk_hash(&header, &lines);
            vec![DiffHunk {
                header,
                old_start: 0,
                old_count: 0,
                new_start: 1,
                new_count: added as u32,
                hash,
                lines,
            }]
        } else {
            Vec::new()
        };

        diffs.push(FileDiff {
            path: rel,
            old_path: None,
            status: FileStatus::Untracked,
            importance,
            muted,
            binary: false,
            added,
            deleted: 0,
            file_sha,
            hunks,
            symbols: Vec::new(),
        });
    }

    Ok(())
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
            // Resolve `@`'s commit ID at the captured operation ID when `snap` is an op ID.
            let from_rev = run_cmd_capture(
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
            .unwrap_or_else(|| snap.to_string());

            run_cmd_capture(
                "jj",
                &["diff", "--git", "--from", &from_rev, "--to", "@"],
                &repo.root,
                &[],
            )?
        }
    };

    Ok(parse_unified_diff(&raw))
}

fn parse_diff_git_header(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("diff --git ")?;
    // Handle quoted paths `"a/..." "b/..."` or standard `a/... b/...`
    if rest.starts_with('"') {
        let mut parts = Vec::new();
        let mut chars = rest.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '"' {
                let mut buf = String::new();
                while let Some(inner) = chars.next() {
                    if inner == '\\' {
                        if let Some(escaped) = chars.next() {
                            buf.push(escaped);
                        }
                    } else if inner == '"' {
                        break;
                    } else {
                        buf.push(inner);
                    }
                }
                parts.push(buf);
            }
        }
        if parts.len() >= 2 {
            let old = parts[0].strip_prefix("a/").unwrap_or(&parts[0]).to_string();
            let new = parts[1].strip_prefix("b/").unwrap_or(&parts[1]).to_string();
            return Some((old, new));
        }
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

fn strip_diff_path_prefix(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    trimmed
        .strip_prefix("a/")
        .or_else(|| trimmed.strip_prefix("b/"))
        .unwrap_or(trimmed)
        .to_string()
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
    let mut raw_file_buf = String::new();

    let flush_hunk = |file: &mut Option<FileDiff>, hunk: &mut Option<PendingHunk>| {
        if let (Some(f), Some(h)) = (file.as_mut(), hunk.take()) {
            f.hunks.push(h.finish());
        }
    };

    let flush_file = |files: &mut Vec<FileDiff>,
                      file: &mut Option<FileDiff>,
                      hunk: &mut Option<PendingHunk>,
                      buf: &mut String| {
        flush_hunk(file, hunk);
        if let Some(mut f) = file.take() {
            let (importance, muted) = classify_file(&f.path);
            f.importance = importance;
            f.muted = muted;
            f.file_sha = sha256_bytes(buf.as_bytes());
            files.push(f);
        }
        buf.clear();
    };

    for line in raw.lines() {
        if line.starts_with("diff --git ") {
            flush_file(&mut files, &mut current, &mut current_hunk, &mut raw_file_buf);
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
            raw_file_buf.push_str(line);
            raw_file_buf.push('\n');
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
            raw_file_buf.push_str(line);
            raw_file_buf.push('\n');
            continue;
        }

        let Some(file) = current.as_mut() else {
            continue;
        };

        raw_file_buf.push_str(line);
        raw_file_buf.push('\n');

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

    flush_file(&mut files, &mut current, &mut current_hunk, &mut raw_file_buf);
    files
}

fn apply_file_header_line(file: &mut FileDiff, line: &str, current_hunk: &mut Option<PendingHunk>) {
    if line.starts_with("new file mode ") {
        file.status = FileStatus::Added;
    } else if line.starts_with("deleted file mode ") {
        file.status = FileStatus::Deleted;
    } else if let Some(from) = line.strip_prefix("rename from ") {
        file.status = FileStatus::Renamed;
        file.old_path = Some(from.trim().to_string());
    } else if let Some(to) = line.strip_prefix("rename to ") {
        file.status = FileStatus::Renamed;
        file.path = to.trim().to_string();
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
            .args(args)
            .current_dir(dir)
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

        // Modify tracked file + add untracked file + modify muted lockfile
        fs::write(
            root.join("src/lib.rs"),
            "pub fn greet() -> &'static str {\n    \"hello world\"\n}\n",
        )
        .unwrap();
        fs::write(root.join("src/extra.rs"), "pub fn extra() -> i32 {\n    7\n}\n").unwrap();
        fs::write(root.join("Cargo.lock"), "# lockfile v2\n").unwrap();

        let status_before = git(root, &["status", "--porcelain"]);
        let snap1 = capture_snapshot(&repo).unwrap();
        assert_eq!(snap1.len(), 40);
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
}
