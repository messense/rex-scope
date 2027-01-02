use crate::model::{AnchorKind, FileDiff, ThreadAnchor};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

const MAX_JOB_LOG_BYTES: usize = 256 * 1024;
const MAX_JOB_LOG_LINES: usize = 4_000;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RateLimitState {
    pub remaining: Option<u32>,
    pub reset_at: Option<u64>,
    pub retry_after_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConditionalCacheEntry {
    pub etag: Option<String>,
    pub body: Vec<u8>,
}

static RATE_LIMIT_STATE: LazyLock<Mutex<RateLimitState>> =
    LazyLock::new(|| Mutex::new(RateLimitState::default()));
static ETAG_CACHE: LazyLock<Mutex<HashMap<(String, String), ConditionalCacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn current_rate_limit() -> RateLimitState {
    *RATE_LIMIT_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

pub fn is_rate_limited(rate: &RateLimitState) -> bool {
    rate.retry_after_secs.is_some_and(|s| s > 0) || rate.remaining.is_some_and(|r| r < 100)
}

fn record_rate_limit(rate: RateLimitState) {
    if rate.remaining.is_none() && rate.reset_at.is_none() && rate.retry_after_secs.is_none() {
        return;
    }
    let mut guard = RATE_LIMIT_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if rate.remaining.is_some() {
        guard.remaining = rate.remaining;
    }
    if rate.reset_at.is_some() {
        guard.reset_at = rate.reset_at;
    }
    guard.retry_after_secs = rate.retry_after_secs;
}

/// Parses an HTTP response produced by `gh api -i`, extracting status code, `ETag`,
/// GitHub rate-limit headers (`X-RateLimit-Remaining`, `X-RateLimit-Reset`, `Retry-After`),
/// and the body slice. Returns `None` if `raw` does not start with an `HTTP/` status line.
pub fn parse_http_response_with_headers(
    raw: &[u8],
) -> Option<(u16, Option<String>, RateLimitState, &[u8])> {
    if !raw.starts_with(b"HTTP/") {
        return None;
    }
    let (header_bytes, body) = if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
        (&raw[..pos], &raw[pos + 4..])
    } else if let Some(pos) = raw.windows(2).position(|w| w == b"\n\n") {
        (&raw[..pos], &raw[pos + 2..])
    } else {
        (raw, &raw[raw.len()..])
    };
    let header_str = std::str::from_utf8(header_bytes).ok()?;
    let mut lines = header_str.lines();
    let status_line = lines.next()?.trim();
    let status: u16 = status_line.split_whitespace().nth(1)?.parse().ok()?;
    let mut etag = None;
    let mut rate = RateLimitState::default();
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("etag") && !value.is_empty() {
            etag = Some(value.to_owned());
        } else if name.eq_ignore_ascii_case("x-ratelimit-remaining") {
            rate.remaining = value.parse::<u32>().ok();
        } else if name.eq_ignore_ascii_case("x-ratelimit-reset") {
            rate.reset_at = value.parse::<u64>().ok();
        } else if name.eq_ignore_ascii_case("retry-after") {
            rate.retry_after_secs = value.parse::<u64>().ok();
        }
    }
    Some((status, etag, rate, body))
}

/// Computes an adaptive polling interval respecting GitHub `Retry-After` and rate-limit headers.
pub fn recommended_poll_interval(base: Duration, rate: &RateLimitState, now_unix: u64) -> Duration {
    const MAX_BACKOFF_SECS: u64 = 600;
    if let Some(retry) = rate.retry_after_secs
        && retry > 0
    {
        return Duration::from_secs(retry.min(MAX_BACKOFF_SECS)).max(base);
    }
    if rate.remaining == Some(0) {
        if let Some(reset_at) = rate.reset_at {
            if reset_at > now_unix {
                let wait = reset_at.saturating_sub(now_unix).min(MAX_BACKOFF_SECS);
                return Duration::from_secs(wait).max(base);
            }
            return base;
        }
        return Duration::from_secs(120).max(base);
    }
    if rate.remaining.is_some_and(|r| r < 25) {
        return Duration::from_secs(120).max(base);
    }
    if rate.remaining.is_some_and(|r| r < 100) {
        return Duration::from_secs(60).max(base);
    }
    base
}

