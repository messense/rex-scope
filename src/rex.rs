use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::env;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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
    pub cwd: Option<String>,
    pub status: AgentActivity,
}

pub fn detect() -> Option<RexClient> {
    let rex_bin = find_rex_binary()?;
    let current_block = env::var("REX_BLOCK")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Some(RexClient {
        rex_bin,
        current_block,
    })
}

fn find_rex_binary() -> Option<PathBuf> {
    let bin_name = if cfg!(windows) { "rex.exe" } else { "rex" };

    if let Ok(bin_dir) = env::var("REX_BIN_DIR") {
        let candidate = PathBuf::from(bin_dir).join(bin_name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }

    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join(bin_name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }

    None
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

        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(stdin_bytes)
                .context("failed to write stdin to rex")?;
        }

        let output = child
            .wait_with_output()
            .context("failed to wait for rex process")?;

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

    pub fn send_to_block(&self, block_id: &str, text: &str, submit: bool) -> Result<()> {
        let args: Vec<&str> = if submit {
            vec!["send", "--submit", "-b", block_id]
        } else {
            vec!["send", "-b", block_id]
        };
        self.run_rex_with_stdin(&args, text.as_bytes())?;
        Ok(())
    }

    pub fn capture_block(&self, block_id: &str, max_lines: usize) -> Result<String> {
        let raw = self.run_rex(&["capture", "-b", block_id, "--trim", "--unwrap"])?;
        Ok(tail_lines(&raw, max_lines))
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

    pub fn open_url(&self, url: &str) -> Result<()> {
        self.run_rex(&["open", url])?;
        Ok(())
    }

    pub fn copy_to_clipboard(text: &str) -> Result<()> {
        #[cfg(target_os = "macos")]
        {
            pipe_to_command("pbcopy", &[], text.as_bytes())
                .context("failed to copy to macOS clipboard via pbcopy")
        }
        #[cfg(not(target_os = "macos"))]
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

fn parse_block_list(raw: &str) -> Result<Vec<BlockSummary>> {
    if let Ok(env) = serde_json::from_str::<BlockListEnvelope>(raw) {
        return Ok(env.blocks);
    }
    serde_json::from_str::<Vec<BlockSummary>>(raw).context("failed to parse rex block ls JSON")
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
        _ => AgentActivity::Idle,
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
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
                && let Ok(val) = u8::from_str_radix(hex_str, 16)
            {
                out.push(val);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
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
}
