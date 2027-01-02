use crate::model::{
    DiffLineKind, DiffScope, FileDiff, LineDrift, ReplyAuthor, ReviewId, ReviewState, ReviewStatus,
    ReviewThread, RexLink, SymbolChange, ThreadAnchor, ThreadId, ThreadIntent, ThreadReply,
    ThreadStatus, VcsKind,
};
use anyhow::{Context, Result, bail};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn generate_review_id(repo_root: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let mut hasher = Sha256::new();
    hasher.update(repo_root.as_bytes());
    hasher.update(nanos.to_le_bytes());
    hasher.update(seq.to_le_bytes());
    hasher.update(pid.to_le_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("rev_{}", &digest[..8])
}

fn repo_hash(repo_root: &str) -> String {
    let canonical = fs::canonicalize(repo_root)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| repo_root.to_string());
    let mut hasher = Sha256::new();
    hasher.update(canonical.as_bytes());
    let digest = hex::encode(hasher.finalize());
    digest[..16].to_string()
}

fn validate_review_id(review_id: &str) -> Result<()> {
    if review_id.is_empty()
        || review_id.contains('/')
        || review_id.contains('\\')
        || review_id.contains("..")
    {
        bail!("invalid review id: {review_id:?}");
    }
    Ok(())
}

fn set_mode_0600(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("failed to set 0600 permissions on {}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn set_dir_mode_0700(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("failed to set 0700 permissions on {}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct DisplayPrefs {
    #[serde(default)]
    pub hide_tests: bool,
    #[serde(default)]
    pub rail_width: Option<u16>,
}

#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    /// Returns `$XDG_STATE_HOME/rex-scope` or defaults to `~/.local/state/rex-scope`.
    pub fn default_dir() -> Result<PathBuf> {
        if let Some(xdg) = std::env::var_os("XDG_STATE_HOME")
            && !xdg.is_empty()
        {
            return Ok(PathBuf::from(xdg).join("rex-scope"));
        }
        if let Some(home) = std::env::var_os("HOME")
            && !home.is_empty()
        {
            return Ok(PathBuf::from(home)
                .join(".local")
                .join("state")
                .join("rex-scope"));
        }
        bail!("neither XDG_STATE_HOME nor HOME is set");
    }

    pub fn new() -> Result<Self> {
        Ok(Self::with_root(Self::default_dir()?))
    }

    pub fn with_root(root: PathBuf) -> Self {
        Self { root }
    }

    fn repo_dir(&self, repo_root: &str) -> PathBuf {
        self.root.join(repo_hash(repo_root))
    }

    pub(crate) fn display_prefs(&self, root: &str) -> DisplayPrefs {
        let dir = self.repo_dir(root);
        let prefs_path = dir.join(".display-prefs.json");
        if let Ok(raw) = fs::read_to_string(&prefs_path)
            && let Ok(prefs) = serde_json::from_str::<DisplayPrefs>(&raw)
        {
            return prefs;
        }
        DisplayPrefs {
            hide_tests: dir.join(".hide-tests").is_file(),
            rail_width: None,
        }
    }

    fn save_display_prefs(&self, root: &str, prefs: &DisplayPrefs) -> Result<()> {
        let dir = self.repo_dir(root);
        let prefs_path = dir.join(".display-prefs.json");
        let legacy_hide = dir.join(".hide-tests");
        if *prefs == DisplayPrefs::default() {
            for path in [&prefs_path, &legacy_hide] {
                if let Err(err) = fs::remove_file(path)
                    && err.kind() != std::io::ErrorKind::NotFound
                {
                    return Err(err.into());
                }
            }
            return Ok(());
        }
        Self::write_private(&dir, ".display-prefs.json", &serde_json::to_vec_pretty(prefs)?)?;
        if !prefs.hide_tests
            && let Err(err) = fs::remove_file(&legacy_hide)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            return Err(err.into());
        }
        Ok(())
    }

    pub(crate) fn load_resume<T: DeserializeOwned>(&self, root: &str, review_id: &str) -> Option<T> {
        let path = self.repo_dir(root).join(format!(".resume-{review_id}.json"));
        serde_json::from_slice(&fs::read(path).ok()?).ok()
    }

    pub(crate) fn save_resume(&self, root: &str, review_id: &str, resume: &impl Serialize) -> Result<()> {
        let name = format!(".resume-{review_id}.json");
        Self::write_private(&self.repo_dir(root), &name, &serde_json::to_vec(resume)?)
    }

    fn write_private(dir: &Path, name: &str, payload: &[u8]) -> Result<()> {
        fs::create_dir_all(dir)?;
        let _ = set_dir_mode_0700(dir);
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let tmp_path = dir.join(format!(".tmp-prefs-{pid}-{seq}"));
        let write_result = (|| -> Result<()> {
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&tmp_path)?;
            set_mode_0600(&tmp_path)?;
            file.write_all(payload)?;
            Ok(())
        })();
        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        if let Err(err) = fs::rename(&tmp_path, dir.join(name)) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err.into());
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn tests_hidden(&self, root: &str) -> bool {
        self.display_prefs(root).hide_tests
    }

    pub(crate) fn set_tests_hidden(&self, root: &str, hidden: bool) -> Result<()> {
        let mut prefs = self.display_prefs(root);
        prefs.hide_tests = hidden;
        self.save_display_prefs(root, &prefs)
    }

    pub(crate) fn set_rail_width(&self, root: &str, width: Option<u16>) -> Result<()> {
        let mut prefs = self.display_prefs(root);
        prefs.rail_width = width;
        self.save_display_prefs(root, &prefs)
    }

    fn review_path(&self, repo_root: &str, review_id: &str) -> PathBuf {
        self.repo_dir(repo_root).join(format!("{review_id}.json"))
    }

    fn lock_path_for(review_path: &Path) -> PathBuf {
        let file_name = review_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("review.json");
        review_path.with_file_name(format!("{file_name}.lock"))
    }

    fn open_exclusive_lock(review_path: &Path) -> Result<File> {
        if let Some(parent) = review_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create state dir {}", parent.display()))?;
            let _ = set_dir_mode_0700(parent);
        }
        let lock_path = Self::lock_path_for(review_path);
        let lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .with_context(|| format!("failed to open lock file {}", lock_path.display()))?;
        let _ = set_mode_0600(&lock_path);
        lock_file
            .lock()
            .with_context(|| format!("failed to lock {}", lock_path.display()))?;
        Ok(lock_file)
    }

    fn save_unlocked(review_path: &Path, state: &ReviewState) -> Result<()> {
        let parent = review_path
            .parent()
            .context("review path has no parent directory")?;
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create state dir {}", parent.display()))?;
        let _ = set_dir_mode_0700(parent);

        let payload = serde_json::to_vec_pretty(state)
            .context("failed to serialize ReviewState to JSON")?;

        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let tmp_path = parent.join(format!(".tmp-{}-{pid}-{seq}", state.id.as_str()));

        let write_result = (|| -> Result<()> {
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&tmp_path)
                .with_context(|| format!("failed to create temp file {}", tmp_path.display()))?;
            set_mode_0600(&tmp_path)?;
            file.write_all(&payload)?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        if let Err(err) = fs::rename(&tmp_path, review_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err).with_context(|| {
                format!(
                    "failed to atomically rename {} to {}",
                    tmp_path.display(),
                    review_path.display()
                )
            });
        }

        Ok(())
    }

    fn find_review_path(&self, review_id: &str) -> Result<PathBuf> {
        validate_review_id(review_id)?;
        let target_name = format!("{review_id}.json");
        if !self.root.exists() {
            bail!("review not found: {review_id}");
        }

        let direct = self.root.join(&target_name);
        let mut found = direct.is_file().then_some(direct);
        for entry in fs::read_dir(&self.root)
            .with_context(|| format!("failed to read store root {}", self.root.display()))?
        {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                let candidate = entry.path().join(&target_name);
                if candidate.is_file() && found.replace(candidate).is_some() {
                    bail!("ambiguous review id: {review_id} exists in multiple locations");
                }
            }
        }
        found.with_context(|| format!("review not found: {review_id}"))
    }

    pub fn fresh(
        repo_root: &str,
        vcs: VcsKind,
        scope: DiffScope,
        branch: Option<String>,
    ) -> ReviewState {
        let now = unix_now();
        ReviewState {
            id: ReviewId::new(generate_review_id(repo_root)),
            name: None,
            branch,
            status: ReviewStatus::Active,
            vcs,
            repo_root: repo_root.to_string(),
            scope,
            base_ref: None,
            commit_ref: None,
            round: 1,
            snapshots: Vec::new(),
            turn: None,
            rex: RexLink::default(),
            threads: Vec::new(),
            reviewed_hashes: BTreeMap::new(),
            agent_notes: Vec::new(),
            brief: None,
            commit_proposal: None,
            created_at: now,
            updated_at: now,
        }
    }

    pub fn create(&self, state: &ReviewState) -> Result<()> {
        validate_review_id(state.id.as_str())?;
        let path = self.review_path(&state.repo_root, state.id.as_str());
        let _lock = Self::open_exclusive_lock(&path)?;
        if path.try_exists()? {
            bail!("review already exists: {}", state.id);
        }
        Self::save_unlocked(&path, state)
    }

    pub fn active_for_repo(
        &self,
        repo_root: &str,
        branch: Option<&str>,
        scope: Option<DiffScope>,
    ) -> Result<Option<ReviewState>> {
        let mut fallback = None;
        for state in self.list_for_repo(repo_root)? {
            if state.status != ReviewStatus::Active || scope.is_some_and(|s| s != state.scope) {
                continue;
            }
            if state.branch.as_deref() == branch {
                return Ok(Some(state));
            }
            if state.branch.is_none() && fallback.is_none() {
                fallback = Some(state);
            }
        }
        Ok(fallback)
    }

    /// Reuse the newest active review matching the checkout and optional scope.
    pub fn load_or_create(
        &self,
        repo_root: &str,
        vcs: VcsKind,
        branch: Option<String>,
        scope: Option<DiffScope>,
    ) -> Result<ReviewState> {
        if let Some(state) = self.active_for_repo(repo_root, branch.as_deref(), scope)? {
            return Ok(state);
        }
        let state = Self::fresh(repo_root, vcs, scope.unwrap_or_default(), branch);
        self.create(&state)?;
        Ok(state)
    }

    pub fn load_by_id(&self, review_id: &str) -> Result<ReviewState> {
        Self::read_review(&self.find_review_path(review_id)?)
    }

    fn read_review(path: &Path) -> Result<ReviewState> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read review file {}", path.display()))?;
        let state: ReviewState = serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse review file {}", path.display()))?;
        if path.file_stem().and_then(|s| s.to_str()) != Some(state.id.as_str()) {
            bail!("review id does not match {}", path.display());
        }
        Ok(state)
    }

    pub fn list_for_repo(&self, repo_root: &str) -> Result<Vec<ReviewState>> {
        self.list_dirs([self.repo_dir(repo_root)])
    }

    pub fn list_all(&self) -> Result<Vec<ReviewState>> {
        let mut dirs = vec![self.root.clone()];
        if self.root.try_exists()? {
            for entry in fs::read_dir(&self.root)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    dirs.push(entry.path());
                }
            }
        }
        self.list_dirs(dirs)
    }

    fn list_dirs(&self, dirs: impl IntoIterator<Item = PathBuf>) -> Result<Vec<ReviewState>> {
        let mut states = Vec::new();
        for dir in dirs {
            if !dir.try_exists()? {
                continue;
            }
            for entry in fs::read_dir(&dir)
                .with_context(|| format!("failed to read review directory {}", dir.display()))?
            {
                let entry = entry?;
                let path = entry.path();
                if path.extension().is_some_and(|s| s == "json")
                    && !entry.file_name().to_string_lossy().starts_with('.')
                    && entry.file_type()?.is_file()
                    && let Ok(state) = Self::read_review(&path)
                {
                    // updated_at is in Unix seconds. Atomic replacements have finer mtimes.
                    let mtime = entry.metadata().and_then(|m| m.modified()).ok();
                    states.push((state, mtime));
                }
            }
        }
        states.sort_by(|(a, ma), (b, mb)| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| mb.cmp(ma))
                .then_with(|| b.created_at.cmp(&a.created_at))
                .then_with(|| b.id.cmp(&a.id))
        });
        Ok(states.into_iter().map(|(state, _)| state).collect())
    }

    /// Save TUI edits without undoing lifecycle commands from a concurrent CLI.
    pub fn save(&self, state: &ReviewState) -> Result<()> {
        self.mutate(state.id.as_str(), |disk| {
            let mut next = state.clone();
            next.name = disk.name.take();
            next.status = disk.status;
            next.branch = disk.branch.take();
            // Agents publish between watcher events. A stale pane only owns its review edits.
            next.agent_notes = std::mem::take(&mut disk.agent_notes);
            next.brief = disk.brief.take();
            next.turn = disk.turn.take();
            *disk = next;
            Ok(())
        })
    }

    pub fn delete(&self, review_id: &str) -> Result<()> {
        let path = self.find_review_path(review_id)?;
        let _lock = Self::open_exclusive_lock(&path)?;
        Self::read_review(&path)?;
        let _ = fs::remove_file(path.with_file_name(format!(".resume-{review_id}.json")));
        fs::remove_file(&path).with_context(|| format!("failed to delete review {review_id}"))
    }

    /// Holds an exclusive lock across load -> mutate -> save for `review_id`.
    pub fn mutate<F, T>(&self, review_id: &str, f: F) -> Result<T>
    where
        F: FnOnce(&mut ReviewState) -> Result<T>,
    {
        let path = self.find_review_path(review_id)?;
        let _lock = Self::open_exclusive_lock(&path)?;
        let mut state = Self::read_review(&path)?;
        let out = f(&mut state)?;
        state.updated_at = unix_now();
        Self::save_unlocked(&path, &state)?;
        Ok(out)
    }
}