/// Splits concatenated HTTP responses produced by `gh api -i --paginate` into
/// `(status, first_etag, latest_rate, combined_body)`.
fn parse_paginated_http_responses(
    raw: &[u8],
) -> Option<(u16, Option<String>, RateLimitState, Vec<u8>)> {
    let (status, first_etag, mut rate, mut rest) = parse_http_response_with_headers(raw)?;
    if status == 304 {
        return Some((status, first_etag, rate, Vec::new()));
    }
    let mut combined = Vec::new();
    loop {
        // Look for a subsequent HTTP response block emitted by `--paginate`.
        let next_http = rest
            .windows(6)
            .position(|w| w == b"\nHTTP/")
            .map(|p| p + 1)
            .or_else(|| {
                rest.windows(7)
                    .position(|w| w == b"\r\nHTTP/")
                    .map(|p| p + 2)
            });
        let Some(pos) = next_http else {
            combined.extend_from_slice(rest);
            break;
        };
        combined.extend_from_slice(&rest[..pos]);
        combined.push(b'\n');
        let Some((_, _, next_rate, next_body)) = parse_http_response_with_headers(&rest[pos..])
        else {
            combined.extend_from_slice(&rest[pos..]);
            break;
        };
        if next_rate.remaining.is_some() {
            rate.remaining = next_rate.remaining;
        }
        if next_rate.reset_at.is_some() {
            rate.reset_at = next_rate.reset_at;
        }
        if next_rate.retry_after_secs.is_some() {
            rate.retry_after_secs = next_rate.retry_after_secs;
        }
        rest = next_body;
    }
    Some((status, first_etag, rate, combined))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrReviewEvent {
    Approve,
    Comment,
    RequestChanges,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeMethod {
    Squash,
    Merge,
    Rebase,
}

impl MergeMethod {
    pub fn label(self) -> &'static str {
        match self {
            Self::Squash => "Squash",
            Self::Merge => "Merge",
            Self::Rebase => "Rebase",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Squash => Self::Merge,
            Self::Merge => Self::Rebase,
            Self::Rebase => Self::Squash,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishCheck {
    InlineSingleLine { line: u32, old_side: bool },
    InlineMultiLine { start_line: u32, line: u32, old_side: bool },
    FileFallback { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostedCommentRef {
    pub comment_id: String,
    pub thread_node_id: Option<String>,
}

/// Validates whether `anchor` can be posted as a GitHub inline review comment within a single
/// diff hunk, or must fall back to a file/issue comment quoting the anchored lines.
pub fn validate_pr_anchor(anchor: &ThreadAnchor, diffs: &[FileDiff]) -> PublishCheck {
    if anchor.kind == AnchorKind::File {
        return PublishCheck::FileFallback {
            reason: "File-level comment".into(),
        };
    }
    if anchor.start_line == 0 || anchor.end_line == 0 || anchor.end_line < anchor.start_line {
        return PublishCheck::FileFallback {
            reason: "Invalid line range; will quote lines in file comment".into(),
        };
    }
    let Some(diff) = diffs.iter().find(|d| d.path == anchor.file) else {
        return PublishCheck::FileFallback {
            reason: "File is outside the current diff; will quote lines in file comment".into(),
        };
    };

    let expected_len = (anchor.end_line - anchor.start_line + 1) as usize;
    let range = anchor.start_line..=anchor.end_line;

    let hunk_covers = |hunk: &crate::model::DiffHunk, old_side: bool| -> bool {
        let covered: HashSet<u32> = hunk
            .lines
            .iter()
            .filter_map(|l| if old_side { l.old_line } else { l.new_line })
            .filter(|ln| range.contains(ln))
            .collect();
        covered.len() == expected_len
    };

    for old_side in [false, true] {
        if diff.hunks.iter().any(|h| hunk_covers(h, old_side)) {
            return if anchor.start_line == anchor.end_line {
                PublishCheck::InlineSingleLine {
                    line: anchor.start_line,
                    old_side,
                }
            } else {
                PublishCheck::InlineMultiLine {
                    start_line: anchor.start_line,
                    line: anchor.end_line,
                    old_side,
                }
            };
        }
    }

    let touched_hunks = diff
        .hunks
        .iter()
        .filter(|h| {
            h.lines.iter().any(|l| {
                l.new_line.is_some_and(|n| range.contains(&n))
                    || l.old_line.is_some_and(|o| range.contains(&o))
            })
        })
        .count();

    let reason = if touched_hunks >= 2 {
        "Selection spans multiple hunks; will quote lines in file comment".into()
    } else {
        "Selection lies outside diff hunk; will quote lines in file comment".into()
    };
    PublishCheck::FileFallback { reason }
}

pub trait Forge {
    fn pull_request(&self, root: &Path, target: &PullRequestTarget) -> Result<PullRequest>;

    fn current_pull_request(&self, root: &Path) -> Result<PullRequest> {
        self.pull_request(root, &PullRequestTarget::Current)
    }

    fn fetch_job_log(&self, _root: &Path, _pr: &PullRequest, _check: &Check) -> Result<String> {
        bail!("Job logs are not supported by this forge")
    }

    fn rerun_check(&self, _root: &Path, _pr: &PullRequest, _check: &Check) -> Result<String> {
        bail!("Re-running checks is not supported by this forge")
    }

    fn submit_review(
        &self,
        _root: &Path,
        _pr: &PullRequest,
        _event: PrReviewEvent,
        _body: &str,
    ) -> Result<()> {
        bail!("Submitting reviews is not supported by this forge")
    }

    fn merge_pr(&self, _root: &Path, _pr: &PullRequest, _method: MergeMethod) -> Result<()> {
        bail!("Merging pull requests is not supported by this forge")
    }

    #[allow(clippy::too_many_arguments)]
    fn post_inline_comment(
        &self,
        _root: &Path,
        _pr: &PullRequest,
        _path: &str,
        _start_line: Option<u32>,
        _line: u32,
        _old_side: bool,
        _body: &str,
    ) -> Result<PostedCommentRef> {
        bail!("Posting inline comments is not supported by this forge")
    }

    fn post_issue_comment(
        &self,
        _root: &Path,
        _pr: &PullRequest,
        _body: &str,
    ) -> Result<PostedCommentRef> {
        bail!("Posting pull request comments is not supported by this forge")
    }

    fn resolve_review_thread(
        &self,
        _root: &Path,
        _pr: &PullRequest,
        _thread_node_id: &str,
        _resolve: bool,
    ) -> Result<()> {
        bail!("Resolving review threads is not supported by this forge")
    }

    fn list_grouped_prs(&self, _root: &Path) -> Result<GroupedPrList> {
        bail!("Listing pull requests is not supported by this forge")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PrSummary {
    pub number: u64,
    pub title: String,
    pub author: String,
    pub head_ref: String,
    pub base_ref: String,
    pub is_draft: bool,
    pub updated_at: String,
    pub url: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub struct GroupedPrList {
    pub current_branch: Option<PrSummary>,
    pub review_requested: Vec<PrSummary>,
    pub mine: Vec<PrSummary>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum PullRequestTarget {
    #[default]
    Current,
    Number(u64),
    Url(String),
}

impl std::str::FromStr for PullRequestTarget {
    type Err = anyhow::Error;

    fn from_str(input: &str) -> Result<Self> {
        let input = input.trim();
        if input.is_empty() {
            return Ok(Self::Current);
        }
        if input.starts_with("https://") && !input.contains(char::is_whitespace) {
            return Ok(Self::Url(input.to_owned()));
        }
        let number = input.strip_prefix('#').unwrap_or(input);
        ensure!(
            number.bytes().all(|b| b.is_ascii_digit()),
            "Enter a PR number or HTTPS URL"
        );
        let number = number.parse::<u64>().context("Invalid PR number")?;
        ensure!(number > 0, "Expected a positive PR number");
        Ok(Self::Number(number))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub author: String,
    pub state: String,
    pub source: String,
    pub target: String,
    pub head_sha: Option<String>,
    pub body: String,
    pub checks: Vec<Check>,
    pub discussion: Vec<Comment>,
    pub warnings: Vec<String>,
    pub allow_local_jumps: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Check {
    pub name: String,
    pub status: String,
    pub details_url: Option<String>,
    pub workflow_name: Option<String>,
    pub run_id: Option<u64>,
    pub job_id: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    pub author: String,
    pub body: String,
    pub review_state: Option<String>,
    pub location: Option<Location>,
    pub comment_id: Option<String>,
    pub thread_node_id: Option<String>,
    pub resolved: Option<bool>,
}

/// Extracts GitHub Actions `(run_id, job_id)` from URLs matching
/// `.../actions/runs/<run_id>` or `.../actions/runs/<run_id>/job(s)/<job_id>`.
pub fn parse_actions_ids(url: &str) -> (Option<u64>, Option<u64>) {
    let clean = url.split(['?', '#']).next().unwrap_or_default();
    let segments: Vec<&str> = clean.split('/').collect();
    for (idx, parts) in segments.windows(3).enumerate() {
        if parts[0] == "actions" && parts[1] == "runs" {
            let Some(run_id) = parts[2].parse::<u64>().ok().filter(|&n| n > 0) else {
                continue;
            };
            let job_id = if matches!(segments.get(idx + 3).copied(), Some("job" | "jobs")) {
                segments
                    .get(idx + 4)
                    .and_then(|s| s.parse::<u64>().ok())
                    .filter(|&n| n > 0)
            } else {
                None
            };
            return (Some(run_id), job_id);
        }
    }
    (None, None)
}

/// Strips ANSI escape sequences, normalizes line endings, and caps log output to
/// the trailing 256 KiB and 4,000 lines for safe TUI display.
pub fn sanitize_job_log(raw: &[u8]) -> String {
    let lossy = String::from_utf8_lossy(raw);
    let stripped = strip_ansi_and_controls(&lossy);

    let mut lines: Vec<&str> = stripped.lines().collect();
    let mut truncated = false;
    if lines.len() > MAX_JOB_LOG_LINES {
        lines.drain(..lines.len() - MAX_JOB_LOG_LINES);
        truncated = true;
    }

    let mut joined = lines.join("\n");
    if joined.len() > MAX_JOB_LOG_BYTES {
        let cut = joined.len() - MAX_JOB_LOG_BYTES;
        let start = joined[cut..]
            .find('\n')
            .map(|offset| cut + offset + 1)
            .unwrap_or_else(|| next_char_boundary(&joined, cut));
        joined = joined[start..].to_owned();
        truncated = true;
    }

    if truncated {
        const BANNER: &str = "[... earlier log output truncated ...]\n";
        let max_body = MAX_JOB_LOG_BYTES.saturating_sub(BANNER.len());
        if joined.len() > max_body {
            let cut = joined.len() - max_body;
            let start = joined[cut..]
                .find('\n')
                .map(|offset| cut + offset + 1)
                .unwrap_or_else(|| next_char_boundary(&joined, cut));
            joined = joined[start..].to_owned();
        }
        let body_lines: Vec<&str> = joined.lines().collect();
        if body_lines.len() >= MAX_JOB_LOG_LINES {
            let keep = MAX_JOB_LOG_LINES.saturating_sub(1);
            joined = body_lines[body_lines.len() - keep..].join("\n");
        }
        format!("{BANNER}{joined}")
    } else {
        joined
    }
}

fn next_char_boundary(text: &str, mut index: usize) -> usize {
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index.min(text.len())
}

fn strip_ansi_and_controls(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            0x1b => {
                i += 1;
                if i >= bytes.len() {
                    break;
                }
                match bytes[i] {
                    b'[' => {
                        i += 1;
                        while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                            i += 1;
                        }
                        if i < bytes.len() {
                            i += 1;
                        }
                    }
                    b']' => {
                        i += 1;
                        while i < bytes.len() {
                            if bytes[i] == 0x07 {
                                i += 1;
                                break;
                            }
                            if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\') {
                                i += 2;
                                break;
                            }
                            i += 1;
                        }
                    }
                    _ => {
                        i += 1;
                    }
                }
            }
            b'\r' => {
                if bytes.get(i + 1) == Some(&b'\n') {
                    i += 1;
                } else {
                    out.push('\n');
                    i += 1;
                }
            }
            b'\t' => {
                out.push_str("    ");
                i += 1;
            }
            b'\n' => {
                out.push('\n');
                i += 1;
            }
            b if b < 0x20 || b == 0x7f => {
                i += 1;
            }
            _ => {
                let ch = text[i..].chars().next().unwrap();
                if !ch.is_control() {
                    out.push(ch);
                }
                i += ch.len_utf8();
            }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub path: String,
    pub line: Option<u32>,
    pub old_side: bool,
    pub outdated: bool,
}

pub struct GitHub<'a> {
    executable: &'a Path,
}

impl Default for GitHub<'static> {
    fn default() -> Self {
        Self {
            executable: Path::new("gh"),
        }
    }
}

impl GitHub<'_> {
    fn prepare_command(&self, root: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(self.executable);
        // Let gh resolve authenticated remotes (including SSH aliases), upstream
        // branches and forks. Never supply a hostname taken from raw git config.
        command
            .current_dir(root)
            .env_remove("GH_REPO")
            .env_remove("GH_DEBUG")
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1");
        if std::env::var_os("GH_ENTERPRISE_TOKEN").is_none()
            && std::env::var_os("GITHUB_ENTERPRISE_TOKEN").is_none()
        {
            command.env_remove("GH_HOST");
        }
        command.args(args);
        command
    }

    fn run(&self, root: &Path, args: &[&str]) -> Result<Vec<u8>> {
        let mut command = self.prepare_command(root, args);
        let output = command
            .output()
            .context("Could not start GitHub CLI. Install gh and run gh auth login")?;
        if !output.status.success() {
            let error = String::from_utf8_lossy(&output.stderr);
            bail!(
                "gh {} failed ({}): {}",
                args[0],
                output.status,
                error.trim()
            );
        }
        Ok(output.stdout)
    }

    fn run_with_stdin(&self, root: &Path, args: &[&str], stdin_bytes: &[u8]) -> Result<Vec<u8>> {
        let mut command = self.prepare_command(root, args);
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("Could not start GitHub CLI. Install gh and run gh auth login")?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(stdin_bytes)
                .context("Failed to write request body to gh stdin")?;
        }
        let output = child
            .wait_with_output()
            .context("Failed waiting for GitHub CLI")?;
        if !output.status.success() {
            let error = String::from_utf8_lossy(&output.stderr);
            bail!(
                "gh {} failed ({}): {}",
                args[0],
                output.status,
                error.trim()
            );
        }
        Ok(output.stdout)
    }

    fn parse_pr_url(url: &str, expected_number: u64) -> Result<(String, String)> {
        let invalid = "Unexpected GitHub pull request URL";
        let trimmed = url
            .strip_prefix("https://")
            .context(invalid)?
            .split(['?', '#'])
            .next()
            .unwrap_or_default();
        let mut parts = trimmed.split('/');
        let host = parts.next().context(invalid)?;
        let owner = parts.next().context(invalid)?;
        let repo = parts.next().context(invalid)?;
        ensure!(parts.next() == Some("pull"), invalid);
        let number = parts.next().context(invalid)?;
        ensure!(
            [host, owner, repo]
                .iter()
                .all(|s| !matches!(*s, "" | "." | "..")
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b)))
                && number.parse::<u64>().ok() == Some(expected_number),
            invalid
        );
        Ok((host.to_owned(), format!("{owner}/{repo}")))
    }

    fn verify_host(&self, root: &Path, host: &str) -> Result<String> {
        let local = self.run(root, &["repo", "view", "--json", "url", "--jq", ".url"]);
        let url = match local {
            Ok(bytes) => String::from_utf8(bytes).context("Invalid gh repo view response")?,
            Err(_) if host.eq_ignore_ascii_case("github.com") => String::new(),
            Err(e) => {
                return Err(e.context("Could not verify this checkout’s GitHub Enterprise host"));
            }
        };
        let local = url
            .trim()
            .trim_end_matches('/')
            .split_once("://")
            .map_or("", |(_, base)| base);
        ensure!(
            host.eq_ignore_ascii_case("github.com")
                || local
                    .split_once('/')
                    .is_some_and(|(h, _)| h.eq_ignore_ascii_case(host)),
            "Use a github.com link or a PR on this checkout’s GitHub Enterprise host"
        );
        Ok(local.to_owned())
    }

    fn verified_pr_repo(&self, root: &Path, pr: &PullRequest) -> Result<(String, String)> {
        let (host, repo) = Self::parse_pr_url(&pr.url, pr.number)?;
        if !host.eq_ignore_ascii_case("github.com") {
            self.verify_host(root, &host)?;
        }
        Ok((host, repo))
    }

    // A pasted hostname must never choose where gh sends enterprise credentials.
    // Resolve the checkout independently before allowing an enterprise URL.
    fn url_selector(&self, root: &Path, input: &str) -> Result<(String, bool)> {
        let invalid = "Expected https://host/owner/repo/pull/123";
        let mut parts = input
            .strip_prefix("https://")
            .context(invalid)?
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .split('/');
        let host = parts.next().context(invalid)?;
        let owner = parts.next().context(invalid)?;
        let repo = parts.next().context(invalid)?;
        ensure!(parts.next() == Some("pull"), invalid);
        let number = parts.next().context(invalid)?;
        ensure!(
            [host, owner, repo]
                .iter()
                .all(|s| !matches!(*s, "" | "." | "..")
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b)))
                && number.bytes().all(|b| b.is_ascii_digit())
                && number.parse::<u64>().is_ok_and(|n| n > 0),
            invalid
        );
        let local = self.verify_host(root, host)?;
        let base = format!("{host}/{owner}/{repo}");
        let same_repo = local.eq_ignore_ascii_case(&base);
        Ok((format!("https://{base}/pull/{number}"), same_repo))
    }

    fn inline_comments(&self, root: &Path, pr: &PullRequest) -> Result<Vec<Comment>> {
        // Use the authenticated PR's base repository, which can differ from origin.
        let url = pr
            .url
            .strip_prefix("https://")
            .or_else(|| pr.url.strip_prefix("http://"))
            .context("Unexpected GitHub pull request URL")?;
        let (host, path) = url.split_once('/').context("Missing GitHub repository")?;
        let repo = path
            .strip_suffix(&format!("/pull/{}", pr.number))
            .context("Unexpected GitHub pull request path")?;
        ensure!(
            !host.is_empty()
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b)),
            "Invalid GitHub hostname"
        );
        let endpoint = format!("repos/{repo}/pulls/{}/comments?per_page=100", pr.number);
        let cache_key = (host.to_ascii_lowercase(), endpoint.clone());
        let cached = ETAG_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&cache_key)
            .cloned();
        let if_none_match = cached
            .as_ref()
            .and_then(|entry| entry.etag.as_deref())
            .map(|etag| format!("If-None-Match: {etag}"));

        let mut args: Vec<&str> = vec!["api", "-i", "--hostname", host, "--paginate"];
        if let Some(header) = if_none_match.as_deref() {
            args.push("-H");
            args.push(header);
        }
        args.push(&endpoint);

        let mut command = self.prepare_command(root, &args);
        let output = command
            .output()
            .context("Could not start GitHub CLI. Install gh and run gh auth login")?;
        let raw = if output.status.success() {
            output.stdout
        } else if let Some((304, _, rate, _)) = parse_http_response_with_headers(&output.stdout) {
            record_rate_limit(rate);
            output.stdout
        } else {
            if let Some((_, _, rate, _)) = parse_http_response_with_headers(&output.stdout) {
                record_rate_limit(rate);
            }
            let error = String::from_utf8_lossy(&output.stderr);
            bail!(
                "gh api failed ({}): {}",
                output.status,
                error.trim()
            );
        };

        let body_bytes: Vec<u8> = if let Some((status, etag, rate, body)) =
            parse_paginated_http_responses(&raw)
        {
            record_rate_limit(rate);
            if status == 304 {
                cached.map(|c| c.body).unwrap_or_default()
            } else {
                if etag.is_some() {
                    ETAG_CACHE
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(
                            cache_key,
                            ConditionalCacheEntry {
                                etag,
                                body: body.clone(),
                            },
                        );
                }
                body
            }
        } else {
            // Plain JSON response from a shim or CLI without HTTP headers.
            raw
        };

        let mut comments = Vec::new();
        for page in
            serde_json::Deserializer::from_slice(&body_bytes).into_iter::<Vec<InlineComment>>()
        {
            for item in page? {
                let comment_id = item.id.map(|v| match v {
                    serde_json::Value::String(s) => s,
                    other => other.to_string(),
                });
                comments.push(Comment {
                    author: login(item.user),
                    body: item.body,
                    review_state: None,
                    location: Some(Location {
                        path: item.path,
                        line: item.line.or(item.original_line),
                        old_side: item.side.as_deref() == Some("LEFT"),
                        outdated: item.line.is_none() && item.original_line.is_some(),
                    }),
                    comment_id,
                    thread_node_id: item.node_id,
                    resolved: None,
                });
            }
        }
        Ok(comments)
    }
}

