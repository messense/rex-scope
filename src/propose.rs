//! Agent hunk-to-commit proposals and non-destructive Git index staging.

use crate::model::{CommitGroup, CommitProposal, DiffLineKind, FileDiff, FileStatus};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Deserialize)]
pub struct ProposalInput {
    pub groups: Vec<ProposalGroupInput>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProposalGroupInput {
    #[serde(default)]
    pub id: Option<String>,
    pub message: String,
    pub hunks: Vec<String>,
}

/// Builds a deterministic hunk identifier `<path>#h<1-based-index>`.
pub fn hunk_id(path: &str, hunk_index_1based: usize) -> String {
    format!("{path}#h{hunk_index_1based}")
}

/// Parses `<path>#h<1-based-index>` into `(path, hunk_index_1based)`.
pub fn parse_hunk_id(raw: &str) -> Option<(&str, usize)> {
    let (path, rest) = raw.rsplit_once("#h")?;
    if path.is_empty() || rest.is_empty() {
        return None;
    }
    let idx: usize = rest.parse().ok()?;
    (idx >= 1).then_some((path, idx))
}

/// Validates every proposed group and hunk ID against `diffs` and constructs a [`CommitProposal`].
pub fn build_commit_proposal(
    input: ProposalInput,
    diffs: &[FileDiff],
    updated_at: String,
) -> Result<CommitProposal> {
    ensure!(
        !input.groups.is_empty(),
        "commit proposal must contain at least one group"
    );

    let mut valid_hunks: HashSet<String> = HashSet::new();
    for file in diffs {
        if file.binary {
            continue;
        }
        for i in 0..file.hunks.len() {
            valid_hunks.insert(hunk_id(&file.path, i + 1));
        }
    }

    let mut assigned_hunks: HashSet<String> = HashSet::new();
    let mut used_ids: HashSet<String> = HashSet::new();
    let mut groups = Vec::with_capacity(input.groups.len());

    for (idx, group) in input.groups.into_iter().enumerate() {
        let message = group.message.trim().to_string();
        ensure!(
            !message.is_empty(),
            "commit group {} has an empty message",
            idx + 1
        );
        ensure!(
            !group.hunks.is_empty(),
            "commit group {} has no hunks",
            idx + 1
        );

        let mut deduped = Vec::with_capacity(group.hunks.len());
        for raw_id in group.hunks {
            let trimmed = raw_id.trim().to_string();
            ensure!(
                parse_hunk_id(&trimmed).is_some(),
                "invalid hunk id `{trimmed}` (expected `<path>#h<N>`)"
            );
            ensure!(
                valid_hunks.contains(&trimmed),
                "hunk `{trimmed}` was not found in the current review diff"
            );
            if !assigned_hunks.insert(trimmed.clone()) {
                bail!("hunk `{trimmed}` is listed more than once across proposed commit groups");
            }
            deduped.push(trimmed);
        }

        let id = group
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("C{}", idx + 1));
        ensure!(
            used_ids.insert(id.clone()),
            "duplicate commit group id `{id}`"
        );

        groups.push(CommitGroup {
            id,
            message,
            hunks: deduped,
            staged: false,
        });
    }

    Ok(CommitProposal { groups, updated_at })
}