pub fn add_thread(
    state: &mut ReviewState,
    anchor: ThreadAnchor,
    intent: ThreadIntent,
    body: String,
    suggestion: Option<String>,
) -> ThreadId {
    let id = state.next_thread_id();
    let now = unix_now();
    state.threads.push(ReviewThread {
        review_note: None,
        id: id.clone(),
        anchor,
        intent,
        status: ThreadStatus::Draft,
        body,
        suggestion,
        drift: None,
        auto_submit: false,
        round: state.round,
        created_at: now,
        replies: Vec::new(),
    });
    state.updated_at = now;
    id
}

pub fn apply_agent_reply(
    state: &mut ReviewState,
    thread_id: &str,
    status: ThreadStatus,
    message: String,
    file_sha: Option<String>,
) -> Result<()> {
    if !status.can_agent_set() {
        bail!("agent is not permitted to set thread status `{}`", status.label());
    }
    let now = unix_now();
    let round = state.round;
    let thread = state
        .threads
        .iter_mut()
        .find(|t| t.id.as_str() == thread_id)
        .with_context(|| format!("thread not found: {thread_id}"))?;

    thread.status = status;
    thread.replies.push(ThreadReply {
        author: ReplyAuthor::Agent,
        body: message,
        round,
        created_at: now,
        file_sha,
    });
    state.updated_at = now;
    Ok(())
}

