mod notes;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use rex_scope::agent::{self, DispatchMode};
use rex_scope::forge::{Forge, GitHub, PullRequestTarget};
use rex_scope::install::{self, InstallOptions};
use rex_scope::model::{
    BriefAnnotation, BriefStep, DiffScope, FileDiff, PrScopeRef, ReviewBrief, ReviewSalience,
    ReviewState, ReviewStatus, ReviewThread, SymbolChange, ThreadStatus, review_key,
};
use rex_scope::rex::{self, AgentActivity, AgentPane};
use rex_scope::store::{self, Store};
use rex_scope::tui::{self, LaunchOptions};
use rex_scope::vcs::{self, RepoContext};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn write_stdout(text: &str) -> Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(text.as_bytes())?;
    out.flush()?;
    Ok(())
}

pub(crate) fn write_stdout_line(line: &str) -> Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(line.as_bytes())?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

fn is_broken_pipe(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
    })
}

#[derive(Debug, Parser)]
#[command(
    name = "rex-scope",
    version,
    about = "Symbol-first, agent-paired code review for Rex"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Launch the interactive Ratatui review TUI (default when no subcommand is given)
    View(ViewArgs),
    /// Review a GitHub pull request or open the grouped PR list
    Pr(PrArgs),
    /// Review a Markdown plan in an interactive TUI with block annotations and verdicts
    Plan(PlanArgs),
    /// Create, inspect and manage saved reviews
    Review {
        #[command(subcommand)]
        command: ReviewCommands,
    },
    /// Print review progress, thread counts, and linked agent status
    Status(StatusArgs),
    /// Agent workflow commands (list, reply, brief, note, propose, ...)
    Agent {
        #[command(subcommand)]
        command: AgentCommands,
    },
    /// Inspect and validate user config.toml
    Config {
        #[command(subcommand)]
        command: ConfigCommands,
    },
    /// Diagnose Rex integration, agent skill, gh auth, LSP, Mermaid, and config
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// Install Rex Lua plugin, watcher script, init.lua block, and agent skill
    Install(InstallArgs),
    /// Uninstall Rex Lua plugin, watcher script, init.lua block, and agent skill
    Uninstall,
    /// Manage the agent skill definition
    Skill {
        #[command(subcommand)]
        command: SkillCommands,
    },
    /// Internal Rex plugin and host plumbing (not part of the human CLI)
    #[command(hide = true)]
    Internal {
        #[command(subcommand)]
        command: InternalCommands,
    },
}