/// Builds a unified diff patch containing only the requested `hunk_ids`.
pub fn build_hunks_patch(diffs: &[FileDiff], hunk_ids: &[String]) -> Result<(String, usize)> {
    ensure!(!hunk_ids.is_empty(), "commit group contains no hunks");

    let mut requested: BTreeMap<&str, BTreeSet<usize>> = BTreeMap::new();
    for raw in hunk_ids {
        let Some((path, idx)) = parse_hunk_id(raw) else {
            bail!("invalid hunk id `{raw}` (expected `<path>#h<N>`)");
        };
        requested.entry(path).or_default().insert(idx);
    }

    let mut patch = String::new();
    let mut staged_count = 0usize;

    for (path, indices) in requested {
        let file = diffs
            .iter()
            .find(|f| f.path == path)
            .with_context(|| format!("file `{path}` is not present in the current diff (stale proposal)"))?;
        ensure!(
            !file.binary,
            "cannot stage binary file `{path}` via hunk patch"
        );

        // Validate all requested hunk indices exist before emitting header.
        let mut selected = Vec::with_capacity(indices.len());
        for idx in indices {
            let hunk = file.hunks.get(idx - 1).with_context(|| {
                format!(
                    "hunk `{}` is not present in the current diff (stale proposal)",
                    hunk_id(path, idx)
                )
            })?;
            selected.push(hunk);
        }

        let old_header_path = file.old_path.as_deref().unwrap_or(&file.path);
        match file.status {
            FileStatus::Added | FileStatus::Untracked => {
                patch.push_str(&format!("diff --git a/{p} b/{p}\n", p = file.path));
                patch.push_str("new file mode 100644\n");
                patch.push_str("--- /dev/null\n");
                patch.push_str(&format!("+++ b/{}\n", file.path));
            }
            FileStatus::Deleted => {
                patch.push_str(&format!("diff --git a/{p} b/{p}\n", p = file.path));
                patch.push_str("deleted file mode 100644\n");
                patch.push_str(&format!("--- a/{}\n", file.path));
                patch.push_str("+++ /dev/null\n");
            }
            FileStatus::Renamed => {
                patch.push_str(&format!(
                    "diff --git a/{old_header_path} b/{}\n",
                    file.path
                ));
                patch.push_str(&format!("--- a/{old_header_path}\n"));
                patch.push_str(&format!("+++ b/{}\n", file.path));
            }
            FileStatus::Modified => {
                patch.push_str(&format!("diff --git a/{p} b/{p}\n", p = file.path));
                patch.push_str(&format!("--- a/{}\n", file.path));
                patch.push_str(&format!("+++ b/{}\n", file.path));
            }
        }

        for hunk in selected {
            let mut old_count = 0u32;
            let mut new_count = 0u32;
            for line in &hunk.lines {
                match line.kind {
                    DiffLineKind::Context => {
                        old_count += 1;
                        new_count += 1;
                    }
                    DiffLineKind::Delete => {
                        old_count += 1;
                    }
                    DiffLineKind::Add => {
                        new_count += 1;
                    }
                }
            }
            let old_start = if old_count == 0 { 0 } else { hunk.old_start };
            let new_start = if new_count == 0 { 0 } else { hunk.new_start };
            patch.push_str(&format!(
                "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
            ));
            for line in &hunk.lines {
                let prefix = match line.kind {
                    DiffLineKind::Context => ' ',
                    DiffLineKind::Add => '+',
                    DiffLineKind::Delete => '-',
                };
                patch.push(prefix);
                patch.push_str(&line.text);
                patch.push('\n');
            }
            staged_count += 1;
        }
    }

    Ok((patch, staged_count))
}

