use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const KNOWN_AGENTS: &[&str] = &[
    "claude",
    "codex",
    "gemini",
    "opencode",
    "pi",
    "crush",
    "vibe",
    "copilot",
    "agy",
    "antigravity",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RexClient {
    pub rex_bin: PathBuf,
    pub current_block: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentActivity {
    Idle,
    Working,
    Blocked,
    Done,
    Error,
    Unknown,
}

impl AgentActivity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Error => "error",
            Self::Unknown => "unknown",
        }
    }

    pub fn is_safe_to_dispatch(self) -> bool {
        matches!(self, Self::Idle | Self::Done)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPane {
    pub block_id: String,
    pub label: String,
    pub program: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub status: AgentActivity,
}

impl AgentPane {
    pub fn short_id(&self) -> &str {
        short_block_id(&self.block_id)
    }

    pub fn display_name(&self) -> String {
        let primary = self
            .app
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let p = self.program.trim();
                (!p.is_empty()).then_some(p)
            })
            .unwrap_or("agent");

        let clean_title = self
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| {
                !t.is_empty()
                    && !t.eq_ignore_ascii_case(primary)
                    && *t != self.block_id.as_str()
            });

        if let Some(title) = clean_title {
            return format!("{primary} · {title}");
        }

        if let Some(dir_name) = self
            .cwd
            .as_deref()
            .and_then(|c| Path::new(c).file_name())
            .and_then(|n| n.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return format!("{primary} ({dir_name})");
        }

        let clean_label = self.label.trim();
        if !clean_label.is_empty()
            && clean_label != self.block_id
            && !clean_label.eq_ignore_ascii_case(primary)
            && !clean_label.eq_ignore_ascii_case("shell")
        {
            return format!("{primary} · {clean_label}");
        }

        format!("{primary} (#{})", self.short_id())
    }
}

