//! Thin terminal multiplexer host abstraction for Rex, Herdr, and tmux.

use crate::editor;
use crate::rex::{AgentActivity, AgentPane, Delivery};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Host {
    Rex,
    Herdr,
    Tmux,
}

impl Host {
    pub fn label(self) -> &'static str {
        match self {
            Self::Rex => "Rex",
            Self::Herdr => "Herdr",
            Self::Tmux => "tmux",
        }
    }

    /// Detects the active terminal multiplexer from process environment variables.
    pub fn detect() -> Option<Self> {
        let rex_session = env::var("REX_SESSION").ok();
        let rex_block = env::var("REX_BLOCK").ok();
        let herdr_env = env::var("HERDR_ENV").ok();
        let herdr_pane = env::var("HERDR_PANE_ID").ok();
        let tmux = env::var("TMUX").ok();
        let tmux_pane = env::var("TMUX_PANE").ok();
        Self::from_env(
            rex_session.as_deref(),
            rex_block.as_deref(),
            herdr_env.as_deref(),
            herdr_pane.as_deref(),
            tmux.as_deref(),
            tmux_pane.as_deref(),
        )
    }

    /// Pure environment-based host detection for deterministic testing.
    pub fn from_env(
        rex_session: Option<&str>,
        rex_block: Option<&str>,
        herdr_env: Option<&str>,
        herdr_pane_id: Option<&str>,
        tmux: Option<&str>,
        tmux_pane: Option<&str>,
    ) -> Option<Self> {
        if non_empty(rex_session) || non_empty(rex_block) {
            return Some(Self::Rex);
        }
        if herdr_env.map(str::trim) == Some("1") && non_empty(herdr_pane_id) {
            return Some(Self::Herdr);
        }
        if non_empty(tmux) && non_empty(tmux_pane) {
            return Some(Self::Tmux);
        }
        None
    }

    /// Resolves the multiplexer that owns `pane`, routing `%N` pane IDs inside tmux to
    /// `Host::Tmux` even when Rex env vars leaked into tmux.
    pub fn for_pane(pane: &str) -> Option<Self> {
        let rex_session = env::var("REX_SESSION").ok();
        let rex_block = env::var("REX_BLOCK").ok();
        let herdr_env = env::var("HERDR_ENV").ok();
        let herdr_pane = env::var("HERDR_PANE_ID").ok();
        let tmux = env::var("TMUX").ok();
        let tmux_pane = env::var("TMUX_PANE").ok();
        Self::for_pane_from_env(
            pane,
            rex_session.as_deref(),
            rex_block.as_deref(),
            herdr_env.as_deref(),
            herdr_pane.as_deref(),
            tmux.as_deref(),
            tmux_pane.as_deref(),
        )
    }

    /// Pure pane-to-host resolution for deterministic testing.
    pub fn for_pane_from_env(
        pane: &str,
        rex_session: Option<&str>,
        rex_block: Option<&str>,
        herdr_env: Option<&str>,
        herdr_pane_id: Option<&str>,
        tmux: Option<&str>,
        tmux_pane: Option<&str>,
    ) -> Option<Self> {
        let trimmed = pane.trim();
        if is_tmux_pane_id(trimmed) && non_empty(tmux) {
            return Some(Self::Tmux);
        }
        if is_herdr_pane_id(trimmed) && herdr_env.map(str::trim) == Some("1") {
            return Some(Self::Herdr);
        }
        Self::from_env(
            rex_session,
            rex_block,
            herdr_env,
            herdr_pane_id,
            tmux,
            tmux_pane,
        )
    }

    /// Returns the pane/block identifier for the current process in this host.
    pub fn own_pane(&self) -> Option<String> {
        let key = match self {
            Self::Rex => "REX_BLOCK",
            Self::Herdr => "HERDR_PANE_ID",
            Self::Tmux => "TMUX_PANE",
        };
        env::var(key)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    /// Opens a sibling split pane beside `beside` (or the current pane) running `argv`.
    pub fn split_beside(
        &self,
        beside: Option<&str>,
        cwd: &Path,
        label: &str,
        argv: &[String],
    ) -> Result<String> {
        ensure!(!argv.is_empty(), "cannot open split pane with empty command");
        match self {
            Self::Rex => {
                let rex = crate::rex::detect()
                    .context("Rex CLI binary was not found in PATH")?;
                let anchor = beside
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| rex.current_block.clone())
                    .or_else(|| self.own_pane())
                    .context("no Rex block ID available to anchor split pane")?;
                let program = editor::resolve_program_in_path(
                    &argv[0],
                    env::var_os("PATH").as_deref(),
                )
                .unwrap_or_else(|| PathBuf::from(&argv[0]));
                rex.open_editor_split(&anchor, cwd, label, &program, &argv[1..])
            }
            Self::Tmux => {
                let mut cmd = Command::new("tmux");
                cmd.args(["split-window", "-h", "-P", "-F", "#{pane_id}", "-c"])
                    .arg(cwd);
                if let Some(target) = beside.map(str::trim).filter(|s| !s.is_empty()) {
                    cmd.args(["-t", target]);
                }
                cmd.arg(shell_quote_argv(argv));
                let out = run_command_output(&mut cmd, "tmux split-window")?;
                let pane_id = out.trim().to_string();
                ensure!(
                    !pane_id.is_empty(),
                    "tmux split-window returned an empty pane id"
                );
                Ok(pane_id)
            }
            Self::Herdr => {
                let mut split = Command::new("herdr");
                split.args(["pane", "split"]);
                if let Some(target) = beside.map(str::trim).filter(|s| !s.is_empty()) {
                    split.args(["--pane", target]);
                } else {
                    split.arg("--current");
                }
                split
                    .args(["--direction", "right", "--cwd"])
                    .arg(cwd)
                    .arg("--focus");
                let raw = run_command_output(&mut split, "herdr pane split")?;
                let pane_id = parse_herdr_split_pane_id(&raw)?;

                if !label.trim().is_empty() {
                    let _ = Command::new("herdr")
                        .args(["pane", "rename", &pane_id, label.trim()])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }

                let exec_cmd = format!("exec {}", shell_quote_argv(argv));
                let mut run = Command::new("herdr");
                run.args(["pane", "run", &pane_id, &exec_cmd]);
                if let Err(err) = run_command_output(&mut run, "herdr pane run") {
                    let _ = Command::new("herdr")
                        .args(["pane", "close", &pane_id])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                    return Err(err);
                }
                Ok(pane_id)
            }
        }
    }

    /// Sends `text` to `pane_id`, optionally pressing Enter to submit it.
    pub fn send_text(&self, pane_id: &str, text: &str, submit: bool) -> Result<Delivery> {
        let pane_id = pane_id.trim();
        ensure!(!pane_id.is_empty(), "target pane id is empty");
        match self {
            Self::Rex => {
                let rex = crate::rex::detect()
                    .context("Rex CLI binary was not found in PATH")?;
                rex.send_to_block(pane_id, text, submit)
            }
            Self::Tmux => {
                run_command_with_stdin("tmux", &["load-buffer", "-"], text.as_bytes())?;
                let mut paste = Command::new("tmux");
                paste.args(["paste-buffer", "-p", "-t", pane_id]);
                run_command_output(&mut paste, "tmux paste-buffer")?;
                if submit {
                    let mut enter = Command::new("tmux");
                    enter.args(["send-keys", "-t", pane_id, "Enter"]);
                    run_command_output(&mut enter, "tmux send-keys")?;
                    Ok(Delivery::Submitted)
                } else {
                    Ok(Delivery::Pasted)
                }
            }
            Self::Herdr => {
                let mut send = Command::new("herdr");
                send.args(["pane", "send-text", pane_id, text]);
                run_command_output(&mut send, "herdr pane send-text")?;
                if submit {
                    let mut keys = Command::new("herdr");
                    keys.args(["pane", "send-keys", pane_id, "enter"]);
                    run_command_output(&mut keys, "herdr pane send-keys")?;
                    Ok(Delivery::Submitted)
                } else {
                    Ok(Delivery::Pasted)
                }
            }
        }
    }

    /// Lists terminal panes currently running a recognized coding agent.
    pub fn list_agent_panes(&self) -> Result<Vec<AgentPane>> {
        match self {
            Self::Rex => {
                let rex = crate::rex::detect()
                    .context("Rex CLI binary was not found in PATH")?;
                rex.list_agent_panes()
            }
            Self::Tmux => {
                let mut list = Command::new("tmux");
                list.args([
                    "list-panes",
                    "-a",
                    "-F",
                    "#{pane_id}\t#{pane_pid}\t#{pane_current_command}\t#{pane_current_path}\t#{pane_title}\t#{window_name}",
                ]);
                let panes_out = run_command_output(&mut list, "tmux list-panes")?;
                let ps_out = Command::new("ps")
                    .args(["-eo", "pid=,ppid=,comm="])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .and_then(|o| String::from_utf8(o.stdout).ok())
                    .unwrap_or_default();
                Ok(parse_tmux_agent_panes(&panes_out, &ps_out))
            }
            Self::Herdr => {
                let mut list = Command::new("herdr");
                list.args(["pane", "list"]);
                let raw = run_command_output(&mut list, "herdr pane list")?;
                parse_herdr_panes(&raw)
            }
        }
    }
}