/// Non-destructively stages only the hunks belonging to `group` into the Git index via
/// `git apply --cached --unidiff-zero`. Leaves existing staged changes and the working tree intact.
pub fn stage_commit_group(
    repo_root: &Path,
    diffs: &[FileDiff],
    group: &CommitGroup,
) -> Result<usize> {
    let git_check = Command::new("git")
        .current_dir(repo_root)
        .args(["rev-parse", "--git-dir"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .context("failed to invoke git to verify repository")?;
    ensure!(
        git_check.status.success(),
        "staging commit proposals requires a Git repository"
    );

    let (patch, count) = build_hunks_patch(diffs, &group.hunks)?;

    let mut child = Command::new("git")
        .current_dir(repo_root)
        .args(["apply", "--cached", "--unidiff-zero", "--whitespace=nowarn", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to spawn git apply --cached")?;

    let (written, output) = std::thread::scope(|s| {
        let writer = child
            .stdin
            .take()
            .map(|mut stdin| s.spawn(move || stdin.write_all(patch.as_bytes())));
        let output = child
            .wait_with_output()
            .context("failed to wait for git apply");
        let written = match writer {
            Some(handle) => handle.join().unwrap_or(Ok(())),
            None => Ok(()),
        };
        (written, output)
    });
    let output = output?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        bail!("git apply --cached failed: {stderr}");
    }
    written.context("failed to pipe patch to git apply")?;

    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DiffScope, VcsKind};
    use crate::vcs::{self, RepoContext};
    use std::fs;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.org",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[test]
    fn hunk_id_roundtrips_and_rejects_invalid_forms() {
        assert_eq!(hunk_id("src/lib.rs", 2), "src/lib.rs#h2");
        assert_eq!(parse_hunk_id("src/lib.rs#h2"), Some(("src/lib.rs", 2)));
        assert_eq!(parse_hunk_id("src/lib.rs#h0"), None);
        assert_eq!(parse_hunk_id("#h1"), None);
        assert_eq!(parse_hunk_id("src/lib.rs"), None);
    }

    #[test]
    fn stages_single_hunk_non_destructively_and_rejects_stale_or_non_git() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        fs::create_dir(&repo_dir).unwrap();
        git(&repo_dir, &["init", "-b", "main"]);

        // Build a file with two well-separated regions so editing both yields 2 distinct hunks.
        let mut lines: Vec<String> = (1..=30).map(|i| format!("line {i}")).collect();
        fs::write(repo_dir.join("app.txt"), format!("{}\n", lines.join("\n"))).unwrap();
        fs::write(repo_dir.join("keep.txt"), "initial\n").unwrap();
        git(&repo_dir, &["add", "."]);
        git(&repo_dir, &["commit", "-m", "init"]);

        // Stage an unrelated change in keep.txt to prove staging is non-destructive.
        fs::write(repo_dir.join("keep.txt"), "staged-before\n").unwrap();
        git(&repo_dir, &["add", "keep.txt"]);

        // Edit line 2 and line 28 in app.txt -> produces 2 hunks.
        lines[1] = "line 2 CHANGED".into();
        lines[27] = "line 28 CHANGED".into();
        fs::write(repo_dir.join("app.txt"), format!("{}\n", lines.join("\n"))).unwrap();

        // Also create an untracked file.
        fs::write(repo_dir.join("new.txt"), "brand new\n").unwrap();

        let repo = RepoContext {
            root: repo_dir.clone(),
            vcs: VcsKind::Git,
            default_branch: Some("main".into()),
        };
        let diffs = vcs::load_diffs(&repo, DiffScope::Uncommitted, None, None).unwrap();
        let app_diff = diffs.iter().find(|f| f.path == "app.txt").unwrap();
        assert_eq!(app_diff.hunks.len(), 2);

        // Validate proposal builder rejects unknown hunks and duplicate assignments.
        let bad_input = ProposalInput {
            groups: vec![ProposalGroupInput {
                id: None,
                message: "bad".into(),
                hunks: vec!["app.txt#h99".into()],
            }],
        };
        assert!(build_commit_proposal(bad_input, &diffs, "2027-01-01T00:00:00Z".into()).is_err());

        let valid_input = ProposalInput {
            groups: vec![
                ProposalGroupInput {
                    id: None,
                    message: "feat: first hunk and new file".into(),
                    hunks: vec!["app.txt#h1".into(), "new.txt#h1".into()],
                },
                ProposalGroupInput {
                    id: None,
                    message: "chore: second hunk".into(),
                    hunks: vec!["app.txt#h2".into()],
                },
            ],
        };
        let proposal =
            build_commit_proposal(valid_input, &diffs, "2027-01-01T00:00:00Z".into()).unwrap();
        assert_eq!(proposal.groups.len(), 2);
        assert_eq!(proposal.groups[0].id, "C1");

        // Stage ONLY group 1.
        let count = stage_commit_group(&repo_dir, &diffs, &proposal.groups[0]).unwrap();
        assert_eq!(count, 2);

        let staged_diff = git(&repo_dir, &["diff", "--cached"]);
        assert!(staged_diff.contains("staged-before"), "existing staged change must remain");
        assert!(staged_diff.contains("line 2 CHANGED"), "hunk 1 must be staged");
        assert!(!staged_diff.contains("line 28 CHANGED"), "hunk 2 must remain unstaged");
        assert!(staged_diff.contains("brand new"), "new untracked file hunk must be staged");

        // Working tree must still have hunk 2 untouched.
        let unstaged_diff = git(&repo_dir, &["diff"]);
        assert!(unstaged_diff.contains("line 28 CHANGED"));

        // Non-Git directory is cleanly rejected.
        let non_git = tmp.path().join("not-a-repo");
        fs::create_dir(&non_git).unwrap();
        let err = stage_commit_group(&non_git, &diffs, &proposal.groups[1]).unwrap_err();
        assert!(err.to_string().contains("Git repository"), "{err}");
    }
}
