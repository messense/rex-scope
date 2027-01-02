use anyhow::{Context, Result, bail};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

pub const LUA_MODULE: &str = include_str!("../lua/rex_scope.lua");
pub const INBOX_BLOCK_MODULE: &str = include_str!("../lua/rex_scope_inbox.lua");
pub const WATCHER_SCRIPT: &str = include_str!("../scripts/rex-scope-watch.lua");
/// Full agent workflow guide printed by `rex-scope skill show`.
pub const AGENT_SKILL: &str = include_str!("../skills/rex-scope/SKILL.md");
/// Thin installed `SKILL.md` that delegates to `rex-scope skill show` so it never drifts.
pub const THIN_AGENT_SKILL: &str = "\
---
name: rex-scope
description: Inspect and respond to symbol-anchored human code review threads in rex-scope, follow read-only vs edit intents, write structured replies, and publish walkthrough briefs.
---

# Rex Scope Agent Workflow

Run `rex-scope skill show` to read the current workflow guide and command reference for your installed `rex-scope` binary.
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallStatus {
    Current,
    Outdated(String),
    Missing(String),
}

const BEGIN_MARKER: &str = "-- BEGIN rex-scope";
const END_MARKER: &str = "-- END rex-scope";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallOptions {
    pub rex_config_dir: PathBuf,
    pub skill_dir: PathBuf,
    pub binary_path: String,
    pub key: String,
    pub placement: String,
    pub dry_run: bool,
    pub plugin_only: bool,
}

/// Maps versioned `mise/installs/<tool>/<version>/...` binary paths to a sibling
/// `global` or `latest` symlink when it canonicalizes to the same binary.
pub fn normalize_mise_binary(path: &Path) -> PathBuf {
    use std::path::Component;

    let components: Vec<Component<'_>> = path.components().collect();
    let mut installs_idx = None;
    for i in 0..components.len().saturating_sub(1) {
        if let (Component::Normal(a), Component::Normal(b)) = (components[i], components[i + 1])
            && a == "mise"
            && b == "installs"
        {
            installs_idx = Some(i + 1);
            break;
        }
    }
    let Some(installs_idx) = installs_idx else {
        return path.to_path_buf();
    };

    // Expect `.../mise/installs/<tool>/<version>/<rest...>`
    let tool_idx = installs_idx + 1;
    let version_idx = installs_idx + 2;
    let rest_start = installs_idx + 3;
    if rest_start >= components.len() {
        return path.to_path_buf();
    }
    let Component::Normal(version) = components[version_idx] else {
        return path.to_path_buf();
    };
    if version == "global" || version == "latest" {
        return path.to_path_buf();
    }

    let Ok(target_canon) = fs::canonicalize(path) else {
        return path.to_path_buf();
    };

    let mut tool_dir = PathBuf::new();
    for comp in &components[..=tool_idx] {
        tool_dir.push(comp.as_os_str());
    }
    let mut tail = PathBuf::new();
    for comp in &components[rest_start..] {
        tail.push(comp.as_os_str());
    }

    for alias in ["global", "latest"] {
        let candidate = tool_dir.join(alias).join(&tail);
        if fs::canonicalize(&candidate).ok().as_ref() == Some(&target_canon) {
            return candidate;
        }
    }

    path.to_path_buf()
}

/// Resolves the default Rex configuration directory across platforms:
/// `$REX_CONFIG` (directory or parent of a `.lua` file), `$XDG_CONFIG_HOME/rex`,
/// `%APPDATA%\rex` on Windows, or `$HOME/.config/rex`.
pub fn default_rex_config_dir() -> Result<PathBuf> {
    resolve_rex_config_dir(
        env::var_os("REX_CONFIG"),
        env::var_os("XDG_CONFIG_HOME"),
        env::var_os("APPDATA"),
        env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")),
        cfg!(windows),
    )
}

fn resolve_rex_config_dir(
    rex_config: Option<OsString>,
    xdg_config_home: Option<OsString>,
    appdata: Option<OsString>,
    home: Option<OsString>,
    is_windows: bool,
) -> Result<PathBuf> {
    if let Some(cfg) = rex_config
        && !cfg.is_empty()
    {
        let p = PathBuf::from(cfg);
        if p.is_dir() {
            return Ok(p);
        }
        if p.is_file() || p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lua")) {
            return Ok(p
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map_or_else(|| PathBuf::from("."), Path::to_path_buf));
        }
        return Ok(p);
    }
    if let Some(xdg) = xdg_config_home
        && !xdg.is_empty()
    {
        return Ok(PathBuf::from(xdg).join("rex"));
    }
    if is_windows
        && let Some(dir) = appdata
        && !dir.is_empty()
    {
        return Ok(PathBuf::from(dir).join("rex"));
    }
    if let Some(dir) = home
        && !dir.is_empty()
    {
        return Ok(PathBuf::from(dir).join(".config").join("rex"));
    }
    bail!(
        "could not determine Rex config directory (set REX_CONFIG, XDG_CONFIG_HOME, APPDATA, or HOME)"
    )
}