pub fn short_block_id(block_id: &str) -> &str {
    let tail = block_id
        .rsplit([':', '-'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(block_id);
    if tail.len() > 8 {
        &tail[tail.len() - 8..]
    } else {
        tail
    }
}

pub fn detect() -> Option<RexClient> {
    let rex_bin = find_rex_binary()?;
    let current_block = if cfg!(test) {
        None
    } else {
        env::var("REX_BLOCK")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    Some(RexClient {
        rex_bin,
        current_block,
    })
}

fn find_rex_binary() -> Option<PathBuf> {
    resolve_rex_binary(
        env::var_os("REX_BIN_DIR").as_deref(),
        env::var_os("PATH").as_deref(),
    )
}

fn resolve_rex_binary(rex_bin_dir: Option<&OsStr>, path_var: Option<&OsStr>) -> Option<PathBuf> {
    let bin_names: &[&str] = if cfg!(windows) {
        &["rex.exe", "rex"]
    } else {
        &["rex"]
    };

    if let Some(bin_dir) = rex_bin_dir
        && !bin_dir.is_empty()
    {
        let dir = PathBuf::from(bin_dir);
        for bin_name in bin_names {
            let candidate = dir.join(bin_name);
            if is_usable_rex_binary(&candidate) {
                return Some(candidate);
            }
        }
    }

    if let Some(path_var) = path_var {
        for dir in env::split_paths(path_var) {
            for bin_name in bin_names {
                let candidate = dir.join(bin_name);
                if is_usable_rex_binary(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }

    None
}

fn is_usable_rex_binary(path: &Path) -> bool {
    is_executable_file(path) && !is_macos_gui_rex_binary(path)
}

fn is_macos_gui_rex_binary(path: &Path) -> bool {
    if path_is_macos_gui_rex_binary(path) {
        return true;
    }
    fs::canonicalize(path)
        .ok()
        .is_some_and(|canon| path_is_macos_gui_rex_binary(&canon))
}

fn path_is_macos_gui_rex_binary(path: &Path) -> bool {
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let Some(macos_dir) = path.parent() else {
        return false;
    };
    let Some(contents_dir) = macos_dir.parent() else {
        return false;
    };
    let Some(bundle_dir) = contents_dir.parent() else {
        return false;
    };
    let macos_ok = macos_dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("MacOS"));
    let contents_ok = contents_dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("Contents"));
    let bundle_name = bundle_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if !macos_ok || !contents_ok || !bundle_name.to_ascii_lowercase().ends_with(".app") {
        return false;
    }
    // Reject the macOS GUI app binary (`Rex.app/Contents/MacOS/Rex`, including case-insensitive
    // `rex` lookups inside `Rex.app`), while keeping `Rex Server.app/Contents/MacOS/rex` valid.
    file_name == "Rex"
        || (bundle_name.eq_ignore_ascii_case("Rex.app")
            && file_name.eq_ignore_ascii_case("rex"))
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[derive(Debug, Deserialize)]
struct BlockListEnvelope {
    blocks: Vec<BlockSummary>,
}

#[derive(Debug, Deserialize)]
struct BlockSummary {
    block_id: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    creator_name: String,
    #[serde(default)]
    flavor: Option<String>,
    #[serde(default)]
    window_id: Option<String>,
    #[serde(default)]
    ui: Option<Vec<String>>,
}

impl BlockSummary {
    fn is_terminal(&self) -> bool {
        if self.creator_name == "com.superlogical.terminal" {
            return true;
        }
        self.ui
            .as_ref()
            .is_some_and(|kinds| kinds.iter().any(|k| k == "terminal"))
    }

    fn is_file_viewer(&self) -> bool {
        self.flavor.as_deref() == Some("com.superlogical.viewer.file")
            || self.creator_name == "com.superlogical.viewer"
    }
}

#[derive(Debug, Deserialize)]
struct FormatBlockResponse {
    content: String,
}

#[derive(Debug, Default, Deserialize)]
struct BlockSizeResponse {
    #[serde(default)]
    cell_width_px: Option<u16>,
    #[serde(default)]
    cell_height_px: Option<u16>,
}

#[derive(Debug, Deserialize)]
struct NewSplitResponse {
    #[serde(default)]
    block_ids: Vec<Option<String>>,
    #[serde(default)]
    block_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WindowListEnvelope {
    #[serde(default)]
    windows: Vec<WindowSummary>,
}

#[derive(Debug, Deserialize)]
struct WindowSummary {
    window_id: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    layers: Vec<WindowLayerSummary>,
}

#[derive(Debug, Deserialize)]
struct WindowLayerSummary {
    #[serde(default)]
    blocks: Vec<WindowLayerBlock>,
}

#[derive(Debug, Deserialize)]
struct WindowLayerBlock {
    block_id: String,
}

#[derive(Debug, Default, Deserialize)]
struct ProcessInfo {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    argv0: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct TerminalProcessResponse {
    #[serde(default)]
    foreground: Option<ProcessInfo>,
    #[serde(default)]
    child: Option<ProcessInfo>,
    #[serde(default)]
    ancestors: Vec<ProcessInfo>,
}

#[derive(Debug, Default, Deserialize)]
struct ProgramStatusOwner {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ProgramStatusRecord {
    #[serde(default)]
    state: String,
    #[serde(default)]
    app: Option<String>,
    #[serde(default)]
    effective_app: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    owner: Option<ProgramStatusOwner>,
}

#[derive(Debug, Default, Deserialize)]
struct ProgramStatusResponse {
    #[serde(default)]
    records: Vec<ProgramStatusRecord>,
}

#[derive(Debug, Default, Deserialize)]
struct TerminalPwdResponse {
    #[serde(default)]
    pwd: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct TerminalTitleResponse {
    #[serde(default)]
    title: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ClientListEnvelope {
    #[serde(default)]
    clients: Vec<ClientEntry>,
}

#[derive(Debug, Default, Deserialize)]
struct ClientEntry {
    #[serde(default)]
    connected: Option<bool>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    attached_session_id: Option<String>,
    #[serde(default)]
    sessions: Vec<String>,
    #[serde(default)]
    info: ClientInfo,
    #[serde(default)]
    principal: ClientPrincipal,
}

#[derive(Debug, Default, Deserialize)]
struct ClientInfo {
    #[serde(default)]
    kind: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ClientPrincipal {
    #[serde(default)]
    transport: Option<String>,
}

/// Returns `true` only when at least one connected `app` client for the session uses a
/// local `unix` transport and no connected `app` client for the session uses a non-unix transport.
pub fn parse_clients_are_local(json: &str, session_id: Option<&str>) -> bool {
    let clients = if let Ok(env) = serde_json::from_str::<ClientListEnvelope>(json) {
        env.clients
    } else if let Ok(list) = serde_json::from_str::<Vec<ClientEntry>>(json) {
        list
    } else {
        return false;
    };

    let target_session = session_id.map(str::trim).filter(|s| !s.is_empty());
    let mut saw_local_unix = false;

    for client in clients {
        if client.connected == Some(false) {
            continue;
        }
        if client
            .info
            .kind
            .as_deref()
            .is_none_or(|k| !k.eq_ignore_ascii_case("app"))
        {
            continue;
        }
        if let Some(sid) = target_session {
            let has_session_scope = client.session_id.is_some()
                || client.attached_session_id.is_some()
                || !client.sessions.is_empty();
            if has_session_scope {
                let matches = client.session_id.as_deref() == Some(sid)
                    || client.attached_session_id.as_deref() == Some(sid)
                    || client.sessions.iter().any(|s| s == sid);
                if !matches {
                    continue;
                }
            }
        }
        match client.principal.transport.as_deref() {
            Some(t) if t.eq_ignore_ascii_case("unix") => saw_local_unix = true,
            _ => return false,
        }
    }

    saw_local_unix
}

const PASTE_CHECKS: usize = 20;
const PASTE_CHECK_INTERVAL: Duration = Duration::from_millis(100);
const PASTE_SETTLE: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Submitted,
    /// The prompt is in the block's input box, and Enter was not pressed.
    Pasted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PastedPromptCheck {
    MatchesPastedPrompt,
    EmptyOrSubmitted,
    DifferentDraftPresent,
    Unavailable,
}

impl RexClient {
    fn run_rex(&self, args: &[&str]) -> Result<String> {
        let output = Command::new(&self.rex_bin)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .with_context(|| format!("failed to execute {}", self.rex_bin.display()))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            bail!(
                "rex {} failed ({}): {}",
                args.join(" "),
                output.status,
                stderr
            );
        }

        String::from_utf8(output.stdout).context("rex stdout was not valid UTF-8")
    }

    fn run_rex_with_stdin(&self, args: &[&str], stdin_bytes: &[u8]) -> Result<String> {
        let mut child = Command::new(&self.rex_bin)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("failed to spawn {}", self.rex_bin.display()))?;

        // Write stdin on a scoped thread while wait_with_output drains stdout/stderr so prompts
        // larger than the OS pipe buffer (64 KiB) cannot deadlock.
        let (written, output) = std::thread::scope(|s| {
            let writer = child.stdin.take().map(|mut stdin| {
                s.spawn(move || stdin.write_all(stdin_bytes))
            });
            let output = child
                .wait_with_output()
                .context("failed to wait for rex process");
            let written = match writer {
                Some(handle) => handle.join().unwrap_or(Ok(())),
                None => Ok(()),
            };
            (written, output)
        });
        let output = output?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            bail!(
                "rex {} failed ({}): {}",
                args.join(" "),
                output.status,
                stderr
            );
        }

        written.context("failed to write stdin to rex")?;
        String::from_utf8(output.stdout).context("rex stdout was not valid UTF-8")
    }

    pub fn list_agent_panes(&self) -> Result<Vec<AgentPane>> {
        let raw = self.run_rex(&["block", "ls", "--json"])?;
        let blocks = parse_block_list(&raw)?;

        let mut panes = Vec::new();
        for block in blocks {
            if !block.is_terminal() {
                continue;
            }

            let proc_resp = self
                .run_rex(&["block", "call", "-b", &block.block_id, "process"])
                .ok()
                .and_then(|s| serde_json::from_str::<TerminalProcessResponse>(&s).ok())
                .unwrap_or_default();

            let status_resp = self
                .run_rex(&["block", "call", "-b", &block.block_id, "program_status"])
                .ok()
                .and_then(|s| serde_json::from_str::<ProgramStatusResponse>(&s).ok())
                .unwrap_or_default();

            let has_osc_status = !status_resp.records.is_empty();
            let status = classify_program_status(&status_resp.records);

            let detected_program = detect_agent_program(&block.label, &proc_resp, &status_resp);
            let program = match detected_program {
                Some(name) => name,
                None if has_osc_status => fallback_program_name(&block.label, &proc_resp, &status_resp),
                None => continue,
            };

            let (status_app, status_title) = extract_status_app_and_title(&status_resp.records);
            let title = status_title.or_else(|| {
                self.run_rex(&["block", "call", "-b", &block.block_id, "title"])
                    .ok()
                    .and_then(|s| parse_terminal_title(&s))
            });

            let cwd = proc_resp
                .foreground
                .as_ref()
                .and_then(|p| p.cwd.clone())
                .filter(|c| !c.is_empty())
                .or_else(|| {
                    self.run_rex(&["block", "call", "-b", &block.block_id, "pwd"])
                        .ok()
                        .and_then(|s| serde_json::from_str::<TerminalPwdResponse>(&s).ok())
                        .and_then(|r| r.pwd)
                        .and_then(|u| parse_file_uri(&u))
                });

            panes.push(AgentPane {
                block_id: block.block_id,
                label: block.label,
                program,
                app: status_app,
                title,
                cwd,
                status,
            });
        }

        Ok(panes)
    }

    pub fn agent_status(&self, block_id: &str) -> Result<AgentActivity> {
        let raw = self.run_rex(&["block", "call", "-b", block_id, "program_status"])?;
        let resp: ProgramStatusResponse =
            serde_json::from_str(&raw).context("failed to parse program_status JSON")?;
        Ok(classify_program_status(&resp.records))
    }

    /// Delivers a review prompt. An error means that nothing reached the block.
    pub fn send_to_block(&self, block_id: &str, text: &str, submit: bool) -> Result<Delivery> {
        static NO_SUBMIT_BINS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
        let no_submit_cache = NO_SUBMIT_BINS.get_or_init(|| Mutex::new(HashSet::new()));
        let skip_submit_flag = no_submit_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&self.rex_bin);

        if submit && !skip_submit_flag {
            let args = ["send", "--submit", "-b", block_id];
            match self.run_rex_with_stdin(&args, text.as_bytes()) {
                Ok(_) => return Ok(Delivery::Submitted),
                // Rex Server before 1.0.2 cannot paste and press Enter in one step.
                Err(err) if err.to_string().contains("unknown flag: --submit") => {
                    no_submit_cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(self.rex_bin.clone());
                }
                Err(err) => return Err(err),
            }
        }
        self.run_rex_with_stdin(&["send", "-b", block_id], text.as_bytes())?;
        if submit && self.submit_when_pasted(block_id) {
            return Ok(Delivery::Submitted);
        }
        Ok(Delivery::Pasted)
    }

    /// Presses Enter once the block shows the prompt that was just pasted.
    fn submit_when_pasted(&self, block_id: &str) -> bool {
        let shown = (0..PASTE_CHECKS).any(|_| {
            std::thread::sleep(PASTE_CHECK_INTERVAL);
            self.inspect_pasted_prompt(block_id, "", &[]) == PastedPromptCheck::MatchesPastedPrompt
        });
        if shown {
            // Agents can read an Enter right after a burst of input as part of the paste.
            std::thread::sleep(PASTE_SETTLE);
        }
        shown && self.submit_block_input(block_id).is_ok()
    }

    pub fn submit_block_input(&self, block_id: &str) -> Result<()> {
        self.run_rex(&["send-key", "-b", block_id, "enter"])?;
        Ok(())
    }

    pub fn capture_block(&self, block_id: &str, max_lines: usize) -> Result<String> {
        let raw = self.run_rex(&["capture", "-b", block_id, "--trim", "--unwrap"])?;
        Ok(tail_lines(&raw, max_lines))
    }

    /// Inspects the bottom lines of an agent pane to detect if the user already has
    /// unsent draft text sitting in the agent's input prompt.
    pub fn has_unsent_input_draft(&self, block_id: &str) -> bool {
        self.capture_block(block_id, 60)
            .map(|tail| pane_has_unsent_draft(&tail))
            .unwrap_or(false)
    }

    /// Verifies whether a previously pasted rex-scope prompt is still waiting unsubmitted
    /// in the agent's input box, without confusing it with an empty prompt or an unrelated user draft.
    pub fn inspect_pasted_prompt(
        &self,
        block_id: &str,
        review_id: &str,
        thread_ids: &[&str],
    ) -> PastedPromptCheck {
        let Ok(tail) = self.capture_block(block_id, 60) else {
            return PastedPromptCheck::Unavailable;
        };
        if extract_input_box_text(&tail).is_none() {
            return PastedPromptCheck::EmptyOrSubmitted;
        }
        if pane_matches_pasted_prompt(&tail, review_id, thread_ids) {
            PastedPromptCheck::MatchesPastedPrompt
        } else {
            PastedPromptCheck::DifferentDraftPresent
        }
    }

    pub fn sync_viewer(&self, viewer_block_id: &str, abs_path: &str) -> Result<()> {
        let mut item = serde_json::Map::new();
        item.insert("kind".to_string(), Value::String("file".to_string()));
        if let Some(name) = Path::new(abs_path).file_name().and_then(|n| n.to_str()) {
            item.insert("name".to_string(), Value::String(name.to_string()));
        }
        item.insert("path".to_string(), Value::String(abs_path.to_string()));

        let payload = json!({
            "items": [Value::Object(item)],
            "index": 0,
        })
        .to_string();

        self.run_rex(&["block", "call", "-b", viewer_block_id, "open", &payload])?;
        Ok(())
    }

    pub fn query_terminal_palette(&self, block_id: &str) -> Result<String> {
        let payload = r#"{"area":{"from":{"tag":"active","x":0,"y":0},"to":{"tag":"active","x":1,"y":0}},"format":"vt","extra_palette":true}"#;
        let raw = self.run_rex(&["block", "call", "-b", block_id, "format", payload])?;
        let resp: FormatBlockResponse = serde_json::from_str(&raw)
            .context("failed to parse terminal format palette JSON")?;
        Ok(resp.content)
    }

    pub fn query_block_size(&self, block_id: &str) -> Result<Option<(u16, u16)>> {
        let raw = self.run_rex(&["block", "call", "-b", block_id, "size"])?;
        parse_block_size(&raw)
    }

    pub fn find_or_open_viewer(
        &self,
        anchor_block_id: &str,
        existing_viewer_id: Option<&str>,
        abs_path: &str,
    ) -> Result<String> {
        if let Some(id) = existing_viewer_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && self.sync_viewer(id, abs_path).is_ok()
        {
            return Ok(id.to_string());
        }

        if let Ok(raw) = self
            .run_rex(&["block", "ls", "-s", anchor_block_id, "--json"])
            .or_else(|_| self.run_rex(&["block", "ls", "--json"]))
            && let Ok(blocks) = parse_block_list(&raw)
            && let Some(viewer_id) = find_same_window_viewer(&blocks, anchor_block_id)
            && self.sync_viewer(&viewer_id, abs_path).is_ok()
        {
            return Ok(viewer_id);
        }

        let payload = json!({
            "anchor_id": anchor_block_id,
            "direction": "horizontal",
            "side": "after",
            "ratio": 0.42,
            "focus": false,
            "layout": {
                "block": {
                    "flavor": "com.superlogical.viewer.file",
                    "label": "rex-scope-viewer",
                    "options": {
                        "path": abs_path,
                    }
                }
            }
        })
        .to_string();

        let raw = self.run_rex(&[
            "api",
            "call",
            "-s",
            anchor_block_id,
            "session.new_split",
            &payload,
        ])?;
        parse_new_split_block_id(&raw)
    }

    /// Opens `$EDITOR` in a sibling Rex terminal split without invoking an interactive shell.
    pub fn open_editor_split(
        &self,
        anchor_block: &str,
        cwd: &Path,
        label: &str,
        program: &Path,
        args: &[String],
    ) -> Result<String> {
        let payload =
            build_editor_split_payload(anchor_block, cwd, label, program, args).to_string();
        let raw = self.run_rex(&[
            "api",
            "call",
            "-s",
            anchor_block,
            "session.new_split",
            &payload,
        ])?;
        parse_new_split_block_id(&raw)
    }

    pub fn ensure_watcher_running(
        &self,
        agent_block: &str,
        review_block: &str,
        review_id: &str,
        cwd: &str,
    ) -> Result<bool> {
        let Some(watch_script) = find_watcher_script() else {
            return Ok(false);
        };

        let pid_path = watcher_pid_path(&format!("{review_block}-{review_id}"));
        if let Ok(existing) = fs::read_to_string(&pid_path)
            && let Ok(pid) = existing.trim().parse::<u32>()
            && is_pid_alive(pid)
        {
            return Ok(false);
        }

        let binary = env::current_exe()
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "rex-scope".to_string());

        let child = Command::new(&self.rex_bin)
            .arg("do")
            .arg(&watch_script)
            .arg(format!("agent_block={agent_block}"))
            .arg(format!("review_block={review_block}"))
            .arg(format!("review={review_id}"))
            .arg(format!("binary={binary}"))
            .arg(format!("cwd={cwd}"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| {
                format!(
                    "failed to spawn rex watcher via {}",
                    self.rex_bin.display()
                )
            })?;

        if let Some(parent) = pid_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&pid_path, format!("{}\n", child.id()));
        Ok(true)
    }

    pub fn set_block_label(&self, block_id: &str, label: &str) -> Result<()> {
        let clamped = clamp_label(label, 128);
        let payload = json!({
            "block_id": block_id,
            "label": clamped,
        })
        .to_string();
        self.run_rex(&[
            "api",
            "call",
            "-s",
            block_id,
            "session.set_block_label",
            &payload,
        ])?;
        Ok(())
    }

    pub fn set_dedicated_window_label(&self, block_id: &str, label: &str) -> Result<()> {
        let block_window_id = self
            .run_rex(&["block", "ls", "-s", block_id, "--json"])
            .or_else(|_| self.run_rex(&["block", "ls", "--json"]))
            .ok()
            .and_then(|raw| parse_block_list(&raw).ok())
            .and_then(|blocks| {
                blocks
                    .into_iter()
                    .find(|b| b.block_id == block_id)
                    .and_then(|b| b.window_id)
            });

        let raw_windows = self
            .run_rex(&["window", "ls", "-s", block_id, "--json"])
            .or_else(|_| self.run_rex(&["window", "ls", "--json"]))?;
        let windows = parse_window_list(&raw_windows)?;

        let target_window = windows.iter().find(|w| {
            if let Some(win_id) = block_window_id.as_deref() {
                w.window_id == win_id
            } else {
                w.layers
                    .iter()
                    .flat_map(|l| l.blocks.iter())
                    .any(|b| b.block_id == block_id)
            }
        });

        let Some(window) = target_window else {
            return Ok(());
        };
        if !is_dedicated_review_window_label(&window.label) {
            return Ok(());
        }

        let clamped = clamp_label(label, 128);
        let payload = json!({
            "window_id": window.window_id,
            "label": clamped,
        })
        .to_string();
        self.run_rex(&[
            "api",
            "call",
            "-s",
            block_id,
            "session.set_window_label",
            &payload,
        ])?;
        Ok(())
    }

    pub fn open_url(&self, url: &str) -> Result<()> {
        self.run_rex(&["open", url])?;
        Ok(())
    }

    /// Returns `true` when this Rex session is shown exclusively by local Unix-transport app
    /// clients, cached per `(rex_bin, session_id)` so repeated theme polls do not spawn `rex`.
    pub fn is_local_rex_session(&self) -> bool {
        let session_id = env::var("REX_SESSION")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let cache_key = (self.rex_bin.clone(), session_id.clone());

        type LocalSessionCache = Mutex<HashMap<(PathBuf, Option<String>), bool>>;
        static LOCAL_SESSION_CACHE: OnceLock<LocalSessionCache> = OnceLock::new();
        let cache = LOCAL_SESSION_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some(&cached) = cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&cache_key)
        {
            return cached;
        }

        let local = self
            .run_rex(&["client", "ls", "--json"])
            .map(|raw| parse_clients_are_local(&raw, session_id.as_deref()))
            .unwrap_or(false);
        cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(cache_key, local);
        local
    }

    #[cfg(test)]
    pub fn copy_to_clipboard(text: &str) -> Result<()> {
        TEST_CLIPBOARD.set(text.to_owned());
        Ok(())
    }

    #[cfg(not(test))]
    pub fn copy_to_clipboard(text: &str) -> Result<()> {
        #[cfg(target_os = "macos")]
        {
            pipe_to_command("pbcopy", &[], text.as_bytes())
                .context("failed to copy to macOS clipboard via pbcopy")
        }
        #[cfg(target_os = "windows")]
        {
            let candidates: &[(&str, &[&str])] = &[("clip.exe", &[]), ("clip", &[])];
            let mut last_err = None;
            for (cmd, args) in candidates {
                match pipe_to_command(cmd, args, text.as_bytes()) {
                    Ok(()) => return Ok(()),
                    Err(e) => last_err = Some(e),
                }
            }
            Err(last_err.unwrap_or_else(|| anyhow::anyhow!("failed to copy to Windows clipboard")))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let candidates: &[(&str, &[&str])] = &[
                ("wl-copy", &[]),
                ("xclip", &["-selection", "clipboard"]),
                ("xsel", &["--clipboard", "--input"]),
            ];
            let mut last_err = None;
            for (cmd, args) in candidates {
                match pipe_to_command(cmd, args, text.as_bytes()) {
                    Ok(()) => return Ok(()),
                    Err(e) => last_err = Some(e),
                }
            }
            Err(last_err.unwrap_or_else(|| anyhow::anyhow!("no clipboard utility found")))
        }
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_CLIPBOARD: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

#[cfg(not(test))]
fn pipe_to_command(program: &str, args: &[&str], data: &[u8]) -> Result<()> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to spawn {program}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(data)
            .with_context(|| format!("failed to write to {program} stdin"))?;
    }

    let output = child
        .wait_with_output()
        .with_context(|| format!("failed to wait for {program}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        bail!("{program} exited with {}: {stderr}", output.status);
    }

    Ok(())
}

fn parse_new_split_block_id(raw: &str) -> Result<String> {
    let resp: NewSplitResponse =
        serde_json::from_str(raw).context("failed to parse session.new_split JSON")?;
    resp.block_ids
        .into_iter()
        .flatten()
        .chain(resp.block_id)
        .find(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("session.new_split returned no block_ids"))
}

fn build_editor_split_payload(
    anchor_block: &str,
    cwd: &Path,
    label: &str,
    program: &Path,
    args: &[String],
) -> Value {
    let mut command = Vec::with_capacity(1 + args.len());
    command.push(program.to_string_lossy().into_owned());
    command.extend(args.iter().cloned());
    json!({
        "anchor_id": anchor_block,
        "direction": "horizontal",
        "side": "after",
        "focus": true,
        "layout": {
            "block": {
                "flavor": "com.superlogical.terminal.shell",
                "label": clamp_label(label, 128),
                "options": {
                    "shell": "none",
                    "cwd": cwd.to_string_lossy(),
                    "command": command,
                }
            }
        }
    })
}

fn parse_block_size(raw: &str) -> Result<Option<(u16, u16)>> {
    let resp: BlockSizeResponse =
        serde_json::from_str(raw).context("failed to parse block size JSON")?;
    match (resp.cell_width_px, resp.cell_height_px) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Ok(Some((w, h))),
        _ => Ok(None),
    }
}

fn parse_block_list(raw: &str) -> Result<Vec<BlockSummary>> {
    if let Ok(env) = serde_json::from_str::<BlockListEnvelope>(raw) {
        return Ok(env.blocks);
    }
    serde_json::from_str::<Vec<BlockSummary>>(raw).context("failed to parse rex block ls JSON")
}

fn parse_window_list(raw: &str) -> Result<Vec<WindowSummary>> {
    if let Ok(env) = serde_json::from_str::<WindowListEnvelope>(raw) {
        return Ok(env.windows);
    }
    serde_json::from_str::<Vec<WindowSummary>>(raw).context("failed to parse rex window ls JSON")
}

fn find_same_window_viewer(blocks: &[BlockSummary], anchor_block_id: &str) -> Option<String> {
    let anchor_window = blocks
        .iter()
        .find(|b| b.block_id == anchor_block_id)
        .and_then(|b| b.window_id.as_deref())?;

    let mut fallback = None;
    for block in blocks {
        if block.block_id == anchor_block_id
            || !block.is_file_viewer()
            || block.window_id.as_deref() != Some(anchor_window)
        {
            continue;
        }
        if block.label == "rex-scope-viewer" {
            return Some(block.block_id.clone());
        }
        if fallback.is_none() {
            fallback = Some(block.block_id.clone());
        }
    }
    fallback
}

fn clamp_label(label: &str, max_chars: usize) -> String {
    label.chars().take(max_chars).collect()
}

fn is_dedicated_review_window_label(label: &str) -> bool {
    label == "Rex Scope" || label.starts_with("Review: ")
}

fn rex_config_dir_candidates() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(rex_cfg) = env::var_os("REX_CONFIG")
        && !rex_cfg.is_empty()
    {
        let p = PathBuf::from(rex_cfg);
        if p.is_dir() {
            dirs.push(p.clone());
        }
        if let Some(parent) = p.parent()
            && !parent.as_os_str().is_empty()
        {
            dirs.push(parent.to_path_buf());
        }
    }
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        dirs.push(PathBuf::from(xdg).join("rex"));
    }
    #[cfg(windows)]
    if let Some(appdata) = env::var_os("APPDATA")
        && !appdata.is_empty()
    {
        dirs.push(PathBuf::from(appdata).join("rex"));
    }
    if let Some(home) = env::var_os("HOME")
        && !home.is_empty()
    {
        dirs.push(PathBuf::from(home).join(".config").join("rex"));
    }
    #[cfg(windows)]
    if let Some(profile) = env::var_os("USERPROFILE")
        && !profile.is_empty()
    {
        dirs.push(PathBuf::from(profile).join(".config").join("rex"));
    }
    dirs
}

fn find_watcher_script() -> Option<PathBuf> {
    for dir in rex_config_dir_candidates() {
        let candidate = dir.join("rex-scope-watch.lua");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn sanitize_pid_component(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "default".to_string()
    } else {
        cleaned
    }
}

fn watcher_pid_path(review_block: &str) -> PathBuf {
    let state_base = if let Some(xdg) = env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(xdg)
    } else {
        #[cfg(windows)]
        let base = env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        #[cfg(not(windows))]
        let base: Option<PathBuf> = None;

        base.or_else(|| {
            env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".local").join("state"))
        })
        .unwrap_or_else(env::temp_dir)
    };

    state_base
        .join("rex-scope")
        .join(format!("watch-{}.pid", sanitize_pid_component(review_block)))
}

fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(windows)]
    {
        let pid_str = pid.to_string();
        Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid_str}"), "/NH"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .is_ok_and(|out| {
                out.status.success()
                    && String::from_utf8_lossy(&out.stdout).contains(&pid_str)
            })
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