pub fn resolve_thread(state: &mut ReviewState, thread_id: &str) -> Result<()> {
    let now = unix_now();
    let thread = state
        .threads
        .iter_mut()
        .find(|t| t.id.as_str() == thread_id)
        .with_context(|| format!("thread not found: {thread_id}"))?;
    thread.status = ThreadStatus::Resolved;
    state.updated_at = now;
    Ok(())
}

pub fn reopen_thread(state: &mut ReviewState, thread_id: &str, note: String) -> Result<()> {
    let now = unix_now();
    let note_for_batch = state.pending_note();
    let round = state.round;
    let thread = state
        .threads
        .iter_mut()
        .find(|t| t.id.as_str() == thread_id)
        .with_context(|| format!("thread not found: {thread_id}"))?;
    thread.status = ThreadStatus::Reopened;
    thread.review_note = note_for_batch;
    if !note.trim().is_empty() {
        thread.replies.push(ThreadReply {
            author: ReplyAuthor::Human,
            body: note,
            round,
            created_at: now,
            file_sha: thread.anchor.file_sha.clone(),
        });
    }
    state.updated_at = now;
    Ok(())
}

pub fn mark_threads_sent(state: &mut ReviewState, ids: &[ThreadId], queued: bool) {
    let target = if queued {
        ThreadStatus::Queued
    } else {
        ThreadStatus::Sent
    };
    let mut changed = false;
    for thread in &mut state.threads {
        if ids.contains(&thread.id) {
            thread.status = target;
            if !queued {
                thread.auto_submit = false;
            }
            changed = true;
        }
    }
    if changed {
        state.updated_at = unix_now();
    }
}

pub fn mark_threads_queued(state: &mut ReviewState, ids: &[ThreadId], auto_submit: bool) {
    let mut changed = false;
    for thread in &mut state.threads {
        if ids.contains(&thread.id) {
            thread.status = ThreadStatus::Queued;
            thread.auto_submit = auto_submit;
            changed = true;
        }
    }
    if changed {
        state.updated_at = unix_now();
    }
}

/// Atomically claims matching `Queued` threads by transitioning them to `Sent`,
/// returning snapshots of the claimed threads (with their original `auto_submit` flags).
/// Call inside `Store::mutate` so concurrent flushers cannot double-send the same thread.
pub fn claim_queued_threads(
    state: &mut ReviewState,
    only_ids: Option<&[ThreadId]>,
) -> Vec<ReviewThread> {
    let mut claimed = Vec::new();
    for thread in &mut state.threads {
        if thread.status != ThreadStatus::Queued {
            continue;
        }
        if let Some(filter) = only_ids
            && !filter.contains(&thread.id)
        {
            continue;
        }
        claimed.push(thread.clone());
        thread.status = ThreadStatus::Sent;
        thread.auto_submit = false;
    }
    if !claimed.is_empty() {
        state.updated_at = unix_now();
    }
    claimed
}

