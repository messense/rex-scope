use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ReviewId(pub String);

impl ReviewId {
    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ReviewId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ThreadId(pub String);

impl ThreadId {
    pub fn from_index(n: u32) -> Self {
        Self(format!("T{n}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ThreadId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VcsKind {
    Git,
    Jj,
}

impl fmt::Display for VcsKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Git => f.write_str("git"),
            Self::Jj => f.write_str("jj"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DiffScope {
    #[default]
    Uncommitted,
    Branch,
    LastCommit,
    Commit,
    LastTurn,
    Interdiff,
    PullRequest,
}

impl DiffScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::Uncommitted => "uncommitted",
            Self::Branch => "branch",
            Self::LastCommit => "last-commit",
            Self::Commit => "commit",
            Self::LastTurn => "last-turn",
            Self::Interdiff => "interdiff",
            Self::PullRequest => "pull-request",
        }
    }

    pub fn next(self, has_interdiff: bool) -> Self {
        match self {
            Self::Uncommitted => Self::Branch,
            Self::Branch => Self::LastCommit,
            Self::LastCommit | Self::Commit => Self::LastTurn,
            Self::LastTurn => {
                if has_interdiff {
                    Self::Interdiff
                } else {
                    Self::Uncommitted
                }
            }
            Self::Interdiff | Self::PullRequest => Self::Uncommitted,
        }
    }

    pub fn prev(self, has_interdiff: bool) -> Self {
        match self {
            Self::Uncommitted => {
                if has_interdiff {
                    Self::Interdiff
                } else {
                    Self::LastTurn
                }
            }
            Self::Branch => Self::Uncommitted,
            Self::LastCommit | Self::Commit => Self::Branch,
            Self::LastTurn => Self::LastCommit,
            Self::Interdiff | Self::PullRequest => Self::LastTurn,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrScopeRef {
    pub number: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    pub base_ref: String,
    pub head_ref: String,
    pub base_sha: String,
    pub head_sha: String,
    pub local_base_ref: String,
    pub local_head_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reviewed_head_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reviewed_base_sha: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadIntent {
    Fix,
    Question,
    Explain,
    Suggestion,
    Nit,
}

impl ThreadIntent {
    pub fn label(self) -> &'static str {
        match self {
            Self::Fix => "fix",
            Self::Question => "question",
            Self::Explain => "explain",
            Self::Suggestion => "suggestion",
            Self::Nit => "nit",
        }
    }

    pub fn is_read_only(self) -> bool {
        matches!(self, Self::Question | Self::Explain)
    }

    pub fn cycle(self) -> Self {
        match self {
            Self::Fix => Self::Question,
            Self::Question => Self::Explain,
            Self::Explain => Self::Suggestion,
            Self::Suggestion => Self::Nit,
            Self::Nit => Self::Fix,
        }
    }

    pub fn cycle_prev(self) -> Self {
        match self {
            Self::Fix => Self::Nit,
            Self::Question => Self::Fix,
            Self::Explain => Self::Question,
            Self::Suggestion => Self::Explain,
            Self::Nit => Self::Suggestion,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Approve,
    ApproveWithNotes,
    RequestChanges,
}

impl ReviewVerdict {
    pub fn label(self) -> &'static str {
        match self {
            Self::Approve => "Approve",
            Self::ApproveWithNotes => "Approve with notes",
            Self::RequestChanges => "Request changes",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::ApproveWithNotes => "approve_with_notes",
            Self::RequestChanges => "request_changes",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "approve" | "approved" => Some(Self::Approve),
            "approve_with_notes" | "approve_notes" | "notes" => Some(Self::ApproveWithNotes),
            "request_changes" | "changes" | "reject" => Some(Self::RequestChanges),
            _ => None,
        }
    }

    pub fn sentence(self) -> &'static str {
        match self {
            Self::Approve => "Verdict: Approve — looks good to proceed.",
            Self::ApproveWithNotes => {
                "Verdict: Approve with notes — proceed while taking these notes into account."
            }
            Self::RequestChanges => {
                "Verdict: Request changes — please revise according to the feedback below before proceeding."
            }
        }
    }

    pub fn cycle(current: Option<Self>) -> Option<Self> {
        match current {
            None => Some(Self::Approve),
            Some(Self::Approve) => Some(Self::ApproveWithNotes),
            Some(Self::ApproveWithNotes) => Some(Self::RequestChanges),
            Some(Self::RequestChanges) => None,
        }
    }

    pub fn cycle_prev(current: Option<Self>) -> Option<Self> {
        match current {
            None => Some(Self::RequestChanges),
            Some(Self::RequestChanges) => Some(Self::ApproveWithNotes),
            Some(Self::ApproveWithNotes) => Some(Self::Approve),
            Some(Self::Approve) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    Draft,
    Queued,
    Sent,
    InProgress,
    Addressed,
    Explained,
    NeedsHuman,
    Resolved,
    Reopened,
}

impl ThreadStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Queued => "queued",
            Self::Sent => "sent",
            Self::InProgress => "in_progress",
            Self::Addressed => "addressed",
            Self::Explained => "explained",
            Self::NeedsHuman => "needs_human",
            Self::Resolved => "resolved",
            Self::Reopened => "reopened",
        }
    }

    pub fn is_pending_send(self) -> bool {
        matches!(self, Self::Draft | Self::Reopened)
    }

    pub fn is_open_for_agent(self) -> bool {
        matches!(self, Self::Sent | Self::InProgress | Self::Reopened | Self::Queued)
    }

    pub fn is_waiting_on_human(self) -> bool {
        matches!(self, Self::Addressed | Self::Explained | Self::NeedsHuman)
    }

    pub fn can_agent_set(self) -> bool {
        matches!(
            self,
            Self::InProgress | Self::Addressed | Self::Explained | Self::NeedsHuman
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyAuthor {
    Human,
    Agent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadReply {
    pub author: ReplyAuthor,
    pub body: String,
    pub round: u32,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_sha: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineDrift {
    NoChange,
    LinesChanged,
    ChangedNearby,
    FileChanged,
    AppliedLocally,
    ChangedSince,
    Removed,
    NotFound,
}

impl LineDrift {
    pub fn label(self) -> &'static str {
        match self {
            Self::NoChange => "no change",
            Self::LinesChanged => "lines changed",
            Self::ChangedNearby => "changed nearby",
            Self::FileChanged => "file changed",
            Self::AppliedLocally => "applied locally",
            Self::ChangedSince => "changed since",
            Self::Removed => "removed",
            Self::NotFound => "not found",
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnchorKind {
    #[default]
    Lines,
    File,
    Hunk,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadAnchor {
    #[serde(default)]
    pub kind: AnchorKind,
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_path: Option<String>,
    pub start_line: u32,
    pub end_line: u32,
    pub hunk_hash: String,
    pub snippet: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_before: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_after: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_sha: Option<String>,
}

impl ThreadAnchor {
    pub fn location(&self) -> String {
        match self.kind {
            AnchorKind::File => format!("{} (whole file)", self.file),
            AnchorKind::Hunk => format!("{}:{}-{} (hunk)", self.file, self.start_line, self.end_line),
            AnchorKind::Lines if self.start_line == self.end_line => format!("{}:{}", self.file, self.start_line),
            AnchorKind::Lines => format!("{}:{}-{}", self.file, self.start_line, self.end_line),
        }
    }

    pub fn file(file: &FileDiff) -> Self {
        Self {
            kind: AnchorKind::File,
            file: file.path.clone(),
            symbol_path: None,
            start_line: 0,
            end_line: 0,
            hunk_hash: String::new(),
            snippet: String::new(),
            context_before: Vec::new(),
            context_after: Vec::new(),
            file_sha: Some(file.file_sha.clone()),
        }
    }

    pub fn hunk(file: &FileDiff, hunk: &DiffHunk) -> Self {
        let (start, count) = if hunk.new_count == 0 {
            (hunk.old_start, hunk.old_count)
        } else {
            (hunk.new_start, hunk.new_count)
        };
        let mut snippet = hunk.header.clone();
        for line in &hunk.lines {
            snippet.push('\n');
            snippet.push(match line.kind {
                DiffLineKind::Add => '+',
                DiffLineKind::Delete => '-',
                DiffLineKind::Context => ' ',
            });
            snippet.push_str(&line.text);
        }
        Self {
            kind: AnchorKind::Hunk,
            hunk_hash: hunk.hash.clone(),
            start_line: start,
            end_line: start.saturating_add(count.saturating_sub(1)),
            snippet,
            ..Self::file(file)
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum NoteKind {
    #[default]
    Rationale,
    TradeOff,
    Risk,
    Verification,
}

impl NoteKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Rationale => "Rationale",
            Self::TradeOff => "Trade-off",
            Self::Risk => "Risk",
            Self::Verification => "Verification",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum NoteEvidence {
    Ran,
    Traced,
    Suspected,
}

impl NoteEvidence {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ran => "ran",
            Self::Traced => "traced",
            Self::Suspected => "suspected",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentNote {
    pub id: String,
    pub anchor: ThreadAnchor,
    pub kind: NoteKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<NoteEvidence>,
    pub body: String,
    #[serde(default)]
    pub dismissed: bool,
}

impl AgentNote {
    pub fn is_stale(&self, file: &FileDiff) -> bool {
        let anchor = &self.anchor;
        if file.path != anchor.file {
            return true;
        }
        if anchor.kind == AnchorKind::File {
            return file.file_sha.is_empty() || anchor.file_sha.as_ref() != Some(&file.file_sha);
        }
        if anchor.hunk_hash.is_empty() {
            return true;
        }
        if file.hunks.iter().any(|h| h.hash == anchor.hunk_hash) {
            return false;
        }
        // Whole-symbol notes pin the exact span, including its location.
        anchor.kind != AnchorKind::Lines || !file.symbols.iter().any(|s| {
            anchor.symbol_path.as_ref() == Some(&s.id)
                && s.start_line == anchor.start_line
                && s.end_line == anchor.end_line
                && s.span_hash == anchor.hunk_hash
        })
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadVisibility {
    #[default]
    Private,
    HostDraft,
    HostPosted,
}

impl ThreadVisibility {
    pub fn label(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::HostDraft => "GH draft",
            Self::HostPosted => "GH posted",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostThreadRef {
    pub pr_number: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_node_id: Option<String>,
    #[serde(default)]
    pub host_resolved: bool,
    #[serde(default)]
    pub deleted_on_host: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub posted_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewThread {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_note: Option<String>,
    pub id: ThreadId,
    pub anchor: ThreadAnchor,
    pub intent: ThreadIntent,
    pub status: ThreadStatus,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drift: Option<LineDrift>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_submit: bool,
    #[serde(default)]
    pub visibility: ThreadVisibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_ref: Option<HostThreadRef>,
    pub round: u32,
    pub created_at: u64,
    #[serde(default)]
    pub replies: Vec<ThreadReply>,
}

impl ReviewThread {
    /// Returns true if this thread should be auto-submitted (Enter pressed) when flushed
    /// from the queue once the target agent becomes idle.
    pub fn wants_auto_submit(&self) -> bool {
        self.auto_submit
    }

    pub fn is_private(&self) -> bool {
        self.visibility == ThreadVisibility::Private
    }

    pub fn is_host_draft(&self) -> bool {
        self.visibility == ThreadVisibility::HostDraft
    }

    pub fn is_host_posted(&self) -> bool {
        self.visibility == ThreadVisibility::HostPosted
    }

    /// Promotes a `Private` thread to `HostDraft`. `Question` and `Explain` threads always
    /// start `Private` and can only become `HostDraft` via this explicit user action.
    pub fn promote_to_host_draft(&mut self) -> bool {
        if self.visibility == ThreadVisibility::Private {
            self.visibility = ThreadVisibility::HostDraft;
            true
        } else {
            false
        }
    }

    /// Demotes a `HostDraft` thread back to `Private`. Cannot demote `HostPosted` threads.
    pub fn demote_to_private(&mut self) -> bool {
        if self.visibility == ThreadVisibility::HostDraft {
            self.visibility = ThreadVisibility::Private;
            true
        } else {
            false
        }
    }

    /// Concise badge for non-private threads; `None` for `Private` threads.
    pub fn host_badge(&self) -> Option<&'static str> {
        match self.visibility {
            ThreadVisibility::Private => None,
            ThreadVisibility::HostDraft => Some("GH draft"),
            ThreadVisibility::HostPosted => {
                if self.host_ref.as_ref().is_some_and(|r| r.deleted_on_host) {
                    Some("deleted on GH")
                } else {
                    Some("GH posted")
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefStep {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    pub note: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewSalience {
    Focus,
    Normal,
    Low,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefAnnotation {
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    pub priority: ReviewSalience,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewBrief {
    pub summary: String,
    #[serde(default)]
    pub steps: Vec<BriefStep>,
    #[serde(default)]
    pub annotations: Vec<BriefAnnotation>,
    #[serde(default)]
    pub risks: Vec<String>,
    #[serde(default)]
    pub checks_run: Vec<String>,
    pub updated_at: u64,
}

impl ReviewBrief {
    /// Resolves the agent-declared review salience and short reason for a file (and optional symbol).
    /// Explicitly declared `annotations` take precedence; otherwise any `step` mentioning the file/symbol
    /// elevates it to `Focus` with its step note as the reason.
    pub fn salience_for(&self, file: &str, symbol: Option<&str>) -> Option<(ReviewSalience, &str)> {
        if let Some(sym) = symbol
            && let Some(ann) = self
                .annotations
                .iter()
                .find(|a| a.file == file && a.symbol.as_deref() == Some(sym))
        {
            return Some((ann.priority, ann.reason.as_str()));
        }
        if let Some(ann) = self
            .annotations
            .iter()
            .find(|a| a.file == file && a.symbol.is_none())
        {
            return Some((ann.priority, ann.reason.as_str()));
        }
        if let Some(sym) = symbol
            && let Some(step) = self
                .steps
                .iter()
                .find(|s| s.file == file && s.symbol.as_deref() == Some(sym))
        {
            return Some((ReviewSalience::Focus, step.note.as_str()));
        }
        if let Some(step) = self.steps.iter().find(|s| s.file == file) {
            return Some((ReviewSalience::Focus, step.note.as_str()));
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct RexLink {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_block_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_block_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer_block_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundSnapshot {
    pub round: u32,
    /// Git tree SHA (from temporary-index `git write-tree`) or `jj` operation ID.
    pub ref_id: String,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<RoundBaseline>,
}

/// Membership and review marks at dispatch survive reopened threads and later edits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundBaseline {
    pub thread_ids: Vec<ThreadId>,
    pub reviewed_hashes: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    #[default]
    Active,
    Completed,
    Archived,
}

impl fmt::Display for ReviewStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Active => "active",
            Self::Completed => "completed",
            Self::Archived => "archived",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitGroup {
    pub id: String,
    pub message: String,
    pub hunks: Vec<String>,
    #[serde(default)]
    pub staged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitProposal {
    pub groups: Vec<CommitGroup>,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewState {
    pub id: ReviewId,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub status: ReviewStatus,
    pub vcs: VcsKind,
    pub repo_root: String,
    pub scope: DiffScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_scope: Option<PrScopeRef>,
    pub round: u32,
    #[serde(default)]
    pub snapshots: Vec<RoundSnapshot>,
    /// The checkout when the agent last started to work, as in `RoundSnapshot::ref_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<String>,
    #[serde(default)]
    pub rex: RexLink,
    #[serde(default)]
    pub threads: Vec<ReviewThread>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent_notes: Vec<AgentNote>,
    /// Keyed by `<file>::<symbol_path>` (or `<file>::__file__`), value is the reviewed hunk/span hash.
    #[serde(default)]
    pub reviewed_hashes: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief: Option<ReviewBrief>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_proposal: Option<CommitProposal>,
    pub created_at: u64,
    pub updated_at: u64,
}

impl ReviewState {
    pub fn pending_note(&self) -> Option<String> {
        self.threads.iter().filter(|t| t.status.is_pending_send())
            .find_map(|t| t.review_note.clone())
    }

    pub fn next_thread_id(&self) -> ThreadId {
        let max_num = self
            .threads
            .iter()
            .filter_map(|t| t.id.as_str().strip_prefix('T')?.parse::<u32>().ok())
            .max()
            .unwrap_or(0);
        ThreadId::from_index(max_num + 1)
    }

    pub fn latest_snapshot(&self) -> Option<&RoundSnapshot> {
        self.snapshots.last()
    }

    /// What `scope` compares against when it shows changes since a moment.
    pub fn snapshot_ref(&self, scope: DiffScope) -> Option<&str> {
        let sent = || self.latest_snapshot().map(|s| s.ref_id.as_str());
        match scope {
            DiffScope::LastTurn => self.turn.as_deref().or_else(sent),
            _ => sent(),
        }
    }

    pub fn active_ref(&self) -> Option<String> {
        match self.scope {
            DiffScope::Commit => self.commit_ref.clone(),
            DiffScope::PullRequest => self
                .pr_scope
                .as_ref()
                .map(|pr| format!("{}..{}", pr.base_sha, pr.head_sha)),
            _ => self.base_ref.clone(),
        }
    }

    pub fn mark_reviewed(&mut self, key: impl Into<String>, hash: impl Into<String>) {
        self.reviewed_hashes.insert(key.into(), hash.into());
    }

    pub fn unmark_reviewed(&mut self, key: &str) {
        self.reviewed_hashes.remove(key);
    }

    pub fn is_reviewed(&self, key: &str, current_hash: &str) -> bool {
        self.reviewed_hashes
            .get(key)
            .is_some_and(|saved| saved == current_hash)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileImportance {
    Core = 1,
    Source = 2,
    Tests = 3,
    Config = 4,
    Muted = 99,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    Context,
    Add,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    pub header: String,
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    pub hash: String,
    pub lines: Vec<DiffLine>,
}

impl DiffHunk {
    /// What the hunk does to the code, with its added and deleted line counts.
    pub fn change(&self) -> (SymbolChange, usize, usize) {
        let (mut added, mut deleted) = (0usize, 0usize);
        for line in &self.lines {
            match line.kind {
                DiffLineKind::Add => added += 1,
                DiffLineKind::Delete => deleted += 1,
                DiffLineKind::Context => {}
            }
        }
        let change = match (added, deleted) {
            (0, 0) => SymbolChange::Unchanged,
            (_, 0) => SymbolChange::Added,
            (0, _) => SymbolChange::Removed,
            _ => SymbolChange::Changed,
        };
        (change, added, deleted)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolChange {
    Added,
    Changed,
    Removed,
    Unchanged,
}

impl SymbolChange {
    pub fn label(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Changed => "changed",
            Self::Removed => "removed",
            Self::Unchanged => "unchanged",
        }
    }

    /// The marker shown next to change counts.
    pub fn code(self) -> &'static str {
        match self {
            Self::Added => "A",
            Self::Changed => "M",
            Self::Removed => "D",
            Self::Unchanged => "·",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolNode {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub signature: String,
    /// Lines in the new file, or in the old file when `change` is `Removed`.
    pub start_line: u32,
    pub end_line: u32,
    pub depth: usize,
    pub change: SymbolChange,
    pub added: usize,
    pub deleted: usize,
    pub span_hash: String,
    /// True when a `Changed` symbol's signature/declaration (not just its body) changed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub declaration_changed: bool,
    /// True when this symbol is an inline test function or test module.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_test: bool,
    /// 1-based inclusive `(start, end)` line range of a function/method's body for skimming.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_range: Option<(u32, u32)>,
}

impl SymbolNode {
    pub fn is_removed(&self) -> bool {
        self.change == SymbolChange::Removed
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
    Untracked,
}

impl FileStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Added => "A",
            Self::Modified => "M",
            Self::Deleted => "D",
            Self::Renamed => "R",
            Self::Untracked => "?",
        }
    }

    /// `code` for reviewing, where a file Git does not track yet is simply new.
    pub fn marker(self) -> &'static str {
        match self {
            Self::Untracked => Self::Added.code(),
            _ => self.code(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiff {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: FileStatus,
    pub importance: FileImportance,
    pub muted: bool,
    pub binary: bool,
    pub added: usize,
    pub deleted: usize,
    pub file_sha: String,
    pub hunks: Vec<DiffHunk>,
    pub symbols: Vec<SymbolNode>,
}

impl FileDiff {
    pub fn changed_symbol_count(&self) -> usize {
        self.symbols
            .iter()
            .filter(|s| s.change != SymbolChange::Unchanged)
            .count()
    }

    /// Finds a symbol by ID or name. A name prefers code that still exists over a removed namesake.
    pub fn find_symbol(&self, query: &str) -> Option<usize> {
        let position = |matches: &dyn Fn(&SymbolNode) -> bool| self.symbols.iter().position(matches);
        position(&|s| s.id == query)
            .or_else(|| position(&|s| s.name == query && !s.is_removed()))
            .or_else(|| position(&|s| s.name == query))
    }

    /// Where `symbol` starts in the new file, or where it used to be when it was removed.
    pub fn working_line(&self, symbol: &SymbolNode) -> u32 {
        if !symbol.is_removed() {
            return symbol.start_line;
        }
        for hunk in &self.hunks {
            let mut next_new = hunk.new_start;
            for line in &hunk.lines {
                if line.old_line == Some(symbol.start_line) {
                    return next_new.max(1);
                }
                if let Some(new) = line.new_line {
                    next_new = new + 1;
                }
            }
        }
        1
    }
}

pub fn review_key(file: &str, symbol_path: Option<&str>) -> String {
    match symbol_path {
        Some(sym) => format!("{file}::{sym}"),
        None => format!("{file}::__file__"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_visibility_defaults_private_and_deserializes_legacy_json() {
        let legacy = serde_json::json!({
            "id": "T1",
            "anchor": {
                "file": "src/lib.rs",
                "start_line": 10,
                "end_line": 10,
                "hunk_hash": "abc",
                "snippet": "let x = 1;"
            },
            "intent": "question",
            "status": "draft",
            "body": "Why?",
            "round": 1,
            "created_at": 100
        });
        let mut thread: ReviewThread = serde_json::from_value(legacy).unwrap();
        assert!(thread.is_private());
        assert!(!thread.is_host_draft());
        assert!(!thread.is_host_posted());
        assert_eq!(thread.host_badge(), None);
        assert!(thread.host_ref.is_none());
        assert_eq!(ThreadVisibility::Private.label(), "private");
        assert_eq!(ThreadVisibility::HostDraft.label(), "GH draft");
        assert_eq!(ThreadVisibility::HostPosted.label(), "GH posted");

        assert!(!thread.demote_to_private());
        assert!(thread.promote_to_host_draft());
        assert!(thread.is_host_draft());
        assert_eq!(thread.host_badge(), Some("GH draft"));
        assert!(!thread.promote_to_host_draft());

        assert!(thread.demote_to_private());
        assert!(thread.is_private());

        // HostPosted cannot be demoted or promoted.
        thread.visibility = ThreadVisibility::HostPosted;
        thread.host_ref = Some(HostThreadRef {
            pr_number: 42,
            comment_id: Some("999".into()),
            ..Default::default()
        });
        assert!(thread.is_host_posted());
        assert_eq!(thread.host_badge(), Some("GH posted"));
        assert!(!thread.demote_to_private());
        assert!(!thread.promote_to_host_draft());

        thread.host_ref.as_mut().unwrap().deleted_on_host = true;
        assert_eq!(thread.host_badge(), Some("deleted on GH"));
    }

    #[test]
    fn pull_request_scope_label_active_ref_and_legacy_json_compat() {
        assert_eq!(DiffScope::PullRequest.label(), "pull-request");
        assert_eq!(DiffScope::PullRequest.next(false), DiffScope::Uncommitted);
        assert_eq!(DiffScope::Uncommitted.next(false), DiffScope::Branch);
        assert_eq!(DiffScope::LastTurn.next(true), DiffScope::Interdiff);
        assert_eq!(DiffScope::Uncommitted.prev(false), DiffScope::LastTurn);
        assert_eq!(DiffScope::Uncommitted.prev(true), DiffScope::Interdiff);
        assert_eq!(DiffScope::Branch.prev(false), DiffScope::Uncommitted);
        assert_eq!(ThreadIntent::Fix.cycle().cycle_prev(), ThreadIntent::Fix);
        assert_eq!(ThreadIntent::Fix.cycle_prev().cycle(), ThreadIntent::Fix);
        assert_eq!(
            ReviewVerdict::cycle_prev(ReviewVerdict::cycle(None)),
            None
        );
        assert_eq!(
            ReviewVerdict::cycle(ReviewVerdict::cycle_prev(None)),
            None
        );

        let legacy_json = serde_json::json!({
            "id": "rev_legacy",
            "vcs": "git",
            "repo_root": "/tmp/repo",
            "scope": "uncommitted",
            "round": 1,
            "created_at": 10,
            "updated_at": 10
        });
        let mut state: ReviewState = serde_json::from_value(legacy_json).unwrap();
        assert!(state.pr_scope.is_none());

        state.scope = DiffScope::PullRequest;
        assert_eq!(state.active_ref(), None);
        state.pr_scope = Some(PrScopeRef {
            number: 42,
            title: "Fix auth".into(),
            url: "https://github.com/org/repo/pull/42".into(),
            base_ref: "main".into(),
            head_ref: "feat/auth".into(),
            base_sha: "aaaa111".into(),
            head_sha: "bbbb222".into(),
            local_base_ref: "refs/rex-scope/pull/42/base".into(),
            local_head_ref: "refs/rex-scope/pull/42/head".into(),
            last_reviewed_head_sha: None,
            last_reviewed_base_sha: None,
        });
        assert_eq!(state.active_ref().as_deref(), Some("aaaa111..bbbb222"));

        let roundtrip: ReviewState =
            serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
        assert_eq!(roundtrip.pr_scope, state.pr_scope);
    }
}