fn classify_program_status(records: &[ProgramStatusRecord]) -> AgentActivity {
    if records.is_empty() {
        return AgentActivity::Unknown;
    }

    let parse_state = |s: &str| match s.trim().to_ascii_lowercase().as_str() {
        "idle" => AgentActivity::Idle,
        "working" => AgentActivity::Working,
        "blocked" => AgentActivity::Blocked,
        "done" => AgentActivity::Done,
        "error" => AgentActivity::Error,
        _ => AgentActivity::Unknown,
    };

    if records
        .iter()
        .any(|r| parse_state(&r.state) == AgentActivity::Working)
    {
        return AgentActivity::Working;
    }
    if records
        .iter()
        .any(|r| parse_state(&r.state) == AgentActivity::Blocked)
    {
        return AgentActivity::Blocked;
    }
    if records
        .iter()
        .any(|r| parse_state(&r.state) == AgentActivity::Error)
    {
        return AgentActivity::Error;
    }

    let latest = records
        .iter()
        .max_by(|a, b| a.updated_at.as_deref().cmp(&b.updated_at.as_deref()));

    latest
        .map(|r| parse_state(&r.state))
        .unwrap_or(AgentActivity::Unknown)
}

fn match_known_agent(candidate: &str) -> Option<&'static str> {
    let trimmed = candidate.trim().trim_start_matches('-');
    if trimmed.is_empty() {
        return None;
    }
    let basename = Path::new(trimmed)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    let stem = basename.strip_suffix(".exe").unwrap_or(&basename);

    for &agent in KNOWN_AGENTS {
        if stem == agent {
            return Some(agent);
        }
        if agent != "pi"
            && (stem.starts_with(&format!("{agent}-"))
                || stem.starts_with(&format!("{agent}_"))
                || stem.ends_with(&format!("-{agent}")))
        {
            return Some(agent);
        }
    }
    None
}