#[derive(Deserialize)]
struct User {
    login: String,
}

fn login(user: Option<User>) -> String {
    user.map_or_else(|| "ghost".into(), |user| user.login)
}

#[derive(Deserialize)]
struct InlineComment {
    #[serde(default)]
    id: Option<serde_json::Value>,
    #[serde(default)]
    node_id: Option<String>,
    user: Option<User>,
    body: String,
    path: String,
    line: Option<u32>,
    original_line: Option<u32>,
    side: Option<String>,
}

#[derive(Deserialize)]
struct Message {
    author: Option<User>,
    body: String,
    state: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Status {
    #[serde(rename_all = "camelCase")]
    Run {
        name: String,
        status: String,
        conclusion: Option<String>,
        #[serde(default)]
        details_url: Option<String>,
        #[serde(default)]
        workflow_name: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Context {
        context: String,
        state: String,
        #[serde(default)]
        target_url: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrSummaryJson {
    number: u64,
    title: String,
    author: Option<User>,
    head_ref_name: String,
    base_ref_name: String,
    #[serde(default)]
    is_draft: bool,
    #[serde(default)]
    updated_at: String,
    url: String,
}

impl From<PrSummaryJson> for PrSummary {
    fn from(raw: PrSummaryJson) -> Self {
        Self {
            number: raw.number,
            title: raw.title,
            author: login(raw.author),
            head_ref: raw.head_ref_name,
            base_ref: raw.base_ref_name,
            is_draft: raw.is_draft,
            updated_at: raw.updated_at,
            url: raw.url,
        }
    }
}

fn is_no_branch_pr_error(err: &anyhow::Error) -> bool {
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("no pull requests found")
        || lower.contains("no pull request")
        || lower.contains("not on any branch")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct View {
    number: u64,
    state: String,
    is_draft: bool,
    title: String,
    body: String,
    author: Option<User>,
    url: String,
    head_ref_name: String,
    base_ref_name: String,
    #[serde(default)]
    head_ref_oid: Option<String>,
    status_check_rollup: Option<Vec<Status>>,
    comments: Vec<Message>,
    reviews: Vec<Message>,
}

impl Forge for GitHub<'_> {
    fn pull_request(&self, root: &Path, target: &PullRequestTarget) -> Result<PullRequest> {
        const FIELDS: &str = "number,state,isDraft,title,body,author,url,headRefName,baseRefName,headRefOid,comments,reviews";
        let mut warnings = Vec::new();
        let (selector, allow_local_jumps) = match target {
            PullRequestTarget::Current => (None, true),
            PullRequestTarget::Number(n) => (Some(n.to_string()), true),
            PullRequestTarget::Url(url) => {
                let (url, same_repo) = self.url_selector(root, url)?;
                (Some(url), same_repo)
            }
        };
        let view = |fields: &str| match &selector {
            Some(target) => self.run(root, &["pr", "view", target, "--json", fields]),
            None => self.run(root, &["pr", "view", "--json", fields]),
        };
        let data = match view(&format!("{FIELDS},statusCheckRollup")) {
            Ok(bytes) => bytes,
            Err(error) if error.to_string().to_lowercase().contains("check") => {
                warnings.push(format!("Checks unavailable: {error}"));
                view(FIELDS)?
            }
            Err(error) => return Err(error),
        };
        let view: View = serde_json::from_slice(&data).context("Invalid gh pr view response")?;
        let checks = view
            .status_check_rollup
            .unwrap_or_default()
            .into_iter()
            .map(|item| match item {
                Status::Run {
                    name,
                    status,
                    conclusion,
                    details_url,
                    workflow_name,
                } => {
                    let details_url = details_url.filter(|s| !s.is_empty());
                    let (run_id, job_id) = details_url
                        .as_deref()
                        .map(parse_actions_ids)
                        .unwrap_or((None, None));
                    Check {
                        name,
                        status: conclusion.filter(|v| !v.is_empty()).unwrap_or(status),
                        details_url,
                        workflow_name: workflow_name.filter(|s| !s.is_empty()),
                        run_id,
                        job_id,
                    }
                }
                Status::Context {
                    context,
                    state,
                    target_url,
                } => {
                    let details_url = target_url.filter(|s| !s.is_empty());
                    let (run_id, job_id) = details_url
                        .as_deref()
                        .map(parse_actions_ids)
                        .unwrap_or((None, None));
                    Check {
                        name: context,
                        status: state,
                        details_url,
                        workflow_name: None,
                        run_id,
                        job_id,
                    }
                }
            })
            .collect();
        let discussion = view
            .comments
            .into_iter()
            .chain(view.reviews)
            .map(|message| Comment {
                author: login(message.author),
                review_state: message.state,
                body: message.body,
                location: None,
                comment_id: None,
                thread_node_id: None,
                resolved: None,
            })
            .collect();
        let mut pr = PullRequest {
            number: view.number,
            title: view.title,
            url: view.url,
            author: login(view.author),
            state: if view.is_draft && view.state == "OPEN" {
                "DRAFT".into()
            } else {
                view.state
            },
            source: view.head_ref_name,
            target: view.base_ref_name,
            head_sha: view.head_ref_oid.filter(|s| !s.is_empty()),
            body: view.body,
            checks,
            discussion,
            warnings,
            allow_local_jumps,
        };
        match self.inline_comments(root, &pr) {
            Ok(comments) => pr.discussion.extend(comments),
            Err(e) => pr
                .warnings
                .push(format!("Inline comments unavailable: {e}")),
        }
        Ok(pr)
    }

    fn fetch_job_log(&self, root: &Path, pr: &PullRequest, check: &Check) -> Result<String> {
        let (host, repo) = self.verified_pr_repo(root, pr)?;
        let (parsed_run, parsed_job) = check
            .details_url
            .as_deref()
            .map(parse_actions_ids)
            .unwrap_or((None, None));
        let run_id = check.run_id.or(parsed_run);
        let job_id = check.job_id.or(parsed_job);
        let repo_arg = format!("{host}/{repo}");

        let bytes = if let Some(job_id) = job_id {
            let endpoint = format!("repos/{repo}/actions/jobs/{job_id}/logs");
            match self.run(root, &["api", "--hostname", &host, &endpoint]) {
                Ok(bytes) => bytes,
                Err(api_err) => {
                    if let Some(run_id) = run_id {
                        let run_s = run_id.to_string();
                        let job_s = job_id.to_string();
                        self.run(
                            root,
                            &[
                                "run", "view", &run_s, "--repo", &repo_arg, "--job", &job_s,
                                "--log",
                            ],
                        )
                        .map_err(|_| api_err)?
                    } else {
                        return Err(api_err);
                    }
                }
            }
        } else if let Some(run_id) = run_id {
            let run_s = run_id.to_string();
            self.run(root, &["run", "view", &run_s, "--repo", &repo_arg, "--log"])?
        } else {
            bail!("Check '{}' has no GitHub Actions job log", check.name);
        };

        Ok(sanitize_job_log(&bytes))
    }

    fn rerun_check(&self, root: &Path, pr: &PullRequest, check: &Check) -> Result<String> {
        let (host, repo) = self.verified_pr_repo(root, pr)?;
        let (parsed_run, parsed_job) = check
            .details_url
            .as_deref()
            .map(parse_actions_ids)
            .unwrap_or((None, None));
        let run_id = check
            .run_id
            .or(parsed_run)
            .with_context(|| format!("Check '{}' has no GitHub Actions run ID", check.name))?;
        let job_id = check.job_id.or(parsed_job);
        let run_s = run_id.to_string();
        let repo_arg = format!("{host}/{repo}");

        if let Some(job_id) = job_id {
            let job_s = job_id.to_string();
            self.run(
                root,
                &["run", "rerun", &run_s, "--repo", &repo_arg, "--job", &job_s],
            )?;
            Ok(format!("Requested rerun of {}", check.name))
        } else {
            self.run(
                root,
                &["run", "rerun", &run_s, "--repo", &repo_arg, "--failed"],
            )?;
            Ok(format!("Requested rerun of failed jobs for {}", check.name))
        }
    }

    fn submit_review(
        &self,
        root: &Path,
        pr: &PullRequest,
        event: PrReviewEvent,
        body: &str,
    ) -> Result<()> {
        let (host, repo) = self.verified_pr_repo(root, pr)?;
        let selector = format!("https://{host}/{repo}/pull/{}", pr.number);
        let body = body.trim();
        match event {
            PrReviewEvent::Approve if body.is_empty() => {
                self.run(root, &["pr", "review", &selector, "--approve"])?;
            }
            PrReviewEvent::Approve => {
                self.run(
                    root,
                    &["pr", "review", &selector, "--approve", "--body", body],
                )?;
            }
            PrReviewEvent::Comment => {
                ensure!(!body.is_empty(), "Review comment cannot be empty");
                self.run(
                    root,
                    &["pr", "review", &selector, "--comment", "--body", body],
                )?;
            }
            PrReviewEvent::RequestChanges => {
                ensure!(!body.is_empty(), "Request changes requires a comment");
                self.run(
                    root,
                    &[
                        "pr",
                        "review",
                        &selector,
                        "--request-changes",
                        "--body",
                        body,
                    ],
                )?;
            }
        }
        Ok(())
    }

    fn merge_pr(&self, root: &Path, pr: &PullRequest, method: MergeMethod) -> Result<()> {
        let (host, repo) = self.verified_pr_repo(root, pr)?;
        let selector = format!("https://{host}/{repo}/pull/{}", pr.number);
        let flag = match method {
            MergeMethod::Squash => "--squash",
            MergeMethod::Merge => "--merge",
            MergeMethod::Rebase => "--rebase",
        };
        self.run(root, &["pr", "merge", &selector, flag])?;
        Ok(())
    }

    fn post_inline_comment(
        &self,
        root: &Path,
        pr: &PullRequest,
        path: &str,
        start_line: Option<u32>,
        line: u32,
        old_side: bool,
        body: &str,
    ) -> Result<PostedCommentRef> {
        let (host, repo) = self.verified_pr_repo(root, pr)?;
        let commit_id = pr
            .head_sha
            .as_deref()
            .filter(|s| !s.is_empty())
            .context("Pull request head commit SHA unavailable")?;
        let body = body.trim();
        ensure!(!body.is_empty(), "Comment body cannot be empty");
        ensure!(!path.is_empty(), "Comment path cannot be empty");
        ensure!(line > 0, "Inline comment line must be positive");
        if let Some(start) = start_line {
            ensure!(
                start > 0 && start <= line,
                "Inline comment start line must be between 1 and {line}"
            );
        }
        let side = if old_side { "LEFT" } else { "RIGHT" };
        let endpoint = format!("repos/{repo}/pulls/{}/comments", pr.number);
        let mut payload = serde_json::json!({
            "commit_id": commit_id,
            "path": path,
            "line": line,
            "side": side,
            "body": body,
        });
        if let Some(start) = start_line.filter(|&s| s != line) {
            payload["start_line"] = serde_json::json!(start);
            payload["start_side"] = serde_json::json!(side);
        }
        let bytes = serde_json::to_vec(&payload)?;
        let out = self.run_with_stdin(
            root,
            &[
                "api",
                "--hostname",
                &host,
                "-X",
                "POST",
                &endpoint,
                "--input",
                "-",
            ],
            &bytes,
        )?;
        let parsed: serde_json::Value =
            serde_json::from_slice(&out).context("Invalid GitHub inline comment response")?;
        let comment_id = parsed
            .get("id")
            .and_then(|v| match v {
                serde_json::Value::Number(n) => Some(n.to_string()),
                serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
                _ => None,
            })
            .context("GitHub inline comment response missing id")?;
        let thread_node_id = parsed
            .get("node_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Ok(PostedCommentRef {
            comment_id,
            thread_node_id,
        })
    }

    fn post_issue_comment(
        &self,
        root: &Path,
        pr: &PullRequest,
        body: &str,
    ) -> Result<PostedCommentRef> {
        let (host, repo) = self.verified_pr_repo(root, pr)?;
        let body = body.trim();
        ensure!(!body.is_empty(), "Comment body cannot be empty");
        let selector = format!("https://{host}/{repo}/pull/{}", pr.number);
        let out = self.run(root, &["pr", "comment", &selector, "--body", body])?;
        let text = String::from_utf8_lossy(&out);
        let trimmed = text.trim();
        let comment_id = trimmed
            .rsplit_once("issuecomment-")
            .map(|(_, id)| {
                id.chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
            })
            .filter(|s| !s.is_empty())
            .or_else(|| (!trimmed.is_empty()).then(|| trimmed.to_owned()))
            .unwrap_or_else(|| format!("pr-{}-issue-comment", pr.number));
        Ok(PostedCommentRef {
            comment_id,
            thread_node_id: None,
        })
    }

    fn resolve_review_thread(
        &self,
        root: &Path,
        pr: &PullRequest,
        thread_node_id: &str,
        resolve: bool,
    ) -> Result<()> {
        let (host, _repo) = self.verified_pr_repo(root, pr)?;
        let thread_node_id = thread_node_id.trim();
        ensure!(!thread_node_id.is_empty(), "Review thread node ID cannot be empty");
        let query = if resolve {
            "mutation($id: ID!) { resolveReviewThread(input: { threadId: $id }) { thread { id isResolved } } }"
        } else {
            "mutation($id: ID!) { unresolveReviewThread(input: { threadId: $id }) { thread { id isResolved } } }"
        };
        let payload = serde_json::json!({
            "query": query,
            "variables": { "id": thread_node_id },
        });
        let bytes = serde_json::to_vec(&payload)?;
        let out = self.run_with_stdin(
            root,
            &["api", "--hostname", &host, "graphql", "--input", "-"],
            &bytes,
        )?;
        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out)
            && let Some(errors) = val.get("errors").and_then(|e| e.as_array())
            && !errors.is_empty()
        {
            let msg = errors[0]
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("GraphQL error");
            bail!("GitHub GraphQL error: {msg}");
        }
        Ok(())
    }

    fn list_grouped_prs(&self, root: &Path) -> Result<GroupedPrList> {
        const SUMMARY_FIELDS: &str =
            "number,title,author,headRefName,baseRefName,isDraft,updatedAt,url";
        let mut grouped = GroupedPrList::default();
        let mut seen = std::collections::HashSet::new();
        let mut successes = 0usize;
        let mut first_fatal: Option<anyhow::Error> = None;

        match self.run(root, &["pr", "view", "--json", SUMMARY_FIELDS]) {
            Ok(bytes) => {
                let raw: PrSummaryJson =
                    serde_json::from_slice(&bytes).context("Invalid gh pr view response")?;
                let summary: PrSummary = raw.into();
                seen.insert(summary.number);
                grouped.current_branch = Some(summary);
                successes += 1;
            }
            Err(err) if is_no_branch_pr_error(&err) => {
                // Current branch simply has no PR; not an error or warning.
            }
            Err(err) => {
                grouped
                    .warnings
                    .push(format!("Current branch PR unavailable: {err}"));
                if first_fatal.is_none() {
                    first_fatal = Some(err);
                }
            }
        }

        match self.run(
            root,
            &[
                "pr",
                "list",
                "--search",
                "review-requested:@me",
                "--state",
                "open",
                "--limit",
                "25",
                "--json",
                SUMMARY_FIELDS,
            ],
        ) {
            Ok(bytes) => {
                let items: Vec<PrSummaryJson> =
                    serde_json::from_slice(&bytes).context("Invalid gh pr list response")?;
                for raw in items {
                    let summary: PrSummary = raw.into();
                    if seen.insert(summary.number) {
                        grouped.review_requested.push(summary);
                    }
                }
                successes += 1;
            }
            Err(err) => {
                grouped
                    .warnings
                    .push(format!("Review-requested PRs unavailable: {err}"));
                if first_fatal.is_none() {
                    first_fatal = Some(err);
                }
            }
        }

        match self.run(
            root,
            &[
                "pr",
                "list",
                "--author",
                "@me",
                "--state",
                "open",
                "--limit",
                "25",
                "--json",
                SUMMARY_FIELDS,
            ],
        ) {
            Ok(bytes) => {
                let items: Vec<PrSummaryJson> =
                    serde_json::from_slice(&bytes).context("Invalid gh pr list response")?;
                for raw in items {
                    let summary: PrSummary = raw.into();
                    if seen.insert(summary.number) {
                        grouped.mine.push(summary);
                    }
                }
                successes += 1;
            }
            Err(err) => {
                grouped
                    .warnings
                    .push(format!("Authored PRs unavailable: {err}"));
                if first_fatal.is_none() {
                    first_fatal = Some(err);
                }
            }
        }

        if successes == 0
            && let Some(err) = first_fatal
        {
            return Err(err);
        }

        Ok(grouped)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn authenticated_checkout_selects_host_and_base_repo_for_all_pages() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let exe = root.join("gh");
        std::fs::write(&exe, r#"#!/bin/sh
set -eu
test -z "${GH_REPO:-}"
test "$GH_PROMPT_DISABLED" = 1
host=$(cat host)
case "$1" in
repo)
    test "$*" = "repo view --json url --jq .url"
    echo "https://$host/base/repo"
    ;;
pr)
    if [ -f selector ]; then
        test "$3" = "$(cat selector)" || exit 3
        set -- "$1" "$2" "$4" "$5"
    fi
    test "$2" = view && test "$3" = --json && test "$#" = 4 || exit 2
    if [ -f denied ] && echo "$4" | grep -q statusCheckRollup; then
        echo "checks permission denied" >&2; exit 1
    fi
    cat <<JSON
{"number":42,"title":"Fix","url":"https://$host/base/repo/pull/42","state":"OPEN","isDraft":true,
"headRefName":"feature","baseRefName":"main","headRefOid":"abc123def","body":"Summary","author":{"login":"dev"},
"statusCheckRollup":[
  {"name":"lint","status":"COMPLETED","conclusion":"SUCCESS","workflowName":"CI","detailsUrl":"https://$host/base/repo/actions/runs/9001/job/42001?check_suite_focus=true"},
  {"context":"build","state":"PENDING","targetUrl":"https://$host/base/repo/actions/runs/9002"}
],
"comments":[{"body":"Hi","author":null}],"reviews":[{"body":"","author":{"login":"bob"},"state":"APPROVED"}]}
JSON
    ;;
api)
    test "$*" = "api -i --hostname $host --paginate repos/base/repo/pulls/42/comments?per_page=100"
    if [ -f denied ]; then echo 'forbidden' >&2; exit 1; fi
    echo '[{"path":"a.rs","line":4,"body":"why","user":{"login":"alice"}}]'
    echo '[{"path":"b.rs","side":"LEFT","original_line":5,"body":"old","user":null}]'
    ;;
*) exit 2 ;;
esac
"#).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let forge = GitHub { executable: &exe };
        for host in ["github.com", "git.corp.example"] {
            std::fs::write(root.join("host"), host).unwrap();
            let pr = forge.current_pull_request(root).unwrap();
            assert!(pr.warnings.is_empty(), "{:?}", pr.warnings);
            assert_eq!(pr.state, "DRAFT");
            assert_eq!(pr.head_sha.as_deref(), Some("abc123def"));
            assert_eq!(pr.checks[0].status, "SUCCESS");
            assert_eq!(pr.checks[0].workflow_name.as_deref(), Some("CI"));
            assert_eq!(pr.checks[0].run_id, Some(9001));
            assert_eq!(pr.checks[0].job_id, Some(42001));
            assert_eq!(pr.checks[1].status, "PENDING");
            assert_eq!(pr.checks[1].run_id, Some(9002));
            assert_eq!(pr.checks[1].job_id, None);
            assert_eq!(pr.discussion.len(), 4);
            assert_eq!(pr.discussion[1].review_state.as_deref(), Some("APPROVED"));
            let loc = pr.discussion[3].location.as_ref().unwrap();
            assert!(loc.outdated && loc.old_side && loc.line == Some(5));
            let expected = format!("https://{host}/base/repo/pull/42");
            for (query, selector) in [
                ("#42".to_owned(), "42"),
                ("42".to_owned(), "42"),
                (format!("{expected}/files#diff-a"), expected.as_str()),
                (format!("{expected}?query=1"), expected.as_str()),
            ] {
                std::fs::write(root.join("selector"), selector).unwrap();
                let pr = forge.pull_request(root, &query.parse().unwrap()).unwrap();
                assert!(pr.allow_local_jumps);
                assert_eq!(pr.discussion.len(), 4);
            }
            let other = format!("https://{host}/other/repo/pull/42");
            std::fs::write(root.join("selector"), &other).unwrap();
            let pr = forge.pull_request(root, &other.parse().unwrap()).unwrap();
            assert!(!pr.allow_local_jumps);
            std::fs::remove_file(root.join("selector")).unwrap();
        }
        std::fs::write(root.join("denied"), "").unwrap();
        let pr = forge.current_pull_request(root).unwrap();
        assert_eq!(pr.warnings.len(), 2);
        assert_eq!(pr.discussion.len(), 2);
        std::fs::write(root.join("selector"), "42").unwrap();
        let pr = forge
            .pull_request(root, &PullRequestTarget::Number(42))
            .unwrap();
        assert_eq!(pr.warnings.len(), 2);
        assert_eq!(pr.discussion.len(), 2);
        for invalid in [
            "https://foreign.example/base/repo/pull/42",
            "https://git.corp.example/base/repo/issues/42",
            "https://github.com/../repo/pull/42",
            "https://github.com/base/repo/pull/0",
            "https://user:pass@github.com/base/repo/pull/42",
        ] {
            assert!(forge.url_selector(root, invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn pull_request_selectors_only_accept_numbers_or_https_links() {
        assert_eq!(
            " ".parse::<PullRequestTarget>().unwrap(),
            PullRequestTarget::Current
        );
        for invalid in [
            "--help",
            "#0",
            "1 2",
            "-3",
            "branch",
            "http://host/r/r/pull/42",
        ] {
            assert!(invalid.parse::<PullRequestTarget>().is_err(), "{invalid}");
        }
    }

    #[test]
    fn parse_actions_ids_extracts_run_and_job_ids() {
        assert_eq!(
            parse_actions_ids(
                "https://github.com/org/repo/actions/runs/123456/job/789012?check_suite_focus=true"
            ),
            (Some(123456), Some(789012))
        );
        assert_eq!(
            parse_actions_ids("https://git.corp.example/org/repo/actions/runs/555/jobs/666#step:1"),
            (Some(555), Some(666))
        );
        assert_eq!(
            parse_actions_ids("https://github.com/org/repo/actions/runs/999"),
            (Some(999), None)
        );
        assert_eq!(
            parse_actions_ids("https://github.com/org/repo/actions/runs/0/job/12"),
            (None, None)
        );
        assert_eq!(
            parse_actions_ids("https://app.netlify.com/sites/demo/deploys/abc"),
            (None, None)
        );
    }

    #[test]
    fn sanitize_job_log_strips_ansi_and_caps_lines_and_bytes() {
        let raw = b"\x1b[32mPASS\x1b[0m\tline 1\r\n\x1b]0;title\x07\x1b[1;31mFAIL\x1b[0m line 2\n";
        assert_eq!(sanitize_job_log(raw), "PASS    line 1\nFAIL line 2");

        let many_lines: String = (0..4_500).map(|i| format!("line-{i}\n")).collect();
        let capped_lines = sanitize_job_log(many_lines.as_bytes());
        assert!(capped_lines.lines().count() <= MAX_JOB_LOG_LINES);
        assert!(capped_lines.starts_with("[... earlier log output truncated ...]"));
        assert!(capped_lines.ends_with("line-4499"));

        let huge_bytes = format!("{}\n", "x".repeat(400)).repeat(1_000);
        let capped_bytes = sanitize_job_log(huge_bytes.as_bytes());
        assert!(capped_bytes.len() <= MAX_JOB_LOG_BYTES);
        assert!(capped_bytes.starts_with("[... earlier log output truncated ...]"));
    }

    #[test]
    fn actionable_github_commands_use_verified_hosts_and_exact_args() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let exe = root.join("gh");
        let log_file = root.join("invocations.log");
        let stdin_file = root.join("stdin.json");
        std::fs::write(
            &exe,
            format!(
                r#"#!/bin/sh
set -eu
echo "$*" >> "{log}"
case "$1" in
repo)
    echo "https://git.corp.example/org/repo"
    ;;
api)
    if [ "$2" = "--hostname" ] && [ "$4" = "graphql" ]; then
        cat > "{stdin}"
        echo '{{"data":{{"resolveReviewThread":{{"thread":{{"id":"PRRT_1","isResolved":true}}}}}}}}'
        exit 0
    fi
    if [ "$2" = "--hostname" ] && [ "$4" = "-X" ] && [ "$5" = "POST" ]; then
        cat > "{stdin}"
        echo '{{"id": 101, "node_id": "PRRC_kwDO101"}}'
        exit 0
    fi
    if [ -f api_fail ]; then
        echo "log api forbidden" >&2
        exit 1
    fi
    printf '\033[32mstep ok\033[0m\r\nsecond line\n'
    ;;
run)
    if [ "$2" = "view" ]; then
        printf '\033[31mfallback log\033[0m\n'
        exit 0
    fi
    if [ "$2" = "rerun" ]; then
        exit 0
    fi
    exit 2
    ;;
pr)
    if [ "$2" = "comment" ]; then
        echo "https://github.com/org/repo/pull/42#issuecomment-777888"
    fi
    exit 0
    ;;
*)
    exit 2
    ;;
esac
"#,
                log = log_file.display(),
                stdin = stdin_file.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();

