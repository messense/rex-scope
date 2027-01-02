use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

const MAX_JOB_LOG_BYTES: usize = 256 * 1024;
const MAX_JOB_LOG_LINES: usize = 4_000;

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

    fn post_inline_comment(
        &self,
        _root: &Path,
        _pr: &PullRequest,
        _path: &str,
        _line: u32,
        _old_side: bool,
        _body: &str,
    ) -> Result<()> {
        bail!("Posting inline comments is not supported by this forge")
    }

    fn post_issue_comment(&self, _root: &Path, _pr: &PullRequest, _body: &str) -> Result<()> {
        bail!("Posting pull request comments is not supported by this forge")
    }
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
        let bytes = self.run(root, &["api", "--hostname", host, "--paginate", &endpoint])?;
        let mut comments = Vec::new();
        for page in serde_json::Deserializer::from_slice(&bytes).into_iter::<Vec<InlineComment>>() {
            for item in page? {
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
        line: u32,
        old_side: bool,
        body: &str,
    ) -> Result<()> {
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
        let side = if old_side { "LEFT" } else { "RIGHT" };
        let endpoint = format!("repos/{repo}/pulls/{}/comments", pr.number);
        let payload = serde_json::json!({
            "commit_id": commit_id,
            "path": path,
            "line": line,
            "side": side,
            "body": body,
        });
        let bytes = serde_json::to_vec(&payload)?;
        self.run_with_stdin(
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
        Ok(())
    }

    fn post_issue_comment(&self, root: &Path, pr: &PullRequest, body: &str) -> Result<()> {
        let (host, repo) = self.verified_pr_repo(root, pr)?;
        let body = body.trim();
        ensure!(!body.is_empty(), "Comment body cannot be empty");
        let selector = format!("https://{host}/{repo}/pull/{}", pr.number);
        self.run(root, &["pr", "comment", &selector, "--body", body])?;
        Ok(())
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
    test "$*" = "api --hostname $host --paginate repos/base/repo/pulls/42/comments?per_page=100"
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
    if [ "$2" = "--hostname" ] && [ "$4" = "-X" ] && [ "$5" = "POST" ]; then
        cat > "{stdin}"
        echo '{{"id": 1}}'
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

        // 6. Inline comment writes JSON payload over stdin (handles @-prefixed body safely).
        forge
            .post_inline_comment(root, &pr, "src/lib.rs", 19, true, "@alice check null")
            .unwrap();
        let posted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&stdin_file).unwrap()).unwrap();
        assert_eq!(posted["commit_id"], "deadbeef");
        assert_eq!(posted["path"], "src/lib.rs");
        assert_eq!(posted["line"], 19);
        assert_eq!(posted["side"], "LEFT");
        assert_eq!(posted["body"], "@alice check null");

        let mut no_sha = pr.clone();
        no_sha.head_sha = None;
        assert!(
            forge
                .post_inline_comment(root, &no_sha, "src/lib.rs", 19, false, "hi")
                .is_err()
        );

        // 7. Issue comment fallback.
        forge
            .post_issue_comment(root, &pr, "File-level note")
            .unwrap();
        assert!(forge.post_issue_comment(root, &pr, "   ").is_err());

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
        assert!(!invocations.contains("evil.example"));
    }
}
