use crate::tui::actions::{self, Action};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

pub const API_REVISION: u64 = 77;
pub const CREATOR_NAME: &str = "app.messense.rex-scope";
pub const FLAVOR_SHORT: &str = "review";
pub const FLAVOR_FULL: &str = "app.messense.rex-scope.review";

/// Parses `REX_PLUGIN_PIPES="<in_fd>,<out_fd>"`.
pub fn parse_plugin_pipes(raw: &str) -> Result<(i32, i32)> {
    let trimmed = raw.trim();
    let (in_str, out_str) = trimmed
        .split_once(',')
        .ok_or_else(|| anyhow!("REX_PLUGIN_PIPES must be formatted as '<in_fd>,<out_fd>'"))?;
    let in_fd: i32 = in_str
        .trim()
        .parse()
        .context("invalid input fd in REX_PLUGIN_PIPES")?;
    let out_fd: i32 = out_str
        .trim()
        .parse()
        .context("invalid output fd in REX_PLUGIN_PIPES")?;
    if in_fd < 0 || out_fd < 0 {
        bail!("REX_PLUGIN_PIPES file descriptors must be non-negative");
    }
    Ok((in_fd, out_fd))
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockOptions {
    pub cwd: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub transient: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockRecord {
    pub block_id: String,
    pub session_id: Option<String>,
    pub cwd: String,
    pub args: Vec<String>,
    pub transient: bool,
}

#[derive(Debug, Deserialize)]
struct CreateOrRestoreParams {
    block_id: String,
    #[serde(default)]
    session_id: Option<String>,
    flavor: String,
    options: BlockOptions,
}

#[derive(Debug, Deserialize)]
struct OpenParams {
    block_id: String,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    cols: Option<u16>,
    #[serde(default)]
    rows: Option<u16>,
}

#[derive(Debug, Deserialize)]
struct ResizeParams {
    block_id: String,
    cols: u16,
    rows: u16,
}

#[derive(Debug, Deserialize)]
struct InputParams {
    block_id: String,
    data: String,
}

#[derive(Debug, Deserialize)]
struct BlockIdParams {
    block_id: String,
}

#[derive(Debug, Deserialize)]
struct BlockCallParams {
    block_id: String,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopeActionParams {
    #[serde(default)]
    block_id: Option<String>,
    action: String,
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    symbol: Option<String>,
}

#[derive(Debug, Serialize)]
struct RpcErrorBody {
    code: &'static str,
    message: String,
}

pub fn welcome_payload() -> Value {
    json!({
        "type": "welcome",
        "api_revision": API_REVISION,
        "creator": {
            "name": CREATOR_NAME,
            "flavors": [
                {
                    "name": FLAVOR_SHORT,
                    "flavor": FLAVOR_FULL,
                    "ui": ["terminal"],
                    "options_schema": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["cwd"],
                        "properties": {
                            "cwd": { "type": "string", "minLength": 1 },
                            "args": {
                                "type": "array",
                                "items": { "type": "string" }
                            },
                            "transient": { "type": "boolean" }
                        }
                    }
                }
            ],
            "api": {
                "methods": {
                    "scope_context": {
                        "params_schema": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["block_id"],
                            "properties": {
                                "block_id": { "type": "string", "minLength": 1 }
                            }
                        }
                    },
                    "scope_action": {
                        "params_schema": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["block_id", "action"],
                            "properties": {
                                "block_id": { "type": "string", "minLength": 1 },
                                "action": {
                                    "type": "string",
                                    "enum": ["threads", "toggle-threads", "toggle-notes", "open"]
                                },
                                "file": { "type": "string" },
                                "symbol": { "type": "string" }
                            }
                        }
                    }
                }
            }
        }
    })
}

pub fn parse_scope_action(action: &str, file: Option<String>, symbol: Option<String>) -> Result<Action> {
    match action.trim() {
        "threads" => Ok(Action::Threads),
        "toggle-threads" => Ok(Action::ToggleThreads),
        "toggle-notes" => Ok(Action::ToggleNotes),
        "open" => {
            let file = file
                .map(|f| f.trim().to_string())
                .filter(|f| !f.is_empty())
                .ok_or_else(|| anyhow!("scope_action 'open' requires a non-empty 'file'"))?;
            let symbol = symbol
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            Ok(Action::Open { file, symbol })
        }
        other => bail!("unknown scope_action '{other}'"),
    }
}

