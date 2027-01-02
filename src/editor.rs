pub(crate) mod diff;

use crate::model::{DiffScope, FileDiff, FileStatus};
use anyhow::{Result, bail};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Instant, SystemTime};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEditor {
    pub program: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchMode {
    BlockingTerminal,
    DetachedGui,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorLaunchRequest {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub display_path: String,
    pub abs_path: PathBuf,
    pub line: Option<u32>,
    pub launch_mode: LaunchMode,
    pub historical_scope_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorExecOutcome {
    Completed { modified: bool, elapsed_ms: u128 },
    OpenedInPane { block_id: String },
    Detached,
    ExitedNonZero { code: Option<i32> },
    SpawnFailed { message: String },
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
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

/// Resolves an editor program name or path to an executable file on disk without invoking a shell.
pub fn resolve_program_in_path(program: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.contains('/') || trimmed.contains('\\') {
        let candidate = PathBuf::from(trimmed);
        return is_executable_file(&candidate).then_some(candidate);
    }

    let path_env = path_env?;
    for dir in env::split_paths(path_env) {
        let candidate = dir.join(trimmed);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        if candidate.extension().is_none() {
            for ext in ["exe", "cmd", "bat", "com"] {
                let with_ext = dir.join(format!("{trimmed}.{ext}"));
                if is_executable_file(&with_ext) {
                    return Some(with_ext);
                }
            }
        }
    }
    None
}

/// Resolves `$EDITOR` strictly (never `$VISUAL`, never falling back to a hardcoded editor).
pub fn read_editor_env() -> Result<String> {
    match env::var("EDITOR") {
        Ok(val) if !val.trim().is_empty() => Ok(val),
        _ => bail!(
            "Unable to open editor: $EDITOR is not set (e.g. export EDITOR=nvim)."
        ),
    }
}

/// Parses an `$EDITOR` value into program + argv without invoking a shell.
pub fn parse_editor_command(raw: &str) -> Result<ParsedEditor> {
    parse_editor_command_for_platform(raw, cfg!(windows))
}

pub fn parse_editor_command_for_platform(raw: &str, windows_paths: bool) -> Result<ParsedEditor> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Unable to open editor: $EDITOR is empty.");
    }

    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = trimmed.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            continue;
        }

        if in_double {
            match ch {
                '"' => {
                    in_double = false;
                }
                '\\' => {
                    if let Some(&next) = chars.peek() {
                        let should_unescape = if windows_paths {
                            next == '"'
                        } else {
                            matches!(next, '"' | '\\' | '$' | '`')
                        };
                        if should_unescape {
                            chars.next();
                            current.push(next);
                        } else {
                            current.push('\\');
                        }
                    } else {
                        current.push('\\');
                    }
                }
                _ => current.push(ch),
            }
            continue;
        }

        match ch {
            '\'' => {
                in_single = true;
                has_token = true;
            }
            '"' => {
                in_double = true;
                has_token = true;
            }
            c if c.is_whitespace() => {
                if has_token {
                    tokens.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            '\\' if !windows_paths => {
                if let Some(next) = chars.next() {
                    current.push(next);
                    has_token = true;
                } else {
                    bail!("Failed to parse $EDITOR: trailing backslash.");
                }
            }
            ';' | '|' | '&' | '`' | '<' | '>' => {
                bail!(
                    "Failed to parse $EDITOR: shell syntax ('{ch}') is not supported; use executable path and arguments directly."
                );
            }
            '$' if chars.peek() == Some(&'(') => {
                bail!(
                    "Failed to parse $EDITOR: shell command substitution '$(' is not supported; use executable path and arguments directly."
                );
            }
            _ => {
                current.push(ch);
                has_token = true;
            }
        }
    }

    if in_single || in_double {
        bail!("Failed to parse $EDITOR: unclosed quote.");
    }
    if has_token {
        tokens.push(current);
    }

    if tokens.is_empty() || tokens[0].trim().is_empty() {
        bail!("Unable to open editor: $EDITOR is empty.");
    }

    let program = expand_leading_tilde(&tokens[0], windows_paths);
    let args = tokens[1..].to_vec();
    Ok(ParsedEditor { program, args })
}

fn expand_leading_tilde(program: &str, windows_paths: bool) -> String {
    let rest = if let Some(r) = program.strip_prefix("~/") {
        Some(r)
    } else if windows_paths {
        program.strip_prefix("~\\")
    } else {
        None
    };

    let Some(rest) = rest else {
        return program.to_string();
    };

    let home = if windows_paths {
        env::var("USERPROFILE").or_else(|_| env::var("HOME")).ok()
    } else {
        env::var("HOME").ok()
    };

    match home {
        Some(h) if !h.is_empty() => Path::new(&h).join(rest).to_string_lossy().into_owned(),
        _ => program.to_string(),
    }
}

pub fn editor_basename(program: &str) -> String {
    let base = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".com"] {
        if let Some(stripped) = base.strip_suffix(ext) {
            return stripped.to_string();
        }
    }
    base
}

fn has_wait_flag(args: &[String]) -> bool {
    args.iter().any(|a| {
        matches!(a.as_str(), "-w" | "--wait" | "-W")
            || (a.starts_with('-') && !a.starts_with("--") && a.chars().skip(1).any(|c| c == 'W'))
    })
}

pub fn classify_launch_mode(parsed: &ParsedEditor) -> LaunchMode {
    let base = editor_basename(&parsed.program);
    let waits = has_wait_flag(&parsed.args);
    match base.as_str() {
        "open" | "xdg-open" | "code" | "code-insiders" | "codium" | "cursor" | "windsurf"
        | "zed" | "subl" => {
            if waits {
                LaunchMode::BlockingTerminal
            } else {
                LaunchMode::DetachedGui
            }
        }
        _ => LaunchMode::BlockingTerminal,
    }
}

pub fn build_editor_args(parsed: &ParsedEditor, abs_path: &Path, line: Option<u32>) -> Vec<String> {
    let mut args = parsed.args.clone();
    let path_str = abs_path.to_string_lossy().into_owned();
    let line = line.filter(|&n| n >= 1);
    let base = editor_basename(&parsed.program);

    match base.as_str() {
        "vi" | "vim" | "nvim" | "nano" | "micro" | "kak" | "emacs" | "emacsclient" | "joe"
        | "jed" | "mg" | "mcedit" => {
            if let Some(ln) = line {
                args.push(format!("+{ln}"));
            }
            args.push(path_str);
        }
        "hx" | "helix" | "zed" | "subl" => {
            if let Some(ln) = line {
                args.push(format!("{path_str}:{ln}"));
            } else {
                args.push(path_str);
            }
        }
        "code" | "code-insiders" | "codium" | "cursor" | "windsurf" => {
            if let Some(ln) = line {
                if !args.iter().any(|a| a == "--goto" || a == "-g") {
                    args.push("--goto".to_string());
                }
                args.push(format!("{path_str}:{ln}"));
            } else {
                args.push(path_str);
            }
        }
        _ => {
            // Never pass guessed `+N` flags to unrecognized editors or wrapper scripts.
            args.push(path_str);
        }
    }

    args
}

/// Validates target path and `$EDITOR` configuration and produces a ready launch request.
/// Pass `editor_override` in tests to avoid mutating process-wide environment variables.
pub fn prepare_editor_launch(
    repo_root: &Path,
    file: &FileDiff,
    line: Option<u32>,
    scope: DiffScope,
    scope_label: &str,
    editor_override: Option<&str>,
) -> Result<EditorLaunchRequest> {
    let rel = Path::new(&file.path);
    if file.path.trim().is_empty()
        || rel.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        bail!(
            "Refusing to open path outside repository root: `{}` — not opening in $EDITOR.",
            file.path
        );
    }

    if file.binary {
        bail!(
            "Binary file `{}` — not opening in $EDITOR (press o for read-only Rex viewer).",
            file.path
        );
    }

    let abs_path = repo_root.join(rel);
    if file.status == FileStatus::Deleted || !abs_path.exists() {
        if scope != DiffScope::Uncommitted {
            bail!(
                "File `{}` does not exist in current working tree (reviewing {}) — not opening in $EDITOR.",
                file.path,
                scope_label
            );
        }
        bail!(
            "File `{}` does not exist in working tree (deleted) — not opening in $EDITOR.",
            file.path
        );
    }

    if !abs_path.is_file() {
        bail!(
            "Path `{}` is not a regular file — not opening in $EDITOR.",
            file.path
        );
    }

    let canonical_root = repo_root.canonicalize().map_err(|err| {
        anyhow::anyhow!(
            "Failed to resolve repository root `{}`: {err}",
            repo_root.display()
        )
    })?;
    let canonical_path = abs_path
        .canonicalize()
        .map_err(|err| anyhow::anyhow!("Failed to resolve path `{}`: {err}", file.path))?;
    if !canonical_path.starts_with(&canonical_root) {
        bail!(
            "Refusing to open path outside repository root: `{}` — not opening in $EDITOR.",
            file.path
        );
    }

    let raw_editor = match editor_override {
        Some(v) => {
            if v.trim().is_empty() {
                bail!("Unable to open editor: $EDITOR is not set (e.g. export EDITOR=nvim).");
            }
            v.to_string()
        }
        None => read_editor_env()?,
    };
    let parsed = parse_editor_command(&raw_editor)?;
    let launch_mode = classify_launch_mode(&parsed);
    let args = build_editor_args(&parsed, &abs_path, line);
    let historical_scope_note = (scope != DiffScope::Uncommitted).then(|| scope_label.to_string());

    Ok(EditorLaunchRequest {
        program: parsed.program,
        args,
        cwd: repo_root.to_path_buf(),
        display_path: file.path.clone(),
        abs_path,
        line,
        launch_mode,
        historical_scope_note,
    })
}