/// Restores previously claimed threads back to `Queued` (preserving `auto_submit`) if
/// delivery to the Rex agent pane failed.
pub fn restore_claimed_threads_to_queued(state: &mut ReviewState, claimed: &[ReviewThread]) {
    let mut changed = false;
    for orig in claimed {
        if let Some(thread) = state.threads.iter_mut().find(|t| t.id == orig.id)
            && thread.status == ThreadStatus::Sent
        {
            thread.status = ThreadStatus::Queued;
            thread.auto_submit = orig.auto_submit;
            changed = true;
        }
    }
    if changed {
        state.updated_at = unix_now();
    }
}

const NEARBY_LINE_DISTANCE: u32 = 10;

fn find_snippet_in_diff(
    diff: &FileDiff,
    snippet: &str,
    preferred_start: u32,
    bounds: Option<(u32, u32)>,
) -> Option<(u32, u32)> {
    let needle: Vec<&str> = snippet.lines().map(str::trim).collect();
    if needle.is_empty() || needle.iter().all(|l| l.is_empty()) {
        return None;
    }

    let mut best: Option<(u32, u32, u32)> = None; // (distance, start_line, end_line)
    for hunk in &diff.hunks {
        let new_lines: Vec<(u32, &str)> = hunk
            .lines
            .iter()
            .filter_map(|l| l.new_line.map(|n| (n, l.text.trim())))
            .collect();
        if new_lines.len() < needle.len() {
            continue;
        }
        for window in new_lines.windows(needle.len()) {
            let start_ln = window[0].0;
            let end_ln = window[needle.len() - 1].0;
            if let Some((lo, hi)) = bounds
                && (start_ln < lo || end_ln > hi)
            {
                continue;
            }
            if window.iter().zip(needle.iter()).all(|((_, t), n)| t == n) {
                let dist = start_ln.abs_diff(preferred_start);
                if best.is_none_or(|(best_dist, _, _)| dist < best_dist) {
                    best = Some((dist, start_ln, end_ln));
                }
            }
        }
    }

    best.map(|(_, s, e)| (s, e))
}

fn collect_changed_positions(diff: &FileDiff) -> Vec<u32> {
    let mut positions = Vec::new();
    for hunk in &diff.hunks {
        let mut cursor = hunk.new_start;
        for line in &hunk.lines {
            match line.kind {
                DiffLineKind::Context => {
                    if let Some(nl) = line.new_line {
                        cursor = nl + 1;
                    }
                }
                DiffLineKind::Add => {
                    if let Some(nl) = line.new_line {
                        positions.push(nl);
                        cursor = nl + 1;
                    }
                }
                DiffLineKind::Delete => {
                    positions.push(cursor.max(1));
                }
            }
        }
    }
    positions
}

/// Updates each thread's `drift` against `diffs` and re-anchors `start_line`/`end_line`
/// when `anchor.symbol_path` matches a moved symbol or `anchor.snippet` is found nearby.
pub fn recompute_drift(state: &mut ReviewState, diffs: &[FileDiff]) {
    if state.threads.is_empty() {
        return;
    }
    let mut diff_by_path: std::collections::HashMap<&str, usize> =
        std::collections::HashMap::with_capacity(diffs.len());
    for (idx, d) in diffs.iter().enumerate() {
        diff_by_path.insert(d.path.as_str(), idx);
        if let Some(old) = d.old_path.as_deref() {
            diff_by_path.entry(old).or_insert(idx);
        }
    }
    let mut changed_positions_cache: std::collections::HashMap<usize, Vec<u32>> =
        std::collections::HashMap::new();

    for thread in &mut state.threads {
        let Some(&diff_idx) = diff_by_path.get(thread.anchor.file.as_str()) else {
            if thread.drift != Some(LineDrift::AppliedLocally) {
                thread.drift = Some(LineDrift::NoChange);
            }
            continue;
        };
        let diff = &diffs[diff_idx];

        if let Some(ref anchor_sha) = thread.anchor.file_sha
            && !diff.file_sha.is_empty()
            && anchor_sha == &diff.file_sha
        {
            if thread.drift != Some(LineDrift::AppliedLocally) {
                thread.drift = Some(LineDrift::NoChange);
            }
            continue;
        }

        match thread.anchor.kind {
            crate::model::AnchorKind::File => {
                thread.anchor.file.clone_from(&diff.path);
                thread.drift = Some(LineDrift::FileChanged);
                continue;
            }
            crate::model::AnchorKind::Hunk => {
                thread.anchor.file.clone_from(&diff.path);
                thread.drift = Some(if diff.hunks.iter().any(|h| h.hash == thread.anchor.hunk_hash) {
                    LineDrift::NoChange
                } else {
                    LineDrift::LinesChanged
                });
                continue;
            }
            crate::model::AnchorKind::Lines => {}
        }

        let orig_span = thread
            .anchor
            .end_line
            .saturating_sub(thread.anchor.start_line);

        // 1. Re-anchor via moved symbol (and snippet inside that symbol if available). A symbol
        // removed from a surviving file has old line numbers, which cannot place the thread.
        let matched_symbol = thread.anchor.symbol_path.as_deref().and_then(|sym_path| {
            diff.symbols
                .iter()
                .find(|s| s.id == sym_path && (diff.status == crate::model::FileStatus::Deleted || !s.is_removed()))
        });

        let mut reanchored = false;
        if let Some(sym) = matched_symbol {
            if let Some((s, e)) = find_snippet_in_diff(
                diff,
                &thread.anchor.snippet,
                thread.anchor.start_line,
                Some((sym.start_line, sym.end_line)),
            ) {
                thread.anchor.start_line = s;
                thread.anchor.end_line = e;
                reanchored = true;
            } else if thread.anchor.start_line < sym.start_line
                || thread.anchor.end_line > sym.end_line
            {
                thread.anchor.start_line = sym.start_line;
                thread.anchor.end_line = sym
                    .start_line
                    .saturating_add(orig_span)
                    .min(sym.end_line);
                reanchored = true;
            }
        }

        // 2. Fallback: re-anchor by locating snippet in diff hunks.
        if !reanchored
            && let Some((s, e)) =
                find_snippet_in_diff(diff, &thread.anchor.snippet, thread.anchor.start_line, None)
        {
            thread.anchor.start_line = s;
            thread.anchor.end_line = e;
        }

        // 3. Classify drift based on proximity of changed lines to the (possibly re-anchored) range.
        let start = thread.anchor.start_line;
        let end = thread.anchor.end_line;
        let changed_positions = changed_positions_cache
            .entry(diff_idx)
            .or_insert_with(|| collect_changed_positions(diff));

        let lines_overlap = changed_positions.iter().any(|&p| p >= start && p <= end);
        let changed_nearby = changed_positions.iter().any(|&p| {
            p >= start.saturating_sub(NEARBY_LINE_DISTANCE)
                && p <= end.saturating_add(NEARBY_LINE_DISTANCE)
        }) || matched_symbol.is_some_and(|s| s.change != SymbolChange::Unchanged);

        let hunk_unchanged = !thread.anchor.hunk_hash.is_empty()
            && diff.hunks.iter().any(|h| h.hash == thread.anchor.hunk_hash);

        thread.drift = if lines_overlap {
            Some(LineDrift::LinesChanged)
        } else if changed_nearby {
            Some(LineDrift::ChangedNearby)
        } else if hunk_unchanged && thread.anchor.file_sha.is_none() {
            Some(LineDrift::NoChange)
        } else {
            Some(LineDrift::FileChanged)
        };
    }
}