fn detect_agent_program(
    label: &str,
    proc_resp: &TerminalProcessResponse,
    status_resp: &ProgramStatusResponse,
) -> Option<String> {
    for rec in &status_resp.records {
        for cand in [
            rec.effective_app.as_deref(),
            rec.app.as_deref(),
            rec.owner.as_ref().and_then(|o| o.name.as_deref()),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(matched) = match_known_agent(cand) {
                return Some(matched.to_string());
            }
        }
    }

    let procs = proc_resp
        .foreground
        .iter()
        .chain(proc_resp.child.iter())
        .chain(proc_resp.ancestors.iter());

    for proc_info in procs {
        for cand in [
            proc_info.name.as_deref(),
            proc_info.argv0.as_deref(),
            proc_info.path.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(matched) = match_known_agent(cand) {
                return Some(matched.to_string());
            }
        }
    }

    if let Some(matched) = match_known_agent(label) {
        return Some(matched.to_string());
    }

    None
}

fn extract_status_app_and_title(records: &[ProgramStatusRecord]) -> (Option<String>, Option<String>) {
    if records.is_empty() {
        return (None, None);
    }
    let mut ordered: Vec<&ProgramStatusRecord> = records.iter().collect();
    ordered.sort_by(|a, b| b.updated_at.as_deref().cmp(&a.updated_at.as_deref()));

    let app = ordered.iter().find_map(|r| {
        r.effective_app
            .as_deref()
            .or(r.app.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    });
    let title = ordered.iter().find_map(|r| {
        r.title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    });
    (app, title)
}

fn parse_terminal_title(raw: &str) -> Option<String> {
    if let Ok(resp) = serde_json::from_str::<TerminalTitleResponse>(raw)
        && let Some(t) = resp.title
    {
        let trimmed = t.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Ok(Value::String(s)) = serde_json::from_str::<Value>(raw) {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn fallback_program_name(
    label: &str,
    proc_resp: &TerminalProcessResponse,
    status_resp: &ProgramStatusResponse,
) -> String {
    for rec in &status_resp.records {
        if let Some(app) = rec.effective_app.as_deref().or(rec.app.as_deref())
            && !app.trim().is_empty()
        {
            return app.trim().to_string();
        }
        if let Some(name) = rec.owner.as_ref().and_then(|o| o.name.as_deref())
            && !name.trim().is_empty()
        {
            return name.trim().to_string();
        }
    }
    if let Some(name) = proc_resp
        .foreground
        .as_ref()
        .and_then(|p| p.name.as_deref())
        .filter(|s| !s.trim().is_empty())
    {
        return name.trim().to_string();
    }
    if !label.trim().is_empty() {
        return label.trim().to_string();
    }
    "unknown".to_string()
}

fn parse_file_uri(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("file://") {
        let slash_idx = rest.find('/')?;
        return Some(percent_decode(&rest[slash_idx..]));
    }
    Some(trimmed.to_string())
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn is_horizontal_divider_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.chars().count() < 8 {
        return false;
    }
    trimmed.chars().all(|c| {
        matches!(
            c,
            '─' | '━' | '═' | '-' | '╭' | '╮' | '╰' | '╯' | '┌' | '┐' | '└' | '┘'
        )
    })
}

fn strip_input_prompt_prefix(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let inner = trimmed
        .strip_prefix('│')
        .or_else(|| trimmed.strip_prefix('┃'))
        .map(str::trim_start)
        .unwrap_or(trimmed);

    for sigil in ['>', '❯', '›'] {
        if let Some(rest) = inner.strip_prefix(sigil)
            && (rest.is_empty() || rest.starts_with(char::is_whitespace))
        {
            return Some(rest);
        }
    }
    None
}

fn is_placeholder_input_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let prefixes = [
        "type a message",
        "type your message",
        "ask anything",
        "send a message",
        "enter a message",
        "enter your",
        "try \"",
        "press ? for",
        "what would you like",
        "type /",
        "type @",
        "add a follow-up",
        "message claude",
        "message codex",
        "message gemini",
        "ask a question",
        "write a prompt",
        "auto mode:",
        "plan mode:",
        "safe mode:",
        "ask mode:",
        "review mode:",
    ];
    prefixes.iter().any(|p| lower.starts_with(p))
        || lower.contains("(shift+tab to cycle)")
        || lower.contains("auto-approved (shift+tab")
}

/// Extracts non-empty, non-placeholder text currently sitting inside the bottom input box
/// of a captured Rex coding-agent pane. Returns `None` when the input box is empty or only
/// shows an idle placeholder.
pub fn extract_input_box_text(captured_tail: &str) -> Option<String> {
    let lines: Vec<&str> = captured_tail.lines().collect();
    if lines.is_empty() {
        return None;
    }

    // Scan up to 60 bottom lines so tall multi-line composers (e.g. agy showing 15+ lines
    // between top and bottom horizontal dividers) are captured in full.
    let start_idx = lines.len().saturating_sub(60);
    let tail = &lines[start_idx..];

    let divider_positions: Vec<usize> = tail
        .iter()
        .enumerate()
        .filter_map(|(i, l)| is_horizontal_divider_line(l).then_some(i))
        .collect();

    let clean_prompt_line = |line: &str| -> Option<Option<String>> {
        let rest = strip_input_prompt_prefix(line)?;
        let cleaned = rest
            .trim()
            .trim_end_matches(['│', '┃'])
            .trim()
            .trim_matches(['▏', '█', '▎', '▌', '▊', '▓', '▒', '░'])
            .trim();
        if cleaned.is_empty() || is_placeholder_input_text(cleaned) {
            Some(None)
        } else {
            Some(Some(cleaned.to_string()))
        }
    };

    if divider_positions.len() >= 2 {
        let last_div = *divider_positions.last().unwrap();
        let prev_div = divider_positions[divider_positions.len() - 2];
        if last_div > prev_div + 1 {
            let box_lines = &tail[prev_div + 1..last_div];
            let mut found_prompt = false;
            let mut content = Vec::new();
            for (idx, bl) in box_lines.iter().enumerate() {
                if let Some(parsed) = clean_prompt_line(bl) {
                    found_prompt = true;
                    if let Some(text) = parsed {
                        content.push(text);
                    }
                } else if found_prompt || idx > 0 {
                    let cleaned = bl
                        .trim()
                        .trim_matches(['│', '┃', '▏', '█', '▎', '▌', '▊', '▓', '▒', '░'])
                        .trim();
                    if !cleaned.is_empty() && !is_placeholder_input_text(cleaned) {
                        content.push(cleaned.to_string());
                    }
                }
            }
            if found_prompt {
                return if content.is_empty() {
                    None
                } else {
                    Some(content.join("\n"))
                };
            }
        }
    }

    for line in tail.iter().rev().take(8) {
        if let Some(parsed) = clean_prompt_line(line) {
            return parsed;
        }
    }

    None
}

/// Detects whether the bottom input prompt of a captured Rex coding-agent pane already contains
/// unsent user-typed draft text (so auto-submit does not concatenate onto and submit the draft).
pub fn pane_has_unsent_draft(captured_tail: &str) -> bool {
    extract_input_box_text(captured_tail).is_some()
}

/// Returns true if the agent pane's current input box still contains a rex-scope review prompt
/// matching `review_id` or `thread_ids` (or a collapsed multi-line paste token).
pub fn pane_matches_pasted_prompt(
    captured_tail: &str,
    review_id: &str,
    thread_ids: &[&str],
) -> bool {
    let Some(input) = extract_input_box_text(captured_tail) else {
        return false;
    };
    if (!review_id.is_empty() && input.contains(review_id))
        || input.contains("rex-scope agent reply")
        || input.contains("rex-scope reply")
        || input.contains("Sandbox fallback")
        || input.contains("## Read-only threads")
        || input.contains("## Threads")
        || thread_ids
            .iter()
            .any(|id| !id.is_empty() && input.contains(&format!("### {id}")))
    {
        return true;
    }
    let lower = input.to_ascii_lowercase();
    lower.contains("[pasted text")
        || lower.contains("[pasted content")
        || lower.contains("[pasted #")
}

fn tail_lines(text: &str, max_lines: usize) -> String {
    if max_lines == 0 {
        return String::new();
    }
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= max_lines {
        return lines.join("\n");
    }
    lines[lines.len() - max_lines..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_file_uri_with_host_and_percent_encoding() {
        assert_eq!(
            parse_file_uri("file://Mac.saga-toad.ts.net/Users/me/My%20Project"),
            Some("/Users/me/My Project".to_string())
        );
        assert_eq!(
            parse_file_uri("file:///Users/me/repo"),
            Some("/Users/me/repo".to_string())
        );
        assert_eq!(
            parse_file_uri("/Users/me/repo"),
            Some("/Users/me/repo".to_string())
        );
    }

    #[test]
    fn classifies_program_status_by_priority_and_timestamp() {
        assert_eq!(classify_program_status(&[]), AgentActivity::Unknown);
        assert_eq!(classify_program_status(&[ProgramStatusRecord {
            state: "unsupported".into(), ..Default::default()
        }]), AgentActivity::Unknown);

        let working = vec![
            ProgramStatusRecord {
                state: "idle".into(),
                updated_at: Some("2027-01-01T00:00:02Z".into()),
                ..Default::default()
            },
            ProgramStatusRecord {
                state: "working".into(),
                updated_at: Some("2027-01-01T00:00:01Z".into()),
                ..Default::default()
            },
        ];
        assert_eq!(classify_program_status(&working), AgentActivity::Working);

        let done = vec![
            ProgramStatusRecord {
                state: "idle".into(),
                updated_at: Some("2027-01-01T00:00:01Z".into()),
                ..Default::default()
            },
            ProgramStatusRecord {
                state: "done".into(),
                updated_at: Some("2027-01-01T00:00:05Z".into()),
                ..Default::default()
            },
        ];
        assert_eq!(classify_program_status(&done), AgentActivity::Done);
    }

    #[test]
    fn matches_known_agents_without_false_positives() {
        assert_eq!(match_known_agent("claude"), Some("claude"));
        assert_eq!(match_known_agent("/opt/homebrew/bin/codex"), Some("codex"));
        assert_eq!(match_known_agent("claude-code"), Some("claude"));
        assert_eq!(match_known_agent("pi"), Some("pi"));
        assert_eq!(match_known_agent("pipewire"), None);
        assert_eq!(match_known_agent("zsh"), None);
        assert_eq!(match_known_agent("antigravity"), Some("antigravity"));
    }

    #[test]
    fn tail_lines_returns_last_n_lines() {
        assert_eq!(tail_lines("a\nb\nc\nd\n", 2), "c\nd");
        assert_eq!(tail_lines("a\nb", 5), "a\nb");
        assert_eq!(tail_lines("a\nb", 0), "");
    }

    #[test]
    fn finds_viewer_only_in_same_window_and_prefers_rex_scope_viewer() {
        let json = r#"{
            "blocks": [
                {
                    "block_id": "block:anchor",
                    "label": "rex-scope",
                    "creator_name": "com.superlogical.terminal",
                    "flavor": "com.superlogical.terminal.shell",
                    "window_id": "window:1"
                },
                {
                    "block_id": "block:other_win_viewer",
                    "label": "rex-scope-viewer",
                    "creator_name": "com.superlogical.viewer",
                    "flavor": "com.superlogical.viewer.file",
                    "window_id": "window:2"
                },
                {
                    "block_id": "block:generic_viewer",
                    "label": "preview",
                    "creator_name": "com.superlogical.viewer",
                    "flavor": "com.superlogical.viewer.file",
                    "window_id": "window:1"
                },
                {
                    "block_id": "block:named_viewer",
                    "label": "rex-scope-viewer",
                    "creator_name": "com.superlogical.viewer",
                    "flavor": "com.superlogical.viewer.file",
                    "window_id": "window:1"
                }
            ]
        }"#;
        let blocks = parse_block_list(json).unwrap();
        assert_eq!(
            find_same_window_viewer(&blocks, "block:anchor").as_deref(),
            Some("block:named_viewer")
        );
        assert_eq!(find_same_window_viewer(&blocks, "block:missing"), None);
    }

    #[test]
    fn clamps_labels_and_guards_dedicated_window_labels() {
        let long = "a".repeat(200);
        assert_eq!(clamp_label(&long, 128).chars().count(), 128);
        let unicode = "🦀".repeat(150);
        assert_eq!(clamp_label(&unicode, 128).chars().count(), 128);

        assert!(is_dedicated_review_window_label("Rex Scope"));
        assert!(is_dedicated_review_window_label("Review: rex-scope"));
        assert!(!is_dedicated_review_window_label("Window 9a5e847c"));
        assert!(!is_dedicated_review_window_label("shell"));
        assert!(!is_dedicated_review_window_label("My Review: foo"));

        assert_eq!(
            sanitize_pid_component("block:01a2/bc\\d"),
            "block_01a2_bc_d"
        );
    }

    #[test]
    fn parses_window_list_envelope() {
        let json = r#"{
            "windows": [
                {
                    "window_id": "window:1",
                    "label": "Review: demo",
                    "layers": [
                        {
                            "blocks": [
                                { "block_id": "block:abc" }
                            ]
                        }
                    ]
                }
            ]
        }"#;
        let windows = parse_window_list(json).unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].window_id, "window:1");
        assert_eq!(windows[0].label, "Review: demo");
        assert_eq!(windows[0].layers[0].blocks[0].block_id, "block:abc");
    }

    #[test]
    fn agent_pane_display_name_formats_app_title_cwd_and_short_id_cleanly() {
        let with_title = AgentPane {
            block_id: "blk-aaaa-3058c816".into(),
            label: "shell".into(),
            program: "agy".into(),
            app: Some("antigravity".into()),
            title: Some("Create Rex code review plugin".into()),
            cwd: Some("/Users/me/Projects/rex-scope".into()),
            status: AgentActivity::Idle,
        };
        assert_eq!(
            with_title.display_name(),
            "antigravity · Create Rex code review plugin"
        );
        assert_eq!(with_title.short_id(), "3058c816");

        let with_cwd = AgentPane {
            block_id: "blk-bbbb-99887766".into(),
            label: "shell".into(),
            program: "claude".into(),
            app: None,
            title: None,
            cwd: Some("/Users/me/Projects/maturin".into()),
            status: AgentActivity::Working,
        };
        assert_eq!(with_cwd.display_name(), "claude (maturin)");

        let fallback = AgentPane {
            block_id: "block:3058c816".into(),
            label: "shell".into(),
            program: "agy".into(),
            app: None,
            title: None,
            cwd: None,
            status: AgentActivity::Unknown,
        };
        assert_eq!(fallback.display_name(), "agy (#3058c816)");
    }

    #[test]
    fn extracts_status_app_and_title_and_parses_terminal_title_fallback() {
        let records = vec![
            ProgramStatusRecord {
                state: "idle".into(),
                app: Some("agy".into()),
                effective_app: Some("antigravity".into()),
                title: Some("Older title".into()),
                updated_at: Some("2027-01-01T00:00:01Z".into()),
                ..Default::default()
            },
            ProgramStatusRecord {
                state: "working".into(),
                app: Some("antigravity".into()),
                title: Some("Latest task".into()),
                updated_at: Some("2027-01-01T00:00:05Z".into()),
                ..Default::default()
            },
        ];
        assert_eq!(
            extract_status_app_and_title(&records),
            (Some("antigravity".into()), Some("Latest task".into()))
        );
        assert_eq!(
            parse_terminal_title(r#"{"title":"  Review PR #42  "}"#),
            Some("Review PR #42".into())
        );
        assert_eq!(parse_terminal_title(r#""Plain title""#), Some("Plain title".into()));
        assert_eq!(parse_terminal_title(r#"{"title":"   "}"#), None);
    }

    #[test]
    fn pane_has_unsent_draft_distinguishes_empty_placeholder_and_real_drafts() {
        let agy_empty = "\
● Ran command
──────────────────────────────────────────────────
>
──────────────────────────────────────────────────
  auto · Gemini Neon · high";
        assert!(!pane_has_unsent_draft(agy_empty));

        let agy_placeholder = "\
──────────────────────────────────────────────────
> Type a message...
──────────────────────────────────────────────────";
        assert!(!pane_has_unsent_draft(agy_placeholder));

        let agy_auto_mode_placeholder = "\
────────────────────────────────────────────────────────────────────────────────
> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)
────────────────────────────────────────────────────────────────────────────────
? for shortcuts                                        auto · Gemini Neon · high";
        assert!(!pane_has_unsent_draft(agy_auto_mode_placeholder));

        let agy_draft = "\
──────────────────────────────────────────────────
> 请继续补齐 Amp 文章中的功能
──────────────────────────────────────────────────";
        assert!(pane_has_unsent_draft(agy_draft));

        let claude_draft = "\
──────────────────────────────
❯ refactor the retry logic
──────────────────────────────";
        assert!(pane_has_unsent_draft(claude_draft));

        let claude_empty_with_quote_above = "\
> quoted line in assistant output
──────────────────────────────
❯ ▏
──────────────────────────────";
        assert!(!pane_has_unsent_draft(claude_empty_with_quote_above));
    }

    #[test]
    fn tall_pasted_prompt_detected_and_distinguished_from_unrelated_draft() {
        // Real agy capture after pasting a 2-thread rex-scope prompt (16 lines incl. dividers).
        let agy_pasted_two_threads = "\
────────────────────────────────────────────────────────────────────────────────
> ↑ 5 more lines

  ### T2 [question] (draft) — src/auth.rs:9 (`verify_session`)
  Comment: Why 12 chars minimum?

  ### T3 [question] (draft) — src/rate_limit.rs:18 (`Bucket::try_acquire`)
  Comment: Should cost == 0 return true instead?

  Rules:
  - Report each thread via CLI: `rex-scope reply <ID> --review rev_17997f5b
  --status addressed|needs_human|explained -m \"...\"`
  - Sandbox fallback: print one plain line per thread

────────────────────────────────────────────────────────────────────────────────
                                                       auto · Gemini Neon · high";
        assert!(pane_has_unsent_draft(agy_pasted_two_threads));
        assert!(pane_matches_pasted_prompt(
            agy_pasted_two_threads,
            "rev_17997f5b",
            &["T2", "T3"]
        ));

        let collapsed_paste = "\
──────────────────────────────────────────────────
❯ [Pasted text #1 +28 lines]
──────────────────────────────────────────────────";
        assert!(pane_has_unsent_draft(collapsed_paste));
        assert!(pane_matches_pasted_prompt(
            collapsed_paste,
            "rev_17997f5b",
            &["T2", "T3"]
        ));

        // Unrelated user draft must be detected by draft guard, but NOT matched as pasted prompt.
        let unrelated_draft = "\
────────────────────────────────────────────────────────────────────────────────
> please refactor the retry loop before lunch
────────────────────────────────────────────────────────────────────────────────";
        assert!(pane_has_unsent_draft(unrelated_draft));
        assert!(!pane_matches_pasted_prompt(
            unrelated_draft,
            "rev_17997f5b",
            &["T2", "T3"]
        ));

        // Already submitted / empty composer must NOT match.
        let idle_empty = "\
────────────────────────────────────────────────────────────────────────────────
> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)
────────────────────────────────────────────────────────────────────────────────";
        assert!(!pane_has_unsent_draft(idle_empty));
        assert!(!pane_matches_pasted_prompt(
            idle_empty,
            "rev_17997f5b",
            &["T2", "T3"]
        ));
    }

    #[test]
    fn parses_block_size_json_cell_dimensions() {
        assert_eq!(
            parse_block_size(r#"{"rows":57,"cols":83,"cell_width_px":16,"cell_height_px":30}"#)
                .unwrap(),
            Some((16, 30))
        );
        assert_eq!(
            parse_block_size(r#"{"cell_width_px":0,"cell_height_px":16}"#).unwrap(),
            None
        );
        assert_eq!(
            parse_block_size(r#"{"cell_width_px":8,"cell_height_px":0}"#).unwrap(),
            None
        );
        assert_eq!(parse_block_size(r#"{"rows":24,"cols":80}"#).unwrap(), None);
        assert!(parse_block_size("not json").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn resolve_rex_binary_rejects_macos_gui_bundle_and_allows_rex_server_cli() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let tmp = tempfile::tempdir().unwrap();
        let gui_dir = tmp.path().join("Applications/Rex.app/Contents/MacOS");
        let server_dir = tmp
            .path()
            .join("RexServer/Versions/Current/Rex Server.app/Contents/MacOS");
        let symlink_dir = tmp.path().join("shims");
        fs::create_dir_all(&gui_dir).unwrap();
        fs::create_dir_all(&server_dir).unwrap();
        fs::create_dir_all(&symlink_dir).unwrap();

        let make_exec = |path: &Path| {
            fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
            let mut perms = fs::metadata(path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(path, perms).unwrap();
        };

        let gui_bin = gui_dir.join("Rex");
        make_exec(&gui_bin);
        let gui_lower = gui_dir.join("rex");
        if !gui_lower.exists() {
            make_exec(&gui_lower);
        }
        symlink(&gui_bin, symlink_dir.join("rex")).unwrap();

        let server_bin = server_dir.join("rex");
        make_exec(&server_bin);

        assert_eq!(resolve_rex_binary(Some(gui_dir.as_os_str()), None), None);
        assert_eq!(
            resolve_rex_binary(Some(symlink_dir.as_os_str()), None),
            None
        );

        let joined_path = env::join_paths([&gui_dir, &symlink_dir, &server_dir]).unwrap();
        assert_eq!(
            resolve_rex_binary(None, Some(joined_path.as_os_str())),
            Some(server_bin.clone())
        );
        assert_eq!(
            resolve_rex_binary(Some(server_dir.as_os_str()), None),
            Some(server_bin)
        );
    }

    #[test]
    fn detect_ignores_ambient_rex_block_under_test() {
        if let Some(client) = detect() {
            assert_eq!(client.current_block, None);
        }
    }

    #[test]
    fn editor_split_payload_and_response_parsing() {
        let payload = build_editor_split_payload(
            "block:review",
            Path::new("/repo/work"),
            "auth.rs",
            Path::new("/usr/local/bin/nvim"),
            &["+42".to_string(), "/repo/work/src/auth.rs".to_string()],
        );
        assert_eq!(payload["anchor_id"], "block:review");
        assert_eq!(payload["direction"], "horizontal");
        assert_eq!(payload["side"], "after");
        assert_eq!(payload["focus"], true);
        let blk = &payload["layout"]["block"];
        assert_eq!(blk["flavor"], "com.superlogical.terminal.shell");
        assert_eq!(blk["label"], "auth.rs");
        assert_eq!(blk["options"]["shell"], "none");
        assert_eq!(blk["options"]["cwd"], "/repo/work");
        assert_eq!(
            blk["options"]["command"],
            json!(["/usr/local/bin/nvim", "+42", "/repo/work/src/auth.rs"])
        );

        assert_eq!(
            parse_new_split_block_id(r#"{"block_ids":["block:ed-1"]}"#).unwrap(),
            "block:ed-1"
        );
        assert_eq!(
            parse_new_split_block_id(r#"{"block_id":"block:ed-2"}"#).unwrap(),
            "block:ed-2"
        );
        assert!(parse_new_split_block_id(r#"{"block_ids":[]}"#).is_err());
    }

    #[test]
    fn parse_clients_are_local_rejects_remote_and_mixed_sessions() {
        let local_only = r#"{
            "clients": [
                {"connected": true, "session_id": "sess:1", "info": {"kind": "app"}, "principal": {"transport": "unix"}},
                {"connected": true, "session_id": "sess:1", "info": {"kind": "cli"}, "principal": {"transport": "tcp"}}
            ]
        }"#;
        assert!(parse_clients_are_local(local_only, Some("sess:1")));

        let mixed_remote = r#"{
            "clients": [
                {"connected": true, "session_id": "sess:1", "info": {"kind": "app"}, "principal": {"transport": "unix"}},
                {"connected": true, "session_id": "sess:1", "info": {"kind": "app"}, "principal": {"transport": "ssh"}}
            ]
        }"#;
        assert!(!parse_clients_are_local(mixed_remote, Some("sess:1")));

        // Remote app on a DIFFERENT session does not disqualify local session sess:1.
        let other_session_remote = r#"{
            "clients": [
                {"connected": true, "session_id": "sess:1", "info": {"kind": "app"}, "principal": {"transport": "unix"}},
                {"connected": true, "session_id": "sess:2", "info": {"kind": "app"}, "principal": {"transport": "ssh"}}
            ]
        }"#;
        assert!(parse_clients_are_local(other_session_remote, Some("sess:1")));
        assert!(!parse_clients_are_local(other_session_remote, Some("sess:2")));

        // Disconnected remote client is ignored; no connected app returns false.
        let disconnected_remote = r#"[
            {"connected": true, "info": {"kind": "app"}, "principal": {"transport": "unix"}},
            {"connected": false, "info": {"kind": "app"}, "principal": {"transport": "tls"}}
        ]"#;
        assert!(parse_clients_are_local(disconnected_remote, None));
        assert!(!parse_clients_are_local(r#"{"clients":[]}"#, None));
        assert!(!parse_clients_are_local("invalid json", None));
    }
}