fn is_known_flavor(flavor: &str) -> bool {
    flavor == FLAVOR_SHORT || flavor == FLAVOR_FULL
}

fn validate_block_cwd(cwd: &str) -> Result<()> {
    let trimmed = cwd.trim();
    if trimmed.is_empty() {
        bail!("block option 'cwd' must not be empty");
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        bail!("block option 'cwd' must be an absolute path: {trimmed}");
    }
    if !path.is_dir() {
        bail!("block option 'cwd' must be an existing directory: {trimmed}");
    }
    Ok(())
}

type ActionDispatcher = Box<dyn Fn(&str, Action) -> Result<String> + Send + Sync>;

pub struct PluginHost {
    no_resume: bool,
    handshake_done: bool,
    blocks: HashMap<String, BlockRecord>,
    dispatcher: ActionDispatcher,
    #[cfg(unix)]
    ptys: HashMap<String, unix_pty::PtyHandle>,
}

impl PluginHost {
    pub fn new(no_resume: bool) -> Self {
        Self::with_dispatcher(no_resume, Box::new(actions::request))
    }

    pub fn with_dispatcher(no_resume: bool, dispatcher: ActionDispatcher) -> Self {
        Self {
            no_resume,
            handshake_done: false,
            blocks: HashMap::new(),
            dispatcher,
            #[cfg(unix)]
            ptys: HashMap::new(),
        }
    }