/// Whether `current`, the lines now at the anchored range, are the code the reviewer selected.
fn anchor_matches(anchor: &crate::model::ThreadAnchor, content: &str, current: &[&str]) -> bool {
    let same = |a: &str, b: &str| a.trim_end() == b.trim_end();
    let selected: Vec<&str> = anchor.snippet.split('\n').collect();
    if selected.len() == current.len() && selected.iter().zip(current).all(|(a, b)| same(a, b)) {
        return true;
    }
    // A symbol keeps only its signature, a long range only its first lines, and a range over a
    // replaced block also holds the deleted lines. Trust those only while the file is unchanged.
    let unchanged = anchor.file_sha.as_deref()
        == Some(hex::encode(Sha256::digest(content.as_bytes())).as_str());
    unchanged
        && current.first().is_some_and(|first| {
            selected.iter().any(|line| same(line, first))
                || (current.len() > 1
                    && !selected[0].is_empty()
                    && first.trim_start().starts_with(selected[0]))
                || first.trim() == selected[0]
        })
}

/// Replaces the anchored 1-indexed inclusive line range in the working-tree file
/// with `thread.suggestion` atomically.
pub fn apply_suggestion_to_file(repo_root: &Path, thread: &ReviewThread) -> Result<()> {
    if thread.anchor.kind != crate::model::AnchorKind::Lines {
        bail!("Local suggestions require a line selection");
    }
    let Some(suggestion) = thread.suggestion.as_deref() else {
        bail!("thread {} has no suggestion to apply", thread.id);
    };
    if thread.anchor.start_line == 0 || thread.anchor.end_line < thread.anchor.start_line {
        bail!(
            "invalid anchor line range {}..={}",
            thread.anchor.start_line,
            thread.anchor.end_line
        );
    }

    let full_path = repo_root.join(&thread.anchor.file);
    let content = fs::read_to_string(&full_path)
        .with_context(|| format!("failed to read target file {}", full_path.display()))?;
    let existing_perms = fs::metadata(&full_path).ok().map(|m| m.permissions());

    let had_trailing_newline = content.ends_with('\n');
    let line_ending = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };

    let mut lines: Vec<&str> = content.lines().collect();
    let start_idx = (thread.anchor.start_line - 1) as usize;
    let end_idx = thread.anchor.end_line as usize;
    if end_idx > lines.len() {
        bail!(
            "anchor range {}..={} exceeds file line count ({})",
            thread.anchor.start_line,
            thread.anchor.end_line,
            lines.len()
        );
    }

    if !anchor_matches(&thread.anchor, &content, &lines[start_idx..end_idx]) {
        bail!(
            "{} no longer contains the code this suggestion replaces",
            thread.anchor.location()
        );
    }

    let replacement: Vec<&str> = if suggestion.is_empty() {
        Vec::new()
    } else {
        suggestion.lines().collect()
    };
    lines.splice(start_idx..end_idx, replacement);

    let mut new_content = lines.join(line_ending);
    if had_trailing_newline && !lines.is_empty() {
        new_content.push_str(line_ending);
    }

    let parent = full_path
        .parent()
        .context("target file has no parent directory")?;
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp_path = parent.join(format!(".rex-scope-apply-{pid}-{seq}.tmp"));

    let write_res = (|| -> Result<()> {
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp_path)?;
        f.write_all(new_content.as_bytes())?;
        f.sync_all()?;
        if let Some(perms) = existing_perms {
            let _ = fs::set_permissions(&tmp_path, perms);
        }
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, &full_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err).with_context(|| {
            format!("failed to replace {} with applied suggestion", full_path.display())
        });
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DiffHunk, DiffLine, FileImportance, FileStatus, SymbolNode};
    use tempfile::TempDir;

    fn sample_anchor(file: &str, symbol_path: Option<&str>, start: u32, end: u32) -> ThreadAnchor {
        ThreadAnchor {
            kind: crate::model::AnchorKind::Lines,
            file: file.to_string(),
            symbol_path: symbol_path.map(str::to_string),
            start_line: start,
            end_line: end,
            hunk_hash: "hunk-abc".to_string(),
            snippet: "let x = compute();".to_string(),
            file_sha: Some("sha-old".to_string()),
        }
    }

    #[test]
    fn store_atomic_save_0600_load_or_create_and_mutate() {
        let tmp = TempDir::new().unwrap();
        let store = Store::with_root(tmp.path().to_path_buf());
        let repo = "/tmp/example-repo";

        let created = store
            .load_or_create(repo, VcsKind::Git, None, Some(DiffScope::Uncommitted))
            .unwrap();
        assert!(created.id.as_str().starts_with("rev_"));
        assert_eq!(created.id.as_str().len(), 12);

        // Reuses latest active review for the same repo root
        let reused = store
            .load_or_create(repo, VcsKind::Git, None, None)
            .unwrap();
        assert_eq!(reused.id, created.id);

        // Verify 0600 permissions on unix
        #[cfg(unix)]
        {
            let file_path = store.review_path(repo, created.id.as_str());
            let mode = fs::metadata(&file_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Mutate under exclusive lock
        let tid = store
            .mutate(created.id.as_str(), |st| {
                Ok(add_thread(
                    st,
                    sample_anchor("src/lib.rs", Some("foo"), 10, 12),
                    ThreadIntent::Fix,
                    "handle error".into(),
                    None,
                ))
            })
            .unwrap();
        assert_eq!(tid, ThreadId::from_index(1));

        let loaded = store.load_by_id(created.id.as_str()).unwrap();
        assert_eq!(loaded.threads.len(), 1);
        assert_eq!(loaded.threads[0].status, ThreadStatus::Draft);

        let listed = store.list_for_repo(repo).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, created.id);
    }

    #[test]
    fn duplicate_ids_cannot_delete_the_wrong_review() {
        let tmp = TempDir::new().unwrap();
        let store = Store::with_root(tmp.path().into());
        let mut state = Store::fresh("/a", VcsKind::Git, DiffScope::Uncommitted, None);
        store.create(&state).unwrap();
        state.repo_root = "/b".into();
        store.create(&state).unwrap();
        assert!(store.delete(state.id.as_str()).is_err());
        assert_eq!(store.list_all().unwrap().len(), 2);
    }

    #[test]
    fn stale_save_preserves_lifecycle_edits_and_cannot_restore_deleted_reviews() {
        let tmp = TempDir::new().unwrap();
        let store = Store::with_root(tmp.path().to_path_buf());
        let mut stale = store
            .load_or_create("repo", VcsKind::Git, None, None)
            .unwrap();
        let id = stale.id.as_str();
        store
            .mutate(id, |state| {
                state.name = Some("renamed".into());
                state.agent_notes.push(crate::model::AgentNote {
                    id: "N1".into(),
                    anchor: sample_anchor("a.rs", None, 3, 3),
                    body: "Removed a redundant check".into(),
                    kind: crate::model::NoteKind::Rationale,
                    dismissed: false,
                });
                state.brief = Some(crate::model::ReviewBrief {
                    summary: "Review the parser first".into(),
                    steps: vec![],
                    annotations: vec![],
                    risks: vec![],
                    checks_run: vec![],
                    updated_at: 1,
                });
                state.status = ReviewStatus::Archived;
                Ok(())
            })
            .unwrap();
        stale.round += 1;
        store.save(&stale).unwrap();
        let saved = store.load_by_id(id).unwrap();
        assert_eq!(saved.name.as_deref(), Some("renamed"));
        assert_eq!(saved.agent_notes[0].id, "N1");
        assert_eq!(saved.brief.unwrap().summary, "Review the parser first");
        assert_eq!(saved.status, ReviewStatus::Archived);
        assert_eq!(saved.round, stale.round);
        store.delete(id).unwrap();
        assert!(store.save(&stale).is_err());
        assert!(store.list_all().unwrap().is_empty());
    }

    #[test]
    fn thread_lifecycle_helpers() {
        let tmp = TempDir::new().unwrap();
        let store = Store::with_root(tmp.path().to_path_buf());
        let mut state = store
            .load_or_create(
                "/tmp/repo-lifecycle",
                VcsKind::Git,
                None,
                Some(DiffScope::Uncommitted),
            )
            .unwrap();

        let t1 = add_thread(
            &mut state,
            sample_anchor("src/a.rs", None, 1, 2),
            ThreadIntent::Fix,
            "fix bug".into(),
            None,
        );
        mark_threads_sent(&mut state, std::slice::from_ref(&t1), true);
        assert_eq!(state.threads[0].status, ThreadStatus::Queued);
        mark_threads_sent(&mut state, std::slice::from_ref(&t1), false);
        assert_eq!(state.threads[0].status, ThreadStatus::Sent);

        // Agent cannot set Resolved or Draft
        assert!(
            apply_agent_reply(&mut state, t1.as_str(), ThreadStatus::Resolved, "done".into(), None)
                .is_err()
        );
        assert!(
            apply_agent_reply(&mut state, t1.as_str(), ThreadStatus::Draft, "no".into(), None)
                .is_err()
        );

        // Agent can set Addressed
        apply_agent_reply(
            &mut state,
            t1.as_str(),
            ThreadStatus::Addressed,
            "fixed it".into(),
            Some("sha-new".into()),
        )
        .unwrap();
        assert_eq!(state.threads[0].status, ThreadStatus::Addressed);
        assert_eq!(state.threads[0].replies.len(), 1);
        assert_eq!(state.threads[0].replies[0].author, ReplyAuthor::Agent);

        reopen_thread(&mut state, t1.as_str(), "still broken on edge case".into()).unwrap();
        assert_eq!(state.threads[0].status, ThreadStatus::Reopened);
        assert_eq!(state.threads[0].replies.len(), 2);
        assert_eq!(state.threads[0].replies[1].author, ReplyAuthor::Human);

        resolve_thread(&mut state, t1.as_str()).unwrap();
        assert_eq!(state.threads[0].status, ThreadStatus::Resolved);
    }

    #[test]
    fn recompute_drift_reanchors_moved_symbol_and_snippet() {
        let tmp = TempDir::new().unwrap();
        let store = Store::with_root(tmp.path().to_path_buf());
        let mut state = store
            .load_or_create(
                "/tmp/repo-drift",
                VcsKind::Git,
                None,
                Some(DiffScope::Uncommitted),
            )
            .unwrap();

        // Thread 1: anchored to symbol `worker` originally at lines 10..11, which moved to 40..44 with snippet at 42
        add_thread(
            &mut state,
            sample_anchor("src/lib.rs", Some("worker"), 10, 10),
            ThreadIntent::Fix,
            "check compute".into(),
            None,
        );
        // Thread 2: anchored to lines 5..6 where lines directly changed
        add_thread(
            &mut state,
            ThreadAnchor {
                kind: crate::model::AnchorKind::Lines,
                file: "src/lib.rs".into(),
                symbol_path: None,
                start_line: 5,
                end_line: 6,
                hunk_hash: "old-h".into(),
                snippet: "old_code();".into(),
                file_sha: Some("sha-old".into()),
            },
            ThreadIntent::Fix,
            "edited line".into(),
            None,
        );
        // Thread 3: unchanged file
        add_thread(
            &mut state,
            sample_anchor("src/untouched.rs", None, 1, 1),
            ThreadIntent::Question,
            "why?".into(),
            None,
        );

        let diffs = vec![FileDiff {
            path: "src/lib.rs".into(),
            old_path: None,
            status: FileStatus::Modified,
            importance: FileImportance::Core,
            muted: false,
            binary: false,
            added: 2,
            deleted: 1,
            file_sha: "sha-new".into(),
            hunks: vec![
                DiffHunk {
                    header: "@@ -5,2 +5,2 @@".into(),
                    old_start: 5,
                    old_count: 2,
                    new_start: 5,
                    new_count: 2,
                    hash: "new-h1".into(),
                    lines: vec![
                        DiffLine {
                            kind: DiffLineKind::Delete,
                            old_line: Some(5),
                            new_line: None,
                            text: "old_code();".into(),
                        },
                        DiffLine {
                            kind: DiffLineKind::Add,
                            old_line: None,
                            new_line: Some(5),
                            text: "new_code();".into(),
                        },
                    ],
                },
                DiffHunk {
                    header: "@@ -10,3 +40,3 @@".into(),
                    old_start: 10,
                    old_count: 3,
                    new_start: 40,
                    new_count: 3,
                    hash: "new-h2".into(),
                    lines: vec![
                        DiffLine {
                            kind: DiffLineKind::Context,
                            old_line: Some(10),
                            new_line: Some(40),
                            text: "fn worker() {".into(),
                        },
                        DiffLine {
                            kind: DiffLineKind::Context,
                            old_line: Some(11),
                            new_line: Some(41),
                            text: "    let a = 1;".into(),
                        },
                        DiffLine {
                            kind: DiffLineKind::Context,
                            old_line: Some(12),
                            new_line: Some(42),
                            text: "    let x = compute();".into(),
                        },
                    ],
                },
            ],
            symbols: vec![SymbolNode {
                id: "worker".into(),
                kind: "fn".into(),
                name: "worker".into(),
                signature: "fn worker()".into(),
                start_line: 40,
                end_line: 44,
                depth: 0,
                change: SymbolChange::Unchanged,
                added: 0,
                deleted: 0,
                span_hash: "sym-sha".into(),
            }],
        }];

        recompute_drift(&mut state, &diffs);

        // Thread 1 re-anchored to line 42 inside moved symbol `worker`, file changed elsewhere
        assert_eq!(state.threads[0].anchor.start_line, 42);
        assert_eq!(state.threads[0].anchor.end_line, 42);
        assert_eq!(state.threads[0].drift, Some(LineDrift::FileChanged));

        // Thread 2 directly overlapped by changed line 5
        assert_eq!(state.threads[1].drift, Some(LineDrift::LinesChanged));

        // Thread 3 file not in diffs -> NoChange
        assert_eq!(state.threads[2].drift, Some(LineDrift::NoChange));
    }

    #[test]
    fn apply_suggestion_replaces_exact_range() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("src/demo.rs");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "line1\nold2\nold3\nline4\n").unwrap();

        let thread = ReviewThread {
            review_note: None,
            id: ThreadId::from_index(1),
            anchor: ThreadAnchor {
                kind: crate::model::AnchorKind::Lines,
                file: "src/demo.rs".into(),
                symbol_path: None,
                start_line: 2,
                end_line: 3,
                hunk_hash: "h".into(),
                snippet: "old2\nold3".into(),
                file_sha: None,
            },
            intent: ThreadIntent::Suggestion,
            status: ThreadStatus::Draft,
            body: "simplify".into(),
            suggestion: Some("new2\nnew3a\nnew3b".into()),
            drift: None,
            auto_submit: false,
            round: 1,
            created_at: 0,
            replies: Vec::new(),
        };

        apply_suggestion_to_file(dir.path(), &thread).unwrap();
        let updated = fs::read_to_string(&file).unwrap();
        assert_eq!(updated, "line1\nnew2\nnew3a\nnew3b\nline4\n");

        // Deleting lines with empty suggestion
        let mut del_thread = thread.clone();
        del_thread.anchor.start_line = 2;
        del_thread.anchor.end_line = 4;
        del_thread.suggestion = Some(String::new());
        del_thread.anchor.snippet = "new2\nnew3a\nnew3b".into();
        apply_suggestion_to_file(dir.path(), &del_thread).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "line1\nline4\n");

        // Out-of-bounds range returns error
        let mut bad_thread = thread;
        bad_thread.anchor.start_line = 10;
        bad_thread.anchor.end_line = 12;
        assert!(apply_suggestion_to_file(dir.path(), &bad_thread).is_err());
    }

    #[test]
    fn apply_suggestion_refuses_code_that_changed_since_it_was_selected() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("demo.rs");
        let original = "fn a() {\n    1\n}\nfn b() {\n    2\n}\n";
        let apply = |content: &str, range: (u32, u32), snippet: &str| {
            fs::write(&file, content).unwrap();
            let mut state = Store::fresh("/repo", VcsKind::Git, DiffScope::Uncommitted, None);
            let mut anchor = sample_anchor("demo.rs", None, range.0, range.1);
            anchor.snippet = snippet.into();
            anchor.file_sha = Some(hex::encode(Sha256::digest(original)));
            add_thread(
                &mut state,
                anchor,
                ThreadIntent::Suggestion,
                "swap".into(),
                Some("NEW".into()),
            );
            let result = apply_suggestion_to_file(dir.path(), &state.threads[0]);
            (result.is_ok(), fs::read_to_string(&file).unwrap())
        };

        // The same line number now holds unrelated code.
        let rewritten = "use std::fs;\nconst KEEP: u8 = 1;\n";
        assert_eq!(apply(rewritten, (2, 2), "    1"), (false, rewritten.into()));
        // The line is intact although the rest of the file changed.
        let edited = "fn a() {\n    1\n}\n// more\n";
        assert_eq!(
            apply(edited, (2, 2), "    1"),
            (true, "fn a() {\nNEW\n}\n// more\n".into())
        );
        // A symbol stores only its signature, so an edited body must also be refused.
        assert_eq!(
            apply(original, (1, 3), "fn a()"),
            (true, "NEW\nfn b() {\n    2\n}\n".into())
        );
        let new_body = original.replace("    1", "    compute()");
        assert_eq!(apply(&new_body, (1, 3), "fn a()"), (false, new_body.clone()));
        // A deleted line's old number points at other code in the new file.
        assert_eq!(apply(original, (5, 5), "    old()"), (false, original.into()));
        // A replaced block also selects the deleted line.
        assert_eq!(
            apply(original, (5, 5), "    old()\n    2"),
            (true, "fn a() {\n    1\n}\nfn b() {\nNEW\n}\n".into())
        );
    }

    #[test]
    fn recompute_drift_changed_nearby_and_concurrent_mutate() {
        let tmp = TempDir::new().unwrap();
        let store = Store::with_root(tmp.path().to_path_buf());
        let review = store
            .load_or_create(
                "/tmp/repo-concurrent",
                VcsKind::Git,
                None,
                Some(DiffScope::Uncommitted),
            )
            .unwrap();

        // Spawn 8 threads mutating the same review concurrently under the file lock
        let mut handles = Vec::new();
        for i in 0..8 {
            let store_clone = store.clone();
            let id = review.id.as_str().to_string();
            handles.push(std::thread::spawn(move || {
                store_clone
                    .mutate(&id, |st| {
                        add_thread(
                            st,
                            sample_anchor("src/lib.rs", None, 20 + i, 20 + i),
                            ThreadIntent::Nit,
                            format!("comment {i}"),
                            None,
                        );
                        Ok(())
                    })
                    .unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        let mut loaded = store.load_by_id(review.id.as_str()).unwrap();
        assert_eq!(loaded.threads.len(), 8);

        // Edit at line 15 is within 10 lines of line 20..25 -> ChangedNearby
        let diff = FileDiff {
            path: "src/lib.rs".into(),
            old_path: None,
            status: FileStatus::Modified,
            importance: FileImportance::Core,
            muted: false,
            binary: false,
            added: 1,
            deleted: 0,
            file_sha: "sha-updated".into(),
            hunks: vec![DiffHunk {
                header: "@@ -15,1 +15,2 @@".into(),
                old_start: 15,
                old_count: 1,
                new_start: 15,
                new_count: 2,
                hash: "h-nearby".into(),
                lines: vec![
                    DiffLine {
                        kind: DiffLineKind::Context,
                        old_line: Some(15),
                        new_line: Some(15),
                        text: "fn before() {}".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Add,
                        old_line: None,
                        new_line: Some(16),
                        text: "let nearby = true;".into(),
                    },
                ],
            }],
            symbols: Vec::new(),
        };

        recompute_drift(&mut loaded, &[diff]);
        assert!(loaded
            .threads
            .iter()
            .any(|t| t.anchor.start_line == 20 && t.drift == Some(LineDrift::ChangedNearby)));
    }

    #[test]
    fn queued_auto_submit_claim_is_atomic_and_restorable() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::with_root(tmp.path().to_path_buf());
        let mut state = store
            .load_or_create(
                "/tmp/repo-claim",
                VcsKind::Git,
                None,
                Some(DiffScope::Uncommitted),
            )
            .unwrap();

        let anchor = ThreadAnchor {
            kind: crate::model::AnchorKind::Lines,
            file: "src/lib.rs".into(),
            symbol_path: Some("foo".into()),
            start_line: 10,
            end_line: 12,
            hunk_hash: "h1".into(),
            snippet: "fn foo() {}".into(),
            file_sha: Some("sha1".into()),
        };
        let t_explain = add_thread(
            &mut state,
            anchor.clone(),
            ThreadIntent::Explain,
            "Explain this code.".into(),
            None,
        );
        let t_paste = add_thread(
            &mut state,
            anchor,
            ThreadIntent::Fix,
            "Manual paste draft.".into(),
            None,
        );
        mark_threads_queued(&mut state, std::slice::from_ref(&t_explain), true);
        mark_threads_queued(&mut state, std::slice::from_ref(&t_paste), false);
        store.save(&state).unwrap();

        assert!(state.threads[0].wants_auto_submit());
        assert!(!state.threads[1].wants_auto_submit());

        // First claim captures t_explain; second claim sees nothing (no duplicate send).
        let first = store
            .mutate(state.id.as_str(), |st| {
                Ok(claim_queued_threads(st, Some(std::slice::from_ref(&t_explain))))
            })
            .unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].id, t_explain);
        assert!(first[0].auto_submit);

        let second = store
            .mutate(state.id.as_str(), |st| {
                Ok(claim_queued_threads(st, Some(std::slice::from_ref(&t_explain))))
            })
            .unwrap();
        assert!(second.is_empty(), "concurrent claim must not duplicate-claim");

        // Rollback on transient send failure restores Queued + auto_submit.
        store
            .mutate(state.id.as_str(), |st| {
                restore_claimed_threads_to_queued(st, &first);
                Ok(())
            })
            .unwrap();
        let reloaded = store.load_by_id(state.id.as_str()).unwrap();
        let restored = reloaded.threads.iter().find(|t| t.id == t_explain).unwrap();
        assert_eq!(restored.status, ThreadStatus::Queued);
        assert!(restored.auto_submit);
    }
}