        let forge = GitHub { executable: &exe };
        let pr = PullRequest {
            number: 42,
            title: "Actionable PR".into(),
            url: "https://github.com/org/repo/pull/42".into(),
            author: "dev".into(),
            state: "OPEN".into(),
            source: "feat".into(),
            target: "main".into(),
            head_sha: Some("deadbeef".into()),
            body: String::new(),
            checks: Vec::new(),
            discussion: Vec::new(),
            warnings: Vec::new(),
            allow_local_jumps: true,
        };
        let check_with_job = Check {
            name: "test".into(),
            status: "FAILURE".into(),
            details_url: Some("https://github.com/org/repo/actions/runs/100/job/200".into()),
            workflow_name: Some("CI".into()),
            run_id: Some(100),
            job_id: Some(200),
        };
        let check_run_only = Check {
            name: "lint".into(),
            status: "FAILURE".into(),
            details_url: Some("https://github.com/org/repo/actions/runs/101".into()),
            workflow_name: None,
            run_id: Some(101),
            job_id: None,
        };

        // 1. Primary API job log fetch strips ANSI.
        let log = forge.fetch_job_log(root, &pr, &check_with_job).unwrap();
        assert_eq!(log, "step ok\nsecond line");

        // 2. Fallback to `gh run view --job --log` when API log fails.
        std::fs::write(root.join("api_fail"), "").unwrap();
        let fallback = forge.fetch_job_log(root, &pr, &check_with_job).unwrap();
        assert_eq!(fallback, "fallback log");
        std::fs::remove_file(root.join("api_fail")).unwrap();

