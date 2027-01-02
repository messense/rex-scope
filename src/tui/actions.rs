use super::{App, Overlay};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, clap::Subcommand, Serialize, Deserialize)]
pub enum Action {
    /// Open the list of threads
    Threads,
    /// Show or hide inline threads
    ToggleThreads,
    /// Show or hide agent notes
    ToggleNotes,
    /// Go to a file or symbol
    Open {
        #[arg(long, allow_hyphen_values = true)]
        file: String,
        #[arg(long, allow_hyphen_values = true)]
        symbol: Option<String>,
    },
}

impl App {
    pub(super) fn open_threads(&mut self) {
        self.overlay = Overlay::Threads {
            selected: 0,
            scroll: 0,
        };
    }

    #[cfg(any(unix, test))]
    pub(super) fn apply_action(&mut self, action: Action) -> Result<&'static str> {
        let leaving = self.should_quit
            || self.pending_editor_launch.is_some()
            || self.pending_checkout.is_some()
            || matches!(self.overlay, Overlay::Preview { edit: Some(_), .. });
        // Going somewhere else closes what is open, and keeps a comment that was being written.
        let busy = !matches!(action, Action::Open { .. })
            && (self.composer.is_some()
                || self.rounds.is_some()
                || self.checkout.is_some()
                || self.repo_search.is_some()
                || self.preview.is_some()
                || !matches!(self.overlay, Overlay::None)
                || self.nav.draft.is_some()
                || self.goto_line.is_some()
                || self.pending_g
                || self.gutter_dragging
                || self.display.drag.is_some());
        if leaving || busy {
            bail!("Return to the main Scope review before using this action");
        }
        Ok(match action {
            Action::Open { file, symbol } => {
                self.open_target(&file, symbol.as_deref());
                "Opened"
            }
            Action::Threads => {
                self.open_threads();
                "Threads opened"
            }
            Action::ToggleThreads => {
                self.toggle_inline_threads();
                if self.inline_threads.hidden {
                    "Inline threads hidden"
                } else {
                    "Inline threads visible"
                }
            }
            Action::ToggleNotes => {
                if !self.toggle_agent_notes() {
                    bail!("No agent notes in this scope");
                }
                if self.guidance.visible {
                    "Agent notes visible"
                } else {
                    "Agent notes hidden"
                }
            }
        })
    }
}

#[cfg(not(unix))]
pub fn request(_: &str, _: Action) -> Result<String> {
    bail!("Live Rex actions require a local Unix session")
}

#[cfg(unix)]
pub(super) use local::Listener;
#[cfg(unix)]
pub use local::request;