/// POSIX single-quote escaping for building shell command strings safely from argv.
pub fn shell_quote_argv(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| shell_quote_arg(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn shell_quote_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "''".to_string();
    }
    if arg.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(b, b'_' | b'-' | b'.' | b'/' | b':' | b'+' | b'=' | b'@' | b',')
    }) {
        return arg.to_string();
    }
    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('\'');
    for ch in arg.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

fn non_empty(value: Option<&str>) -> bool {
    value.map(str::trim).is_some_and(|v| !v.is_empty())
}

fn is_tmux_pane_id(pane: &str) -> bool {
    pane.strip_prefix('%')
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn is_herdr_pane_id(pane: &str) -> bool {
    let Some((ws, p)) = pane.split_once(':') else {
        return false;
    };
    let ws_ok = ws
        .strip_prefix('w')
        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()));
    let pane_ok = p
        .strip_prefix('p')
        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()));
    ws_ok && pane_ok
}

fn run_command_output(cmd: &mut Command, label: &str) -> Result<String> {
    let output = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .with_context(|| format!("failed to execute {label}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        bail!("{label} failed ({}): {stderr}", output.status);
    }
    String::from_utf8(output.stdout).with_context(|| format!("{label} stdout was not valid UTF-8"))
}

fn run_command_with_stdin(program: &str, args: &[&str], stdin_bytes: &[u8]) -> Result<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to spawn {program}"))?;

    let (written, output) = std::thread::scope(|s| {
        let writer = child
            .stdin
            .take()
            .map(|mut stdin| s.spawn(move || stdin.write_all(stdin_bytes)));
        let output = child
            .wait_with_output()
            .with_context(|| format!("failed to wait for {program}"));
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
            "{program} {} failed ({}): {stderr}",
            args.join(" "),
            output.status
        );
    }
    written.with_context(|| format!("failed to write stdin to {program}"))?;
    String::from_utf8(output.stdout)
        .with_context(|| format!("{program} stdout was not valid UTF-8"))
}

