use super::{DiffScope, FileDiff, RepoContext, ReviewState, VcsKind, hash_file};
use anyhow::{Context, Result, ensure};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::Mutex;

/// The right side of a review. A pinned comparison must never fall back to
/// working files, even when the historical path no longer exists locally.
pub(crate) struct ReviewFiles<'a> {
    repo: &'a RepoContext,
    revision: Option<String>,
    batch: Mutex<Option<Batch>>,
}

impl<'a> ReviewFiles<'a> {
    pub(crate) fn for_state(repo: &'a RepoContext, state: &'a ReviewState) -> Self {
        let active_ref = state.active_ref();
        Self::new(repo, state.scope, active_ref.as_deref())
    }

    pub(crate) fn for_revision(repo: &'a RepoContext, revision: Option<String>) -> Self {
        Self {
            repo,
            revision,
            batch: Mutex::new(None),
        }
    }

    pub(super) fn new(repo: &'a RepoContext, scope: DiffScope, reference: Option<&str>) -> Self {
        let revision = match (repo.vcs, scope) {
            (VcsKind::Git, DiffScope::LastCommit) => Some("HEAD".to_owned()),
            (VcsKind::Git, DiffScope::Commit | DiffScope::PullRequest) => {
                let rev = reference.unwrap_or("HEAD");
                Some(rev.split_once("..").map_or(rev, |(_, head)| head).to_owned())
            }
            (VcsKind::Jj, DiffScope::LastCommit) => Some("@-".to_owned()),
            (VcsKind::Jj, DiffScope::Commit) => Some(reference.unwrap_or("@").to_owned()),
            (VcsKind::Jj, DiffScope::PullRequest) => {
                let rev = reference.unwrap_or("@");
                Some(rev.split_once("..").map_or(rev, |(_, head)| head).to_owned())
            }
            _ => None,
        };
        Self {
            repo,
            revision,
            batch: Mutex::new(None),
        }
    }

    fn read<T>(&self, path: &str, read: impl FnOnce(&mut dyn Read) -> io::Result<T>) -> Result<T> {
        let Some(rev) = self.revision.as_deref() else {
            return Ok(read(&mut std::fs::File::open(self.repo.root.join(path))?)?);
        };
        if self.repo.vcs == VcsKind::Jj {
            let bytes = super::read_revision(self.repo, rev, path)?;
            return Ok(read(&mut bytes.as_slice())?);
        }
        // Workers share a single streaming Git process. Only blob reads are
        // serialized; parsing and highlighting stay outside the lock.
        let mut slot = self.batch.lock().unwrap();
        if slot.is_none() {
            *slot = Some(Batch::start(&self.repo.root)?);
        }
        let batch = slot.as_mut().unwrap();
        let result = batch.read(rev, path, read);
        if result.is_err() {
            // Do not interpret a partial body as the next object's header.
            let _ = batch.child.kill();
            slot.take();
        }
        result
    }

    pub(crate) fn bytes(&self, path: &str) -> Result<Vec<u8>> {
        self.read(path, |input| {
            let mut bytes = Vec::new();
            input.read_to_end(&mut bytes)?;
            Ok(bytes)
        })
    }

    pub(crate) fn bytes_capped(&self, path: &str, max_bytes: usize) -> Result<Option<Vec<u8>>> {
        if self.revision.is_none() {
            let full = self.repo.root.join(path);
            if std::fs::metadata(&full)?.len() > max_bytes as u64 {
                return Ok(None);
            }
        }
        self.read(path, |input| {
            let mut out = Vec::new();
            let mut buf = [0u8; 64 * 1024];
            let mut over_cap = false;
            loop {
                match input.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if !over_cap {
                            if out.len().saturating_add(n) > max_bytes {
                                out = Vec::new();
                                over_cap = true;
                            } else {
                                out.extend_from_slice(&buf[..n]);
                            }
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => return Err(err),
                }
            }
            Ok((!over_cap).then_some(out))
        })
    }

