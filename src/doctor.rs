//! Environment and integration diagnostics (`rex-scope doctor`).

use crate::config;
use crate::install::{self, InstallStatus};
use serde::Serialize;
use std::env;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Ok,
    Warn,
    Missing,
}

impl CheckStatus {
    pub const fn icon(self) -> &'static str {
        match self {
            Self::Ok => "✓",
            Self::Warn => "!",
            Self::Missing => "✗",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorCheck {
    pub name: String,
    pub status: CheckStatus,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorReport {
    pub version: String,
    pub checks: Vec<DoctorCheck>,
}

fn find_on_path(bin: &str) -> Option<std::path::PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{bin}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

fn check_rex_plugins(rex_config_dir: &Path) -> DoctorCheck {
    match install::rex_plugin_status(rex_config_dir) {
        InstallStatus::Current => DoctorCheck {
            name: "rex-plugin".into(),
            status: CheckStatus::Ok,
            detail: format!("current in {}", rex_config_dir.display()),
            hint: None,
        },
        InstallStatus::Outdated(detail) => DoctorCheck {
            name: "rex-plugin".into(),
            status: CheckStatus::Warn,
            detail,
            hint: Some("Run `rex-scope install` and `rex config reload`.".into()),
        },
        InstallStatus::Missing(detail) => DoctorCheck {
            name: "rex-plugin".into(),
            status: CheckStatus::Missing,
            detail,
            hint: Some("Run `rex-scope install` to set up Rex integration.".into()),
        },
    }
}

fn check_skill(skill_dir: &Path) -> DoctorCheck {
    match install::skill_status(skill_dir) {
        InstallStatus::Current => DoctorCheck {
            name: "agent-skill".into(),
            status: CheckStatus::Ok,
            detail: format!(
                "current at {}",
                skill_dir.join("rex-scope").join("SKILL.md").display()
            ),
            hint: None,
        },
        InstallStatus::Outdated(detail) => DoctorCheck {
            name: "agent-skill".into(),
            status: CheckStatus::Warn,
            detail,
            hint: Some("Run `rex-scope skill setup` to refresh SKILL.md.".into()),
        },
        InstallStatus::Missing(detail) => DoctorCheck {
            name: "agent-skill".into(),
            status: CheckStatus::Missing,
            detail,
            hint: Some("Run `rex-scope skill setup` to install the agent skill.".into()),
        },
    }
}

fn check_gh() -> DoctorCheck {
    let Some(path) = find_on_path("gh") else {
        return DoctorCheck {
            name: "github-cli".into(),
            status: CheckStatus::Missing,
            detail: "`gh` not found on PATH".into(),
            hint: Some("Install GitHub CLI and run `gh auth login` for PR review.".into()),
        };
    };
    let ok = Command::new(&path)
        .args(["auth", "status"])
        .env("GH_PROMPT_DISABLED", "1")
        .output()
        .is_ok_and(|o| o.status.success());
    if ok {
        DoctorCheck {
            name: "github-cli".into(),
            status: CheckStatus::Ok,
            detail: format!("authenticated ({})", path.display()),
            hint: None,
        }
    } else {
        DoctorCheck {
            name: "github-cli".into(),
            status: CheckStatus::Warn,
            detail: format!("installed at {}, not logged in", path.display()),
            hint: Some("Run `gh auth login` to enable GitHub PR reviews.".into()),
        }
    }
}

fn check_vcs() -> DoctorCheck {
    let has_git = find_on_path("git").is_some();
    let has_jj = find_on_path("jj").is_some();
    match (has_git, has_jj) {
        (true, true) => DoctorCheck {
            name: "vcs".into(),
            status: CheckStatus::Ok,
            detail: "git and jj available".into(),
            hint: None,
        },
        (true, false) => DoctorCheck {
            name: "vcs".into(),
            status: CheckStatus::Ok,
            detail: "git available (jj not installed)".into(),
            hint: None,
        },
        (false, true) => DoctorCheck {
            name: "vcs".into(),
            status: CheckStatus::Warn,
            detail: "jj available, git not found on PATH".into(),
            hint: Some("Install git for Git repositories and GitHub PR reviews.".into()),
        },
        (false, false) => DoctorCheck {
            name: "vcs".into(),
            status: CheckStatus::Missing,
            detail: "neither git nor jj found on PATH".into(),
            hint: Some("Install git or jj.".into()),
        },
    }
}

fn check_mermaid_runtime() -> DoctorCheck {
    if !cfg!(feature = "svg-preview") {
        return DoctorCheck {
            name: "mermaid".into(),
            status: CheckStatus::Warn,
            detail: "built without `svg-preview` feature".into(),
            hint: None,
        };
    }
    for bin in ["bun", "node"] {
        if let Some(path) = find_on_path(bin) {
            return DoctorCheck {
                name: "mermaid".into(),
                status: CheckStatus::Ok,
                detail: format!("JS runtime ready ({})", path.display()),
                hint: None,
            };
        }
    }
    DoctorCheck {
        name: "mermaid".into(),
        status: CheckStatus::Warn,
        detail: "neither `bun` nor `node` found on PATH".into(),
        hint: Some("Install bun or node, or configure `[markdown] mermaid_command`.".into()),
    }
}

fn check_lsps() -> DoctorCheck {
    const SERVERS: &[&str] = &[
        "rust-analyzer",
        "typescript-language-server",
        "gopls",
        "basedpyright-langserver",
        "pyright-langserver",
        "ty",
        "lua-language-server",
    ];
    let found: Vec<&str> = SERVERS
        .iter()
        .copied()
        .filter(|bin| find_on_path(bin).is_some())
        .collect();
    if found.is_empty() {
        DoctorCheck {
            name: "lsp".into(),
            status: CheckStatus::Warn,
            detail: "no built-in LSP binaries on PATH (Tree-sitter fallback active)".into(),
            hint: None,
        }
    } else {
        DoctorCheck {
            name: "lsp".into(),
            status: CheckStatus::Ok,
            detail: format!("found: {}", found.join(", ")),
            hint: None,
        }
    }
}

fn check_editor() -> DoctorCheck {
    match env::var("EDITOR").ok().filter(|v| !v.trim().is_empty()) {
        Some(editor) => {
            let bin = editor.split_whitespace().next().unwrap_or(&editor);
            let exists = Path::new(bin).is_file() || find_on_path(bin).is_some();
            if exists {
                DoctorCheck {
                    name: "editor".into(),
                    status: CheckStatus::Ok,
                    detail: format!("$EDITOR={editor}"),
                    hint: None,
                }
            } else {
                DoctorCheck {
                    name: "editor".into(),
                    status: CheckStatus::Warn,
                    detail: format!("$EDITOR={editor} (`{bin}` not found)"),
                    hint: Some("Set $EDITOR to an installed editor for Shift+O.".into()),
                }
            }
        }
        None => DoctorCheck {
            name: "editor".into(),
            status: CheckStatus::Warn,
            detail: "$EDITOR is not set".into(),
            hint: Some("Set $EDITOR to enable Shift+O and external diff.".into()),
        },
    }
}

fn check_config() -> DoctorCheck {
    match config::config_path() {
        Ok(path) if path.exists() => match config::Config::load_from(&path) {
            Ok(_) => DoctorCheck {
                name: "config".into(),
                status: CheckStatus::Ok,
                detail: format!("valid ({})", path.display()),
                hint: None,
            },
            Err(err) => DoctorCheck {
                name: "config".into(),
                status: CheckStatus::Warn,
                detail: format!("invalid {}: {err}", path.display()),
                hint: Some("Run `rex-scope config check` for details.".into()),
            },
        },
        Ok(path) => DoctorCheck {
            name: "config".into(),
            status: CheckStatus::Ok,
            detail: format!("using defaults ({} not created)", path.display()),
            hint: None,
        },
        Err(err) => DoctorCheck {
            name: "config".into(),
            status: CheckStatus::Warn,
            detail: format!("could not resolve config path: {err}"),
            hint: None,
        },
    }
}

pub fn run_doctor(rex_config_dir: Option<&Path>, skill_dir: Option<&Path>) -> DoctorReport {
    let mut checks = Vec::new();
    if let Some(dir) = rex_config_dir {
        checks.push(check_rex_plugins(dir));
    } else if let Ok(dir) = install::default_rex_config_dir() {
        checks.push(check_rex_plugins(&dir));
    }
    if let Some(dir) = skill_dir {
        checks.push(check_skill(dir));
    }
    checks.push(check_vcs());
    checks.push(check_gh());
    checks.push(check_mermaid_runtime());
    checks.push(check_lsps());
    checks.push(check_editor());
    checks.push(check_config());

    DoctorReport {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        checks,
    }
}

pub fn format_report(report: &DoctorReport) -> String {
    let mut out = format!("rex-scope {} doctor\n", report.version);
    for check in &report.checks {
        out.push_str(&format!(
            "  {} {:<14} {}\n",
            check.status.icon(),
            check.name,
            check.detail
        ));
        if let Some(hint) = &check.hint {
            out.push_str(&format!("                   hint: {hint}\n"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::{InstallOptions, install_rex};
    use tempfile::tempdir;

    #[test]
    fn doctor_reports_missing_then_current_after_install() {
        let tmp = tempdir().unwrap();
        let rex_dir = tmp.path().join("rex");
        let skill_dir = tmp.path().join("skills");

        let before = run_doctor(Some(&rex_dir), Some(&skill_dir));
        assert!(before.checks.iter().any(|c| c.name == "rex-plugin" && c.status == CheckStatus::Missing));
        assert!(before.checks.iter().any(|c| c.name == "agent-skill" && c.status == CheckStatus::Missing));

        install_rex(&InstallOptions {
            rex_config_dir: rex_dir.clone(),
            skill_dir: skill_dir.clone(),
            binary_path: "rex-scope".into(),
            key: "auto".into(),
            placement: "right".into(),
            dry_run: false,
            plugin_only: false,
        })
        .unwrap();

        let after = run_doctor(Some(&rex_dir), Some(&skill_dir));
        assert!(after.checks.iter().any(|c| c.name == "rex-plugin" && c.status == CheckStatus::Ok));
        assert!(after.checks.iter().any(|c| c.name == "agent-skill" && c.status == CheckStatus::Ok));
        let rendered = format_report(&after);
        assert!(rendered.contains("rex-plugin"));
        assert!(rendered.contains("agent-skill"));
    }
}