fn normalize_known_agent(raw: &str) -> Option<String> {
    let token = raw
        .split_whitespace()
        .next()
        .unwrap_or("")
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim_start_matches('-')
        .to_ascii_lowercase();
    let stem = token.strip_suffix(".exe").unwrap_or(&token);
    if stem.is_empty() {
        return None;
    }
    for &agent in KNOWN_AGENTS {
        if stem == agent
            || stem.starts_with(&format!("{agent}-"))
            || stem.starts_with(&format!("{agent}_"))
        {
            return Some(agent.to_string());
        }
    }
    None
}

fn parse_activity(raw: Option<&str>) -> AgentActivity {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("idle" | "ready") => AgentActivity::Idle,
        Some("working" | "running" | "busy") => AgentActivity::Working,
        Some("blocked" | "waiting" | "needs_input" | "attention") => AgentActivity::Blocked,
        Some("done" | "completed" | "finished") => AgentActivity::Done,
        Some("error" | "failed") => AgentActivity::Error,
        _ => AgentActivity::Unknown,
    }
}

/// Parses `tmux list-panes` tab-separated output together with `ps -eo pid=,ppid=,comm=`
/// to discover agent panes even when the pane's direct command is a shell or runtime wrapper.
pub fn parse_tmux_agent_panes(panes_out: &str, ps_out: &str) -> Vec<AgentPane> {
    let mut children: HashMap<u32, Vec<(u32, String)>> = HashMap::new();
    for line in ps_out.lines() {
        let mut parts = line.split_whitespace();
        let Some(pid) = parts.next().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Some(ppid) = parts.next().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let comm: Vec<&str> = parts.collect();
        if comm.is_empty() {
            continue;
        }
        children.entry(ppid).or_default().push((pid, comm.join(" ")));
    }

    let mut result = Vec::new();
    for line in panes_out.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let mut cols = line.split('\t');
        let Some(pane_id) = cols.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let pane_pid = cols.next().and_then(|s| s.trim().parse::<u32>().ok());
        let current_cmd = cols.next().map(str::trim).unwrap_or("");
        let current_path = cols
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let pane_title = cols
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let window_name = cols.next().map(str::trim).unwrap_or("");

        let program = normalize_known_agent(current_cmd)
            .or_else(|| pane_pid.and_then(|pid| find_descendant_agent(pid, &children)))
            .or_else(|| pane_title.as_deref().and_then(normalize_known_agent));

        let Some(program) = program else {
            continue;
        };

        let label = if !window_name.is_empty() {
            window_name.to_string()
        } else {
            pane_id.to_string()
        };

        result.push(AgentPane {
            block_id: pane_id.to_string(),
            label,
            program,
            app: None,
            title: pane_title,
            cwd: current_path,
            status: AgentActivity::Unknown,
        });
    }
    result
}