    pub(crate) fn hash_and_read_if_small(
        &self,
        path: &str,
        max_bytes: usize,
    ) -> Result<(String, Option<Vec<u8>>)> {
        use sha2::{Digest, Sha256};

        self.read(path, |input| {
            let mut hash = Sha256::new();
            let mut out = Vec::new();
            let mut buf = [0u8; 64 * 1024];
            let mut over_cap = false;
            loop {
                match input.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        hash.update(&buf[..n]);
                        if !over_cap {
                            if out.len().saturating_add(n) > max_bytes {
                                out = Vec::new();
                                over_cap = true;
                            } else {
                                out.extend_from_slice(&buf[..n]);
                            }
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => return Err(err),
                }
            }
            Ok((hex::encode(hash.finalize()), (!over_cap).then_some(out)))
        })
    }

    pub(crate) fn text(&self, path: &str) -> Result<String> {
        Ok(String::from_utf8(self.bytes(path)?)?)
    }

    pub(crate) fn resolve_hash(&self, file: &mut FileDiff) {
        if let Ok(hash) = self.read(&file.path, |input| hash_file(input)) {
            file.file_sha = hash;
        }
    }
}

struct Batch {
    child: Child,
    output: BufReader<ChildStdout>,
}

impl Batch {
    fn start(root: &Path) -> Result<Self> {
        let mut child = Command::new("git")
            .args(["cat-file", "--batch=%(objecttype) %(objectsize)", "-z"])
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let output = BufReader::new(child.stdout.take().unwrap());
        Ok(Self { child, output })
    }

    fn read<T>(
        &mut self,
        rev: &str,
        path: &str,
        read: impl FnOnce(&mut dyn Read) -> io::Result<T>,
    ) -> Result<T> {
        write!(self.child.stdin.as_mut().unwrap(), "{rev}:{path}\0")?;
        let mut header = String::new();
        self.output.read_line(&mut header)?;
        let size: u64 = header
            .trim_end()
            .strip_prefix("blob ")
            .with_context(|| format!("expected Git blob for {rev}:{path}"))?
            .parse()?;
        let mut body = self.output.by_ref().take(size);
        let value = read(&mut body)?;
        ensure!(body.limit() == 0, "incomplete Git object");
        let mut terminator = [0];
        self.output.read_exact(&mut terminator)?;
        ensure!(terminator[0] == b'\n', "invalid Git object terminator");
        Ok(value)
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn selects_pinned_revisions_for_git_and_jujutsu_historical_scopes() {
        let git_repo = RepoContext {
            root: PathBuf::from("/tmp/repo"),
            vcs: VcsKind::Git,
            default_branch: Some("main".into()),
        };
        assert_eq!(
            ReviewFiles::new(&git_repo, DiffScope::Uncommitted, None).revision.as_deref(),
            None
        );
        assert_eq!(
            ReviewFiles::new(&git_repo, DiffScope::LastCommit, None).revision.as_deref(),
            Some("HEAD")
        );
        assert_eq!(
            ReviewFiles::new(&git_repo, DiffScope::Commit, Some("abc123..def456")).revision.as_deref(),
            Some("def456")
        );
        assert_eq!(
            ReviewFiles::new(&git_repo, DiffScope::PullRequest, Some("base111..head222"))
                .revision
                .as_deref(),
            Some("head222")
        );

        let jj_repo = RepoContext {
            root: PathBuf::from("/tmp/jj-repo"),
            vcs: VcsKind::Jj,
            default_branch: None,
        };
        assert_eq!(
            ReviewFiles::new(&jj_repo, DiffScope::Uncommitted, None).revision.as_deref(),
            None
        );
        assert_eq!(
            ReviewFiles::new(&jj_repo, DiffScope::Branch, Some("main")).revision.as_deref(),
            None
        );
        assert_eq!(
            ReviewFiles::new(&jj_repo, DiffScope::LastCommit, None).revision.as_deref(),
            Some("@-")
        );
        assert_eq!(
            ReviewFiles::new(&jj_repo, DiffScope::Commit, Some("kxyz")).revision.as_deref(),
            Some("kxyz")
        );
        assert_eq!(
            ReviewFiles::new(&jj_repo, DiffScope::Commit, None).revision.as_deref(),
            Some("@")
        );
        assert_eq!(
            ReviewFiles::new(&jj_repo, DiffScope::PullRequest, Some("base111..head222"))
                .revision
                .as_deref(),
            Some("head222")
        );
    }
}