fn file_fingerprint(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

fn format_spawn_error(program: &str, err: &io::Error) -> String {
    match err.kind() {
        io::ErrorKind::NotFound => format!("Editor binary `{program}` not found in PATH."),
        io::ErrorKind::PermissionDenied => {
            format!("Failed to launch editor `{program}`: permission denied.")
        }
        _ => format!("Failed to launch editor `{program}`: {err}"),
    }
}

pub fn execute_editor_launch(req: &EditorLaunchRequest) -> EditorExecOutcome {
    match req.launch_mode {
        LaunchMode::DetachedGui => {
            match Command::new(&req.program)
                .args(&req.args)
                .current_dir(&req.cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(_child) => EditorExecOutcome::Detached,
                Err(err) => EditorExecOutcome::SpawnFailed {
                    message: format_spawn_error(&req.program, &err),
                },
            }
        }
        LaunchMode::BlockingTerminal => {
            let before = file_fingerprint(&req.abs_path);
            let started = Instant::now();
            match Command::new(&req.program)
                .args(&req.args)
                .current_dir(&req.cwd)
                .stdin(Stdio::inherit())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .status()
            {
                Ok(status) => {
                    let elapsed_ms = started.elapsed().as_millis();
                    if status.success() {
                        let after = file_fingerprint(&req.abs_path);
                        let modified = before != after;
                        EditorExecOutcome::Completed {
                            modified,
                            elapsed_ms,
                        }
                    } else {
                        EditorExecOutcome::ExitedNonZero {
                            code: status.code(),
                        }
                    }
                }
                Err(err) => EditorExecOutcome::SpawnFailed {
                    message: format_spawn_error(&req.program, &err),
                },
            }
        }
    }
}

pub fn format_outcome_status(req: &EditorLaunchRequest, outcome: &EditorExecOutcome) -> String {
    let scope_suffix = match req.historical_scope_note.as_deref() {
        Some(sc) => format!(" (working-tree file; historical scope `{sc}` diff itself is unchanged)"),
        None => String::new(),
    };
    let line_suffix = match req.line {
        Some(ln) if ln > 1 => format!(":{ln}"),
        _ => String::new(),
    };

    match outcome {
        EditorExecOutcome::OpenedInPane { block_id } => format!(
            "Opened `{}{}` in `{}` pane #{} (watching workspace for saves).{}",
            req.display_path,
            line_suffix,
            req.program,
            crate::rex::short_block_id(block_id),
            scope_suffix
        ),
        EditorExecOutcome::Detached => format!(
            "Opened `{}{}` in `{}` (watching workspace for saves).{}",
            req.display_path, line_suffix, req.program, scope_suffix
        ),
        EditorExecOutcome::Completed {
            modified,
            elapsed_ms,
        } => {
            if *modified {
                format!(
                    "Saved changes in `{}{}` — reloaded diff and anchors.{}",
                    req.display_path, line_suffix, scope_suffix
                )
            } else if *elapsed_ms < 300 {
                format!(
                    "Opened `{}{}` in `{}` (exited quickly — watching workspace for saves).{}",
                    req.display_path, line_suffix, req.program, scope_suffix
                )
            } else {
                format!(
                    "Closed `{}` (no file changes).{}",
                    req.display_path, scope_suffix
                )
            }
        }
        EditorExecOutcome::ExitedNonZero { code } => match code {
            Some(c) => format!(
                "Editor `{}` exited with status {c} for `{}`.",
                req.program, req.display_path
            ),
            None => format!(
                "Editor `{}` terminated unexpectedly for `{}`.",
                req.program, req.display_path
            ),
        },
        EditorExecOutcome::SpawnFailed { message } => message.clone(),
    }
}

pub fn open_url(url: &str) -> Result<()> {
    let Some((scheme, rest)) = url.split_once("://") else {
        bail!("Only HTTP and HTTPS links can be opened");
    };
    if !matches!(scheme, "https" | "http")
        || rest.is_empty()
        || rest.starts_with('/')
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        bail!("Invalid HTTP or HTTPS link");
    }
    #[cfg(target_os = "macos")]
    let mut command = Command::new("open");
    #[cfg(windows)]
    let mut command = {
        let mut command = Command::new("rundll32.exe");
        command.arg("url.dll,FileProtocolHandler");
        command
    };
    #[cfg(not(any(target_os = "macos", windows)))]
    let mut command = Command::new("xdg-open");
    let mut child = command
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || { let _ = child.wait(); });
    Ok(())
}