#[cfg(unix)]
mod local {
    use super::*;
    use anyhow::{Context, ensure};
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::io::{ErrorKind, Read, Write};
    use std::net::Shutdown;
    use std::os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    };
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    fn directory() -> Result<PathBuf> {
        let home = std::env::var_os("HOME").context("Missing HOME")?;
        let dir = PathBuf::from(home).join(".rex-scope-ipc");
        ensure!(dir.is_absolute(), "Expected absolute HOME");
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e.into()),
            _ => {}
        }
        let meta = dir.symlink_metadata()?;
        ensure!(
            meta.is_dir() && meta.permissions().mode() & 0o077 == 0,
            "Expected private Scope action directory"
        );
        Ok(dir)
    }

    fn prefix(block: &str) -> Result<String> {
        ensure!(!block.trim().is_empty(), "Focus a Scope review first");
        Ok(format!(
            "{:.24}-",
            hex::encode(Sha256::digest(block.as_bytes()))
        ))
    }

    pub(crate) struct Listener {
        socket: UnixListener,
        _dir: tempfile::TempDir,
    }

    impl Listener {
        pub(crate) fn start() -> Option<Self> {
            let block = std::env::var("REX_BLOCK").ok()?;
            Self::bind(&directory().ok()?, &block).ok()
        }

        fn bind(root: &Path, block: &str) -> Result<Self> {
            let dir = tempfile::Builder::new()
                .prefix(&prefix(block)?)
                .tempdir_in(root)?;
            let socket = UnixListener::bind(dir.path().join("s"))?;
            socket.set_nonblocking(true)?;
            Ok(Self { socket, _dir: dir })
        }

        pub(crate) fn poll(&self, app: &mut App) -> bool {
            let Ok((mut stream, _)) = self.socket.accept() else {
                return false;
            };
            if let Ok(action) = receive(&mut stream) {
                let reply = match app.apply_action(action) {
                    Ok(status) => format!("ok {status}"),
                    Err(error) => error.to_string(),
                };
                let _ = stream.write_all(reply.as_bytes());
                return true;
            }
            false
        }
    }

    const READY: &[u8] = b"scope/2";
    fn receive(stream: &mut UnixStream) -> Result<Action> {
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_millis(200)))?;
        stream.set_write_timeout(Some(Duration::from_millis(200)))?;
        stream.write_all(READY)?;
        let mut request = Vec::new();
        stream.take(64 * 1024).read_to_end(&mut request)?;
        Ok(serde_json::from_slice(&request)?)
    }

    fn connect(root: &Path, block: &str) -> Result<UnixStream> {
        let prefix = prefix(block)?;
        let mut found = None;
        for item in fs::read_dir(root)? {
            let entry = item?;
            if !entry.file_name().to_string_lossy().starts_with(&prefix) {
                continue;
            }
            match UnixStream::connect(entry.path().join("s")) {
                Ok(stream) => {
                    ensure!(
                        found.is_none(),
                        "Multiple Scope reviews in this block. Close the extra instance first"
                    );
                    found = Some(stream);
                }
                Err(e)
                    if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {}
                Err(e) => return Err(e.into()),
            }
        }
        found.context(
            "No live Scope review in this block. Focus a local review running the updated binary",
        )
    }

    pub fn request(block: &str, action: Action) -> Result<String> {
        exchange(connect(&directory()?, block)?, action)
    }

    fn exchange(mut stream: UnixStream, action: Action) -> Result<String> {
        stream.set_read_timeout(Some(Duration::from_secs(1)))?;
        stream.set_write_timeout(Some(Duration::from_secs(1)))?;
        // A paused TUI (e.g. external editor) must never replay a timed-out toggle.
        let mut ready = [0; READY.len()];
        stream
            .read_exact(&mut ready)
            .context("Scope is busy or unavailable")?;
        ensure!(ready == READY, "Incompatible Scope version");
        stream.write_all(&serde_json::to_vec(&action)?)?;
        stream.shutdown(Shutdown::Write)?;
        let mut reply = String::new();
        stream
            .take(256)
            .read_to_string(&mut reply)
            .context("Check Scope before retrying the action")?;
        ensure!(!reply.is_empty(), "Scope disconnected");
        match reply.strip_prefix("ok ") {
            Some(status) => Ok(status.to_owned()),
            None => bail!("{reply}"),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn only_a_unique_live_block_can_receive_an_action() {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path();
            let first = Listener::bind(dir, "block:first").unwrap();
            let _other = Listener::bind(dir, "block:other").unwrap();
            assert!(connect(dir, "").is_err());
            assert!(connect(dir, "block:missing").is_err());
            let second = Listener::bind(dir, "block:first").unwrap();
            let err = connect(dir, "block:first").unwrap_err();
            assert!(err.to_string().contains("Multiple"));
            for listener in [&first, &second] {
                let (mut stream, _) = listener.socket.accept().unwrap();
                assert!(receive(&mut stream).is_err());
            }
            drop(second);
            let stale = dir.join(format!("{}stale", prefix("block:first").unwrap()));
            fs::create_dir(&stale).unwrap();
            drop(UnixListener::bind(stale.join("s")).unwrap());
            // A process another test is spawning holds a copy of the socket until it execs.
            while UnixStream::connect(stale.join("s")).is_ok() {
                std::thread::yield_now();
            }

            let client = connect(dir, "block:first").unwrap();
            let (mut stream, _) = first.socket.accept().unwrap();
            let worker = std::thread::spawn(move || exchange(client, Action::ToggleNotes));
            assert!(matches!(receive(&mut stream), Ok(Action::ToggleNotes)));
            stream.write_all(b"ok Agent notes visible").unwrap();
            drop(stream);
            assert_eq!(worker.join().unwrap().unwrap(), "Agent notes visible");
            drop(first);
            assert!(connect(dir, "block:first").is_err());
        }

        #[test]
        fn no_command_is_sent_before_a_compatible_handshake() {
            let (client, mut server) = UnixStream::pair().unwrap();
            server.write_all(b"scope/0").unwrap();
            assert!(exchange(client, Action::Threads).is_err());
            assert_eq!(server.read(&mut [0; 32]).unwrap(), 0);
        }

        #[test]
        fn open_action_round_trips_over_ipc_with_symbol() {
            let (client, mut server) = UnixStream::pair().unwrap();
            let sent = Action::Open {
                file: "-leading.rs".into(),
                symbol: Some("-heading".into()),
            };
            let worker = std::thread::spawn(move || exchange(client, sent));
            assert!(matches!(
                receive(&mut server),
                Ok(Action::Open { file, symbol }) if file == "-leading.rs" && symbol.as_deref() == Some("-heading")
            ));
            server.write_all(b"ok Opened").unwrap();
            drop(server);
            assert_eq!(worker.join().unwrap().unwrap(), "Opened");
        }
    }
}