pub fn install_rex(opts: &InstallOptions) -> Result<Vec<String>> {
    let lua_path = opts.rex_config_dir.join("rex_scope.lua");
    let inbox_path = opts.rex_config_dir.join("rex_scope_inbox.lua");
    let watcher_path = opts.rex_config_dir.join("rex-scope-watch.lua");
    let init_path = opts.rex_config_dir.join("init.lua");
    let skill_path = opts.skill_dir.join("rex-scope").join("SKILL.md");

    let updated_init = if opts.plugin_only {
        None
    } else {
        let fenced_block = render_init_block(opts);
        let existing_init = if init_path.exists() {
            fs::read_to_string(&init_path)
                .with_context(|| format!("failed to read {}", init_path.display()))?
        } else {
            String::new()
        };
        Some(upsert_fenced_block(&existing_init, &fenced_block))
    };

    let mut summary = Vec::new();
    if opts.dry_run {
        summary.push(format!("[dry-run] write {}", lua_path.display()));
        summary.push(format!("[dry-run] write {}", inbox_path.display()));
        summary.push(format!("[dry-run] write {}", watcher_path.display()));
        if !opts.plugin_only {
            summary.push(format!("[dry-run] update {}", init_path.display()));
        }
        summary.push(format!("[dry-run] write {}", skill_path.display()));
        return Ok(summary);
    }

    fs::create_dir_all(&opts.rex_config_dir)
        .with_context(|| format!("failed to create {}", opts.rex_config_dir.display()))?;

    fs::write(&lua_path, LUA_MODULE)
        .with_context(|| format!("failed to write {}", lua_path.display()))?;
    summary.push(format!("wrote {}", lua_path.display()));

    fs::write(&inbox_path, INBOX_BLOCK_MODULE)
        .with_context(|| format!("failed to write {}", inbox_path.display()))?;
    summary.push(format!("wrote {}", inbox_path.display()));

    fs::write(&watcher_path, WATCHER_SCRIPT)
        .with_context(|| format!("failed to write {}", watcher_path.display()))?;
    summary.push(format!("wrote {}", watcher_path.display()));

    if let Some(updated_init) = updated_init {
        fs::write(&init_path, updated_init)
            .with_context(|| format!("failed to write {}", init_path.display()))?;
        summary.push(format!("updated {}", init_path.display()));
    }

    let written_skill = install_skill_only(&opts.skill_dir)?;
    summary.push(format!("wrote {}", written_skill.display()));

    Ok(summary)
}

pub fn uninstall_rex(rex_config_dir: &Path, skill_dir: &Path) -> Result<Vec<String>> {
    let mut summary = Vec::new();

    let init_path = rex_config_dir.join("init.lua");
    if init_path.exists() {
        let content = fs::read_to_string(&init_path)
            .with_context(|| format!("failed to read {}", init_path.display()))?;
        if let Some(cleaned) = remove_fenced_block(&content) {
            fs::write(&init_path, cleaned)
                .with_context(|| format!("failed to update {}", init_path.display()))?;
            summary.push(format!("removed rex-scope block from {}", init_path.display()));
        }
    }

    for filename in ["rex_scope.lua", "rex_scope_inbox.lua", "rex-scope-watch.lua"] {
        let path = rex_config_dir.join(filename);
        if path.exists() {
            fs::remove_file(&path)
                .with_context(|| format!("failed to remove {}", path.display()))?;
            summary.push(format!("removed {}", path.display()));
        }
    }

    let skill_subdir = skill_dir.join("rex-scope");
    let skill_path = skill_subdir.join("SKILL.md");
    if skill_path.exists() {
        fs::remove_file(&skill_path)
            .with_context(|| format!("failed to remove {}", skill_path.display()))?;
        summary.push(format!("removed {}", skill_path.display()));
    }
    if skill_subdir.is_dir() && fs::read_dir(&skill_subdir).is_ok_and(|mut d| d.next().is_none()) {
        let _ = fs::remove_dir(&skill_subdir);
    }

    Ok(summary)
}