fn find_descendant_agent(
    root_pid: u32,
    children: &HashMap<u32, Vec<(u32, String)>>,
) -> Option<String> {
    let mut stack = vec![root_pid];
    let mut visited = HashSet::new();
    while let Some(pid) = stack.pop() {
        if !visited.insert(pid) {
            continue;
        }
        if let Some(list) = children.get(&pid) {
            for (child_pid, comm) in list {
                if let Some(agent) = normalize_known_agent(comm) {
                    return Some(agent);
                }
                stack.push(*child_pid);
            }
        }
    }
    None
}

/// Parses `herdr pane split` JSON output and extracts the created pane ID.
pub fn parse_herdr_split_pane_id(raw: &str) -> Result<String> {
    let value: Value =
        serde_json::from_str(raw).context("failed to parse herdr pane split JSON")?;
    let candidate = value
        .pointer("/result/pane/pane_id")
        .or_else(|| value.pointer("/result/pane/id"))
        .or_else(|| value.pointer("/result/pane_id"))
        .or_else(|| value.pointer("/pane/pane_id"))
        .or_else(|| value.pointer("/pane/id"))
        .or_else(|| value.get("pane_id"))
        .or_else(|| value.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    candidate
        .map(str::to_owned)
        .context("herdr pane split JSON did not include a pane_id")
}

/// Parses `herdr pane list` (or `herdr agent list`) JSON into [`AgentPane`] entries.
pub fn parse_herdr_panes(json: &str) -> Result<Vec<AgentPane>> {
    let value: Value = serde_json::from_str(json).context("failed to parse herdr panes JSON")?;
    let items = value
        .pointer("/result/panes")
        .or_else(|| value.pointer("/result/agents"))
        .or_else(|| value.get("panes"))
        .or_else(|| value.get("agents"))
        .or_else(|| value.get("result"))
        .unwrap_or(&value)
        .as_array()
        .context("herdr panes JSON did not contain a pane array")?;

    let mut panes = Vec::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let pane_id = obj
            .get("pane_id")
            .or_else(|| obj.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(pane_id) = pane_id else {
            continue;
        };

        let agent_obj = obj.get("agent").and_then(Value::as_object);
        let agent_str = obj
            .get("agent")
            .and_then(Value::as_str)
            .or_else(|| {
                agent_obj.and_then(|a| {
                    a.get("kind")
                        .or_else(|| a.get("label"))
                        .or_else(|| a.get("program"))
                        .or_else(|| a.get("name"))
                        .and_then(Value::as_str)
                })
            })
            .or_else(|| obj.get("agent_kind").and_then(Value::as_str))
            .or_else(|| obj.get("display_agent").and_then(Value::as_str))
            .or_else(|| obj.get("program").and_then(Value::as_str))
            .or_else(|| obj.get("command").and_then(Value::as_str));

        let label = obj
            .get("label")
            .or_else(|| obj.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let cwd = obj
            .get("cwd")
            .or_else(|| obj.get("working_dir"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let status_str = obj
            .get("state")
            .or_else(|| obj.get("status"))
            .or_else(|| obj.get("agent_state"))
            .and_then(Value::as_str)
            .or_else(|| {
                agent_obj.and_then(|a| {
                    a.get("state")
                        .or_else(|| a.get("status"))
                        .and_then(Value::as_str)
                })
            });

        let detected_program = agent_str
            .and_then(normalize_known_agent)
            .or_else(|| normalize_known_agent(label))
            .or_else(|| title.as_deref().and_then(normalize_known_agent))
            .or_else(|| {
                // If Herdr explicitly tagged an agent field/state, keep it even if custom.
                let has_explicit_agent =
                    agent_obj.is_some() || obj.get("agent_kind").is_some() || status_str.is_some();
                has_explicit_agent
                    .then(|| agent_str.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned))
                    .flatten()
            });

        let Some(program) = detected_program else {
            continue;
        };

        let app = agent_str
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        panes.push(AgentPane {
            block_id: pane_id.to_string(),
            label: if label.is_empty() {
                pane_id.to_string()
            } else {
                label.to_string()
            },
            program,
            app,
            title,
            cwd,
            status: parse_activity(status_str),
        });
    }
    Ok(panes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_detection_respects_precedence_and_pane_routing() {
        // Rex wins when present in generic detection.
        assert_eq!(
            Host::from_env(
                Some("sess-1"),
                Some("blk-1"),
                Some("1"),
                Some("w1:p1"),
                Some("/tmp/tmux-501/default,123,0"),
                Some("%3"),
            ),
            Some(Host::Rex)
        );
        // Herdr requires HERDR_ENV == "1" and non-empty HERDR_PANE_ID.
        assert_eq!(
            Host::from_env(None, None, Some("1"), Some("w1:p2"), Some("/tmp/tmux"), Some("%3")),
            Some(Host::Herdr)
        );
        assert_eq!(
            Host::from_env(None, None, Some("0"), Some("w1:p2"), Some("/tmp/tmux"), Some("%3")),
            Some(Host::Tmux)
        );
        // Tmux requires both TMUX and TMUX_PANE.
        assert_eq!(
            Host::from_env(None, None, None, None, Some("/tmp/tmux"), Some("%7")),
            Some(Host::Tmux)
        );
        assert_eq!(
            Host::from_env(None, None, None, None, Some("/tmp/tmux"), Some("   ")),
            None
        );
        assert_eq!(Host::from_env(None, None, None, None, None, None), None);

        // `%N` pane IDs inside tmux route to Tmux even when REX_SESSION/REX_BLOCK leaked.
        assert_eq!(
            Host::for_pane_from_env(
                "%42",
                Some("leaked-sess"),
                Some("leaked-blk"),
                None,
                None,
                Some("/tmp/tmux-501/default,123,0"),
                Some("%1"),
            ),
            Some(Host::Tmux)
        );
        // Non-tmux pane ID still routes to Rex when Rex env is active.
        assert_eq!(
            Host::for_pane_from_env(
                "blk-999",
                Some("sess"),
                Some("blk-1"),
                None,
                None,
                Some("/tmp/tmux"),
                Some("%1"),
            ),
            Some(Host::Rex)
        );
        // Herdr pane ID routes to Herdr when HERDR_ENV=1 even if Rex env leaked.
        assert_eq!(
            Host::for_pane_from_env(
                "w2:p5",
                Some("leaked-sess"),
                None,
                Some("1"),
                Some("w2:p1"),
                None,
                None,
            ),
            Some(Host::Herdr)
        );
    }

    #[test]
    fn shell_quote_argv_escapes_posix_special_characters() {
        let argv = vec![
            "nvim".into(),
            "+42".into(),
            "/tmp/my file/it's $HOME $(rm -rf /).rs".into(),
            "".into(),
            "line1\nline2".into(),
            "plain_arg-1.txt".into(),
        ];
        assert_eq!(
            shell_quote_argv(&argv),
            "nvim +42 '/tmp/my file/it'\\''s $HOME $(rm -rf /).rs' '' 'line1\nline2' plain_arg-1.txt"
        );
    }

    #[test]
    fn parse_tmux_agent_panes_finds_direct_and_child_agents() {
        let panes_out = concat!(
            "%1\t100\tzsh\t/repo/a\tdev\tmain\n",
            "%2\t200\tcodex\t/repo/b\tCodex\tagent\n",
            "%3\t300\tzsh\t/repo/c\tshell\twork\n",
        );
        let ps_out = concat!(
            "  100     1 zsh\n",
            "  101   100 node\n",
            "  102   101 /usr/local/bin/claude\n",
            "  300     1 zsh\n",
            "  301   300 vim\n",
        );
        let panes = parse_tmux_agent_panes(panes_out, ps_out);
        assert_eq!(panes.len(), 2);
        assert_eq!(panes[0].block_id, "%1");
        assert_eq!(panes[0].program, "claude");
        assert_eq!(panes[0].cwd.as_deref(), Some("/repo/a"));
        assert_eq!(panes[0].label, "main");
        assert_eq!(panes[1].block_id, "%2");
        assert_eq!(panes[1].program, "codex");
        assert_eq!(panes[1].cwd.as_deref(), Some("/repo/b"));
        assert_eq!(panes[1].title.as_deref(), Some("Codex"));
    }

    #[test]
    fn parse_herdr_panes_and_split_response() {
        let split_nested = r#"{"ok":true,"result":{"pane":{"pane_id":"w1:p9","label":"plan"}}}"#;
        assert_eq!(parse_herdr_split_pane_id(split_nested).unwrap(), "w1:p9");
        let split_flat = r#"{"pane_id":"w1:p4"}"#;
        assert_eq!(parse_herdr_split_pane_id(split_flat).unwrap(), "w1:p4");

        let list_json = r#"{
            "result": {
                "panes": [
                    {
                        "pane_id": "w1:p1",
                        "label": "reviewer",
                        "cwd": "/repo/app",
                        "title": "Claude Code",
                        "agent": {"kind": "claude", "state": "idle"}
                    },
                    {
                        "pane_id": "w1:p2",
                        "label": "shell",
                        "cwd": "/repo/app",
                        "command": "zsh"
                    },
                    {
                        "pane_id": "w1:p3",
                        "label": "codex-worker",
                        "cwd": "/repo/lib",
                        "agent_kind": "codex",
                        "state": "working"
                    }
                ]
            }
        }"#;
        let panes = parse_herdr_panes(list_json).unwrap();
        assert_eq!(panes.len(), 2);
        assert_eq!(panes[0].block_id, "w1:p1");
        assert_eq!(panes[0].program, "claude");
        assert_eq!(panes[0].status, AgentActivity::Idle);
        assert_eq!(panes[1].block_id, "w1:p3");
        assert_eq!(panes[1].program, "codex");
        assert_eq!(panes[1].status, AgentActivity::Working);
    }
}