    pub fn handle_line(
        &mut self,
        line: &str,
        event_sink: Option<&Arc<Mutex<Box<dyn Write + Send>>>>,
    ) -> Option<Value> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                return Some(json!({
                    "error": RpcErrorBody {
                        code: "parse_error",
                        message: format!("invalid JSON: {err}"),
                    }
                }));
            }
        };

        let id = msg.get("id").cloned();
        let msg_type = msg.get("type").and_then(Value::as_str);
        let method = msg.get("method").and_then(Value::as_str);

        if msg_type == Some("hello") || method == Some("hello") {
            let rev = msg
                .get("api_revision")
                .or_else(|| msg.get("params").and_then(|p| p.get("api_revision")))
                .and_then(Value::as_u64);
            if let Some(r) = rev
                && r != API_REVISION
            {
                let err = RpcErrorBody {
                    code: "unsupported_revision",
                    message: format!(
                        "unsupported api_revision {r} (expected {API_REVISION})"
                    ),
                };
                return Some(match id {
                    Some(req_id) => json!({ "id": req_id, "error": err }),
                    None => json!({ "type": "error", "error": err }),
                });
            }
            self.handshake_done = true;
            let welcome = welcome_payload();
            return Some(match id {
                Some(req_id) => json!({ "id": req_id, "result": welcome }),
                None => welcome,
            });
        }

        let Some(method_name) = method else {
            let err = RpcErrorBody {
                code: "invalid_request",
                message: "missing 'method' field".to_string(),
            };
            return Some(match id {
                Some(req_id) => json!({ "id": req_id, "error": err }),
                None => json!({ "type": "error", "error": err }),
            });
        };

        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
        let outcome = self.dispatch_method(method_name, params, event_sink);
        id.map(|req_id| match outcome {
            Ok(result) => json!({ "id": req_id, "result": result }),
            Err((code, message)) => json!({
                "id": req_id,
                "error": RpcErrorBody { code, message }
            }),
        })
    }

    fn dispatch_method(
        &mut self,
        method: &str,
        params: Value,
        event_sink: Option<&Arc<Mutex<Box<dyn Write + Send>>>>,
    ) -> std::result::Result<Value, (&'static str, String)> {
        match method {
            "block.create" => self.handle_create_or_restore(params, false),
            "block.restore" => self.handle_create_or_restore(params, true),
            "block.open" => self.handle_open(params, event_sink),
            "block.close" => self.handle_close(params),
            "block.resize" => self.handle_resize(params),
            "block.input" => self.handle_input(params),
            "block.call" => {
                let req: BlockCallParams = serde_json::from_value(params)
                    .map_err(|e| ("invalid_params", format!("invalid block.call params: {e}")))?;
                self.dispatch_creator_rpc(&req.method, Some(&req.block_id), req.params)
            }
            "scope_context" | "scope_action" => {
                let block_id = params
                    .get("block_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                self.dispatch_creator_rpc(method, block_id.as_deref(), params)
            }
            other => Err(("method_not_found", format!("unknown method '{other}'"))),
        }
    }

    fn handle_create_or_restore(
        &mut self,
        params: Value,
        is_restore: bool,
    ) -> std::result::Result<Value, (&'static str, String)> {
        let req: CreateOrRestoreParams = serde_json::from_value(params)
            .map_err(|e| ("invalid_params", format!("invalid block options: {e}")))?;

        if req.block_id.trim().is_empty() {
            return Err(("invalid_params", "block_id must not be empty".to_string()));
        }
        if !is_known_flavor(&req.flavor) {
            return Err((
                "unknown_flavor",
                format!("unsupported flavor '{}'", req.flavor),
            ));
        }

        if is_restore {
            if self.no_resume {
                return Err((
                    "restore_rejected",
                    "block restore disabled via --no-resume".to_string(),
                ));
            }
            if req.options.transient {
                return Err((
                    "restore_rejected",
                    "transient blocks cannot be restored".to_string(),
                ));
            }
            if req.options.args.iter().any(|a| a == "--no-persist") {
                return Err((
                    "restore_rejected",
                    "--no-persist blocks cannot be restored".to_string(),
                ));
            }
        }

        validate_block_cwd(&req.options.cwd)
            .map_err(|e| ("invalid_params", e.to_string()))?;

        let record = BlockRecord {
            block_id: req.block_id.clone(),
            session_id: req.session_id,
            cwd: req.options.cwd.clone(),
            args: req.options.args,
            transient: req.options.transient,
        };
        self.blocks.insert(req.block_id.clone(), record);

        Ok(json!({
            "block_id": req.block_id,
            "flavor": FLAVOR_FULL,
            "cwd": req.options.cwd,
        }))
    }

    fn dispatch_creator_rpc(
        &self,
        method: &str,
        block_id_override: Option<&str>,
        params: Value,
    ) -> std::result::Result<Value, (&'static str, String)> {
        match method {
            "scope_context" => {
                let block_id = block_id_override
                    .or_else(|| params.get("block_id").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ("invalid_params", "scope_context requires block_id".to_string())
                    })?;
                let record = self.blocks.get(block_id).ok_or_else(|| {
                    ("not_found", format!("unknown Scope block '{block_id}'"))
                })?;
                Ok(json!({
                    "view": "review",
                    "cwd": record.cwd,
                    "block_id": record.block_id,
                }))
            }
            "scope_action" => {
                let req: ScopeActionParams = serde_json::from_value(params)
                    .map_err(|e| ("invalid_params", format!("invalid scope_action params: {e}")))?;
                let block_id = block_id_override
                    .or(req.block_id.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ("invalid_params", "scope_action requires block_id".to_string())
                    })?;
                let action = parse_scope_action(&req.action, req.file, req.symbol)
                    .map_err(|e| ("invalid_params", e.to_string()))?;
                let status = (self.dispatcher)(block_id, action)
                    .map_err(|e| ("action_failed", e.to_string()))?;
                Ok(json!({
                    "block_id": block_id,
                    "status": status,
                }))
            }
            other => Err(("method_not_found", format!("unknown RPC method '{other}'"))),
        }
    }

    #[cfg(unix)]
    fn handle_open(
        &mut self,
        params: Value,
        event_sink: Option<&Arc<Mutex<Box<dyn Write + Send>>>>,
    ) -> std::result::Result<Value, (&'static str, String)> {
        let req: OpenParams = serde_json::from_value(params)
            .map_err(|e| ("invalid_params", format!("invalid block.open params: {e}")))?;
        let record = self
            .blocks
            .get_mut(&req.block_id)
            .ok_or_else(|| ("not_found", format!("unknown Scope block '{}'", req.block_id)))?;
        if let Some(sid) = req.session_id.filter(|s| !s.trim().is_empty()) {
            record.session_id = Some(sid);
        }
        let record_snapshot = record.clone();

        if self.ptys.contains_key(&req.block_id) {
            return Ok(json!({ "block_id": req.block_id, "opened": true }));
        }

        let handle = unix_pty::spawn_scope_pty(
            &record_snapshot,
            req.cols.unwrap_or(100),
            req.rows.unwrap_or(30),
            event_sink.cloned(),
        )
        .map_err(|e| ("open_failed", e.to_string()))?;
        self.ptys.insert(req.block_id.clone(), handle);
        Ok(json!({ "block_id": req.block_id, "opened": true }))
    }

    #[cfg(not(unix))]
    fn handle_open(
        &mut self,
        params: Value,
        _event_sink: Option<&Arc<Mutex<Box<dyn Write + Send>>>>,
    ) -> std::result::Result<Value, (&'static str, String)> {
        let _req: OpenParams = serde_json::from_value(params)
            .map_err(|e| ("invalid_params", format!("invalid block.open params: {e}")))?;
        Err((
            "unsupported_platform",
            "external block PTY bridge requires Unix".to_string(),
        ))
    }

    fn handle_close(&mut self, params: Value) -> std::result::Result<Value, (&'static str, String)> {
        let req: BlockIdParams = serde_json::from_value(params)
            .map_err(|e| ("invalid_params", format!("invalid block.close params: {e}")))?;
        #[cfg(unix)]
        if let Some(mut handle) = self.ptys.remove(&req.block_id) {
            handle.close();
        }
        self.blocks.remove(&req.block_id);
        Ok(json!({ "block_id": req.block_id, "closed": true }))
    }

    #[cfg(unix)]
    fn handle_resize(
        &mut self,
        params: Value,
    ) -> std::result::Result<Value, (&'static str, String)> {
        let req: ResizeParams = serde_json::from_value(params)
            .map_err(|e| ("invalid_params", format!("invalid block.resize params: {e}")))?;
        let handle = self
            .ptys
            .get(&req.block_id)
            .ok_or_else(|| ("not_found", format!("block '{}' is not open", req.block_id)))?;
        handle
            .resize(req.cols, req.rows)
            .map_err(|e| ("resize_failed", e.to_string()))?;
        Ok(json!({ "block_id": req.block_id }))
    }

    #[cfg(not(unix))]
    fn handle_resize(
        &mut self,
        params: Value,
    ) -> std::result::Result<Value, (&'static str, String)> {
        let _req: ResizeParams = serde_json::from_value(params)
            .map_err(|e| ("invalid_params", format!("invalid block.resize params: {e}")))?;
        Err((
            "unsupported_platform",
            "external block PTY bridge requires Unix".to_string(),
        ))
    }

    #[cfg(unix)]
    fn handle_input(
        &mut self,
        params: Value,
    ) -> std::result::Result<Value, (&'static str, String)> {
        let req: InputParams = serde_json::from_value(params)
            .map_err(|e| ("invalid_params", format!("invalid block.input params: {e}")))?;
        let bytes = STANDARD
            .decode(req.data.as_bytes())
            .map_err(|e| ("invalid_params", format!("invalid base64 input: {e}")))?;
        let handle = self
            .ptys
            .get_mut(&req.block_id)
            .ok_or_else(|| ("not_found", format!("block '{}' is not open", req.block_id)))?;
        handle
            .write_input(&bytes)
            .map_err(|e| ("io_error", e.to_string()))?;
        Ok(json!({ "block_id": req.block_id, "bytes": bytes.len() }))
    }

    #[cfg(not(unix))]
    fn handle_input(
        &mut self,
        params: Value,
    ) -> std::result::Result<Value, (&'static str, String)> {
        let _req: InputParams = serde_json::from_value(params)
            .map_err(|e| ("invalid_params", format!("invalid block.input params: {e}")))?;
        Err((
            "unsupported_platform",
            "external block PTY bridge requires Unix".to_string(),
        ))
    }
}