pub fn install_skill_only(skill_dir: &Path) -> Result<PathBuf> {
    let dir = skill_dir.join("rex-scope");
    fs::create_dir_all(&dir).with_context(|| format!("failed to create {}", dir.display()))?;
    let path = dir.join("SKILL.md");
    fs::write(&path, THIN_AGENT_SKILL)
        .with_context(|| format!("failed to write {}", path.display()))?;
    Ok(path)
}

pub fn skill_status(skill_dir: &Path) -> InstallStatus {
    let path = skill_dir.join("rex-scope").join("SKILL.md");
    match fs::read_to_string(&path) {
        Ok(content) if content == THIN_AGENT_SKILL || content == AGENT_SKILL => {
            InstallStatus::Current
        }
        Ok(_) => InstallStatus::Outdated(format!("{} differs from this binary", path.display())),
        Err(_) => InstallStatus::Missing(format!("{} not installed", path.display())),
    }
}

pub fn rex_plugin_status(rex_config_dir: &Path) -> InstallStatus {
    let files = [
        ("rex_scope.lua", LUA_MODULE),
        ("rex_scope_inbox.lua", INBOX_BLOCK_MODULE),
        ("rex-scope-watch.lua", WATCHER_SCRIPT),
    ];
    let mut missing = Vec::new();
    let mut outdated = Vec::new();
    for (name, expected) in files {
        let path = rex_config_dir.join(name);
        match fs::read_to_string(&path) {
            Ok(content) if content == expected => {}
            Ok(_) => outdated.push(name),
            Err(_) => missing.push(name),
        }
    }
    if !missing.is_empty() {
        return InstallStatus::Missing(format!(
            "missing {} in {}",
            missing.join(", "),
            rex_config_dir.display()
        ));
    }
    if !outdated.is_empty() {
        return InstallStatus::Outdated(format!(
            "outdated {} in {}",
            outdated.join(", "),
            rex_config_dir.display()
        ));
    }
    InstallStatus::Current
}

fn lua_quote(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    format!("\"{escaped}\"")
}

fn render_binary_lua_expr(binary: &str, home: Option<&Path>) -> String {
    let trimmed = binary.trim();
    if trimmed.is_empty() {
        return lua_quote("rex-scope");
    }
    if let Some(home_dir) = home
        && home_dir.is_absolute()
        && let Ok(rel) = Path::new(trimmed).strip_prefix(home_dir)
        && !rel.as_os_str().is_empty()
    {
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        return format!("os.getenv(\"HOME\") .. {}", lua_quote(&format!("/{rel_str}")));
    }
    lua_quote(trimmed)
}

fn render_init_block(opts: &InstallOptions) -> String {
    let home = env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    render_init_block_with_home(opts, home.as_deref())
}

fn render_init_block_with_home(opts: &InstallOptions, home: Option<&Path>) -> String {
    let binary_expr = render_binary_lua_expr(&opts.binary_path, home);
    let placement = if opts.placement.trim().is_empty() {
        "right"
    } else {
        opts.placement.trim()
    };
    let trimmed_key = opts.key.trim();
    let key_line = if trimmed_key.is_empty() || trimmed_key.eq_ignore_ascii_case("auto") {
        String::new()
    } else if trimmed_key.eq_ignore_ascii_case("false") {
        "  key = false,\n".to_string()
    } else {
        format!("  key = {},\n", lua_quote(trimmed_key))
    };

    format!(
        "{BEGIN_MARKER}\n\
         local rex_scope = require(\"rex_scope\")\n\
         rex_scope.setup({{\n\
         \x20\x20binary = {binary_expr},\n\
         {key_line}\
         \x20\x20placement = {},\n\
         }})\n\
         {END_MARKER}",
        lua_quote(placement),
    )
}

fn find_fenced_span(content: &str) -> Option<(usize, usize)> {
    let begin_start = content.find(BEGIN_MARKER)?;
    let search_from = begin_start + BEGIN_MARKER.len();
    let rel_end = content[search_from..].find(END_MARKER)?;
    let end_finish = search_from + rel_end + END_MARKER.len();
    Some((begin_start, end_finish))
}

