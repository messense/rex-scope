use crate::model::VcsKind;
use crate::rex::RexClient;
use crate::vcs::RepoContext;
use notify::event::{AccessKind, AccessMode};
use notify::{Config, Event, EventKind, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const THEME_CHECK_INTERVAL: Duration = Duration::from_secs(2);

pub(super) fn should_ignore_watch_path(path: &Path) -> bool {
    for comp in path.components() {
        let name = comp.as_os_str().to_string_lossy();
        if matches!(name.as_ref(), ".git" | ".jj" | ".DS_Store") {
            return true;
        }
    }
    if let Some(name) = path.file_name().and_then(|n| n.to_str())
        && (name.starts_with(".tmp-")
            || name.starts_with(".rex-scope-")
            || name.ends_with(".swp")
            || name.ends_with(".swo")
            || name.ends_with(".swx")
            || name.ends_with('~')
            || name.starts_with(".#")
            || (name.starts_with('#') && name.ends_with('#'))
            || name == "4913")
    {
        return true;
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WatchKind {
    Repo,
    State,
}

fn is_change(kind: EventKind) -> bool {
    match kind {
        EventKind::Access(access) => access == AccessKind::Close(AccessMode::Write),
        _ => true,
    }
}

// Keep the index check enabled so tracked files matching ignore rules still reload.
fn all_git_ignored(root: &Path, paths: &HashSet<PathBuf>) -> io::Result<bool> {
    let mut git = Command::new("git")
        .current_dir(root)
        .args(["check-ignore", "--stdin", "-z"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = io::BufWriter::new(git.stdin.take().unwrap());
    // Git can fill the output pipe before it finishes reading a large batch.
    std::thread::scope(|scope| {
        let writer = scope.spawn(move || {
            for path in paths {
                stdin.write_all(path.as_os_str().as_encoded_bytes())?;
                stdin.write_all(&[0])?;
            }
            stdin.flush()
        });
        let output = git.wait_with_output()?;
        writer.join().unwrap()?;
        Ok(output.status.success()
            && output.stdout.iter().filter(|&&b| b == 0).count() == paths.len())
    })
}

#[derive(Default)]
struct Changes {
    paths: HashSet<PathBuf>,
    state: bool,
    rescan: bool,
}

impl Changes {
    fn add(&mut self, event: Event, repo: &RepoContext, state_dir: Option<&Path>) {
        self.rescan |= event.need_rescan();
        for path in event.paths {
            if state_dir.is_some_and(|dir| path.starts_with(dir)) {
                let ignore = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| name.starts_with(".resume-") || name.starts_with(".tmp-"));
                if !ignore {
                    self.state = true;
                }
                continue;
            }
            let relative = path.strip_prefix(&repo.root).unwrap_or(&path);
            if should_ignore_watch_path(relative) {
                continue;
            }
            if repo.vcs == VcsKind::Jj
                && relative
                    .components()
                    .any(|p| matches!(p.as_os_str().to_str(), Some("target" | "node_modules")))
            {
                continue;
            }
            self.paths.insert(path);
        }
    }

    fn kind(&self, repo: &RepoContext) -> Option<WatchKind> {
        let state = self.state.then_some(WatchKind::State);
        if self.rescan {
            return Some(WatchKind::Repo);
        }
        if self.paths.is_empty() {
            return state;
        }
        if repo.vcs == VcsKind::Git && all_git_ignored(&repo.root, &self.paths).unwrap_or(false) {
            return state;
        }
        Some(WatchKind::Repo)
    }
}

fn palette_fingerprint(reply: &str) -> Option<&str> {
    // What follows the palette is the text on the screen.
    reply.rsplit_once("\x1b]4;").map(|(palette, _)| palette)
}

/// Reports when Rex gives this pane other colors, such as after a light or dark switch.
///
/// Terminals can announce that with mode 2031, but crossterm 0.29 swallows every key after the
/// announcement (crossterm-rs/crossterm#1104), and Rex has no event for it. So compare palettes.
pub(super) fn start_theme_watcher(rex: RexClient, block: String) -> mpsc::Receiver<()> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut last = None;
        loop {
            if let Ok(reply) = rex.query_terminal_palette(&block)
                && let Some(palette) = palette_fingerprint(&reply)
                && last.as_deref() != Some(palette)
                && last.replace(palette.to_owned()).is_some()
                && tx.send(()).is_err()
            {
                break;
            }
            std::thread::sleep(THEME_CHECK_INTERVAL);
        }
    });
    rx
}

pub(super) fn start_fs_watcher(
    repo: &RepoContext,
    state_dir: Option<&Path>,
) -> Option<(RecommendedWatcher, mpsc::Receiver<WatchKind>)> {
    let (raw_tx, raw_rx) = mpsc::channel();
    let (ui_tx, ui_rx) = mpsc::channel();
    let mut watcher = RecommendedWatcher::new(
        move |res: notify::Result<Event>| {
            if let Ok(event) = res
                && (event.need_rescan() || is_change(event.kind))
            {
                let _ = raw_tx.send(event);
            }
        },
        Config::default().with_event_kinds(EventKindMask::CORE | EventKindMask::ACCESS_CLOSE),
    )
    .ok()?;

    let _ = watcher.watch(&repo.root, RecursiveMode::Recursive);
    if let Some(dir) = state_dir
        && dir.exists()
    {
        let _ = watcher.watch(dir, RecursiveMode::Recursive);
    }

    let repo = repo.clone();
    let state_dir = state_dir.map(Path::to_path_buf);
    std::thread::spawn(move || {
        while let Ok(first) = raw_rx.recv() {
            let mut changes = Changes::default();
            changes.add(first, &repo, state_dir.as_deref());
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(1)
                && let Ok(next) = raw_rx.recv_timeout(Duration::from_millis(250))
            {
                changes.add(next, &repo, state_dir.as_deref());
            }
            if let Some(kind) = changes.kind(&repo)
                && ui_tx.send(kind).is_err()
            {
                break;
            }
        }
    });

    Some((watcher, ui_rx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::ModifyKind;

    #[test]
    fn reading_files_cannot_trigger_another_reload() {
        for access in [
            AccessKind::Open(AccessMode::Any),
            AccessKind::Read,
            AccessKind::Close(AccessMode::Read),
        ] {
            assert!(!is_change(EventKind::Access(access)));
        }
        assert!(is_change(EventKind::Access(AccessKind::Close(
            AccessMode::Write
        ))));
        assert!(is_change(EventKind::Modify(ModifyKind::Any)));
    }

    #[test]
    fn git_ignores_build_noise_without_losing_state_or_source_changes() {
        let dir = tempfile::tempdir().unwrap();
        let repo = RepoContext {
            root: dir.path().canonicalize().unwrap(),
            vcs: VcsKind::Git,
            default_branch: None,
        };
        let git = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .current_dir(&repo.root)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        git(&["init", "-q"]);
        std::fs::write(repo.root.join(".gitignore"), "build/\n*.lock\n").unwrap();
        std::fs::write(repo.root.join("Cargo.lock"), "tracked").unwrap();
        git(&["add", "-f", "Cargo.lock"]);
        let state = repo.root.join("state");
        let change = |path: &str| Event::new(EventKind::Any).add_path(repo.root.join(path));
        let mut changes = Changes::default();
        changes.add(change("build/build log"), &repo, Some(&state));
        changes.add(change("build/cache"), &repo, Some(&state));
        assert_eq!(changes.kind(&repo), None);
        changes.add(change("state/.resume-rev_1.json"), &repo, Some(&state));
        changes.add(change("state/.tmp-prefs-1-0"), &repo, Some(&state));
        assert_eq!(changes.kind(&repo), None);
        changes.add(change("state/review.json"), &repo, Some(&state));
        assert_eq!(changes.kind(&repo), Some(WatchKind::State));
        changes.add(change("Cargo.lock"), &repo, Some(&state));
        assert_eq!(changes.kind(&repo), Some(WatchKind::Repo));
        changes.paths.remove(&repo.root.join("Cargo.lock"));
        changes.add(change("new.rs"), &repo, Some(&state));
        assert_eq!(changes.kind(&repo), Some(WatchKind::Repo));
    }

    #[test]
    fn palette_fingerprint_ignores_screen_text_after_osc4() {
        let dark = "\x1b]11;rgb:0000/0000/0000\x1b\\\x1b]4;0;rgb:1111/1111/1111\x1b\\\x1b]4;255;rgb:eeee/eeee/eeee\x1b\\screen A";
        let dark_different_screen =
            "\x1b]11;rgb:0000/0000/0000\x1b\\\x1b]4;0;rgb:1111/1111/1111\x1b\\\x1b]4;255;rgb:eeee/eeee/eeee\x1b\\screen B";
        let light = "\x1b]11;rgb:ffff/ffff/ffff\x1b\\\x1b]4;0;rgb:1111/1111/1111\x1b\\\x1b]4;255;rgb:eeee/eeee/eeee\x1b\\screen B";
        assert_eq!(palette_fingerprint(dark), palette_fingerprint(dark_different_screen));
        assert_ne!(palette_fingerprint(dark), palette_fingerprint(light));
        assert_eq!(palette_fingerprint("no osc palette"), None);
    }
}