fn write_json_line(sink: &Arc<Mutex<Box<dyn Write + Send>>>, value: &Value) -> Result<()> {
    let mut line = serde_json::to_string(value)?;
    line.push('\n');
    let mut guard = sink.lock().unwrap_or_else(|e| e.into_inner());
    guard.write_all(line.as_bytes())?;
    guard.flush()?;
    Ok(())
}

/// Runs the newline-delimited JSON protocol loop over arbitrary streams.
pub fn serve_streams<R: BufRead, W: Write + Send + 'static>(
    mut reader: R,
    writer: W,
    mut host: PluginHost,
) -> Result<()> {
    let sink: Arc<Mutex<Box<dyn Write + Send>>> = Arc::new(Mutex::new(Box::new(writer)));
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        if let Some(reply) = host.handle_line(&line, Some(&sink)) {
            write_json_line(&sink, &reply)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
pub fn run_plugin_host(no_resume: bool) -> Result<()> {
    use std::fs::File;
    use std::os::unix::io::FromRawFd;

    let raw = std::env::var("REX_PLUGIN_PIPES")
        .context("REX_PLUGIN_PIPES is not set (expected '<in_fd>,<out_fd>')")?;
    let (in_fd, out_fd) = parse_plugin_pipes(&raw)?;
    // SAFETY: Rex spawns the plugin host with valid inherited pipe FDs in `REX_PLUGIN_PIPES`.
    let in_file = unsafe { File::from_raw_fd(in_fd) };
    let out_file = unsafe { File::from_raw_fd(out_fd) };
    serve_streams(BufReader::new(in_file), out_file, PluginHost::new(no_resume))
}

#[cfg(not(unix))]
pub fn run_plugin_host(_no_resume: bool) -> Result<()> {
    bail!("rex-scope internal rex-block requires Unix REX_PLUGIN_PIPES")
}

#[cfg(unix)]
mod unix_pty {
    use super::*;
    use std::ffi::{CStr, CString, c_char, c_int, c_ulong, c_void};
    use std::fs::File;
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::Mutex as StdMutex;

    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    const O_RDWR: c_int = 0x0002;
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    const O_NOCTTY: c_int = 0x20000;
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    const TIOCSWINSZ: c_ulong = 0x8008_7467;
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    const TIOCSCTTY: c_ulong = 0x2000_7461;

    #[cfg(target_os = "linux")]
    const O_RDWR: c_int = 0x0002;
    #[cfg(target_os = "linux")]
    const O_NOCTTY: c_int = 0x0100;
    #[cfg(target_os = "linux")]
    const TIOCSWINSZ: c_ulong = 0x5414;
    #[cfg(target_os = "linux")]
    const TIOCSCTTY: c_ulong = 0x540E;

    #[repr(C)]
    struct Winsize {
        ws_row: u16,
        ws_col: u16,
        ws_xpixel: u16,
        ws_ypixel: u16,
    }

    unsafe extern "C" {
        fn posix_openpt(flags: c_int) -> c_int;
        fn grantpt(fd: c_int) -> c_int;
        fn unlockpt(fd: c_int) -> c_int;
        fn ptsname(fd: c_int) -> *const c_char;
        fn open(path: *const c_char, oflag: c_int, ...) -> c_int;
        fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
        fn setsid() -> c_int;
    }

    pub(super) struct PtyHandle {
        master: File,
        child: Child,
    }

    impl PtyHandle {
        pub(super) fn resize(&self, cols: u16, rows: u16) -> Result<()> {
            set_winsize(self.master.as_raw_fd(), cols, rows)
        }

        pub(super) fn write_input(&mut self, bytes: &[u8]) -> Result<()> {
            self.master.write_all(bytes)?;
            self.master.flush()?;
            Ok(())
        }

        pub(super) fn close(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    impl Drop for PtyHandle {
        fn drop(&mut self) {
            self.close();
        }
    }

    fn set_winsize(fd: c_int, cols: u16, rows: u16) -> Result<()> {
        let ws = Winsize {
            ws_row: rows.max(1),
            ws_col: cols.max(1),
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: `fd` is an open PTY master descriptor and `ws` is a valid `Winsize`.
        let rc = unsafe { ioctl(fd, TIOCSWINSZ, &ws as *const Winsize as *const c_void) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error()).context("TIOCSWINSZ failed");
        }
        Ok(())
    }

    fn open_pty_pair(cols: u16, rows: u16) -> Result<(OwnedFd, OwnedFd)> {
        static PTSNAME_LOCK: StdMutex<()> = StdMutex::new(());

        // SAFETY: POSIX PTY allocation sequence.
        let master_raw = unsafe { posix_openpt(O_RDWR | O_NOCTTY) };
        if master_raw < 0 {
            return Err(std::io::Error::last_os_error()).context("posix_openpt failed");
        }
        let master = unsafe { OwnedFd::from_raw_fd(master_raw) };

        if unsafe { grantpt(master.as_raw_fd()) } != 0 {
            return Err(std::io::Error::last_os_error()).context("grantpt failed");
        }
        if unsafe { unlockpt(master.as_raw_fd()) } != 0 {
            return Err(std::io::Error::last_os_error()).context("unlockpt failed");
        }

        let slave_path = {
            let _guard = PTSNAME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let ptr = unsafe { ptsname(master.as_raw_fd()) };
            if ptr.is_null() {
                return Err(std::io::Error::last_os_error()).context("ptsname failed");
            }
            let cstr = unsafe { CStr::from_ptr(ptr) };
            CString::new(cstr.to_bytes()).context("ptsname contained interior NUL")?
        };

        let slave_raw = unsafe { open(slave_path.as_ptr(), O_RDWR | O_NOCTTY) };
        if slave_raw < 0 {
            return Err(std::io::Error::last_os_error()).context("failed to open PTY slave");
        }
        let slave = unsafe { OwnedFd::from_raw_fd(slave_raw) };
        let _ = set_winsize(master.as_raw_fd(), cols, rows);
        Ok((master, slave))
    }

    pub(super) fn spawn_scope_pty(
        record: &BlockRecord,
        cols: u16,
        rows: u16,
        event_sink: Option<Arc<Mutex<Box<dyn Write + Send>>>>,
    ) -> Result<PtyHandle> {
        let (master_fd, slave_fd) = open_pty_pair(cols, rows)?;
        let stdin_fd = slave_fd.try_clone().context("clone slave stdin fd")?;
        let stdout_fd = slave_fd.try_clone().context("clone slave stdout fd")?;
        let stderr_fd = slave_fd;

        let exe = std::env::current_exe().context("failed to locate rex-scope binary")?;
        let mut cmd = Command::new(exe);
        cmd.arg("view");
        if !record.args.iter().any(|a| a == "--cwd") {
            cmd.arg("--cwd").arg(&record.cwd);
        }
        cmd.args(&record.args)
            .current_dir(&record.cwd)
            .env("REX_BLOCK", &record.block_id)
            .env_remove("REX_PLUGIN_PIPES")
            .stdin(Stdio::from(stdin_fd))
            .stdout(Stdio::from(stdout_fd))
            .stderr(Stdio::from(stderr_fd));
        if let Some(session_id) = &record.session_id {
            cmd.env("REX_SESSION", session_id);
        }

        // SAFETY: Runs only async-signal-safe `setsid` and `ioctl(TIOCSCTTY)` in the child.
        unsafe {
            cmd.pre_exec(|| {
                if setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                let _ = ioctl(0, TIOCSCTTY, 0 as c_int);
                Ok(())
            });
        }

        let child = cmd.spawn().context("failed to spawn rex-scope view in PTY")?;
        let reader_fd = master_fd.try_clone().context("clone master reader fd")?;
        let master = File::from(master_fd);

        if let Some(sink) = event_sink {
            let block_id = record.block_id.clone();
            std::thread::spawn(move || {
                let mut reader = File::from(reader_fd);
                let mut buf = [0u8; 4096];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let event = json!({
                                "type": "block.output",
                                "block_id": block_id,
                                "data": STANDARD.encode(&buf[..n]),
                            });
                            if write_json_line(&sink, &event).is_err() {
                                break;
                            }
                        }
                    }
                }
                let _ = write_json_line(
                    &sink,
                    &json!({
                        "type": "block.exited",
                        "block_id": block_id,
                    }),
                );
            });
        }

        Ok(PtyHandle { master, child })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn test_host(no_resume: bool, log: Arc<Mutex<Vec<(String, String)>>>) -> PluginHost {
        PluginHost::with_dispatcher(
            no_resume,
            Box::new(move |block_id, action| {
                let desc = match action {
                    Action::Threads => "threads".to_string(),
                    Action::ToggleThreads => "toggle-threads".to_string(),
                    Action::ToggleNotes => "toggle-notes".to_string(),
                    Action::Open { file, symbol } => match symbol {
                        Some(s) => format!("open:{file}:{s}"),
                        None => format!("open:{file}"),
                    },
                };
                log.lock().unwrap().push((block_id.to_string(), desc.clone()));
                Ok(format!("dispatched {desc}"))
            }),
        )
    }

    #[test]
    fn parses_plugin_pipes_env_value() {
        assert_eq!(parse_plugin_pipes("3,4").unwrap(), (3, 4));
        assert_eq!(parse_plugin_pipes(" 10 , 11 ").unwrap(), (10, 11));
        assert!(parse_plugin_pipes("3").is_err());
        assert!(parse_plugin_pipes("-1,4").is_err());
        assert!(parse_plugin_pipes("a,b").is_err());
    }

    #[test]
    fn hello_handshake_negotiates_revision_and_declares_schema_and_rpcs() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut host = test_host(false, log);

        let reply = host
            .handle_line(r#"{"type":"hello","api_revision":77}"#, None)
            .expect("welcome reply");
        assert_eq!(reply["type"], "welcome");
        assert_eq!(reply["api_revision"], API_REVISION);
        assert_eq!(reply["creator"]["name"], CREATOR_NAME);
        let flavor = &reply["creator"]["flavors"][0];
        assert_eq!(flavor["name"], FLAVOR_SHORT);
        assert_eq!(flavor["flavor"], FLAVOR_FULL);
        assert_eq!(flavor["ui"], json!(["terminal"]));
        assert_eq!(flavor["options_schema"]["additionalProperties"], false);
        assert!(reply["creator"]["api"]["methods"]["scope_context"].is_object());
        assert!(reply["creator"]["api"]["methods"]["scope_action"].is_object());

        let wrong_rev = host
            .handle_line(r#"{"type":"hello","api_revision":99}"#, None)
            .expect("revision error");
        assert_eq!(wrong_rev["error"]["code"], "unsupported_revision");
    }

    #[test]
    fn create_and_restore_validate_flavor_cwd_transient_and_no_resume() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().to_string_lossy().into_owned();
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut host = test_host(false, log.clone());

        // Unknown flavor rejected.
        let bad_flavor = host
            .handle_line(
                &json!({
                    "id": 1,
                    "method": "block.create",
                    "params": {
                        "block_id": "b1",
                        "flavor": "app.messense.rex-scope.unknown",
                        "options": { "cwd": cwd }
                    }
                })
                .to_string(),
                None,
            )
            .unwrap();
        assert_eq!(bad_flavor["error"]["code"], "unknown_flavor");

        // Relative or nonexistent cwd rejected.
        let bad_rel = host
            .handle_line(
                &json!({
                    "id": 2,
                    "method": "block.create",
                    "params": {
                        "block_id": "b1",
                        "flavor": FLAVOR_FULL,
                        "options": { "cwd": "relative/dir" }
                    }
                })
                .to_string(),
                None,
            )
            .unwrap();
        assert_eq!(bad_rel["error"]["code"], "invalid_params");

        let bad_missing = host
            .handle_line(
                &json!({
                    "id": 3,
                    "method": "block.create",
                    "params": {
                        "block_id": "b1",
                        "flavor": FLAVOR_FULL,
                        "options": { "cwd": tmp.path().join("does-not-exist").to_string_lossy() }
                    }
                })
                .to_string(),
                None,
            )
            .unwrap();
        assert_eq!(bad_missing["error"]["code"], "invalid_params");

        // Unknown extra option rejected (additionalProperties: false).
        let bad_opt = host
            .handle_line(
                &json!({
                    "id": 4,
                    "method": "block.create",
                    "params": {
                        "block_id": "b1",
                        "flavor": FLAVOR_FULL,
                        "options": { "cwd": cwd, "secret_token": "nope" }
                    }
                })
                .to_string(),
                None,
            )
            .unwrap();
        assert_eq!(bad_opt["error"]["code"], "invalid_params");

        // Restore rejects transient: true and --no-persist.
        let restore_transient = host
            .handle_line(
                &json!({
                    "id": 5,
                    "method": "block.restore",
                    "params": {
                        "block_id": "b-tr",
                        "flavor": FLAVOR_FULL,
                        "options": { "cwd": cwd, "transient": true }
                    }
                })
                .to_string(),
                None,
            )
            .unwrap();
        assert_eq!(restore_transient["error"]["code"], "restore_rejected");

        let restore_nopersist = host
            .handle_line(
                &json!({
                    "id": 6,
                    "method": "block.restore",
                    "params": {
                        "block_id": "b-np",
                        "flavor": FLAVOR_FULL,
                        "options": { "cwd": cwd, "args": ["--no-persist"] }
                    }
                })
                .to_string(),
                None,
            )
            .unwrap();
        assert_eq!(restore_nopersist["error"]["code"], "restore_rejected");

        // Valid restore succeeds when no_resume == false.
        let restore_ok = host
            .handle_line(
                &json!({
                    "id": 7,
                    "method": "block.restore",
                    "params": {
                        "block_id": "b-ok",
                        "flavor": FLAVOR_FULL,
                        "options": { "cwd": cwd, "args": ["--scope", "branch"] }
                    }
                })
                .to_string(),
                None,
            )
            .unwrap();
        assert_eq!(restore_ok["result"]["block_id"], "b-ok");

        // With --no-resume, restore is always rejected.
        let mut no_resume_host = test_host(true, log);
        let restore_blocked = no_resume_host
            .handle_line(
                &json!({
                    "id": 8,
                    "method": "block.restore",
                    "params": {
                        "block_id": "b-nr",
                        "flavor": FLAVOR_FULL,
                        "options": { "cwd": cwd }
                    }
                })
                .to_string(),
                None,
            )
            .unwrap();
        assert_eq!(restore_blocked["error"]["code"], "restore_rejected");
    }

    #[test]
    fn scope_context_and_scope_action_rpc_round_trip_over_streams() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().to_string_lossy().into_owned();
        let log = Arc::new(Mutex::new(Vec::new()));
        let host = test_host(false, log.clone());

        let input_lines = [
            json!({"type": "hello", "api_revision": 77}).to_string(),
            json!({
                "id": 1,
                "method": "block.create",
                "params": {
                    "block_id": "block:scope-1",
                    "flavor": FLAVOR_FULL,
                    "options": { "cwd": cwd }
                }
            })
            .to_string(),
            json!({
                "id": 2,
                "method": "block.call",
                "params": {
                    "block_id": "block:scope-1",
                    "method": "scope_context",
                    "params": {}
                }
            })
            .to_string(),
            json!({
                "id": 3,
                "method": "block.call",
                "params": {
                    "block_id": "block:scope-1",
                    "method": "scope_action",
                    "params": { "action": "threads" }
                }
            })
            .to_string(),
            json!({
                "id": 4,
                "method": "scope_action",
                "params": {
                    "block_id": "block:scope-1",
                    "action": "open",
                    "file": "src/main.rs",
                    "symbol": "run"
                }
            })
            .to_string(),
            json!({
                "id": 5,
                "method": "scope_action",
                "params": {
                    "block_id": "block:scope-1",
                    "action": "open"
                }
            })
            .to_string(),
        ]
        .join("\n")
            + "\n";

        let out_buf: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        struct SharedVec(Arc<Mutex<Vec<u8>>>);
        impl Write for SharedVec {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        serve_streams(
            BufReader::new(Cursor::new(input_lines.into_bytes())),
            SharedVec(out_buf.clone()),
            host,
        )
        .unwrap();

        let output_str = String::from_utf8(out_buf.lock().unwrap().clone()).unwrap();
        let responses: Vec<Value> = output_str
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(responses.len(), 6);
        assert_eq!(responses[0]["type"], "welcome");
        assert_eq!(responses[1]["result"]["block_id"], "block:scope-1");
        assert_eq!(
            responses[2]["result"],
            json!({ "view": "review", "cwd": cwd, "block_id": "block:scope-1" })
        );
        assert_eq!(responses[3]["result"]["status"], "dispatched threads");
        assert_eq!(
            responses[4]["result"]["status"],
            "dispatched open:src/main.rs:run"
        );
        assert_eq!(responses[5]["error"]["code"], "invalid_params");

        let dispatched = log.lock().unwrap();
        assert_eq!(
            dispatched.as_slice(),
            &[
                ("block:scope-1".to_string(), "threads".to_string()),
                (
                    "block:scope-1".to_string(),
                    "open:src/main.rs:run".to_string()
                ),
            ]
        );
    }
}