fn upsert_fenced_block(existing: &str, block: &str) -> String {
    if let Some((start, end)) = find_fenced_span(existing) {
        let mut out = String::with_capacity(existing.len() + block.len());
        out.push_str(&existing[..start]);
        out.push_str(block);
        out.push_str(&existing[end..]);
        if !out.ends_with('\n') {
            out.push('\n');
        }
        return out;
    }

    if existing.trim().is_empty() {
        return format!("{block}\n");
    }

    let mut out = existing.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.ends_with("\n\n") {
        out.push('\n');
    }
    out.push_str(block);
    out.push('\n');
    out
}

fn remove_fenced_block(existing: &str) -> Option<String> {
    let (start, end) = find_fenced_span(existing)?;
    let before = existing[..start].trim_end_matches('\n');
    let after = existing[end..].trim_start_matches('\n');

    let mut out = String::new();
    match (before.is_empty(), after.is_empty()) {
        (true, true) => {}
        (false, true) => {
            out.push_str(before);
            out.push('\n');
        }
        (true, false) => {
            out.push_str(after);
            if !out.ends_with('\n') {
                out.push('\n');
            }
        }
        (false, false) => {
            out.push_str(before);
            out.push_str("\n\n");
            out.push_str(after);
            if !out.ends_with('\n') {
                out.push('\n');
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn test_opts(dir: &Path, key: &str, placement: &str, dry_run: bool) -> InstallOptions {
        InstallOptions {
            rex_config_dir: dir.join("rex"),
            skill_dir: dir.join("skills"),
            binary_path: "/usr/local/bin/rex-scope".into(),
            key: key.into(),
            placement: placement.into(),
            dry_run,
            plugin_only: false,
        }
    }

    #[test]
    fn install_is_idempotent_and_preserves_existing_init_lua() {
        let tmp = tempdir().unwrap();
        let rex_dir = tmp.path().join("rex");
        fs::create_dir_all(&rex_dir).unwrap();

        let original_init = "-- user settings\nrex.bind(\"cmd+k\", \"palette.open\")\n";
        fs::write(rex_dir.join("init.lua"), original_init).unwrap();

        let opts1 = test_opts(tmp.path(), "shift+cmd+r", "right", false);
        let summary1 = install_rex(&opts1).unwrap();
        assert_eq!(summary1.len(), 5);

        let init_after_1 = fs::read_to_string(rex_dir.join("init.lua")).unwrap();
        assert!(init_after_1.starts_with(original_init));
        assert!(init_after_1.contains(BEGIN_MARKER));
        assert!(init_after_1.contains(END_MARKER));
        assert!(init_after_1.contains("placement = \"right\""));
        assert_eq!(
            fs::read_to_string(rex_dir.join("rex_scope.lua")).unwrap(),
            LUA_MODULE
        );
        assert_eq!(
            fs::read_to_string(rex_dir.join("rex-scope-watch.lua")).unwrap(),
            WATCHER_SCRIPT
        );
        assert_eq!(
            fs::read_to_string(tmp.path().join("skills/rex-scope/SKILL.md")).unwrap(),
            THIN_AGENT_SKILL
        );

        // Append trailing user config after the fenced block, then reinstall with new options.
        let with_trailing = format!("{init_after_1}\n-- trailing user config\n");
        fs::write(rex_dir.join("init.lua"), &with_trailing).unwrap();

        let opts2 = test_opts(tmp.path(), "alt+cmd+r", "layer", false);
        install_rex(&opts2).unwrap();

        let init_after_2 = fs::read_to_string(rex_dir.join("init.lua")).unwrap();
        assert_eq!(init_after_2.matches(BEGIN_MARKER).count(), 1);
        assert_eq!(init_after_2.matches(END_MARKER).count(), 1);
        assert!(init_after_2.contains("-- user settings"));
        assert!(init_after_2.contains("-- trailing user config"));
        assert!(init_after_2.contains("key = \"alt+cmd+r\""));
        assert!(init_after_2.contains("placement = \"layer\""));
        assert!(!init_after_2.contains("placement = \"right\""));

        // Uninstall cleanly removes fenced block and files while keeping user config intact.
        let removed = uninstall_rex(&rex_dir, &tmp.path().join("skills")).unwrap();
        assert!(!removed.is_empty());
        assert!(!rex_dir.join("rex_scope.lua").exists());
        assert!(!rex_dir.join("rex_scope_inbox.lua").exists());
        assert!(!rex_dir.join("rex-scope-watch.lua").exists());
        assert!(!tmp.path().join("skills/rex-scope/SKILL.md").exists());

        let init_after_uninstall = fs::read_to_string(rex_dir.join("init.lua")).unwrap();
        assert!(!init_after_uninstall.contains(BEGIN_MARKER));
        assert!(!init_after_uninstall.contains(END_MARKER));
        assert!(init_after_uninstall.contains("-- user settings"));
        assert!(init_after_uninstall.contains("rex.bind(\"cmd+k\", \"palette.open\")"));
        assert!(init_after_uninstall.contains("-- trailing user config"));
    }

    #[test]
    fn dry_run_writes_nothing() {
        let tmp = tempdir().unwrap();
        let opts = test_opts(tmp.path(), "shift+cmd+r", "right", true);
        let summary = install_rex(&opts).unwrap();
        assert_eq!(summary.len(), 5);
        assert!(summary.iter().all(|s| s.starts_with("[dry-run]")));
        assert!(!tmp.path().join("rex").exists());
        assert!(!tmp.path().join("skills").exists());
    }

    #[test]
    fn install_skill_only_creates_skill_file() {
        let tmp = tempdir().unwrap();
        let path = install_skill_only(&tmp.path().join("agent-skills")).unwrap();
        assert_eq!(path, tmp.path().join("agent-skills/rex-scope/SKILL.md"));
        assert_eq!(fs::read_to_string(&path).unwrap(), THIN_AGENT_SKILL);
    }

    #[test]
    fn render_init_block_omits_key_for_auto_or_empty_and_preserves_explicit_keys() {
        let tmp = tempdir().unwrap();

        let auto_block = render_init_block(&test_opts(tmp.path(), "auto", "right", false));
        assert!(!auto_block.contains("key ="));
        assert!(auto_block.contains("placement = \"right\""));

        let empty_block = render_init_block(&test_opts(tmp.path(), "", "tab_viewer", false));
        assert!(!empty_block.contains("key ="));
        assert!(empty_block.contains("placement = \"tab_viewer\""));

        let disabled_block = render_init_block(&test_opts(tmp.path(), "false", "right", false));
        assert!(disabled_block.contains("key = false,"));

        let custom_block = render_init_block(&test_opts(tmp.path(), "ctrl+shift+r", "right", false));
        assert!(custom_block.contains("key = \"ctrl+shift+r\","));
    }

    #[test]
    fn resolve_rex_config_dir_handles_rex_config_xdg_windows_appdata_and_unix_home() {
        let tmp = tempdir().unwrap();
        let existing_dir = tmp.path().join("custom-rex-dir");
        fs::create_dir_all(&existing_dir).unwrap();
        let existing_file = existing_dir.join("init.lua");
        fs::write(&existing_file, "-- config\n").unwrap();

        assert_eq!(
            resolve_rex_config_dir(
                Some(existing_dir.as_os_str().to_owned()),
                Some(OsString::from("/xdg")),
                Some(OsString::from("C:\\AppData")),
                Some(OsString::from("/home/u")),
                true,
            )
            .unwrap(),
            existing_dir
        );
        assert_eq!(
            resolve_rex_config_dir(
                Some(existing_file.as_os_str().to_owned()),
                Some(OsString::from("/xdg")),
                None,
                Some(OsString::from("/home/u")),
                false,
            )
            .unwrap(),
            existing_dir
        );
        assert_eq!(
            resolve_rex_config_dir(
                Some(OsString::from("/custom/rex/init.lua")),
                Some(OsString::from("/xdg")),
                None,
                Some(OsString::from("/home/u")),
                false,
            )
            .unwrap(),
            PathBuf::from("/custom/rex")
        );
        assert_eq!(
            resolve_rex_config_dir(
                Some(OsString::from("/custom/rex-dir")),
                Some(OsString::from("/xdg")),
                None,
                Some(OsString::from("/home/u")),
                false,
            )
            .unwrap(),
            PathBuf::from("/custom/rex-dir")
        );
        assert_eq!(
            resolve_rex_config_dir(
                Some(OsString::new()),
                Some(OsString::from("/xdg")),
                Some(OsString::from("C:\\AppData")),
                Some(OsString::from("/home/u")),
                true,
            )
            .unwrap(),
            PathBuf::from("/xdg/rex")
        );
        assert_eq!(
            resolve_rex_config_dir(
                None,
                None,
                Some(OsString::from("C:\\Users\\u\\AppData\\Roaming")),
                Some(OsString::from("C:\\Users\\u")),
                true,
            )
            .unwrap(),
            PathBuf::from("C:\\Users\\u\\AppData\\Roaming").join("rex")
        );
        assert_eq!(
            resolve_rex_config_dir(
                None,
                None,
                Some(OsString::from("/ignored-on-unix")),
                Some(OsString::from("/home/u")),
                false,
            )
            .unwrap(),
            PathBuf::from("/home/u/.config/rex")
        );
        assert!(resolve_rex_config_dir(None, None, None, None, false).is_err());
    }

    #[test]
    fn plugin_only_skips_init_lua_in_real_and_dry_run() {
        let tmp = tempdir().unwrap();
        let rex_dir = tmp.path().join("rex");
        fs::create_dir_all(&rex_dir).unwrap();
        let original_init = "-- managed by nix\n";
        fs::write(rex_dir.join("init.lua"), original_init).unwrap();

        let mut dry_opts = test_opts(tmp.path(), "auto", "right", true);
        dry_opts.plugin_only = true;
        let dry_summary = install_rex(&dry_opts).unwrap();
        assert_eq!(dry_summary.len(), 4);
        assert!(!dry_summary.iter().any(|s| s.contains("init.lua")));

        let mut opts = test_opts(tmp.path(), "auto", "right", false);
        opts.plugin_only = true;
        let summary = install_rex(&opts).unwrap();
        assert_eq!(summary.len(), 4);
        assert!(!summary.iter().any(|s| s.contains("init.lua")));
        assert_eq!(
            fs::read_to_string(rex_dir.join("init.lua")).unwrap(),
            original_init
        );
        assert!(rex_dir.join("rex_scope.lua").exists());
        assert!(rex_dir.join("rex_scope_inbox.lua").exists());
        assert!(rex_dir.join("rex-scope-watch.lua").exists());
        assert!(tmp.path().join("skills/rex-scope/SKILL.md").exists());
    }

    #[test]
    fn render_init_block_uses_home_env_for_home_relative_binary_paths() {
        let tmp = tempdir().unwrap();
        let home = Path::new("/Users/alice");

        let mut home_opts = test_opts(tmp.path(), "auto", "right", false);
        home_opts.binary_path = "/Users/alice/.cargo/bin/rex-scope".into();
        let home_block = render_init_block_with_home(&home_opts, Some(home));
        assert!(
            home_block.contains(r#"binary = os.getenv("HOME") .. "/.cargo/bin/rex-scope","#),
            "{home_block}"
        );

        let mut system_opts = test_opts(tmp.path(), "auto", "right", false);
        system_opts.binary_path = "/usr/local/bin/rex-scope".into();
        let system_block = render_init_block_with_home(&system_opts, Some(home));
        assert!(
            system_block.contains(r#"binary = "/usr/local/bin/rex-scope","#),
            "{system_block}"
        );

        let mut bare_opts = test_opts(tmp.path(), "auto", "right", false);
        bare_opts.binary_path = "rex-scope".into();
        let bare_block = render_init_block_with_home(&bare_opts, Some(home));
        assert!(bare_block.contains(r#"binary = "rex-scope","#), "{bare_block}");
    }

    #[cfg(unix)]
    #[test]
    fn normalize_mise_binary_maps_versioned_installs_to_global_or_latest_symlink() {
        use std::os::unix::fs::symlink;

        let tmp = tempdir().unwrap();
        let tool_dir = tmp.path().join(".local/share/mise/installs/rex-scope");
        let v1 = tool_dir.join("1.2.0/bin");
        let v2 = tool_dir.join("1.3.0/bin");
        fs::create_dir_all(&v1).unwrap();
        fs::create_dir_all(&v2).unwrap();
        let bin_v1 = v1.join("rex-scope");
        let bin_v2 = v2.join("rex-scope");
        fs::write(&bin_v1, "v1").unwrap();
        fs::write(&bin_v2, "v2").unwrap();

        // When only `latest` points to 1.2.0, versioned path resolves to `latest`.
        symlink(tool_dir.join("1.2.0"), tool_dir.join("latest")).unwrap();
        assert_eq!(
            normalize_mise_binary(&bin_v1),
            tool_dir.join("latest/bin/rex-scope")
        );
        // Different version (1.3.0) does not match `latest` -> stays unchanged.
        assert_eq!(normalize_mise_binary(&bin_v2), bin_v2);

        // When `global` also points to 1.2.0, `global` takes priority.
        symlink(tool_dir.join("1.2.0"), tool_dir.join("global")).unwrap();
        assert_eq!(
            normalize_mise_binary(&bin_v1),
            tool_dir.join("global/bin/rex-scope")
        );

        // Non-mise path is untouched.
        let regular = tmp.path().join("bin/rex-scope");
        assert_eq!(normalize_mise_binary(&regular), regular);
    }
}
