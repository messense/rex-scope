//! User configuration loaded from `config.toml`.
//!
//! Controls `[diff] scrolloff`, `[markdown] mermaid_command`, `[keys]` action rebinding, and
//! `[keys.layout]` non-Latin keyboard layout translation.

use crate::tui::keymap::{self, ActionSpec};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub diff: DiffConfig,
    pub markdown: MarkdownConfig,
    pub keys: KeysConfig,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DiffConfig {
    /// Context lines kept above and below the cursor when scrolling (0 uses default behavior,
    /// non-zero values are clamped to half the viewport height).
    pub scrolloff: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MarkdownConfig {
    /// Optional external command converting Mermaid source on stdin to SVG on stdout.
    pub mermaid_command: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeysConfig {
    /// Non-Latin character runs mapped to Latin key labels during non-text-input dispatch.
    #[serde(default)]
    pub layout: BTreeMap<String, String>,
    /// Per-action chord overrides (`"action" = "key"` or `["k1", "k2"]`, `[]` unbinds).
    #[serde(flatten)]
    pub overrides: BTreeMap<String, KeySpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum KeySpec {
    Single(String),
    Multiple(Vec<String>),
}

impl KeySpec {
    pub fn chords(&self) -> Vec<&str> {
        match self {
            Self::Single(s) => vec![s.as_str()],
            Self::Multiple(list) => list.iter().map(String::as_str).collect(),
        }
    }
}

impl KeysConfig {
    /// Expands all `[keys.layout]` string pairs into a per-character lookup table.
    pub fn layout_map(&self) -> Result<HashMap<char, char>> {
        let mut map = HashMap::new();
        for (from, to) in &self.layout {
            let from_chars: Vec<char> = from.chars().collect();
            let to_chars: Vec<char> = to.chars().collect();
            if from_chars.is_empty() || to_chars.is_empty() {
                bail!("keys.layout entries must be non-empty strings (got {:?} = {:?})", from, to);
            }
            if from_chars.len() != to_chars.len() {
                bail!(
                    "keys.layout length mismatch: {:?} has {} chars, {:?} has {} chars",
                    from,
                    from_chars.len(),
                    to,
                    to_chars.len()
                );
            }
            for (src, dst) in from_chars.into_iter().zip(to_chars) {
                map.insert(src, dst);
            }
        }
        Ok(map)
    }
}

/// Resolves the user `config.toml` path:
/// - `$XDG_CONFIG_HOME/rex-scope/config.toml` when `XDG_CONFIG_HOME` is set,
/// - `%APPDATA%\rex-scope\config.toml` on Windows when `APPDATA` is set,
/// - otherwise `~/.config/rex-scope/config.toml`.
pub fn config_path() -> Result<PathBuf> {
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(xdg).join("rex-scope").join("config.toml"));
    }
    #[cfg(windows)]
    if let Some(appdata) = env::var_os("APPDATA").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(appdata).join("rex-scope").join("config.toml"));
    }
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .context("neither XDG_CONFIG_HOME nor HOME is set")?;
    Ok(PathBuf::from(home)
        .join(".config")
        .join("rex-scope")
        .join("config.toml"))
}

impl Config {
    /// Loads and parses `config.toml` from [`config_path`], returning [`Config::default`] when
    /// the file does not exist.
    pub fn load() -> Result<Self> {
        let path = config_path()?;
        Self::load_from(&path)
    }

    /// Loads and parses `config.toml` from `path`, returning [`Config::default`] when missing.
    pub fn load_from(path: &Path) -> Result<Self> {
        match fs::read_to_string(path) {
            Ok(raw) => Self::parse_toml(&raw)
                .with_context(|| format!("failed to parse {}", path.display())),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err).with_context(|| format!("failed to read {}", path.display())),
        }
    }

    /// Parses a TOML configuration string into [`Config`].
    pub fn parse_toml(raw: &str) -> Result<Self> {
        toml::from_str(raw).context("invalid config.toml syntax")
    }

    /// Validates all configuration sections, collecting every error so `config check` can report
    /// them together.
    pub fn validate(&self) -> Result<()> {
        let mut errors = Vec::new();

        if let Some(cmd) = &self.markdown.mermaid_command
            && (cmd.is_empty() || cmd[0].trim().is_empty())
        {
            errors.push("markdown.mermaid_command must contain at least one non-empty command".to_string());
        }

        if let Err(err) = self.keys.layout_map() {
            errors.push(err.to_string());
        }

        let valid_actions: Vec<&'static str> =
            keymap::action_specs().into_iter().map(|s| s.name).collect();
        for (action, spec) in &self.keys.overrides {
            if !valid_actions.contains(&action.as_str()) {
                errors.push(format!(
                    "keys.{action}: unknown action name (run `rex-scope config keys` to list valid names)"
                ));
                continue;
            }
            match spec {
                KeySpec::Single(raw) => {
                    if let Err(err) = parse_and_normalize_chord(raw) {
                        errors.push(format!("keys.{action}: {err}"));
                    }
                }
                KeySpec::Multiple(list) => {
                    for raw in list {
                        if let Err(err) = parse_and_normalize_chord(raw) {
                            errors.push(format!("keys.{action}: {err}"));
                        }
                    }
                }
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            bail!("{}", errors.join("\n"))
        }
    }
}