        // 3. Rerun with job_id uses --job; rerun with only run_id uses --failed.
        let msg = forge.rerun_check(root, &pr, &check_with_job).unwrap();
        assert!(msg.contains("test"));
        let msg2 = forge.rerun_check(root, &pr, &check_run_only).unwrap();
        assert!(msg2.contains("lint"));

        // 4. Reviews: approve omits empty body; comment/request-changes require non-empty body.
        forge
            .submit_review(root, &pr, PrReviewEvent::Approve, "   ")
            .unwrap();
        forge
            .submit_review(root, &pr, PrReviewEvent::Approve, "Looks great")
            .unwrap();
        assert!(
            forge
                .submit_review(root, &pr, PrReviewEvent::Comment, "")
                .is_err()
        );
        assert!(
            forge
                .submit_review(root, &pr, PrReviewEvent::RequestChanges, "  ")
                .is_err()
        );
        forge
            .submit_review(root, &pr, PrReviewEvent::Comment, "One question")
            .unwrap();
        forge
            .submit_review(root, &pr, PrReviewEvent::RequestChanges, "Fix panic")
            .unwrap();

        // 5. Merge methods.
        forge.merge_pr(root, &pr, MergeMethod::Squash).unwrap();
        forge.merge_pr(root, &pr, MergeMethod::Merge).unwrap();
        forge.merge_pr(root, &pr, MergeMethod::Rebase).unwrap();