#[derive(Debug, Subcommand)]
enum InternalCommands {
    /// Run a local Rex action in the specified live Scope block
    Action {
        #[arg(long)]
        block: String,
        #[command(subcommand)]
        action: tui::actions::Action,
    },
    /// List changed files and changed symbols for Rex Quick Open
    Pick(PickArgs),
    /// Discover Git/jj repositories under a directory (dirty repos first)
    Repos(ReposArgs),
    /// Run the Rex 1.1 external block plugin host over REX_PLUGIN_PIPES
    #[command(name = "rex-block")]
    RexBlock(RexBlockArgs),
    /// List waiting agent replies, drafts, and open PR reviews for the Rex Review Inbox block
    Inbox {
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
struct PrArgs {
    #[command(subcommand)]
    command: Option<PrCommands>,
    /// Pull request number (123 or #123) or GitHub HTTPS URL; omit to open the grouped PR list
    target: Option<String>,
    #[arg(long)]
    cwd: Option<PathBuf>,
    #[arg(long)]
    agent_block: Option<String>,
    #[arg(long)]
    file: Option<String>,
    #[arg(long)]
    symbol: Option<String>,
    /// Keep this review in memory only and disable agent integration
    #[arg(long, conflicts_with = "agent_block")]
    no_persist: bool,
}

#[derive(Debug, Subcommand)]
enum PrCommands {
    /// List open pull requests grouped by current branch, review requested, and authored
    List {
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
struct PlanArgs {
    /// Path to the Markdown plan file
    file: PathBuf,
    /// Wait for the human reviewer to submit and print the review to stdout
    #[arg(long, conflicts_with = "print")]
    wait: bool,
    /// Print the formatted review to stdout on submit
    #[arg(long)]
    print: bool,
    /// Deliver the submitted review back to this multiplexer pane ID
    #[arg(long)]
    reply_to: Option<String>,
    /// Write the submitted review output to this file path
    #[arg(long)]
    result: Option<PathBuf>,
    /// Override the plan title shown in the TUI header and review output
    #[arg(long)]
    title: Option<String>,
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
struct ProposeArgs {
    #[command(subcommand)]
    command: Option<ProposeCommands>,
    #[arg(long)]
    cwd: Option<PathBuf>,
    #[arg(long)]
    review: Option<String>,
    /// JSON file containing {"groups":[{"message":"...","hunks":["path#h1"]}]} (reads stdin by default)
    #[arg(long)]
    file: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum ProposeCommands {
    /// List proposed commit groups for a review
    List {
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        review: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Clear the saved commit proposal for a review
    Clear {
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        review: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCommands {
    /// Print the resolved config.toml path
    Path,
    /// Print a commented [keys] reference table for config.toml
    Keys,
    /// Load and validate config.toml
    Check {
        #[arg(long)]
        path: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ScopeArg {
    Uncommitted,
    Branch,
    #[value(name = "last-commit")]
    LastCommit,
    Commit,
    #[value(name = "last-turn")]
    LastTurn,
    Interdiff,
    #[value(name = "pull-request")]
    PullRequest,
}

impl From<ScopeArg> for DiffScope {
    fn from(value: ScopeArg) -> Self {
        match value {
            ScopeArg::Uncommitted => DiffScope::Uncommitted,
            ScopeArg::Branch => DiffScope::Branch,
            ScopeArg::LastCommit => DiffScope::LastCommit,
            ScopeArg::Commit => DiffScope::Commit,
            ScopeArg::LastTurn => DiffScope::LastTurn,
            ScopeArg::Interdiff => DiffScope::Interdiff,
            ScopeArg::PullRequest => DiffScope::PullRequest,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum AgentReplyStatusArg {
    #[value(name = "in_progress")]
    InProgress,
    #[value(name = "addressed")]
    Addressed,
    #[value(name = "explained")]
    Explained,
    #[value(name = "needs_human")]
    NeedsHuman,
}

impl From<AgentReplyStatusArg> for ThreadStatus {
    fn from(value: AgentReplyStatusArg) -> Self {
        match value {
            AgentReplyStatusArg::InProgress => ThreadStatus::InProgress,
            AgentReplyStatusArg::Addressed => ThreadStatus::Addressed,
            AgentReplyStatusArg::Explained => ThreadStatus::Explained,
            AgentReplyStatusArg::NeedsHuman => ThreadStatus::NeedsHuman,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum PlacementArg {
    Right,
    Down,
    Layer,
    Tab,
    #[value(name = "tab-viewer", alias = "tab_viewer")]
    TabViewer,
}

impl PlacementArg {
    fn as_str(self) -> &'static str {
        match self {
            Self::Right => "right",
            Self::Down => "down",
            Self::Layer => "layer",
            Self::Tab => "tab",
            Self::TabViewer => "tab_viewer",
        }
    }
}

#[derive(Debug, Default, Args)]
struct ViewArgs {
    #[arg(long)]
    cwd: Option<PathBuf>,
    #[arg(long)]
    agent_block: Option<String>,
    #[arg(long)]
    file: Option<String>,
    #[arg(long)]
    symbol: Option<String>,
    #[arg(long)]
    review: Option<String>,
    #[arg(long, value_enum)]
    scope: Option<ScopeArg>,
    /// Fetch and open a GitHub pull request without checking it out
    #[arg(long, value_name = "NUMBER")]
    pr: Option<u64>,
    /// Keep this review in memory only and disable agent integration
    #[arg(long, conflicts_with_all = ["review", "agent_block"])]
    no_persist: bool,
}

#[derive(Debug, Subcommand)]
enum ReviewCommands {
    /// Start a new review even if the checkout already has an active review
    Create {
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, value_enum)]
        scope: Option<ScopeArg>,
        /// Compare against a branch or revision (implies --scope branch)
        #[arg(long, conflicts_with_all = ["commit", "pr"])]
        base: Option<String>,
        /// Pin a revision or compare Git trees A..B (implies --scope commit)
        #[arg(long, conflicts_with = "pr")]
        commit: Option<String>,
        /// Fetch and review a GitHub pull request without checking it out (implies --scope pull-request)
        #[arg(long, value_name = "NUMBER")]
        pr: Option<u64>,
        #[arg(long)]
        json: bool,
    },
    /// List saved reviews, most recently updated first
    List {
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        all_repos: bool,
        #[arg(long)]
        json: bool,
    },
    /// Show changed files, symbols and numbered hunks without patch text
    Outline {
        #[arg(long)]
        review: String,
        #[arg(long)]
        json: bool,
    },
    /// Inspect one review, including its threads
    Show {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Rename a review
    Edit {
        id: String,
        #[arg(long)]
        name: String,
    },
    /// Mark a review complete
    Complete { id: String },
    /// Archive a review
    Archive { id: String },
    /// Make a completed or archived review active again
    Reopen { id: String },
    /// Permanently delete a review
    Delete { id: String },
}

#[derive(Debug, Args)]
struct PickArgs {
    #[arg(long)]
    cwd: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct ReposArgs {
    #[arg(long)]
    cwd: Option<PathBuf>,
    #[arg(long, default_value_t = 2)]
    depth: usize,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Subcommand)]
enum AgentCommands {
    /// List open review threads in markdown or JSON
    List {
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        review: Option<String>,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        all: bool,
        /// Restrict output to the comma-separated thread IDs in this batch
        #[arg(long, value_delimiter = ',')]
        threads: Vec<String>,
    },
    /// Post a structured agent reply to a review thread
    Reply(ReplyArgs),
    /// Attach or update the Agent Review Brief walkthrough banner
    Brief(BriefArgs),
    /// Publish or inspect agent explanations without sending review threads
    Note {
        #[command(subcommand)]
        command: notes::NoteCommand,
    },
    /// Propose, list, or clear hunk-to-commit groupings for a review
    Propose(ProposeArgs),
    /// Mark a thread as in_progress
    Start {
        thread_id: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        review: Option<String>,
    },
    /// Remember the checkout as the start of the agent's turn, for the Last Turn scope
    Turn {
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        review: Option<String>,
    },
    /// Flush queued threads to the linked agent block once idle
    #[command(name = "flush-queued")]
    FlushQueued {
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        review: Option<String>,
        #[arg(long)]
        block: Option<String>,
        #[arg(long)]
        submit: bool,
    },
    /// Harvest sandbox-fallback `[T1 addressed] ...` replies from the agent pane
    Harvest {
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        review: Option<String>,
        #[arg(long)]
        block: Option<String>,
    },
    /// Show linked agent pane activity and open agent thread counts
    Status {
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        review: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
struct ReplyArgs {
    thread_id: String,
    #[arg(long, value_enum)]
    status: AgentReplyStatusArg,
    #[arg(short = 'm', long = "message")]
    message: String,
    #[arg(long)]
    cwd: Option<PathBuf>,
    #[arg(long)]
    review: Option<String>,
}

#[derive(Debug, Args)]
struct BriefArgs {
    #[arg(long)]
    summary: String,
    /// Ordered JSON steps with file, optional group and symbol, and note
    #[arg(long, conflicts_with = "steps")]
    walkthrough: Option<PathBuf>,
    #[arg(long = "step")]
    steps: Vec<String>,
    #[arg(long = "focus")]
    focus: Vec<String>,
    #[arg(long = "low")]
    low: Vec<String>,
    #[arg(long = "risk")]
    risks: Vec<String>,
    #[arg(long = "check")]
    checks: Vec<String>,
    #[arg(long)]
    cwd: Option<PathBuf>,
    #[arg(long)]
    review: Option<String>,
}

#[derive(Debug, Args)]
struct StatusArgs {
    #[arg(long)]
    cwd: Option<PathBuf>,
    #[arg(long)]
    review: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct InstallArgs {
    #[arg(long)]
    key: Option<String>,
    #[arg(long, value_enum, default_value_t = PlacementArg::Right)]
    placement: PlacementArg,
    #[arg(long)]
    binary: Option<String>,
    #[arg(long)]
    dry_run: bool,
    /// Write plugin files and agent skill without modifying init.lua
    #[arg(long)]
    plugin_only: bool,
}

#[derive(Debug, Subcommand)]
enum SkillCommands {
    /// Install the thin rex-scope agent skill SKILL.md
    Setup {
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// Print the full current rex-scope agent workflow guide
    Show,
    /// Check whether the installed SKILL.md matches this binary
    Status {
        #[arg(long)]
        dir: Option<PathBuf>,
    },
}

#[derive(Debug, Args)]
struct RexBlockArgs {
    /// Reject block.restore requests when session resume is disabled
    #[arg(long)]
    no_resume: bool,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn resolve_cwd(cwd: Option<&Path>) -> Result<PathBuf> {
    match cwd {
        Some(dir) => Ok(dir.to_path_buf()),
        None => env::current_dir().context("failed to determine current directory"),
    }
}

fn load_review_context(
    store: &Store,
    cwd: Option<&Path>,
    review_id: Option<&str>,
) -> Result<(RepoContext, ReviewState)> {
    if let Some(id) = review_id {
        let state = store.load_by_id(id)?;
        let repo = vcs::detect_repo(Path::new(&state.repo_root)).unwrap_or_else(|_| RepoContext {
            root: PathBuf::from(&state.repo_root),
            vcs: state.vcs,
            default_branch: None,
        });
        return Ok((repo, state));
    }

    let dir = resolve_cwd(cwd)?;
    let repo = vcs::detect_repo(&dir)?;
    let repo_root = repo.root.to_string_lossy().into_owned();
    let branch = vcs::checkout_branch(&repo)?;
    let state = store
        .active_for_repo(&repo_root, Some(&branch), None)?
        .context(
            "no active review for this checkout. Run `rex-scope review create` or `rex-scope view`",
        )?;
    Ok((repo, state))
}

fn default_skill_dir() -> Result<PathBuf> {
    if let Some(home) = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE"))
        && !home.is_empty()
    {
        return Ok(PathBuf::from(home).join(".agents").join("skills"));
    }
    bail!("HOME is not set");
}

#[derive(Debug, Serialize)]
struct PickItem {
    id: String,
    kind: String,
    file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    symbol: Option<String>,
    title: String,
    subtitle: String,
    added: usize,
    deleted: usize,
    detail: String,
}

#[derive(Debug, Serialize)]
struct PickOutput {
    items: Vec<PickItem>,
}

fn build_pick_items(diffs: &[FileDiff], repo_files: &[String]) -> Vec<PickItem> {
    let mut items = Vec::new();
    let mut seen_paths = std::collections::BTreeSet::new();
    for file in diffs {
        seen_paths.insert(file.path.as_str());
        if file.muted {
            continue;
        }
        items.push(PickItem {
            id: format!("file:{}", file.path),
            kind: "file".to_string(),
            file: file.path.clone(),
            symbol: None,
            title: file.path.clone(),
            subtitle: format!(
                "{} · {} changed symbols",
                file.status.code(),
                file.changed_symbol_count()
            ),
            added: file.added,
            deleted: file.deleted,
            detail: format!("+{} -{}", file.added, file.deleted),
        });

        for sym in &file.symbols {
            if sym.change == SymbolChange::Unchanged {
                continue;
            }
            items.push(PickItem {
                id: format!("sym:{}::{}", file.path, sym.id),
                kind: "symbol".to_string(),
                file: file.path.clone(),
                symbol: Some(sym.id.clone()),
                title: format!("{} {}", sym.kind, sym.name),
                subtitle: format!("{}:{}", file.path, sym.start_line),
                added: sym.added,
                deleted: sym.deleted,
                detail: format!("+{} -{} ({})", sym.added, sym.deleted, sym.change.label()),
            });
        }
    }
    for path in repo_files {
        if seen_paths.contains(path.as_str()) {
            continue;
        }
        items.push(PickItem {
            id: format!("repo:{path}"),
            kind: "repo".to_string(),
            file: path.clone(),
            symbol: None,
            title: path.clone(),
            subtitle: "repo file".to_string(),
            added: 0,
            deleted: 0,
            detail: "[repo]".to_string(),
        });
    }
    items
}

fn parse_brief_step(raw: &str) -> BriefStep {
    let mut parts = raw.splitn(3, ':');
    let file = parts.next().unwrap_or("").trim().to_string();
    match (parts.next(), parts.next()) {
        (Some(sym), Some(note)) => {
            let sym_clean = sym.trim();
            BriefStep {
                group: None,
                file,
                symbol: if sym_clean.is_empty() {
                    None
                } else {
                    Some(sym_clean.to_string())
                },
                note: note.trim().to_string(),
            }
        }
        (Some(note), None) => BriefStep {
            group: None,
            file,
            symbol: None,
            note: note.trim().to_string(),
        },
        (None, _) => BriefStep {
            group: None,
            file,
            symbol: None,
            note: String::new(),
        },
    }
}

fn parse_brief_annotation(raw: &str, priority: ReviewSalience) -> BriefAnnotation {
    let step = parse_brief_step(raw);
    BriefAnnotation {
        file: step.file,
        symbol: step.symbol,
        priority,
        reason: step.note,
    }
}

fn file_sha_for_thread(repo: &RepoContext, state: &ReviewState, thread_id: &str) -> Option<String> {
    let thread = state.threads.iter().find(|t| t.id.as_str() == thread_id)?;
    let bytes = vcs::read_review_file_bytes(repo, state, &thread.anchor.file).ok()?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Some(hex::encode(hasher.finalize()))
}

#[derive(Debug, Serialize)]
struct ThreadCounts {
    total: usize,
    draft: usize,
    queued: usize,
    sent: usize,
    in_progress: usize,
    addressed: usize,
    explained: usize,
    needs_human: usize,
    resolved: usize,
    reopened: usize,
}

fn count_threads(threads: &[ReviewThread]) -> ThreadCounts {
    let mut c = ThreadCounts {
        total: threads.len(),
        draft: 0,
        queued: 0,
        sent: 0,
        in_progress: 0,
        addressed: 0,
        explained: 0,
        needs_human: 0,
        resolved: 0,
        reopened: 0,
    };
    for t in threads {
        match t.status {
            ThreadStatus::Draft => c.draft += 1,
            ThreadStatus::Queued => c.queued += 1,
            ThreadStatus::Sent => c.sent += 1,
            ThreadStatus::InProgress => c.in_progress += 1,
            ThreadStatus::Addressed => c.addressed += 1,
            ThreadStatus::Explained => c.explained += 1,
            ThreadStatus::NeedsHuman => c.needs_human += 1,
            ThreadStatus::Resolved => c.resolved += 1,
            ThreadStatus::Reopened => c.reopened += 1,
        }
    }
    c
}

fn compute_review_progress(state: &ReviewState, diffs: &[FileDiff]) -> (usize, usize, u8) {
    let mut total = 0usize;
    let mut reviewed = 0usize;
    for file in diffs {
        if file.muted {
            continue;
        }
        let changed: Vec<_> = file
            .symbols
            .iter()
            .filter(|s| s.change != SymbolChange::Unchanged)
            .collect();
        if !changed.is_empty() {
            for sym in changed {
                total += 1;
                if state.is_reviewed(&review_key(&file.path, Some(&sym.id)), &sym.span_hash) {
                    reviewed += 1;
                }
            }
        } else {
            total += 1;
            if state.is_reviewed(&review_key(&file.path, None), &file.file_sha) {
                reviewed += 1;
            }
        }
    }
    let pct = (reviewed * 100)
        .checked_div(total)
        .map_or(100, |v| v.min(100) as u8);
    (reviewed, total, pct)
}

#[derive(Debug, Serialize)]
struct StatusReport<'a> {
    review_id: &'a str,
    name: Option<&'a str>,
    status: ReviewStatus,
    branch: Option<&'a str>,
    repo_root: &'a str,
    vcs: String,
    scope: &'a str,
    round: u32,
    files_changed: usize,
    symbols_changed: usize,
    reviewed_items: usize,
    total_items: usize,
    progress_percent: u8,
    agent_block_id: Option<&'a str>,
    has_brief: bool,
    threads: ThreadCounts,
}

#[derive(Debug, Serialize)]
struct AgentStatusReport<'a> {
    review_id: &'a str,
    linked_block_id: Option<&'a str>,
    linked_activity: AgentActivity,
    detected_panes: Vec<AgentPane>,
    threads: ThreadCounts,
}

#[derive(Debug, Serialize)]
struct ReposOutput {
    inside_repo: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    repo_root: Option<String>,
    repos: Vec<vcs::DiscoveredRepo>,
}

fn cmd_repos(args: ReposArgs) -> Result<()> {
    let dir = resolve_cwd(args.cwd.as_deref())?;
    let output = match vcs::detect_repo(&dir) {
        Ok(repo) => ReposOutput {
            inside_repo: true,
            repo_root: Some(repo.root.to_string_lossy().into_owned()),
            repos: Vec::new(),
        },
        Err(_) => ReposOutput {
            inside_repo: false,
            repo_root: None,
            repos: vcs::discover_repos(&dir, args.depth)?,
        },
    };

    if args.json {
        write_stdout_line(&serde_json::to_string_pretty(&output)?)?;
    } else if let Some(root) = output.repo_root {
        write_stdout_line(&format!("inside repo: {root}"))?;
    } else if output.repos.is_empty() {
        write_stdout_line(&format!(
            "No Git or jj repositories found under {}",
            dir.display()
        ))?;
    } else {
        for r in output.repos {
            let status = if r.dirty_count > 0 {
                format!("{} changed", r.dirty_count)
            } else {
                "clean".to_string()
            };
            write_stdout_line(&format!("[{}] {} ({})", r.vcs, r.rel_path, status))?;
        }
    }
    Ok(())
}

fn print_review_line(state: &ReviewState) -> Result<()> {
    write_stdout_line(&format!(
        "{}  {}  {}  {}  {}  {}",
        state.id,
        state.status,
        state.scope.label(),
        state.branch.as_deref().unwrap_or("-"),
        state.name.as_deref().unwrap_or("(unnamed)"),
        state.repo_root,
    ))
}

fn set_review_status(store: &Store, id: &str, status: ReviewStatus) -> Result<()> {
    store.mutate(id, |state| {
        state.status = status;
        Ok(())
    })?;
    write_stdout_line(&format!("Review {id} is {status}."))?;
    Ok(())
}

fn resolve_pr_scope(repo: &RepoContext, target: &PullRequestTarget) -> Result<PrScopeRef> {
    if let PullRequestTarget::Number(0) = target {
        bail!("--pr requires a positive pull request number");
    }
    let pr = GitHub::default().pull_request(&repo.root, target)?;
    let remote = vcs::default_git_remote(repo);
    let fetched = vcs::fetch_pr_refs(repo, pr.number, &pr.target, &remote)?;
    Ok(PrScopeRef {
        number: pr.number,
        title: pr.title,
        url: pr.url,
        base_ref: pr.target,
        head_ref: pr.source,
        base_sha: fetched.base_sha,
        head_sha: fetched.head_sha,
        local_base_ref: fetched.local_base_ref,
        local_head_ref: fetched.local_head_ref,
        last_reviewed_head_sha: None,
        last_reviewed_base_sha: None,
    })
}

fn cmd_review(command: ReviewCommands) -> Result<()> {
    let store = Store::new()?;
    match command {
        ReviewCommands::Create {
            cwd,
            name,
            scope,
            base,
            commit,
            pr,
            json,
        } => {
            let repo = vcs::detect_repo(&resolve_cwd(cwd.as_deref())?)?;
            let scope = scope.map(DiffScope::from).unwrap_or_else(|| {
                if pr.is_some() {
                    DiffScope::PullRequest
                } else if commit.is_some() {
                    DiffScope::Commit
                } else if base.is_some() {
                    DiffScope::Branch
                } else {
                    DiffScope::Uncommitted
                }
            });
            if base.is_some() && scope != DiffScope::Branch {
                bail!("--base requires branch scope");
            }
            if commit.is_some() && scope != DiffScope::Commit {
                bail!("--commit requires commit scope");
            }
            if pr.is_some() && scope != DiffScope::PullRequest {
                bail!("--pr requires pull-request scope");
            }
            if scope == DiffScope::PullRequest && pr.is_none() {
                bail!("--scope pull-request requires --pr <NUMBER>");
            }
            if let Some(reference) = &base {
                vcs::resolve_commit(&repo, reference)?;
            }
            let pr_scope = match pr {
                Some(number) => Some(resolve_pr_scope(&repo, &PullRequestTarget::Number(number))?),
                None => None,
            };
            let mut state = Store::fresh(
                &repo.root.to_string_lossy(),
                repo.vcs,
                scope,
                Some(vcs::checkout_branch(&repo)?),
            );
            state.name = name;
            state.base_ref = base;
            state.pr_scope = pr_scope;
            if scope == DiffScope::Commit {
                let head = match repo.vcs {
                    rex_scope::model::VcsKind::Git => "HEAD",
                    rex_scope::model::VcsKind::Jj => "@",
                };
                state.commit_ref = Some(vcs::resolve_review_commit(
                    &repo,
                    commit.as_deref().unwrap_or(head),
                )?);
            }
            store.create(&state)?;
            if json {
                write_stdout_line(&serde_json::to_string_pretty(&state)?)?;
            } else {
                print_review_line(&state)?;
            }
        }
        ReviewCommands::List {
            cwd,
            all_repos,
            json,
        } => {
            let states = if all_repos {
                store.list_all()?
            } else {
                let repo = vcs::detect_repo(&resolve_cwd(cwd.as_deref())?)?;
                store.list_for_repo(&repo.root.to_string_lossy())?
            };
            if json {
                let summaries: Vec<_> = states.iter().map(|state| serde_json::json!({
                    "id": state.id, "name": state.name, "status": state.status,
                    "branch": state.branch, "scope": state.scope, "repo_root": state.repo_root,
                    "vcs": state.vcs, "created_at": state.created_at, "updated_at": state.updated_at,
                    "base_ref": state.base_ref, "commit_ref": state.commit_ref,
                })).collect();
                write_stdout_line(&serde_json::to_string_pretty(&summaries)?)?;
            } else {
                for state in &states {
                    print_review_line(state)?;
                }
            }
        }
        ReviewCommands::Outline { review, json } => notes::outline(&store, &review, json)?,
        ReviewCommands::Show { id, json } => {
            let state = store.load_by_id(&id)?;
            if json {
                write_stdout_line(&serde_json::to_string_pretty(&state)?)?;
            } else {
                print_review_line(&state)?;
                if let Some(reference) = state.active_ref() {
                    write_stdout_line(&format!("Reference: {reference}"))?;
                }
                write_stdout_line(&format!(
                    "Round {} · {} threads",
                    state.round,
                    state.threads.len()
                ))?;
                for thread in &state.threads {
                    write_stdout_line(&format!(
                        "{}  {}  {}  {}",
                        thread.id,
                        thread.status.label(),
                        thread.anchor.location(),
                        thread.body
                    ))?;
                }
            }
        }
        ReviewCommands::Edit { id, name } => {
            store.mutate(&id, |state| {
                state.name = Some(name);
                Ok(())
            })?;
            write_stdout_line(&format!("Renamed review {id}."))?;
        }
        ReviewCommands::Complete { id } => set_review_status(&store, &id, ReviewStatus::Completed)?,
        ReviewCommands::Archive { id } => set_review_status(&store, &id, ReviewStatus::Archived)?,
        ReviewCommands::Reopen { id } => set_review_status(&store, &id, ReviewStatus::Active)?,
        ReviewCommands::Delete { id } => {
            store.delete(&id)?;
            write_stdout_line(&format!("Deleted review {id}."))?;
        }
    }
    Ok(())
}

fn cmd_view(args: ViewArgs) -> Result<()> {
    let mut scope = args.scope.map(DiffScope::from);
    if args.pr.is_some() {
        if scope.is_some_and(|s| s != DiffScope::PullRequest) {
            bail!("--pr requires pull-request scope");
        }
        scope = Some(DiffScope::PullRequest);
    }
    let store = (!args.no_persist).then(Store::new).transpose()?;
    let (repo, mut state) = if let (Some(store), Some(id)) = (&store, args.review.as_deref()) {
        load_review_context(store, args.cwd.as_deref(), Some(id))?
    } else {
        let dir = resolve_cwd(args.cwd.as_deref())?;
        let repo = match vcs::detect_repo(&dir) {
            Ok(repo) => repo,
            Err(err) => {
                let repos = vcs::discover_repos(&dir, 2)?;
                let chosen = match repos.len() {
                    0 => return Err(err),
                    1 => PathBuf::from(&repos[0].path),
                    _ => match tui::run_repo_picker(&dir, repos)? {
                        Some(path) => path,
                        None => return Ok(()),
                    },
                };
                vcs::detect_repo(&chosen)?
            }
        };
        let root = repo.root.to_string_lossy();
        let state = match &store {
            Some(store) => {
                store.load_or_create(&root, repo.vcs, Some(vcs::checkout_branch(&repo)?), scope)?
            }
            None => Store::fresh(&root, repo.vcs, scope.unwrap_or_default(), None),
        };
        (repo, state)
    };
    if let Some(pr_number) = args.pr {
        let mut pr_scope = resolve_pr_scope(&repo, &PullRequestTarget::Number(pr_number))?;
        if let Some(prev) = &state.pr_scope
            && prev.number == pr_scope.number
        {
            pr_scope.last_reviewed_head_sha = prev.last_reviewed_head_sha.clone();
            pr_scope.last_reviewed_base_sha = prev.last_reviewed_base_sha.clone();
        }
        state.scope = DiffScope::PullRequest;
        state.pr_scope = Some(pr_scope);
        if let Some(store) = &store {
            store.save(&state)?;
        }
    }
    let launch = LaunchOptions {
        resume: args.review.is_some() && args.file.is_none() && args.symbol.is_none(),
        file: args.file,
        symbol: args.symbol,
        agent_block: args.agent_block,
        scope,
        open_pr_picker: false,
    };
    tui::run_tui(repo, store, state, launch)
}

fn format_pr_summary_line(pr: &rex_scope::forge::PrSummary) -> String {
    let draft = if pr.is_draft { " [draft]" } else { "" };
    format!(
        "  #{:<5} {}{}  (@{} · {} → {})",
        pr.number, pr.title, draft, pr.author, pr.head_ref, pr.base_ref
    )
}

fn cmd_pr(args: PrArgs) -> Result<()> {
    if let Some(PrCommands::List { cwd, json }) = args.command {
        let dir = resolve_cwd(cwd.as_deref())?;
        let repo = vcs::detect_repo(&dir)?;
        let list = GitHub::default().list_grouped_prs(&repo.root)?;
        if json {
            write_stdout_line(&serde_json::to_string_pretty(&list)?)?;
            return Ok(());
        }
        let mut printed = false;
        if let Some(pr) = &list.current_branch {
            write_stdout_line("Current branch")?;
            write_stdout_line(&format_pr_summary_line(pr))?;
            printed = true;
        }
        if !list.review_requested.is_empty() {
            if printed {
                write_stdout_line("")?;
            }
            write_stdout_line("Review requested")?;
            for pr in &list.review_requested {
                write_stdout_line(&format_pr_summary_line(pr))?;
            }
            printed = true;
        }
        if !list.mine.is_empty() {
            if printed {
                write_stdout_line("")?;
            }
            write_stdout_line("Your open PRs")?;
            for pr in &list.mine {
                write_stdout_line(&format_pr_summary_line(pr))?;
            }
            printed = true;
        }
        if !printed {
            write_stdout_line("No open pull requests found.")?;
        }
        for warn in &list.warnings {
            write_stdout_line(&format!("Warning: {warn}"))?;
        }
        return Ok(());
    }

    let dir = resolve_cwd(args.cwd.as_deref())?;
    let repo = vcs::detect_repo(&dir)?;
    let store = (!args.no_persist).then(Store::new).transpose()?;
    let root = repo.root.to_string_lossy();
    let scope = args.target.as_ref().map(|_| DiffScope::PullRequest);
    let mut state = match &store {
        Some(store) => {
            store.load_or_create(&root, repo.vcs, Some(vcs::checkout_branch(&repo)?), scope)?
        }
        None => Store::fresh(&root, repo.vcs, scope.unwrap_or_default(), None),
    };

    let open_pr_picker = if let Some(raw) = args.target.as_deref() {
        let target: PullRequestTarget = raw.parse()?;
        let mut pr_scope = resolve_pr_scope(&repo, &target)?;
        if let Some(prev) = &state.pr_scope
            && prev.number == pr_scope.number
        {
            pr_scope.last_reviewed_head_sha = prev.last_reviewed_head_sha.clone();
            pr_scope.last_reviewed_base_sha = prev.last_reviewed_base_sha.clone();
        }
        state.scope = DiffScope::PullRequest;
        state.pr_scope = Some(pr_scope);
        if let Some(store) = &store {
            store.save(&state)?;
        }
        false
    } else {
        true
    };

    let launch = LaunchOptions {
        resume: false,
        file: args.file,
        symbol: args.symbol,
        agent_block: args.agent_block,
        scope,
        open_pr_picker,
    };
    tui::run_tui(repo, store, state, launch)
}

fn cmd_pick(args: PickArgs) -> Result<()> {
    let dir = resolve_cwd(args.cwd.as_deref())?;
    let repo = vcs::detect_repo(&dir)?;
    let store = Store::new()?;
    let repo_root = repo.root.to_string_lossy().into_owned();
    let active = store.active_for_repo(&repo_root, Some(&vcs::checkout_branch(&repo)?), None)?;
    let (scope, active_ref, snap) = match &active {
        Some(st) => (
            st.scope,
            st.active_ref(),
            st.snapshot_ref(st.scope),
        ),
        None => (DiffScope::Uncommitted, None, None),
    };

    let mut diffs = vcs::load_diffs(&repo, scope, active_ref.as_deref(), snap)?;
    if diffs.is_empty() && scope == DiffScope::Uncommitted {
        let branch_diffs = vcs::load_diffs(&repo, DiffScope::Branch, active_ref.as_deref(), None)?;
        if !branch_diffs.is_empty() {
            diffs = branch_diffs;
        } else {
            let commit_diffs = vcs::load_diffs(&repo, DiffScope::LastCommit, None, None)?;
            if !commit_diffs.is_empty() {
                diffs = commit_diffs;
            }
        }
    }
    let repo_files = vcs::list_repo_files(&repo).unwrap_or_default();
    let items = build_pick_items(&diffs, &repo_files);

    if args.json {
        let out = serde_json::to_string_pretty(&PickOutput { items })?;
        write_stdout_line(&out)?;
    } else if items.is_empty() {
        write_stdout_line(&format!("No changed files in {} scope.", scope.label()))?;
    } else {
        for item in items {
            write_stdout_line(&format!(
                "[{}] {} ({}) {}",
                item.kind, item.title, item.subtitle, item.detail
            ))?;
        }
    }
    Ok(())
}

fn cmd_agent(cmd: AgentCommands) -> Result<()> {
    match cmd {
        AgentCommands::Reply(args) => return cmd_reply(args),
        AgentCommands::Brief(args) => return cmd_brief(args),
        AgentCommands::Note { command } => return notes::run(command),
        AgentCommands::Propose(args) => return cmd_propose(args),
        _ => {}
    }
    let store = Store::new()?;
    match cmd {
        AgentCommands::Reply(_)
        | AgentCommands::Brief(_)
        | AgentCommands::Note { .. }
        | AgentCommands::Propose(_) => unreachable!(),
        AgentCommands::List {
            cwd,
            review,
            json,
            all,
            threads,
        } => {
            let (repo, mut state) = load_review_context(&store, cwd.as_deref(), review.as_deref())?;
            if !threads.is_empty() {
                let ids: std::collections::HashSet<_> =
                    threads.iter().map(String::as_str).collect();
                state.threads.retain(|t| ids.contains(t.id.as_str()));
                if state.threads.len() != ids.len() {
                    bail!("Unknown thread in batch");
                }
            }
            if json {
                write_stdout_line(&agent::format_agent_list_json(&state, all)?)?;
            } else {
                let snap = state.snapshot_ref(state.scope);
                let active_ref = state.active_ref();
                let diffs = if state.threads.iter().any(|t| {
                    t.anchor.kind != rex_scope::model::AnchorKind::File
                        && t.anchor.snippet.trim().is_empty()
                }) {
                    vcs::load_diffs(&repo, state.scope, active_ref.as_deref(), snap)
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                write_stdout(&agent::format_agent_list_markdown(&state, &diffs, all))?;
            }
            Ok(())
        }
        AgentCommands::Turn { cwd, review } => {
            let (repo, state) = load_review_context(&store, cwd.as_deref(), review.as_deref())?;
            let turn = vcs::capture_snapshot(&repo)?;
            store.mutate(state.id.as_str(), |st| {
                st.turn = Some(turn);
                Ok(())
            })
        }
        AgentCommands::Start {
            thread_id,
            cwd,
            review,
        } => {
            let (repo, state) = load_review_context(&store, cwd.as_deref(), review.as_deref())?;
            let file_sha = file_sha_for_thread(&repo, &state, &thread_id);
            store.mutate(state.id.as_str(), |st| {
                store::apply_agent_reply(
                    st,
                    &thread_id,
                    ThreadStatus::InProgress,
                    "Started working on thread.".to_string(),
                    file_sha,
                )
            })?;
            write_stdout_line(&format!(
                "Marked {thread_id} as in_progress (review {}).",
                state.id
            ))?;
            Ok(())
        }
        AgentCommands::FlushQueued {
            cwd,
            review,
            block,
            submit,
        } => {
            let (_repo, state) = load_review_context(&store, cwd.as_deref(), review.as_deref())?;
            let has_queued = state
                .threads
                .iter()
                .any(|t| t.status == ThreadStatus::Queued);
            if !has_queued {
                return Ok(());
            }

            let Some(block_id) = block.or_else(|| state.rex.agent_block_id.clone()) else {
                bail!("no agent block specified (pass --block or link an agent block)");
            };
            let Some(rex_client) = rex::detect() else {
                bail!("rex CLI not found in PATH or REX_BIN_DIR");
            };

            if state.rex.agent_block_id.as_ref() != Some(&block_id) {
                bail!("Queued review belongs to another agent");
            }
            if !matches!(
                rex_client.agent_status(&block_id)?,
                AgentActivity::Idle | AgentActivity::Done
            ) {
                let n = state
                    .threads
                    .iter()
                    .filter(|t| t.status == ThreadStatus::Queued)
                    .count();
                write_stdout_line(&format!(
                    "Agent {block_id} is still busy; keeping {n} thread(s) queued."
                ))?;
                return Ok(());
            }

            let has_draft = rex::pane_has_unsent_draft(&rex_client.capture_block(&block_id, 60)?);
            let mut auto_ids = Vec::new();
            let mut paste_ids = Vec::new();
            for t in &state.threads {
                if t.status != ThreadStatus::Queued {
                    continue;
                }
                if submit || t.wants_auto_submit() {
                    auto_ids.push(t.id.clone());
                } else {
                    paste_ids.push(t.id.clone());
                }
            }

            let mut total_flushed = 0usize;

            // Group 1: Auto-submit threads (Explain, Send Now, Shift+S, or explicit --submit).
            // Refuse to paste/submit if the user already has an unsent draft in the input box.
            if !auto_ids.is_empty() {
                if has_draft {
                    write_stdout_line(&format!(
                        "Agent {block_id} input box has an unsent draft; keeping {} auto-submit thread(s) queued.",
                        auto_ids.len()
                    ))?;
                } else {
                    // Atomically claim queued threads under lock BEFORE sending so concurrent
                    // watchers or UI actions can never duplicate-send the same thread.
                    let (claimed_state, claimed) = store.mutate(state.id.as_str(), |st| {
                        anyhow::ensure!(
                            st.rex.agent_block_id.as_ref() == Some(&block_id),
                            "Agent changed"
                        );
                        let claimed = store::claim_queued_threads(st, Some(&auto_ids));
                        Ok((st.clone(), claimed))
                    })?;
                    if !claimed.is_empty() {
                        let refs: Vec<&ReviewThread> = claimed.iter().collect();
                        let prompt =
                            agent::build_dispatch_prompt(&claimed_state, &refs, DispatchMode::Auto);
                        match rex_client.send_to_block(&block_id, &prompt, true) {
                            Ok(rex::Delivery::Submitted) => {}
                            Ok(rex::Delivery::Pasted) => write_stdout_line(&format!(
                                "Could not confirm the pasted prompt in {block_id}. Press Enter there to submit it."
                            ))?,
                            Err(err) => {
                                let _ = store.mutate(state.id.as_str(), |st| {
                                    store::restore_claimed_threads_to_queued(st, &claimed);
                                    Ok(())
                                });
                                return Err(err);
                            }
                        }
                        total_flushed += claimed.len();
                    }
                }
            }

            // Group 2: Paste-only queued threads (`s` without Shift). Also avoid clobbering
            // an existing draft in the agent's input box.
            if !paste_ids.is_empty() && !has_draft && total_flushed == 0 {
                let (claimed_state, claimed) = store.mutate(state.id.as_str(), |st| {
                    anyhow::ensure!(
                        st.rex.agent_block_id.as_ref() == Some(&block_id),
                        "Agent changed"
                    );
                    let claimed = store::claim_queued_threads(st, Some(&paste_ids));
                    Ok((st.clone(), claimed))
                })?;
                if !claimed.is_empty() {
                    let refs: Vec<&ReviewThread> = claimed.iter().collect();
                    let prompt =
                        agent::build_dispatch_prompt(&claimed_state, &refs, DispatchMode::Auto);
                    if let Err(err) = rex_client.send_to_block(&block_id, &prompt, false) {
                        let _ = store.mutate(state.id.as_str(), |st| {
                            store::restore_claimed_threads_to_queued(st, &claimed);
                            Ok(())
                        });
                        return Err(err);
                    }
                    total_flushed += claimed.len();
                }
            }

            if total_flushed > 0 {
                write_stdout_line(&format!(
                    "Flushed {total_flushed} queued thread(s) to agent block {block_id}."
                ))?;
            }
            Ok(())
        }
        AgentCommands::Harvest {
            cwd,
            review,
            block,
        } => {
            let (repo, state) = load_review_context(&store, cwd.as_deref(), review.as_deref())?;
            let Some(block_id) = block.or_else(|| state.rex.agent_block_id.clone()) else {
                bail!("no agent block specified (pass --block or link an agent block)");
            };
            let Some(rex_client) = rex::detect() else {
                bail!("rex CLI not found in PATH or REX_BIN_DIR");
            };

            let captured = rex_client.capture_block(&block_id, 250)?;
            let snap = state.snapshot_ref(state.scope);
            let active_ref = state.active_ref();
            let diffs =
                vcs::load_diffs(&repo, state.scope, active_ref.as_deref(), snap).unwrap_or_default();

            let applied = store.mutate(state.id.as_str(), |st| {
                let count = tui::apply_harvested_replies(st, &diffs, &captured);
                store::recompute_drift(st, &diffs);
                Ok(count)
            })?;
            write_stdout_line(&format!(
                "Harvested {applied} reply(ies) from block {block_id}."
            ))?;
            Ok(())
        }
        AgentCommands::Status { cwd, review, json } => {
            let (_repo, state) = load_review_context(&store, cwd.as_deref(), review.as_deref())?;
            let rex_client = rex::detect();
            let linked_id = state.rex.agent_block_id.as_deref();
            let linked_activity = match (&rex_client, linked_id) {
                (Some(client), Some(id)) => {
                    client.agent_status(id).unwrap_or(AgentActivity::Unknown)
                }
                _ => AgentActivity::Unknown,
            };
            let detected_panes = rex_client
                .as_ref()
                .and_then(|c| c.list_agent_panes().ok())
                .unwrap_or_default();
            let threads = count_threads(&state.threads);

            if json {
                let report = AgentStatusReport {
                    review_id: state.id.as_str(),
                    linked_block_id: linked_id,
                    linked_activity,
                    detected_panes,
                    threads,
                };
                write_stdout_line(&serde_json::to_string_pretty(&report)?)?;
            } else {
                write_stdout_line(&format!(
                    "Review {}: linked agent = {} ({})",
                    state.id,
                    linked_id.unwrap_or("none"),
                    linked_activity.label()
                ))?;
                write_stdout_line(&format!(
                    "Threads: {} total ({} draft, {} queued, {} sent, {} in_progress, {} addressed, {} explained, {} needs_human, {} resolved)",
                    threads.total,
                    threads.draft,
                    threads.queued,
                    threads.sent,
                    threads.in_progress,
                    threads.addressed,
                    threads.explained,
                    threads.needs_human,
                    threads.resolved
                ))?;
                if !detected_panes.is_empty() {
                    write_stdout_line("Detected Rex agent panes:")?;
                    for pane in detected_panes {
                        write_stdout_line(&format!(
                            "  - {} [{}] ({}) {}",
                            pane.block_id,
                            pane.program,
                            pane.status.label(),
                            pane.cwd.as_deref().unwrap_or("")
                        ))?;
                    }
                }
            }
            Ok(())
        }
    }
}

fn cmd_reply(args: ReplyArgs) -> Result<()> {
    let store = Store::new()?;
    let (repo, state) = load_review_context(&store, args.cwd.as_deref(), args.review.as_deref())?;
    let status = ThreadStatus::from(args.status);
    let file_sha = file_sha_for_thread(&repo, &state, &args.thread_id);

    store.mutate(state.id.as_str(), |st| {
        store::apply_agent_reply(st, &args.thread_id, status, args.message, file_sha)
    })?;
    write_stdout_line(&format!(
        "Updated {} -> {} (review {}).",
        args.thread_id,
        status.label(),
        state.id
    ))?;
    Ok(())
}

fn cmd_brief(args: BriefArgs) -> Result<()> {
    let store = Store::new()?;
    let state = if let Some(id) = args.review.as_deref() {
        store.load_by_id(id)?
    } else {
        let repo = vcs::detect_repo(&resolve_cwd(args.cwd.as_deref())?)?;
        store.load_or_create(
            &repo.root.to_string_lossy(),
            repo.vcs,
            Some(vcs::checkout_branch(&repo)?),
            None,
        )?
    };
    let mut annotations = Vec::with_capacity(args.focus.len() + args.low.len());
    for raw in &args.focus {
        annotations.push(parse_brief_annotation(raw, ReviewSalience::Focus));
    }
    for raw in &args.low {
        annotations.push(parse_brief_annotation(raw, ReviewSalience::Low));
    }
    let steps = if let Some(path) = args.walkthrough {
        let input = fs::read(&path).with_context(|| format!("Cannot read {}", path.display()))?;
        let steps: Vec<BriefStep> =
            serde_json::from_slice(&input).context("Invalid walkthrough JSON")?;
        for step in &steps {
            if step.file.trim().is_empty()
                || step.note.trim().is_empty()
                || !Path::new(&step.file)
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
            {
                bail!("Walkthrough steps require a repository-relative file and a note");
            }
        }
        steps
    } else {
        args.steps.iter().map(|s| parse_brief_step(s)).collect()
    };
    let brief = ReviewBrief {
        summary: args.summary,
        steps,
        annotations,
        risks: args.risks,
        checks_run: args.checks,
        updated_at: unix_now(),
    };
    let step_count = brief.steps.len();
    let ann_count = brief.annotations.len();
    store.mutate(state.id.as_str(), |st| {
        st.brief = Some(brief);
        Ok(())
    })?;
    write_stdout_line(&format!(
        "Saved Agent Review Brief for {} ({step_count} walkthrough step(s), {ann_count} salience annotation(s)).",
        state.id
    ))?;
    Ok(())
}

fn cmd_status(args: StatusArgs) -> Result<()> {
    let store = Store::new()?;
    let (repo, state) = load_review_context(&store, args.cwd.as_deref(), args.review.as_deref())?;
    let snap = state.snapshot_ref(state.scope);
    let active_ref = state.active_ref();
    let diffs = vcs::load_diffs(&repo, state.scope, active_ref.as_deref(), snap)?;

    let files_changed = diffs.iter().filter(|d| !d.muted).count();
    let symbols_changed: usize = diffs
        .iter()
        .filter(|d| !d.muted)
        .map(FileDiff::changed_symbol_count)
        .sum();
    let (reviewed_items, total_items, progress_percent) = compute_review_progress(&state, &diffs);
    let threads = count_threads(&state.threads);

    if args.json {
        let report = StatusReport {
            review_id: state.id.as_str(),
            name: state.name.as_deref(),
            branch: state.branch.as_deref(),
            status: state.status,
            repo_root: &state.repo_root,
            vcs: state.vcs.to_string(),
            scope: state.scope.label(),
            round: state.round,
            files_changed,
            symbols_changed,
            reviewed_items,
            total_items,
            progress_percent,
            agent_block_id: state.rex.agent_block_id.as_deref(),
            has_brief: state.brief.is_some(),
            threads,
        };
        write_stdout_line(&serde_json::to_string_pretty(&report)?)?;
    } else {
        write_stdout_line(&format!(
            "Review {} {} ({} · {} · scope: {} · round {})",
            state.id,
            state.name.as_deref().unwrap_or("(unnamed)"),
            state.status,
            state.vcs,
            state.scope.label(),
            state.round
        ))?;
        write_stdout_line(&format!("Repo: {}", state.repo_root))?;
        write_stdout_line(&format!(
            "Diff: {files_changed} file(s), {symbols_changed} changed symbol(s) · Reviewed: {reviewed_items}/{total_items} ({progress_percent}%)"
        ))?;
        write_stdout_line(&format!(
            "Threads: {} total (draft={}, queued={}, sent={}, in_progress={}, addressed={}, explained={}, needs_human={}, resolved={}, reopened={})",
            threads.total,
            threads.draft,
            threads.queued,
            threads.sent,
            threads.in_progress,
            threads.addressed,
            threads.explained,
            threads.needs_human,
            threads.resolved,
            threads.reopened
        ))?;
    }
    Ok(())
}

fn cmd_install(args: InstallArgs) -> Result<()> {
    let binary_path = match args.binary {
        Some(path) => path,
        None => env::current_exe()
            .ok()
            .map(|p| install::normalize_mise_binary(&p))
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "rex-scope".to_string()),
    };
    let opts = InstallOptions {
        rex_config_dir: install::default_rex_config_dir()?,
        skill_dir: default_skill_dir()?,
        binary_path,
        key: args.key.unwrap_or_default(),
        placement: args.placement.as_str().to_string(),
        dry_run: args.dry_run,
        plugin_only: args.plugin_only,
    };
    for line in install::install_rex(&opts)? {
        write_stdout_line(&line)?;
    }
    Ok(())
}

fn cmd_uninstall() -> Result<()> {
    let rex_dir = install::default_rex_config_dir()?;
    let skill_dir = default_skill_dir()?;
    let lines = install::uninstall_rex(&rex_dir, &skill_dir)?;
    if lines.is_empty() {
        write_stdout_line("Nothing to uninstall.")?;
    } else {
        for line in lines {
            write_stdout_line(&line)?;
        }
    }
    Ok(())
}

fn cmd_skill(cmd: SkillCommands) -> Result<()> {
    match cmd {
        SkillCommands::Setup { dir } => {
            let target_dir = match dir {
                Some(p) => p,
                None => default_skill_dir()?,
            };
            let installed = install::install_skill_only(&target_dir)?;
            write_stdout_line(&format!(
                "Installed rex-scope skill to {}",
                installed.display()
            ))?;
            Ok(())
        }
        SkillCommands::Show => {
            write_stdout(install::AGENT_SKILL)?;
            Ok(())
        }
        SkillCommands::Status { dir } => {
            let target_dir = match dir {
                Some(p) => p,
                None => default_skill_dir()?,
            };
            match install::skill_status(&target_dir) {
                install::InstallStatus::Current => write_stdout_line("current")?,
                install::InstallStatus::Outdated(msg) => {
                    write_stdout_line(&format!("outdated: {msg}"))?;
                }
                install::InstallStatus::Missing(msg) => {
                    write_stdout_line(&format!("missing: {msg}"))?;
                }
            }
            Ok(())
        }
    }
}

fn cmd_doctor(as_json: bool) -> Result<()> {
    let skill_dir = default_skill_dir().ok();
    let report = rex_scope::doctor::run_doctor(None, skill_dir.as_deref());
    if as_json {
        write_stdout_line(&serde_json::to_string_pretty(&report)?)?;
    } else {
        write_stdout(&rex_scope::doctor::format_report(&report))?;
    }
    Ok(())
}

fn cmd_inbox(cwd: Option<PathBuf>, as_json: bool) -> Result<()> {
    let store = Store::new()?;
    let mut reviews = store.list_all()?;
    if let Some(dir) = cwd.as_deref()
        && let Ok(canon) = std::fs::canonicalize(dir)
    {
        let root_str = canon.to_string_lossy().to_string();
        let matching: Vec<_> = reviews
            .iter()
            .filter(|r| r.repo_root == root_str || root_str.starts_with(&format!("{}/", r.repo_root)))
            .cloned()
            .collect();
        if !matching.is_empty() {
            reviews = matching;
        }
    }

    let mut answered = Vec::new();
    let mut waiting_agent = Vec::new();
    let mut drafts = Vec::new();
    let mut pull_requests = Vec::new();
    let mut watch = Vec::new();

    for rev in reviews
        .into_iter()
        .filter(|r| r.status == rex_scope::model::ReviewStatus::Active)
    {
        let repo_name = Path::new(&rev.repo_root)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&rev.repo_root)
            .to_owned();
        let path = store.review_file_path(&rev.repo_root, rev.id.as_str());
        if path.exists() {
            watch.push(path.display().to_string());
        }
        if let Some(pr) = &rev.pr_scope {
            let pr_drafts = rev
                .threads
                .iter()
                .filter(|t| t.status.is_pending_send() || t.is_host_draft())
                .count();
            let pr_open = rev
                .threads
                .iter()
                .filter(|t| t.status != ThreadStatus::Resolved)
                .count();
            pull_requests.push(serde_json::json!({
                "review_id": rev.id.as_str(),
                "repo_root": rev.repo_root,
                "repo_name": repo_name,
                "number": pr.number,
                "title": pr.title,
                "url": pr.url,
                "drafts": pr_drafts,
                "open": pr_open,
            }));
        }
        for tr in &rev.threads {
            if tr.status == ThreadStatus::Resolved {
                continue;
            }
            let summary: String = tr
                .body
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(80)
                .collect();
            let entry = serde_json::json!({
                "review_id": rev.id.as_str(),
                "thread_id": tr.id.as_str(),
                "repo_root": rev.repo_root,
                "repo_name": repo_name,
                "file": tr.anchor.file,
                "location": tr.anchor.location(),
                "status": tr.status.label(),
                "summary": summary,
            });
            if tr.status.is_waiting_on_human() {
                answered.push(entry);
            } else if tr.status.is_pending_send() {
                drafts.push(entry);
            } else {
                waiting_agent.push(entry);
            }
        }
    }

    let payload = serde_json::json!({
        "answered": answered,
        "pull_requests": pull_requests,
        "waiting_agent": waiting_agent,
        "drafts": drafts,
        "watch": watch,
    });
    if as_json {
        write_stdout_line(&serde_json::to_string(&payload)?)?;
    } else {
        write_stdout_line(&format!(
            "Inbox: {} answered, {} PR reviews, {} with agent, {} drafts",
            payload["answered"].as_array().map_or(0, Vec::len),
            payload["pull_requests"].as_array().map_or(0, Vec::len),
            payload["waiting_agent"].as_array().map_or(0, Vec::len),
            payload["drafts"].as_array().map_or(0, Vec::len),
        ))?;
    }
    Ok(())
}

fn cmd_config(cmd: ConfigCommands) -> Result<()> {
    match cmd {
        ConfigCommands::Path => {
            let path = rex_scope::config::config_path()?;
            write_stdout_line(&path.display().to_string())?;
            Ok(())
        }
        ConfigCommands::Keys => {
            write_stdout(&rex_scope::config::render_keys_template())?;
            Ok(())
        }
        ConfigCommands::Check { path } => {
            let resolved = match path {
                Some(p) => p,
                None => rex_scope::config::config_path()?,
            };
            let existed = resolved.exists();
            let cfg = rex_scope::config::Config::load_from(&resolved)?;
            cfg.validate()?;
            if existed {
                write_stdout_line(&format!("Config OK: {}", resolved.display()))?;
            } else {
                write_stdout_line(&format!(
                    "Config OK (using defaults; {} does not exist yet)",
                    resolved.display()
                ))?;
            }
            Ok(())
        }
    }
}

fn cmd_propose(args: ProposeArgs) -> Result<()> {
    let store = Store::new()?;
    match args.command {
        Some(ProposeCommands::List { cwd, review, json }) => {
            let (_repo, state) = load_review_context(&store, cwd.as_deref(), review.as_deref())?;
            if json {
                write_stdout_line(&serde_json::to_string_pretty(&state.commit_proposal)?)?;
                return Ok(());
            }
            let Some(proposal) = state.commit_proposal else {
                write_stdout_line(&format!("No commit proposal saved for {}.", state.id))?;
                return Ok(());
            };
            for group in &proposal.groups {
                let mark = if group.staged { "✓" } else { "·" };
                let first_line = group.message.lines().next().unwrap_or_default();
                write_stdout_line(&format!(
                    "{mark} {}  {}  [{}]",
                    group.id,
                    first_line,
                    group.hunks.join(", ")
                ))?;
            }
            Ok(())
        }
        Some(ProposeCommands::Clear { cwd, review }) => {
            let (_repo, state) = load_review_context(&store, cwd.as_deref(), review.as_deref())?;
            store.mutate(state.id.as_str(), |disk| {
                disk.commit_proposal = None;
                Ok(())
            })?;
            write_stdout_line(&format!("Cleared commit proposal for {}.", state.id))?;
            Ok(())
        }
        None => {
            let (repo, state) =
                load_review_context(&store, args.cwd.as_deref(), args.review.as_deref())?;
            let snap = state.snapshot_ref(state.scope);
            let active_ref = state.active_ref();
            let diffs = vcs::load_diffs(&repo, state.scope, active_ref.as_deref(), snap)?;
            let raw = match args.file {
                Some(path) if path.as_os_str() != "-" => fs::read_to_string(&path)
                    .with_context(|| format!("failed to read {}", path.display()))?,
                _ => {
                    let mut buf = String::new();
                    io::Read::read_to_string(&mut io::stdin().lock(), &mut buf)
                        .context("failed to read commit proposal JSON from stdin")?;
                    buf
                }
            };
            let input: rex_scope::propose::ProposalInput = serde_json::from_str(&raw)
                .context("expected JSON object {\"groups\":[{\"message\":\"...\",\"hunks\":[\"path#h1\"]}]}")?;
            let proposal = rex_scope::propose::build_commit_proposal(
                input,
                &diffs,
                unix_now().to_string(),
            )?;
            let count = proposal.groups.len();
            store.mutate(state.id.as_str(), |disk| {
                disk.commit_proposal = Some(proposal);
                Ok(())
            })?;
            write_stdout_line(&format!(
                "Saved {count} proposed commit group{} for {}.",
                if count == 1 { "" } else { "s" },
                state.id
            ))?;
            Ok(())
        }
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        None => cmd_view(ViewArgs::default()),
        Some(Commands::View(args)) => cmd_view(args),
        Some(Commands::Pr(args)) => cmd_pr(args),
        Some(Commands::Plan(args)) => tui::plan::run_plan_command(tui::plan::PlanLaunchOptions {
            file: args.file,
            title: args.title,
            wait: args.wait,
            print: args.print,
            reply_to: args.reply_to,
            result: args.result,
        }),
        Some(Commands::Review { command }) => cmd_review(command),
        Some(Commands::Status(args)) => cmd_status(args),
        Some(Commands::Agent { command }) => cmd_agent(command),
        Some(Commands::Config { command }) => cmd_config(command),
        Some(Commands::Doctor { json }) => cmd_doctor(json),
        Some(Commands::Install(args)) => cmd_install(args),
        Some(Commands::Uninstall) => cmd_uninstall(),
        Some(Commands::Skill { command }) => cmd_skill(command),
        Some(Commands::Internal { command }) => match command {
            InternalCommands::Action { block, action } => {
                write_stdout_line(&tui::actions::request(&block, action)?)?;
                Ok(())
            }
            InternalCommands::Pick(args) => cmd_pick(args),
            InternalCommands::Repos(args) => cmd_repos(args),
            InternalCommands::RexBlock(args) => rex_scope::rex_block::run_plugin_host(args.no_resume),
            InternalCommands::Inbox { cwd, json } => cmd_inbox(cwd, json),
        },
    }
}

fn main() -> Result<()> {
    match run() {
        Ok(()) => Ok(()),
        Err(err) if is_broken_pipe(&err) => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use rex_scope::model::{FileImportance, FileStatus, SymbolNode};

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
        assert!(Cli::try_parse_from(["rex-scope", "plan", "PLAN.md", "--wait"]).is_ok());
        assert!(Cli::try_parse_from([
            "rex-scope",
            "plan",
            "PLAN.md",
            "--reply-to",
            "%12",
            "--title",
            "Rollout"
        ])
        .is_ok());
        assert!(Cli::try_parse_from(["rex-scope", "agent", "propose", "--review", "rev_1", "--file", "p.json"]).is_ok());
        assert!(Cli::try_parse_from(["rex-scope", "agent", "propose", "list", "--review", "rev_1", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["rex-scope", "agent", "propose", "clear", "--review", "rev_1"]).is_ok());
        assert!(Cli::try_parse_from(["rex-scope", "pr"]).is_ok());
        assert!(Cli::try_parse_from(["rex-scope", "pr", "42"]).is_ok());
        assert!(Cli::try_parse_from(["rex-scope", "pr", "#42"]).is_ok());
        assert!(
            Cli::try_parse_from(["rex-scope", "pr", "https://github.com/o/r/pull/42"]).is_ok()
        );
        assert!(Cli::try_parse_from(["rex-scope", "pr", "list", "--json"]).is_ok());
    }

    #[test]
    fn parses_all_required_subcommands() {
        let view = Cli::try_parse_from([
            "rex-scope",
            "view",
            "--cwd",
            "/tmp/repo",
            "--agent-block",
            "blk-1",
            "--file",
            "src/lib.rs",
            "--symbol",
            "foo",
            "--review",
            "rev_1234",
            "--scope",
            "interdiff",
        ])
        .unwrap();
        assert!(matches!(view.command, Some(Commands::View(_))));

        let pick = Cli::try_parse_from(["rex-scope", "internal", "pick", "--cwd", "/tmp", "--json"]).unwrap();
        assert!(matches!(
            pick.command,
            Some(Commands::Internal {
                command: InternalCommands::Pick(_)
            })
        ));

        let agent_flush = Cli::try_parse_from([
            "rex-scope",
            "agent",
            "flush-queued",
            "--block",
            "blk-1",
            "--submit",
        ])
        .unwrap();
        assert!(matches!(
            agent_flush.command,
            Some(Commands::Agent {
                command: AgentCommands::FlushQueued { submit: true, .. }
            })
        ));

        let reply = Cli::try_parse_from([
            "rex-scope",
            "agent",
            "reply",
            "T1",
            "--status",
            "addressed",
            "-m",
            "Fixed it",
        ])
        .unwrap();
        assert!(matches!(
            reply.command,
            Some(Commands::Agent {
                command: AgentCommands::Reply(_)
            })
        ));

        // Agent must not be able to pass `--status resolved`
        assert!(
            Cli::try_parse_from([
                "rex-scope",
                "agent",
                "reply",
                "T1",
                "--status",
                "resolved",
                "-m",
                "nope"
            ])
            .is_err()
        );

        let brief = Cli::try_parse_from([
            "rex-scope",
            "agent",
            "brief",
            "--summary",
            "Refactored auth",
            "--step",
            "src/auth.rs:verify:Core change",
            "--focus",
            "src/auth.rs:verify:Security critical path",
            "--low",
            "src/types.rs::Mechanical rename ripple",
            "--risk",
            "Strict expiry",
            "--check",
            "cargo test",
        ])
        .unwrap();
        assert!(matches!(
            brief.command,
            Some(Commands::Agent {
                command: AgentCommands::Brief(ref b)
            }) if b.focus.len() == 1 && b.low.len() == 1
        ));

        let install = Cli::try_parse_from([
            "rex-scope",
            "install",
            "--placement",
            "tab-viewer",
            "--dry-run",
        ])
        .unwrap();
        assert!(matches!(
            install.command,
            Some(Commands::Install(ref i))
                if i.key.is_none() && i.placement.as_str() == "tab_viewer"
        ));

        let install_underscore = Cli::try_parse_from([
            "rex-scope",
            "install",
            "--key",
            "shift+cmd+r",
            "--placement",
            "tab_viewer",
            "--plugin-only",
            "--dry-run",
        ])
        .unwrap();
        assert!(matches!(
            install_underscore.command,
            Some(Commands::Install(ref i))
                if i.key.as_deref() == Some("shift+cmd+r")
                    && i.placement.as_str() == "tab_viewer"
                    && i.plugin_only
        ));

        let open_hyphen = Cli::try_parse_from([
            "rex-scope",
            "internal",
            "action",
            "--block",
            "block:1",
            "open",
            "--file",
            "-weird.rs",
            "--symbol",
            "-heading",
        ])
        .unwrap();
        assert!(matches!(
            open_hyphen.command,
            Some(Commands::Internal {
                command: InternalCommands::Action {
                    ref block,
                    action: rex_scope::tui::actions::Action::Open { ref file, ref symbol },
                }
            }) if block == "block:1" && file == "-weird.rs" && symbol.as_deref() == Some("-heading")
        ));

        let turn = Cli::try_parse_from(["rex-scope", "agent", "turn", "--review", "rev_1"]).unwrap();
        assert!(matches!(
            turn.command,
            Some(Commands::Agent {
                command: AgentCommands::Turn { review: Some(ref id), .. }
            }) if id == "rev_1"
        ));

        let ann_focus = parse_brief_annotation(
            "src/auth.rs:verify:Security critical",
            ReviewSalience::Focus,
        );
        assert_eq!(ann_focus.file, "src/auth.rs");
        assert_eq!(ann_focus.symbol.as_deref(), Some("verify"));
        assert_eq!(ann_focus.priority, ReviewSalience::Focus);
        assert_eq!(ann_focus.reason, "Security critical");

        let ann_low =
            parse_brief_annotation("src/types.rs:Mechanical rename", ReviewSalience::Low);
        assert_eq!(ann_low.file, "src/types.rs");
        assert_eq!(ann_low.symbol, None);
        assert_eq!(ann_low.priority, ReviewSalience::Low);
        assert_eq!(ann_low.reason, "Mechanical rename");

        let skill =
            Cli::try_parse_from(["rex-scope", "skill", "setup", "--dir", "/tmp/skills"]).unwrap();
        assert!(matches!(skill.command, Some(Commands::Skill { .. })));
        let skill_show = Cli::try_parse_from(["rex-scope", "skill", "show"]).unwrap();
        assert!(matches!(
            skill_show.command,
            Some(Commands::Skill { command: SkillCommands::Show })
        ));
        let skill_status = Cli::try_parse_from(["rex-scope", "skill", "status"]).unwrap();
        assert!(matches!(
            skill_status.command,
            Some(Commands::Skill { command: SkillCommands::Status { .. } })
        ));
        let doctor = Cli::try_parse_from(["rex-scope", "doctor", "--json"]).unwrap();
        assert!(matches!(
            doctor.command,
            Some(Commands::Doctor { json: true })
        ));
        let inbox = Cli::try_parse_from(["rex-scope", "internal", "inbox", "--json"]).unwrap();
        assert!(matches!(
            inbox.command,
            Some(Commands::Internal {
                command: InternalCommands::Inbox { json: true, .. }
            })
        ));

        let rex_block = Cli::try_parse_from(["rex-scope", "internal", "rex-block", "--no-resume"]).unwrap();
        assert!(matches!(
            rex_block.command,
            Some(Commands::Internal {
                command: InternalCommands::RexBlock(ref rb)
            }) if rb.no_resume
        ));

        // Legacy top-level plumbing & agent commands are removed.
        for removed in ["action", "pick", "repos", "rex-block", "inbox", "reply", "brief", "note", "propose"] {
            assert!(
                Cli::try_parse_from(["rex-scope", removed]).is_err(),
                "{removed} should not be a top-level command"
            );
        }

        let cfg_path = Cli::try_parse_from(["rex-scope", "config", "path"]).unwrap();
        assert!(matches!(
            cfg_path.command,
            Some(Commands::Config { command: ConfigCommands::Path })
        ));
        let cfg_keys = Cli::try_parse_from(["rex-scope", "config", "keys"]).unwrap();
        assert!(matches!(
            cfg_keys.command,
            Some(Commands::Config { command: ConfigCommands::Keys })
        ));
        let cfg_check =
            Cli::try_parse_from(["rex-scope", "config", "check", "--path", "/tmp/c.toml"])
                .unwrap();
        assert!(matches!(
            cfg_check.command,
            Some(Commands::Config {
                command: ConfigCommands::Check { path: Some(_) }
            })
        ));
    }

    #[test]
    fn parses_brief_steps_and_builds_pick_json_items() {
        let s1 = parse_brief_step("src/auth.rs:verify_token:Core change");
        assert_eq!(s1.file, "src/auth.rs");
        assert_eq!(s1.symbol.as_deref(), Some("verify_token"));
        assert_eq!(s1.note, "Core change");

        let s2 = parse_brief_step("src/auth.rs::File-level note");
        assert_eq!(s2.symbol, None);
        assert_eq!(s2.note, "File-level note");

        let diffs = vec![FileDiff {
            path: "src/auth.rs".into(),
            old_path: None,
            status: FileStatus::Modified,
            importance: FileImportance::Core,
            muted: false,
            binary: false,
            added: 3,
            deleted: 1,
            file_sha: "abc".into(),
            hunks: vec![],
            symbols: vec![SymbolNode {
                id: "verify_token".into(),
                kind: "fn".into(),
                name: "verify_token".into(),
                signature: "pub fn verify_token()".into(),
                start_line: 10,
                end_line: 20,
                depth: 0,
                change: SymbolChange::Changed,
                added: 3,
                deleted: 1,
                span_hash: "h".into(),
                declaration_changed: false,
                is_test: false,
                body_range: None,
            }],
        }];
        let repo_files = vec!["Cargo.toml".to_string(), "src/auth.rs".to_string()];
        let items = build_pick_items(&diffs, &repo_files);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].kind, "file");
        assert_eq!(items[1].kind, "symbol");
        assert_eq!(items[1].symbol.as_deref(), Some("verify_token"));
        assert_eq!(items[2].kind, "repo");
        assert_eq!(items[2].file, "Cargo.toml");
    }

    #[test]
    fn broken_pipe_detector_matches_direct_and_contextualized_io_errors() {
        let direct: anyhow::Error = io::Error::new(io::ErrorKind::BrokenPipe, "pipe closed").into();
        assert!(is_broken_pipe(&direct));
        let wrapped = direct.context("writing output");
        assert!(is_broken_pipe(&wrapped));
        let other: anyhow::Error = io::Error::new(io::ErrorKind::NotFound, "missing").into();
        assert!(!is_broken_pipe(&other));
    }

    #[test]
    fn file_sha_for_thread_reads_pinned_commit_blob_instead_of_worktree() {
        use rex_scope::model::{AnchorKind, ThreadAnchor, ThreadId, ThreadIntent, VcsKind};
        use std::process::Command;

        let tmp = tempfile::tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        fs::create_dir_all(&repo_dir).unwrap();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .current_dir(&repo_dir)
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
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        git(&["init", "-b", "main"]);
        fs::write(repo_dir.join("a.rs"), "fn v1() {}\n").unwrap();
        git(&["add", "a.rs"]);
        git(&["commit", "-m", "v1"]);
        let v1_sha_out = Command::new("git")
            .current_dir(&repo_dir)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        let v1_commit = String::from_utf8(v1_sha_out.stdout)
            .unwrap()
            .trim()
            .to_string();

        fs::write(repo_dir.join("a.rs"), "fn v2_dirty() {}\n").unwrap();

        let repo = RepoContext {
            root: repo_dir.clone(),
            vcs: VcsKind::Git,
            default_branch: Some("main".into()),
        };
        let mut state = Store::fresh(
            &repo_dir.to_string_lossy(),
            VcsKind::Git,
            DiffScope::Commit,
            Some("main".into()),
        );
        state.commit_ref = Some(v1_commit);
        state.threads.push(ReviewThread {
            review_note: None,
            id: ThreadId::from_index(1),
            anchor: ThreadAnchor {
                kind: AnchorKind::File,
                file: "a.rs".into(),
                symbol_path: None,
                start_line: 1,
                end_line: 1,
                hunk_hash: String::new(),
                file_sha: None,
                snippet: String::new(),
                context_before: Vec::new(),
                context_after: Vec::new(),
            },
            intent: ThreadIntent::Question,
            status: ThreadStatus::Sent,
            body: "check".into(),
            suggestion: None,
            drift: None,
            auto_submit: false,
            visibility: rex_scope::model::ThreadVisibility::Private,
            host_ref: None,
            round: 1,
            created_at: 0,
            replies: Vec::new(),
        });

        let expected = {
            let mut h = Sha256::new();
            h.update(b"fn v1() {}\n");
            hex::encode(h.finalize())
        };
        assert_eq!(
            file_sha_for_thread(&repo, &state, "T1").as_deref(),
            Some(expected.as_str())
        );
    }
}