/// Parses a user-authored chord string (e.g. `"ctrl+d"`, `"alt+left"`, `"shift+tab"`, `"G"`,
/// `"space"`, `"g]"`, `"gg"`) into the canonical name produced by `keymap::chord`.
pub fn parse_and_normalize_chord(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("empty key chord (use [] to unbind an action)");
    }

    // `g`-prefixed two-key sequence (e.g. `gg`, `g]`, `gd`, `g/`, `g~`).
    if let Some(rest) = trimmed.strip_prefix('g')
        && !rest.is_empty()
        && !trimmed.contains('+')
        && rest.chars().count() == 1
    {
        return Ok(format!("g{rest}"));
    }

    if trimmed == "g" {
        bail!("invalid chord \"g\": plain `g` is reserved for two-key `g…` sequences");
    }

    // Special case for literal `+` key (or `ctrl++` -> split carefully).
    let (mods, key_token) = split_chord_parts(trimmed)?;

    let mut has_cmd = false;
    let mut has_ctrl = false;
    let mut has_alt = false;
    let mut has_shift = false;

    for m in mods {
        match m.to_ascii_lowercase().as_str() {
            "cmd" | "super" | "meta" => has_cmd = true,
            "ctrl" | "control" => has_ctrl = true,
            "alt" | "opt" | "option" => has_alt = true,
            "shift" => has_shift = true,
            other => bail!("unknown modifier `{other}` in chord `{raw}`"),
        }
    }

    let has_command_mod = has_cmd || has_ctrl || has_alt;
    let lower = key_token.to_ascii_lowercase();

    let (canonical_key, is_char) = match lower.as_str() {
        "space" => ("Space".to_string(), false),
        "enter" | "return" | "cr" => ("Enter".to_string(), false),
        "esc" | "escape" => ("Esc".to_string(), false),
        "tab" => ("Tab".to_string(), false),
        "backtab" => {
            has_shift = true;
            ("Tab".to_string(), false)
        }
        "backspace" | "bs" => ("Backspace".to_string(), false),
        "delete" | "del" => ("Delete".to_string(), false),
        "left" => ("Left".to_string(), false),
        "right" => ("Right".to_string(), false),
        "up" => ("Up".to_string(), false),
        "down" => ("Down".to_string(), false),
        "home" => ("Home".to_string(), false),
        "end" => ("End".to_string(), false),
        "pageup" | "pgup" => ("PageUp".to_string(), false),
        "pagedown" | "pgdn" => ("PageDown".to_string(), false),
        _ if lower.starts_with('f') && lower[1..].parse::<u8>().is_ok_and(|n| (1..=24).contains(&n)) => {
            let n: u8 = lower[1..].parse().unwrap();
            (format!("F{n}"), false)
        }
        _ => {
            let mut chars = key_token.chars();
            let Some(ch) = chars.next() else {
                bail!("missing key name in chord `{raw}`");
            };
            if chars.next().is_some() {
                bail!("unknown key `{key_token}` in chord `{raw}`");
            }
            if ch.is_control() {
                bail!("control character is not allowed in chord `{raw}`");
            }
            if ch == ' ' {
                ("Space".to_string(), false)
            } else if has_command_mod || has_shift {
                (ch.to_uppercase().collect(), true)
            } else {
                (ch.to_string(), true)
            }
        }
    };

    let mut out = String::new();
    if has_cmd {
        out.push_str("Cmd+");
    }
    if has_ctrl {
        out.push_str("Ctrl+");
    }
    if has_alt {
        out.push_str("Alt+");
    }
    if has_shift && !is_char {
        out.push_str("Shift+");
    }
    out.push_str(&canonical_key);

    if out == "g" {
        bail!("invalid chord \"g\": plain `g` is reserved for two-key `g…` sequences");
    }

    Ok(out)
}

fn split_chord_parts(s: &str) -> Result<(Vec<&str>, &str)> {
    if s == "+" {
        return Ok((Vec::new(), "+"));
    }
    if let Some(prefix) = s.strip_suffix("++") {
        let mods: Vec<&str> = prefix.split('+').filter(|p| !p.is_empty()).collect();
        return Ok((mods, "+"));
    }
    let parts: Vec<&str> = s.split('+').collect();
    if parts.iter().any(|p| p.trim().is_empty()) {
        bail!("malformed chord `{s}`");
    }
    let (key, mods) = parts.split_last().context("empty chord")?;
    Ok((mods.iter().map(|m| m.trim()).collect(), key.trim()))
}