        // 6. Inline comment writes JSON payload over stdin (handles @-prefixed body safely)
        // and supports multi-line start_line/start_side.
        let posted_ref = forge
            .post_inline_comment(root, &pr, "src/lib.rs", Some(15), 19, true, "@alice check null")
            .unwrap();
        assert_eq!(posted_ref.comment_id, "101");
        assert_eq!(posted_ref.thread_node_id.as_deref(), Some("PRRC_kwDO101"));
        let posted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&stdin_file).unwrap()).unwrap();
        assert_eq!(posted["commit_id"], "deadbeef");
        assert_eq!(posted["path"], "src/lib.rs");
        assert_eq!(posted["start_line"], 15);
        assert_eq!(posted["start_side"], "LEFT");
        assert_eq!(posted["line"], 19);
        assert_eq!(posted["side"], "LEFT");
        assert_eq!(posted["body"], "@alice check null");

        let mut no_sha = pr.clone();
        no_sha.head_sha = None;
        assert!(
            forge
                .post_inline_comment(root, &no_sha, "src/lib.rs", None, 19, false, "hi")
                .is_err()
        );

        // 7. Issue comment fallback parses issuecomment ID from URL.
        let issue_ref = forge
            .post_issue_comment(root, &pr, "File-level note")
            .unwrap();
        assert_eq!(issue_ref.comment_id, "777888");
        assert!(forge.post_issue_comment(root, &pr, "   ").is_err());

        // 7b. GraphQL resolve_review_thread sends mutation payload over stdin.
        forge
            .resolve_review_thread(root, &pr, "PRRT_1", true)
            .unwrap();
        let gql: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&stdin_file).unwrap()).unwrap();
        assert!(gql["query"].as_str().unwrap().contains("resolveReviewThread"));
        assert_eq!(gql["variables"]["id"], "PRRT_1");
        forge
            .resolve_review_thread(root, &pr, "PRRT_1", false)
            .unwrap();
        let gql_unresolve: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&stdin_file).unwrap()).unwrap();
        assert!(
            gql_unresolve["query"]
                .as_str()
                .unwrap()
                .contains("unresolveReviewThread")
        );

        // 8. Enterprise host verification blocks unverified foreign hosts.
        let mut foreign = pr.clone();
        foreign.url = "https://evil.example/org/repo/pull/42".into();
        assert!(forge.merge_pr(root, &foreign, MergeMethod::Squash).is_err());
        assert!(forge.fetch_job_log(root, &foreign, &check_with_job).is_err());

        // Verified enterprise host succeeds.
        let mut corp = pr.clone();
        corp.url = "https://git.corp.example/org/repo/pull/42".into();
        forge.merge_pr(root, &corp, MergeMethod::Squash).unwrap();

        let invocations = std::fs::read_to_string(&log_file).unwrap();
        assert!(invocations.contains("api --hostname github.com repos/org/repo/actions/jobs/200/logs"));
        assert!(invocations.contains("run view 100 --repo github.com/org/repo --job 200 --log"));
        assert!(invocations.contains("run rerun 100 --repo github.com/org/repo --job 200"));
        assert!(invocations.contains("run rerun 101 --repo github.com/org/repo --failed"));
        assert!(invocations.contains("pr review https://github.com/org/repo/pull/42 --approve\n"));
        assert!(invocations.contains(
            "pr review https://github.com/org/repo/pull/42 --approve --body Looks great"
        ));
        assert!(invocations.contains(
            "pr review https://github.com/org/repo/pull/42 --comment --body One question"
        ));
        assert!(invocations.contains(
            "pr review https://github.com/org/repo/pull/42 --request-changes --body Fix panic"
        ));
        assert!(invocations.contains("pr merge https://github.com/org/repo/pull/42 --squash"));
        assert!(invocations.contains("pr merge https://github.com/org/repo/pull/42 --merge"));
        assert!(invocations.contains("pr merge https://github.com/org/repo/pull/42 --rebase"));
        assert!(invocations.contains(
            "api --hostname github.com -X POST repos/org/repo/pulls/42/comments --input -"
        ));
        assert!(invocations.contains(
            "pr comment https://github.com/org/repo/pull/42 --body File-level note"
        ));
        assert!(invocations.contains("api --hostname github.com graphql --input -"));
        assert!(!invocations.contains("evil.example"));
    }

    #[test]
    fn validate_pr_anchor_checks_single_hunk_multiline_old_side_and_fallback() {
        use crate::model::{DiffHunk, DiffLine, DiffLineKind, FileImportance, FileStatus};

        let diffs = vec![FileDiff {
            path: "src/lib.rs".into(),
            old_path: None,
            status: FileStatus::Modified,
            importance: FileImportance::Core,
            muted: false,
            binary: false,
            added: 3,
            deleted: 2,
            file_sha: "sha1".into(),
            hunks: vec![
                DiffHunk {
                    header: "@@ -10,3 +10,3 @@".into(),
                    old_start: 10,
                    old_count: 3,
                    new_start: 10,
                    new_count: 3,
                    hash: "h1".into(),
                    lines: vec![
                        DiffLine { kind: DiffLineKind::Context, old_line: Some(10), new_line: Some(10), text: "a".into() },
                        DiffLine { kind: DiffLineKind::Delete, old_line: Some(11), new_line: None, text: "old1".into() },
                        DiffLine { kind: DiffLineKind::Delete, old_line: Some(12), new_line: None, text: "old2".into() },
                        DiffLine { kind: DiffLineKind::Add, old_line: None, new_line: Some(11), text: "new1".into() },
                        DiffLine { kind: DiffLineKind::Add, old_line: None, new_line: Some(12), text: "new2".into() },
                    ],
                },
                DiffHunk {
                    header: "@@ -50,2 +50,2 @@".into(),
                    old_start: 50,
                    old_count: 2,
                    new_start: 50,
                    new_count: 2,
                    hash: "h2".into(),
                    lines: vec![
                        DiffLine { kind: DiffLineKind::Context, old_line: Some(50), new_line: Some(50), text: "b".into() },
                        DiffLine { kind: DiffLineKind::Add, old_line: None, new_line: Some(51), text: "c".into() },
                    ],
                },
            ],
            symbols: Vec::new(),
        }];

        let make = |kind, start, end| ThreadAnchor {
            kind,
            file: "src/lib.rs".into(),
            symbol_path: None,
            start_line: start,
            end_line: end,
            hunk_hash: "h1".into(),
            snippet: String::new(),
            context_before: Vec::new(),
            context_after: Vec::new(),
            file_sha: None,
        };

        assert_eq!(
            validate_pr_anchor(&make(AnchorKind::File, 0, 0), &diffs),
            PublishCheck::FileFallback { reason: "File-level comment".into() }
        );
        assert_eq!(
            validate_pr_anchor(&make(AnchorKind::Lines, 11, 11), &diffs),
            PublishCheck::InlineSingleLine { line: 11, old_side: false }
        );
        assert_eq!(
            validate_pr_anchor(&make(AnchorKind::Lines, 10, 12), &diffs),
            PublishCheck::InlineMultiLine { start_line: 10, line: 12, old_side: false }
        );
        // Spanning across h1 and h2 falls back cleanly.
        match validate_pr_anchor(&make(AnchorKind::Lines, 12, 50), &diffs) {
            PublishCheck::FileFallback { reason } => assert!(reason.contains("multiple hunks")),
            other => panic!("expected FileFallback, got {other:?}"),
        }
        // Outside all hunks falls back cleanly.
        match validate_pr_anchor(&make(AnchorKind::Lines, 30, 32), &diffs) {
            PublishCheck::FileFallback { reason } => assert!(reason.contains("outside diff hunk")),
            other => panic!("expected FileFallback, got {other:?}"),
        }
        // Old-side only lines when hunk has only deletions.
        let del_diffs = vec![FileDiff {
            path: "src/del.rs".into(),
            old_path: None,
            status: FileStatus::Modified,
            importance: FileImportance::Core,
            muted: false,
            binary: false,
            added: 0,
            deleted: 2,
            file_sha: "sha2".into(),
            hunks: vec![DiffHunk {
                header: "@@ -20,2 +20,0 @@".into(),
                old_start: 20,
                old_count: 2,
                new_start: 20,
                new_count: 0,
                hash: "hd".into(),
                lines: vec![
                    DiffLine { kind: DiffLineKind::Delete, old_line: Some(20), new_line: None, text: "d1".into() },
                    DiffLine { kind: DiffLineKind::Delete, old_line: Some(21), new_line: None, text: "d2".into() },
                ],
            }],
            symbols: Vec::new(),
        }];
        let mut del_anchor = make(AnchorKind::Lines, 20, 21);
        del_anchor.file = "src/del.rs".into();
        assert_eq!(
            validate_pr_anchor(&del_anchor, &del_diffs),
            PublishCheck::InlineMultiLine { start_line: 20, line: 21, old_side: true }
        );
    }

    #[test]
    fn parse_http_headers_and_recommended_poll_interval_handle_rate_limits() {
        let raw = b"HTTP/2 200\r\nETag: W/\"abc123\"\r\nX-RateLimit-Remaining: 42\r\nX-RateLimit-Reset: 1700000300\r\n\r\n[{\"id\":1}]";
        let (status, etag, rate, body) = parse_http_response_with_headers(raw).unwrap();
        assert_eq!(status, 200);
        assert_eq!(etag.as_deref(), Some("W/\"abc123\""));
        assert_eq!(rate.remaining, Some(42));
        assert_eq!(rate.reset_at, Some(1_700_000_300));
        assert_eq!(rate.retry_after_secs, None);
        assert_eq!(body, b"[{\"id\":1}]");

        let lf_304 = b"HTTP/1.1 304 Not Modified\nETag: \"v1\"\nRetry-After: 45\n\n";
        let (status, etag, rate, body) = parse_http_response_with_headers(lf_304).unwrap();
        assert_eq!(status, 304);
        assert_eq!(etag.as_deref(), Some("\"v1\""));
        assert_eq!(rate.retry_after_secs, Some(45));
        assert!(body.is_empty());

        // Plain JSON from shims returns None.
        assert!(parse_http_response_with_headers(b"[{\"id\":1}]").is_none());

        let base = Duration::from_secs(10);
        assert_eq!(
            recommended_poll_interval(
                base,
                &RateLimitState { remaining: Some(500), reset_at: None, retry_after_secs: None },
                1_700_000_000
            ),
            Duration::from_secs(10)
        );
        assert_eq!(
            recommended_poll_interval(
                base,
                &RateLimitState { remaining: Some(80), reset_at: None, retry_after_secs: None },
                1_700_000_000
            ),
            Duration::from_secs(60)
        );
        assert_eq!(
            recommended_poll_interval(
                base,
                &RateLimitState { remaining: Some(10), reset_at: None, retry_after_secs: None },
                1_700_000_000
            ),
            Duration::from_secs(120)
        );
        assert_eq!(
            recommended_poll_interval(
                base,
                &RateLimitState {
                    remaining: Some(0),
                    reset_at: Some(1_700_000_180),
                    retry_after_secs: None
                },
                1_700_000_000
            ),
            Duration::from_secs(180)
        );
        assert_eq!(
            recommended_poll_interval(
                base,
                &RateLimitState { remaining: Some(500), reset_at: None, retry_after_secs: Some(75) },
                1_700_000_000
            ),
            Duration::from_secs(75)
        );
    }

    #[test]
    fn inline_comments_caches_etag_and_reuses_body_on_304() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let exe = root.join("gh");
        let log_file = root.join("etag.log");
        std::fs::write(
            &exe,
            format!(
                r#"#!/bin/sh
set -eu
echo "$*" >> "{log}"
case "$*" in
*"If-None-Match: \"etag-pr-909\""*)
    printf 'HTTP/2 304\r\nETag: "etag-pr-909"\r\nX-RateLimit-Remaining: 4999\r\n\r\n'
    ;;
*)
    printf 'HTTP/2 200\r\nETag: "etag-pr-909"\r\nX-RateLimit-Remaining: 4998\r\n\r\n[{{"id":9,"node_id":"PRRC_9","path":"src/lib.rs","line":7,"body":"cached comment","user":{{"login":"alice"}}}}]'
    ;;