#[test]
fn reject_non_web_links() {
    for url in ["file:///etc/passwd", "javascript:alert(1)", "https://", "https://x\ncmd"] {
        assert!(open_url(url).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::FileImportance;

    fn sample_diff(path: &str, status: FileStatus, binary: bool) -> FileDiff {
        FileDiff {
            path: path.to_string(),
            old_path: None,
            status,
            importance: FileImportance::Core,
            muted: false,
            binary,
            added: 1,
            deleted: 0,
            file_sha: "abc".into(),
            hunks: Vec::new(),
            symbols: Vec::new(),
        }
    }

    #[test]
    fn parses_editor_with_args_quotes_spaces_and_windows_paths() {
        let p = parse_editor_command_for_platform("nvim -u NONE --clean", false).unwrap();
        assert_eq!(p.program, "nvim");
        assert_eq!(p.args, vec!["-u", "NONE", "--clean"]);

        let quoted = parse_editor_command_for_platform(
            "\"/Applications/Sublime Text.app/Contents/SharedSupport/bin/subl\" -w",
            false,
        )
        .unwrap();
        assert_eq!(
            quoted.program,
            "/Applications/Sublime Text.app/Contents/SharedSupport/bin/subl"
        );
        assert_eq!(quoted.args, vec!["-w"]);

        let escaped = parse_editor_command_for_platform(
            r"/Applications/My\ Editor/bin/ed --flag 'single quoted'",
            false,
        )
        .unwrap();
        assert_eq!(escaped.program, "/Applications/My Editor/bin/ed");
        assert_eq!(escaped.args, vec!["--flag", "single quoted"]);

        let win = parse_editor_command_for_platform(
            r#""C:\Program Files\Neovim\bin\nvim.exe" -u NONE"#,
            true,
        )
        .unwrap();
        assert_eq!(win.program, r"C:\Program Files\Neovim\bin\nvim.exe");
        assert_eq!(win.args, vec!["-u", "NONE"]);
    }

    #[test]
    fn rejects_empty_unclosed_quotes_and_shell_metacharacters() {
        assert!(parse_editor_command_for_platform("   ", false).is_err());
        assert!(parse_editor_command_for_platform("nvim \"unclosed", false).is_err());
        assert!(parse_editor_command_for_platform("nvim 'unclosed", false).is_err());
        assert!(parse_editor_command_for_platform("vim; rm -rf /", false).is_err());
        assert!(parse_editor_command_for_platform("vim && echo hi", false).is_err());
        assert!(parse_editor_command_for_platform("vim | cat", false).is_err());
        assert!(parse_editor_command_for_platform("vim $(whoami)", false).is_err());
    }

    #[test]
    fn builds_safe_line_args_only_for_known_editors_and_classifies_gui_wait_modes() {
        let path = Path::new("/repo/src/auth.rs");

        let nvim = parse_editor_command_for_platform("nvim -u NONE", false).unwrap();
        assert_eq!(classify_launch_mode(&nvim), LaunchMode::BlockingTerminal);
        assert_eq!(
            build_editor_args(&nvim, path, Some(42)),
            vec!["-u", "NONE", "+42", "/repo/src/auth.rs"]
        );

        let code_nowait = parse_editor_command_for_platform("code", false).unwrap();
        assert_eq!(classify_launch_mode(&code_nowait), LaunchMode::DetachedGui);
        assert_eq!(
            build_editor_args(&code_nowait, path, Some(15)),
            vec!["--goto", "/repo/src/auth.rs:15"]
        );

        let code_wait = parse_editor_command_for_platform("code --wait", false).unwrap();
        assert_eq!(classify_launch_mode(&code_wait), LaunchMode::BlockingTerminal);

        let hx = parse_editor_command_for_platform("hx", false).unwrap();
        assert_eq!(classify_launch_mode(&hx), LaunchMode::BlockingTerminal);
        assert_eq!(
            build_editor_args(&hx, path, Some(9)),
            vec!["/repo/src/auth.rs:9"]
        );

        let open_mac = parse_editor_command_for_platform("open -a TextEdit", false).unwrap();
        assert_eq!(classify_launch_mode(&open_mac), LaunchMode::DetachedGui);
        let open_wait = parse_editor_command_for_platform("open -W -a TextEdit", false).unwrap();
        assert_eq!(classify_launch_mode(&open_wait), LaunchMode::BlockingTerminal);

        // Unknown binary must NOT receive a guessed `+N` flag.
        let custom = parse_editor_command_for_platform("/usr/local/bin/my-wrapper --foo", false).unwrap();
        assert_eq!(classify_launch_mode(&custom), LaunchMode::BlockingTerminal);
        assert_eq!(
            build_editor_args(&custom, path, Some(12)),
            vec!["--foo", "/repo/src/auth.rs"]
        );
    }

    #[test]
    fn validates_deleted_binary_traversal_historical_and_unset_editor() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("src")).unwrap();
        fs::write(tmp.path().join("src/live.rs"), "fn main() {}\n").unwrap();

        // Deleted file refused (never creates ghost file).
        let deleted = sample_diff("src/deleted.rs", FileStatus::Deleted, false);
        let err = prepare_editor_launch(
            tmp.path(),
            &deleted,
            Some(1),
            DiffScope::Uncommitted,
            "uncommitted",
            Some("vim"),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("does not exist") && err.contains("not opening in $EDITOR"), "{err}");
        assert!(!tmp.path().join("src/deleted.rs").exists());

        // Missing file in historical commit refused.
        let old_gone = sample_diff("src/gone.rs", FileStatus::Modified, false);
        let err = prepare_editor_launch(
            tmp.path(),
            &old_gone,
            Some(3),
            DiffScope::Commit,
            "commit abc1234",
            Some("vim"),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("commit abc1234") && err.contains("not opening in $EDITOR"), "{err}");

        // Binary file refused.
        let bin = sample_diff("src/live.rs", FileStatus::Modified, true);
        let err = prepare_editor_launch(
            tmp.path(),
            &bin,
            Some(1),
            DiffScope::Uncommitted,
            "uncommitted",
            Some("vim"),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("Binary file") && err.contains("Rex viewer"), "{err}");

        // Traversal rejected.
        let escape = sample_diff("../outside.rs", FileStatus::Modified, false);
        let err = prepare_editor_launch(
            tmp.path(),
            &escape,
            Some(1),
            DiffScope::Uncommitted,
            "uncommitted",
            Some("vim"),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("outside repository root"), "{err}");

        // Empty `$EDITOR` fails cleanly without falling back to vim.
        let live = sample_diff("src/live.rs", FileStatus::Modified, false);
        let err = prepare_editor_launch(
            tmp.path(),
            &live,
            Some(1),
            DiffScope::Uncommitted,
            "uncommitted",
            Some("   "),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("$EDITOR is not set"), "{err}");

        // Historical scope with existing working-tree file attaches scope note.
        let req = prepare_editor_launch(
            tmp.path(),
            &live,
            Some(1),
            DiffScope::LastCommit,
            "last-commit",
            Some("nvim -u NONE"),
        )
        .unwrap();
        assert_eq!(req.program, "nvim");
        assert_eq!(req.historical_scope_note.as_deref(), Some("last-commit"));
    }

    #[cfg(unix)]
    #[test]
    fn executes_editor_with_spaces_args_exit_errors_and_fast_exit_detection() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir_all(repo.join("src")).unwrap();
        let target = repo.join("src/mod.rs");
        fs::write(&target, "pub fn a() {}\n").unwrap();

        let bin_dir = tmp.path().join("My Editor Bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let argv_log = tmp.path().join("argv.log");
        let cwd_log = tmp.path().join("cwd.log");

        // 1. Blocking editor with spaces in binary path + extra arg that modifies the file.
        let editor_path = bin_dir.join("vim");
        // Execute the pre-existing shell. A child forked by another test can briefly inherit
        // a writable descriptor for a freshly written executable and make exec fail with ETXTBSY.
        symlink("/bin/sh", &editor_path).unwrap();
        let script_path = tmp.path().join("editor script.sh");
        fs::write(
            &script_path,
            format!(
                "pwd > \"{}\"\n\
                 printf '%s\\n' \"$@\" > \"{}\"\n\
                 sleep 0.05\n\
                 printf 'pub fn a() {{}}\npub fn b() {{}}\n' > \"$4\"\n",
                cwd_log.display(),
                argv_log.display()
            ),
        )
        .unwrap();

        let diff = sample_diff("src/mod.rs", FileStatus::Modified, false);
        let editor_val = format!("\"{}\" \"{}\" -u NONE", editor_path.display(), script_path.display());
        let req = prepare_editor_launch(
            &repo,
            &diff,
            Some(3),
            DiffScope::Uncommitted,
            "uncommitted",
            Some(&editor_val),
        )
        .unwrap();
        assert_eq!(req.launch_mode, LaunchMode::BlockingTerminal);
        assert_eq!(
            req.args,
            vec![&*script_path.to_string_lossy(), "-u", "NONE", "+3", &target.to_string_lossy()]
        );

        let outcome = execute_editor_launch(&req);
        assert!(
            matches!(outcome, EditorExecOutcome::Completed { modified: true, .. }),
            "expected modified Completed outcome, got {outcome:?}"
        );
        let status = format_outcome_status(&req, &outcome);
        assert!(status.contains("Saved changes in `src/mod.rs:3`"), "{status}");
        let recorded_argv = fs::read_to_string(&argv_log).unwrap();
        assert!(recorded_argv.contains("+3"), "{recorded_argv}");
        assert!(
            recorded_argv.contains(&target.to_string_lossy().into_owned()),
            "{recorded_argv}"
        );
        assert_eq!(
            fs::canonicalize(fs::read_to_string(&cwd_log).unwrap().trim()).unwrap(),
            fs::canonicalize(&repo).unwrap()
        );

        // 2. Non-zero exit reports clear error status.
        let fail_req = prepare_editor_launch(
            &repo,
            &diff,
            Some(1),
            DiffScope::Uncommitted,
            "uncommitted",
            Some("/bin/sh -c 'exit 7'"),
        )
        .unwrap();
        let fail_out = execute_editor_launch(&fail_req);
        assert_eq!(fail_out, EditorExecOutcome::ExitedNonZero { code: Some(7) });
        assert!(
            format_outcome_status(&fail_req, &fail_out).contains("exited with status 7")
        );

        // 3. Missing binary reports not found in PATH.
        let miss_req = prepare_editor_launch(
            &repo,
            &diff,
            Some(1),
            DiffScope::Uncommitted,
            "uncommitted",
            Some("definitely-nonexistent-editor-xyz-999"),
        )
        .unwrap();
        let miss_out = execute_editor_launch(&miss_req);
        assert!(
            matches!(miss_out, EditorExecOutcome::SpawnFailed { ref message } if message.contains("not found in PATH")),
            "{miss_out:?}"
        );

        let noop_req = prepare_editor_launch(
            &repo,
            &diff,
            Some(2),
            DiffScope::Uncommitted,
            "uncommitted",
            Some("/bin/sh -c 'exit 0'"),
        )
        .unwrap();
        let noop_out = execute_editor_launch(&noop_req);
        assert!(
            matches!(noop_out, EditorExecOutcome::Completed { modified: false, .. }),
            "expected unmodified Completed outcome, got {noop_out:?}"
        );
    }

    #[test]
    fn formats_fast_exit_and_normal_close_deterministically() {
        let req = EditorLaunchRequest {
            program: "fast-wrapper".into(),
            args: vec!["/repo/src/mod.rs".into()],
            cwd: PathBuf::from("/repo"),
            display_path: "src/mod.rs".into(),
            abs_path: PathBuf::from("/repo/src/mod.rs"),
            line: Some(2),
            launch_mode: LaunchMode::BlockingTerminal,
            historical_scope_note: None,
        };

        let fast_msg = format_outcome_status(
            &req,
            &EditorExecOutcome::Completed {
                modified: false,
                elapsed_ms: 50,
            },
        );
        assert!(fast_msg.contains("exited quickly"), "{fast_msg}");
        assert!(fast_msg.contains("watching workspace for saves"), "{fast_msg}");

        let slow_msg = format_outcome_status(
            &req,
            &EditorExecOutcome::Completed {
                modified: false,
                elapsed_ms: 500,
            },
        );
        assert!(slow_msg.contains("Closed `src/mod.rs` (no file changes)."), "{slow_msg}");

        let pane_msg = format_outcome_status(
            &req,
            &EditorExecOutcome::OpenedInPane {
                block_id: "block:01234567-89ab-cdef".into(),
            },
        );
        assert!(pane_msg.contains("src/mod.rs:2"), "{pane_msg}");
        assert!(pane_msg.contains("fast-wrapper"), "{pane_msg}");
        assert!(pane_msg.contains("watching workspace for saves"), "{pane_msg}");
    }

    #[cfg(unix)]
    #[test]
    fn resolve_program_in_path_handles_direct_paths_path_lookup_and_exec_bit() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let dir_a = tmp.path().join("bin-a");
        let dir_b = tmp.path().join("bin-b");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();

        let non_exec = dir_a.join("my-ed");
        fs::write(&non_exec, "#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = fs::metadata(&non_exec).unwrap().permissions();
        perms.set_mode(0o644);
        fs::set_permissions(&non_exec, perms).unwrap();

        let exec_b = dir_b.join("my-ed");
        fs::write(&exec_b, "#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = fs::metadata(&exec_b).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&exec_b, perms).unwrap();

        // Direct path checks executable bit.
        assert_eq!(
            resolve_program_in_path(non_exec.to_str().unwrap(), None),
            None
        );
        assert_eq!(
            resolve_program_in_path(exec_b.to_str().unwrap(), None),
            Some(exec_b.clone())
        );

        // PATH lookup skips non-executable entry in dir_a and resolves executable in dir_b.
        let joined = env::join_paths([&dir_a, &dir_b]).unwrap();
        assert_eq!(
            resolve_program_in_path("my-ed", Some(joined.as_os_str())),
            Some(exec_b)
        );
        assert_eq!(
            resolve_program_in_path("missing-ed", Some(joined.as_os_str())),
            None
        );
        assert_eq!(resolve_program_in_path("   ", Some(joined.as_os_str())), None);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escaping_repository_root() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir_all(repo.join("src")).unwrap();
        let outside = tmp.path().join("secret.txt");
        fs::write(&outside, "outside secret\n").unwrap();
        let escape_link = repo.join("src/escape.rs");
        symlink(&outside, &escape_link).unwrap();

        let escape_diff = sample_diff("src/escape.rs", FileStatus::Modified, false);
        let err = prepare_editor_launch(
            &repo,
            &escape_diff,
            Some(1),
            DiffScope::Uncommitted,
            "uncommitted",
            Some("vim"),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("outside repository root"), "{err}");

        let inside = repo.join("src/real.rs");
        fs::write(&inside, "fn ok() {}\n").unwrap();
        let inside_link = repo.join("src/alias.rs");
        symlink(&inside, &inside_link).unwrap();
        let inside_diff = sample_diff("src/alias.rs", FileStatus::Modified, false);
        assert!(
            prepare_editor_launch(
                &repo,
                &inside_diff,
                Some(1),
                DiffScope::Uncommitted,
                "uncommitted",
                Some("vim"),
            )
            .is_ok()
        );
    }
}