/// Renders a commented `[keys]` TOML template listing every bindable action, its default chords,
/// and its description for `rex-scope config keys`.
pub fn render_keys_template() -> String {
    let mut out = String::new();
    out.push_str("# rex-scope keymap reference (copy into your config.toml under [keys])\n");
    out.push_str("# Set an action to a string or list of chords, or [] to unbind it.\n\n");
    out.push_str("[keys]\n");

    let mut current_group = "";
    for ActionSpec {
        name,
        group_title,
        default_keys,
        label,
    } in keymap::action_specs()
    {
        if group_title != current_group {
            if !current_group.is_empty() {
                out.push('\n');
            }
            let _ = writeln!(out, "# --- {group_title} ---");
            current_group = group_title;
        }
        let formatted_keys = if default_keys.len() == 1 {
            toml_quote(default_keys[0])
        } else {
            let items: Vec<String> = default_keys.iter().map(|k| toml_quote(k)).collect();
            format!("[{}]", items.join(", "))
        };
        let _ = writeln!(out, "# {name} = {formatted_keys}  # {label}");
    }

    out.push_str("\n# Map non-Latin keyboard layouts to Latin shortcuts outside text inputs:\n");
    out.push_str("# [keys.layout]\n");
    out.push_str(
        "# \"йцукенгшщзхъфывапролджэячсмитьбю\" = \"qwertyuiop[]asdfghjkl;'zxcvbnm,.\"\n",
    );
    out
}

fn toml_quote(s: &str) -> String {
    let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_config_toml_and_defaults_missing_fields() {
        let raw = r#"
[diff]
scrolloff = 5

[markdown]
mermaid_command = ["mmdc", "-i", "-", "-o", "-"]

[keys]
next_file = "ctrl+n"
previous_file = ["ctrl+p", "alt+left"]
toggle_muted = []

[keys.layout]
"йцук" = "qwer"
"#;
        let cfg = Config::parse_toml(raw).unwrap();
        cfg.validate().unwrap();
        assert_eq!(cfg.diff.scrolloff, 5);
        assert_eq!(
            cfg.markdown.mermaid_command,
            Some(vec!["mmdc".into(), "-i".into(), "-".into(), "-o".into(), "-".into()])
        );
        assert_eq!(
            cfg.keys.overrides.get("next_file"),
            Some(&KeySpec::Single("ctrl+n".into()))
        );
        assert_eq!(
            cfg.keys.overrides.get("toggle_muted"),
            Some(&KeySpec::Multiple(vec![]))
        );
        let layout = cfg.keys.layout_map().unwrap();
        assert_eq!(layout.get(&'й'), Some(&'q'));
        assert_eq!(layout.get(&'к'), Some(&'r'));
    }

    #[test]
    fn chord_parser_normalizes_modifiers_named_keys_and_g_sequences() {
        assert_eq!(parse_and_normalize_chord("j").unwrap(), "j");
        assert_eq!(parse_and_normalize_chord("G").unwrap(), "G");
        assert_eq!(parse_and_normalize_chord("ctrl+d").unwrap(), "Ctrl+D");
        assert_eq!(parse_and_normalize_chord("alt+left").unwrap(), "Alt+Left");
        assert_eq!(parse_and_normalize_chord("shift+tab").unwrap(), "Shift+Tab");
        assert_eq!(parse_and_normalize_chord("space").unwrap(), "Space");
        assert_eq!(parse_and_normalize_chord("enter").unwrap(), "Enter");
        assert_eq!(parse_and_normalize_chord("esc").unwrap(), "Esc");
        assert_eq!(parse_and_normalize_chord("pgdn").unwrap(), "PageDown");
        assert_eq!(parse_and_normalize_chord("g]").unwrap(), "g]");
        assert_eq!(parse_and_normalize_chord("gd").unwrap(), "gd");
        assert_eq!(parse_and_normalize_chord("gg").unwrap(), "gg");
        assert_eq!(parse_and_normalize_chord("+").unwrap(), "+");
        assert_eq!(parse_and_normalize_chord("ctrl++").unwrap(), "Ctrl++");

        assert!(parse_and_normalize_chord("").is_err());
        assert!(parse_and_normalize_chord("g").is_err());
        assert!(parse_and_normalize_chord("hyper+a").is_err());
        assert!(parse_and_normalize_chord("ctrl+notakey").is_err());
    }

    #[test]
    fn validate_rejects_unknown_actions_invalid_chords_and_bad_layouts() {
        let cfg = Config::parse_toml(
            r#"
[keys]
not_a_real_action = "x"
next_file = "bogus+key"

[keys.layout]
"йцу" = "qw"
"#,
        )
        .unwrap();
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("not_a_real_action"), "{err}");
        assert!(err.contains("next_file"), "{err}");
        assert!(err.contains("length mismatch"), "{err}");
    }

    #[test]
    fn render_keys_template_includes_every_action() {
        let rendered = render_keys_template();
        assert!(rendered.contains("[keys]"));
        assert!(rendered.contains("next_file"));
        assert!(rendered.contains("open_editor"));
        assert!(rendered.contains("toggle_layout"));
        assert!(rendered.contains("[keys.layout]"));
    }
}