esac
"#,
                log = log_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();

        let forge = GitHub { executable: &exe };
        let pr = PullRequest {
            number: 909,
            title: "ETag PR".into(),
            url: "https://github.com/org/etag-repo/pull/909".into(),
            author: "dev".into(),
            state: "OPEN".into(),
            source: "feat".into(),
            target: "main".into(),
            head_sha: Some("abc".into()),
            body: String::new(),
            checks: Vec::new(),
            discussion: Vec::new(),
            warnings: Vec::new(),
            allow_local_jumps: true,
        };

        let first = forge.inline_comments(root, &pr).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].body, "cached comment");
        assert_eq!(first[0].comment_id.as_deref(), Some("9"));
        assert_eq!(first[0].thread_node_id.as_deref(), Some("PRRC_9"));

        let second = forge.inline_comments(root, &pr).unwrap();
        assert_eq!(second, first);

        let log = std::fs::read_to_string(&log_file).unwrap();
        assert!(log.contains("If-None-Match: \"etag-pr-909\""));
    }

    #[test]
    fn list_grouped_prs_groups_deduplicates_and_collects_partial_warnings() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let exe = root.join("gh");
        std::fs::write(
            &exe,
            r#"#!/bin/sh
set -eu
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
    if [ -f no_branch_pr ]; then
        echo "no pull requests found for branch \"main\"" >&2
        exit 1
    fi
    cat <<'JSON'
{"number":10,"title":"Current branch PR","author":{"login":"me"},"headRefName":"feat/current","baseRefName":"main","isDraft":false,"updatedAt":"2026-01-01T00:00:00Z","url":"https://github.com/org/repo/pull/10"}
JSON
    exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "list" ]; then
    case "$*" in
    *"review-requested:@me"*)
        if [ -f fail_review_req ]; then
            echo "rate limited" >&2
            exit 1
        fi
        cat <<'JSON'
[
  {"number":10,"title":"Duplicate of current","author":{"login":"me"},"headRefName":"feat/current","baseRefName":"main","isDraft":false,"updatedAt":"2026-01-01T00:00:00Z","url":"https://github.com/org/repo/pull/10"},
  {"number":20,"title":"Needs my review","author":{"login":"alice"},"headRefName":"fix/cache","baseRefName":"main","isDraft":false,"updatedAt":"2026-01-02T00:00:00Z","url":"https://github.com/org/repo/pull/20"}
]
JSON
        exit 0
        ;;
    *"--author @me"*)
        if [ -f fail_mine ]; then
            echo "api timeout" >&2
            exit 1
        fi
        cat <<'JSON'
[
  {"number":10,"title":"Duplicate of current","author":{"login":"me"},"headRefName":"feat/current","baseRefName":"main","isDraft":false,"updatedAt":"2026-01-01T00:00:00Z","url":"https://github.com/org/repo/pull/10"},
  {"number":20,"title":"Duplicate of review req","author":{"login":"alice"},"headRefName":"fix/cache","baseRefName":"main","isDraft":false,"updatedAt":"2026-01-02T00:00:00Z","url":"https://github.com/org/repo/pull/20"},
  {"number":30,"title":"My draft PR","author":{"login":"me"},"headRefName":"feat/draft","baseRefName":"main","isDraft":true,"updatedAt":"2026-01-03T00:00:00Z","url":"https://github.com/org/repo/pull/30"}
]
JSON
        exit 0
        ;;
    esac
fi
exit 2
"#,
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let forge = GitHub { executable: &exe };

        // 1. All 3 queries succeed with strict deduplication: This branch > Review requested > Mine.
        let grouped = forge.list_grouped_prs(root).unwrap();
        assert!(grouped.warnings.is_empty(), "{:?}", grouped.warnings);
        assert_eq!(grouped.current_branch.as_ref().map(|p| p.number), Some(10));
        assert_eq!(
            grouped
                .review_requested
                .iter()
                .map(|p| p.number)
                .collect::<Vec<_>>(),
            vec![20]
        );
        assert_eq!(
            grouped.mine.iter().map(|p| p.number).collect::<Vec<_>>(),
            vec![30]
        );
        assert!(grouped.mine[0].is_draft);

        // 2. Branch with no PR is silent (no warning) and PR #10 now surfaces in review_requested.
        std::fs::write(root.join("no_branch_pr"), "").unwrap();
        let no_branch = forge.list_grouped_prs(root).unwrap();
        assert!(no_branch.warnings.is_empty(), "{:?}", no_branch.warnings);
        assert!(no_branch.current_branch.is_none());
        assert_eq!(
            no_branch
                .review_requested
                .iter()
                .map(|p| p.number)
                .collect::<Vec<_>>(),
            vec![10, 20]
        );
        assert_eq!(
            no_branch.mine.iter().map(|p| p.number).collect::<Vec<_>>(),
            vec![30]
        );

        // 3. Partial failure records a non-fatal warning while returning available sections.
        std::fs::write(root.join("fail_review_req"), "").unwrap();
        let partial = forge.list_grouped_prs(root).unwrap();
        assert_eq!(partial.warnings.len(), 1);
        assert!(partial.warnings[0].contains("rate limited"));
        assert!(partial.review_requested.is_empty());
        assert_eq!(
            partial.mine.iter().map(|p| p.number).collect::<Vec<_>>(),
            vec![10, 20, 30]
        );

        // 4. Total failure returns Err.
        std::fs::write(root.join("fail_mine"), "").unwrap();
        assert!(forge.list_grouped_prs(root).is_err());
    }
}
