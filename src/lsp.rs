use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::env;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const MAX_LSP_BODY_BYTES: usize = 64 * 1024 * 1024;
const INIT_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_HOVER_TIMEOUT: Duration = Duration::from_millis(2500);
const DEFAULT_DEFINITION_TIMEOUT: Duration = Duration::from_millis(3500);
const DEFAULT_REFERENCES_TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspLocation {
    /// Repo-relative path (forward-slash separated) when inside the repository, else full path.
    pub file: String,
    /// 1-based line number.
    pub line: u32,
    /// 0-based column offset.
    pub col: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoverInfo {
    pub server_name: String,
    pub signature_and_docs: String,
    pub references: Vec<LspLocation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefinitionResult {
    pub server_name: String,
    pub locations: Vec<LspLocation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspServerSpec {
    pub name: &'static str,
    pub binary: &'static str,
    pub args: &'static [&'static str],
    pub language_id: &'static str,
}

const PYTHON_CANDIDATES: &[LspServerSpec] = &[
    LspServerSpec {
        name: "basedpyright-langserver",
        binary: "basedpyright-langserver",
        args: &["--stdio"],
        language_id: "python",
    },
    LspServerSpec {
        name: "pyright-langserver",
        binary: "pyright-langserver",
        args: &["--stdio"],
        language_id: "python",
    },
    LspServerSpec {
        name: "ty",
        binary: "ty",
        args: &["server"],
        language_id: "python",
    },
];

/// Returns the preferred LSP server specification for a given file path based on extension.
///
/// For Python files (`.py`, `.pyi`), checks `PATH` in priority order for `basedpyright-langserver`,
/// `pyright-langserver`, and `ty`, returning the first available binary (or defaulting to
/// `basedpyright-langserver` if none are installed).
pub fn server_spec_for_path(path: &str) -> Option<LspServerSpec> {
    use crate::languages::{LangKind::*, detect_lang};
    match detect_lang(path)? {
        Rust => Some(LspServerSpec {
            name: "rust-analyzer",
            binary: "rust-analyzer",
            args: &[],
            language_id: "rust",
        }),
        TypeScript | Tsx => Some(LspServerSpec {
            name: "typescript-language-server",
            binary: "typescript-language-server",
            args: &["--stdio"],
            language_id: "typescript",
        }),
        JavaScript => Some(LspServerSpec {
            name: "typescript-language-server",
            binary: "typescript-language-server",
            args: &["--stdio"],
            language_id: "javascript",
        }),
        Go => Some(LspServerSpec {
            name: "gopls",
            binary: "gopls",
            args: &[],
            language_id: "go",
        }),
        Python => {
            for candidate in PYTHON_CANDIDATES {
                if find_on_path(candidate.binary).is_some() {
                    return Some(candidate.clone());
                }
            }
            Some(PYTHON_CANDIDATES[0].clone())
        }
        Lua => Some(LspServerSpec {
            name: "lua-language-server",
            binary: "lua-language-server",
            args: &[],
            language_id: "lua",
        }),
        _ => None,
    }
}

/// Writes a single JSON-RPC 2.0 message framed with `Content-Length: N\r\n\r\n`.
pub fn write_lsp_message(writer: &mut impl Write, payload: &Value) -> Result<()> {
    let body = serde_json::to_vec(payload).context("serialize JSON-RPC payload")?;
    write!(writer, "Content-Length: {}\r\n\r\n", body.len())
        .context("write LSP Content-Length header")?;
    writer.write_all(&body).context("write LSP JSON-RPC body")?;
    writer.flush().context("flush LSP stdin")?;
    Ok(())
}

/// Reads a single `Content-Length`-framed JSON-RPC 2.0 message.
///
/// Returns `Ok(None)` on clean EOF before any headers are read.
pub fn read_lsp_message(reader: &mut impl BufRead) -> Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();
    let mut saw_header = false;

    loop {
        line.clear();
        let n = reader.read_line(&mut line).context("read LSP header line")?;
        if n == 0 {
            if !saw_header {
                return Ok(None);
            }
            bail!("unexpected EOF while reading LSP headers");
        }

        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if saw_header {
                break;
            }
            continue;
        }
        saw_header = true;

        if let Some((name, value)) = trimmed.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            let parsed = value
                .trim()
                .parse::<usize>()
                .with_context(|| format!("invalid LSP Content-Length: {value:?}"))?;
            content_length = Some(parsed);
        }
    }

    let len = content_length.ok_or_else(|| anyhow!("missing Content-Length header in LSP frame"))?;
    if len > MAX_LSP_BODY_BYTES {
        bail!("LSP message exceeds safety limit ({len} bytes)");
    }

    let mut body = vec![0u8; len];
    reader
        .read_exact(&mut body)
        .with_context(|| format!("read LSP body ({len} bytes)"))?;
    let val: Value = serde_json::from_slice(&body).context("decode LSP JSON-RPC body")?;
    Ok(Some(val))
}

/// Converts a filesystem path into a percent-encoded `file://` URI.
pub fn path_to_file_uri(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let normalized = raw.replace('\\', "/");
    let mut out = String::from("file://");
    if !normalized.starts_with('/') {
        out.push('/');
    }
    for byte in normalized.bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~' | b':');
        if keep {
            out.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Decodes a `file://` URI (including `%XX` escapes) back into a filesystem `PathBuf`.
pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let path_part = if let Some(after_host) = rest.strip_prefix("localhost/") {
        format!("/{after_host}")
    } else {
        rest.to_string()
    };

    let bytes = path_part.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            decoded.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        decoded.push(bytes[i]);
        i += 1;
    }

    let mut path_str = String::from_utf8(decoded).ok()?;
    // Handle Windows drive URIs such as `/C:/path/to/file`.
    if cfg!(windows)
        && path_str.len() >= 3
        && path_str.as_bytes()[0] == b'/'
        && path_str.as_bytes()[1].is_ascii_alphabetic()
        && path_str.as_bytes()[2] == b':'
    {
        path_str.remove(0);
    }

    Some(PathBuf::from(path_str))
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn uri_to_repo_relative(uri: &str, repo_root: &Path) -> String {
    let Some(path) = file_uri_to_path(uri) else {
        return uri.to_string();
    };

    if let Ok(rel) = path.strip_prefix(repo_root) {
        return path_to_forward_slash(rel);
    }

    if let (Ok(canon_path), Ok(canon_root)) = (path.canonicalize(), repo_root.canonicalize())
        && let Ok(rel) = canon_path.strip_prefix(&canon_root)
    {
        return path_to_forward_slash(rel);
    }

    path_to_forward_slash(&path)
}

fn path_to_forward_slash(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Active stdio JSON-RPC 2.0 client connected to a single language server process.
pub struct LspClient {
    server_name: String,
    repo_root: PathBuf,
    child: Child,
    stdin: Option<BufWriter<ChildStdin>>,
    rx: Receiver<Result<Value, String>>,
    reader_handle: Option<JoinHandle<()>>,
    next_id: u64,
    opened_docs: HashMap<String, (i32, String)>,
    hover_timeout: Duration,
    definition_timeout: Duration,
    references_timeout: Duration,
}

impl LspClient {
    /// Spawns `binary` with `args` in `repo_root` and completes the LSP `initialize` +
    /// `initialized` handshake over stdio.
    pub fn from_command(
        name: &str,
        binary: &str,
        args: &[&str],
        repo_root: &Path,
    ) -> Result<Self> {
        let canonical_root = repo_root
            .canonicalize()
            .unwrap_or_else(|_| repo_root.to_path_buf());

        let mut child = Command::new(binary)
            .args(args)
            .current_dir(&canonical_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("failed to spawn LSP server `{binary}`"))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("failed to capture stdin for `{binary}`"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("failed to capture stdout for `{binary}`"))?;

        let (tx, rx) = mpsc::channel::<Result<Value, String>>();
        let reader_handle = thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                match read_lsp_message(&mut reader) {
                    Ok(Some(msg)) => {
                        if tx.send(Ok(msg)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        let _ = tx.send(Err(err.to_string()));
                        break;
                    }
                }
            }
        });

        let mut client = Self {
            server_name: name.to_string(),
            repo_root: canonical_root,
            child,
            stdin: Some(BufWriter::new(stdin)),
            rx,
            reader_handle: Some(reader_handle),
            next_id: 1,
            opened_docs: HashMap::new(),
            hover_timeout: DEFAULT_HOVER_TIMEOUT,
            definition_timeout: DEFAULT_DEFINITION_TIMEOUT,
            references_timeout: DEFAULT_REFERENCES_TIMEOUT,
        };

        client.initialize()?;
        Ok(client)
    }

    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    pub fn child_pid(&self) -> u32 {
        self.child.id()
    }

    pub fn set_timeouts(&mut self, hover: Duration, references: Duration) {
        self.hover_timeout = hover;
        self.definition_timeout = hover;
        self.references_timeout = references;
    }

    fn initialize(&mut self) -> Result<()> {
        let root_uri = path_to_file_uri(&self.repo_root);
        let params = json!({
            "processId": std::process::id(),
            "rootUri": root_uri,
            "capabilities": {
                "textDocument": {
                    "hover": {
                        "contentFormat": ["markdown", "plaintext"]
                    },
                    "definition": {
                        "linkSupport": true
                    },
                    "references": {}
                }
            }
        });

        self.send_request("initialize", params, INIT_TIMEOUT)
            .with_context(|| format!("LSP `{}` failed during initialize", self.server_name))?;
        self.send_notification("initialized", json!({}))?;
        Ok(())
    }

    /// Ensures the document is open and synchronized with `content` via `didOpen` or `didChange`.
    pub fn sync_document(
        &mut self,
        rel_path: &str,
        language_id: &str,
        content: &str,
    ) -> Result<String> {
        let full_path = self.repo_root.join(rel_path);
        let uri = path_to_file_uri(&full_path);

        match self.opened_docs.get(&uri) {
            None => {
                self.send_notification(
                    "textDocument/didOpen",
                    json!({
                        "textDocument": {
                            "uri": uri,
                            "languageId": language_id,
                            "version": 1,
                            "text": content,
                        }
                    }),
                )?;
                self.opened_docs
                    .insert(uri.clone(), (1, content.to_string()));
            }
            Some((version, last_content)) if last_content != content => {
                let next_version = version + 1;
                self.send_notification(
                    "textDocument/didChange",
                    json!({
                        "textDocument": {
                            "uri": uri,
                            "version": next_version,
                        },
                        "contentChanges": [
                            { "text": content }
                        ]
                    }),
                )?;
                self.opened_docs
                    .insert(uri.clone(), (next_version, content.to_string()));
            }
            Some(_) => {}
        }

        Ok(uri)
    }

    /// Requests hover documentation and cross-references for a symbol at `(line_1based, col_0based)`.
    pub fn hover_and_references(
        &mut self,
        rel_path: &str,
        language_id: &str,
        content: &str,
        line_1based: u32,
        col_0based: u32,
    ) -> Result<HoverInfo> {
        let uri = self.sync_document(rel_path, language_id, content)?;
        let line_0 = line_1based.saturating_sub(1);

        let hover_val = self.send_request(
            "textDocument/hover",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": line_0, "character": col_0based }
            }),
            self.hover_timeout,
        )?;
        let signature_and_docs = extract_hover_text(&hover_val);

        let references = match self.send_request(
            "textDocument/references",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": line_0, "character": col_0based },
                "context": { "includeDeclaration": false }
            }),
            self.references_timeout,
        ) {
            Ok(val) => extract_references(&val, &self.repo_root),
            Err(_) => Vec::new(),
        };

        Ok(HoverInfo {
            server_name: self.server_name.clone(),
            signature_and_docs,
            references,
        })
    }

    /// Requests definition location(s) for a symbol at `(line_1based, col_0based)` via
    /// `textDocument/definition` (supports `Location`, `Location[]`, and `LocationLink[]`).
    pub fn definition(
        &mut self,
        rel_path: &str,
        language_id: &str,
        content: &str,
        line_1based: u32,
        col_0based: u32,
    ) -> Result<Vec<LspLocation>> {
        let uri = self.sync_document(rel_path, language_id, content)?;
        let line_0 = line_1based.saturating_sub(1);

        let def_val = self.send_request(
            "textDocument/definition",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": line_0, "character": col_0based }
            }),
            self.definition_timeout,
        )?;
        Ok(extract_definition_locations(&def_val, &self.repo_root))
    }

    fn send_notification(&mut self, method: &str, params: Value) -> Result<()> {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let writer = self
            .stdin
            .as_mut()
            .ok_or_else(|| anyhow!("LSP `{}` stdin is closed", self.server_name))?;
        write_lsp_message(writer, &msg)
    }

    fn send_request(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;

        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        {
            let writer = self
                .stdin
                .as_mut()
                .ok_or_else(|| anyhow!("LSP `{}` stdin is closed", self.server_name))?;
            write_lsp_message(writer, &req)?;
        }

        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                bail!(
                    "LSP `{}` timed out waiting for `{method}` response",
                    self.server_name
                );
            }
            let remaining = deadline - now;

            match self.rx.recv_timeout(remaining) {
                Ok(Ok(msg)) => {
                    let has_method = msg.get("method").is_some();
                    let msg_id = msg.get("id");

                    // Handle server-to-client requests so the server never blocks waiting for us.
                    if has_method {
                        if let Some(req_id) = msg_id
                            && let Some(writer) = self.stdin.as_mut()
                        {
                            let reply = json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "result": Value::Null,
                            });
                            let _ = write_lsp_message(writer, &reply);
                        }
                        continue;
                    }

                    if msg_id.and_then(Value::as_u64) == Some(id) {
                        if let Some(err) = msg.get("error") {
                            let message = err
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("unknown JSON-RPC error");
                            bail!("LSP `{}` returned error for `{method}`: {message}", self.server_name);
                        }
                        return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
                    }
                }
                Ok(Err(err)) => {
                    bail!("LSP `{}` stream error: {err}", self.server_name);
                }
                Err(RecvTimeoutError::Timeout) => {
                    bail!(
                        "LSP `{}` timed out waiting for `{method}` response",
                        self.server_name
                    );
                }
                Err(RecvTimeoutError::Disconnected) => {
                    bail!("LSP `{}` exited unexpectedly", self.server_name);
                }
            }
        }
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        if let Some(mut writer) = self.stdin.take() {
            let shutdown_id = self.next_id;
            let _ = write_lsp_message(
                &mut writer,
                &json!({
                    "jsonrpc": "2.0",
                    "id": shutdown_id,
                    "method": "shutdown",
                    "params": Value::Null,
                }),
            );
            let _ = write_lsp_message(
                &mut writer,
                &json!({
                    "jsonrpc": "2.0",
                    "method": "exit",
                    "params": Value::Null,
                }),
            );
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(handle) = self.reader_handle.take() {
            let _ = handle.join();
        }
    }
}

/// Lazily manages at most one stdio language server per `(language_id, repo_root)`.
#[derive(Default)]
pub struct LspManager {
    clients: HashMap<(String, PathBuf), LspClient>,
}

impl LspManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active_server_count(&self) -> usize {
        self.clients.len()
    }

    fn resolve_spec_and_key(
        &self,
        repo_root: &Path,
        rel_path: &str,
    ) -> Result<(LspServerSpec, (String, PathBuf))> {
        let Some(spec) = server_spec_for_path(rel_path) else {
            let ext_display = Path::new(rel_path)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| format!(".{e}"))
                .unwrap_or_else(|| rel_path.to_string());
            bail!("No LSP server configured for {ext_display}");
        };

        let canonical_root = repo_root
            .canonicalize()
            .unwrap_or_else(|_| repo_root.to_path_buf());
        let key = (spec.language_id.to_string(), canonical_root);
        Ok((spec, key))
    }

    fn ensure_client(
        &mut self,
        rel_path: &str,
        spec: &LspServerSpec,
        key: &(String, PathBuf),
    ) -> Result<&mut LspClient> {
        if !self.clients.contains_key(key) {
            if find_on_path(spec.binary).is_none() {
                bail!("{}", missing_binary_message(rel_path, spec));
            }
            let client =
                LspClient::from_command(spec.name, spec.binary, spec.args, &key.1)?;
            self.clients.insert(key.clone(), client);
        }
        Ok(self
            .clients
            .get_mut(key)
            .expect("client inserted immediately above"))
    }

    fn evict_if_dead(&mut self, key: &(String, PathBuf), err: &anyhow::Error) {
        let msg = err.to_string();
        if msg.contains("exited unexpectedly") || msg.contains("stdin is closed") {
            self.clients.remove(key);
        }
    }

    /// Inserts a pre-initialized client (used by tests to inject a mock stdio server).
    pub fn insert_client_for_test(
        &mut self,
        language_id: &str,
        repo_root: &Path,
        client: LspClient,
    ) {
        let canonical_root = repo_root
            .canonicalize()
            .unwrap_or_else(|_| repo_root.to_path_buf());
        self.clients
            .insert((language_id.to_string(), canonical_root), client);
    }

    /// Lazily starts the appropriate language server on first use and queries hover + references.
    pub fn hover_and_references(
        &mut self,
        repo_root: &Path,
        rel_path: &str,
        content: &str,
        line_1based: u32,
        col_0based: u32,
    ) -> Result<HoverInfo> {
        let (spec, key) = self.resolve_spec_and_key(repo_root, rel_path)?;
        let result = {
            let client = self.ensure_client(rel_path, &spec, &key)?;
            client.hover_and_references(rel_path, spec.language_id, content, line_1based, col_0based)
        };
        if let Err(ref err) = result {
            self.evict_if_dead(&key, err);
        }
        result
    }

    /// Lazily starts the appropriate language server on first use and queries `textDocument/definition`.
    pub fn definition(
        &mut self,
        repo_root: &Path,
        rel_path: &str,
        content: &str,
        line_1based: u32,
        col_0based: u32,
    ) -> Result<DefinitionResult> {
        let (spec, key) = self.resolve_spec_and_key(repo_root, rel_path)?;
        let result = {
            let client = self.ensure_client(rel_path, &spec, &key)?;
            let server_name = client.server_name().to_string();
            let locations =
                client.definition(rel_path, spec.language_id, content, line_1based, col_0based)?;
            Ok(DefinitionResult {
                server_name,
                locations,
            })
        };
        if let Err(ref err) = result {
            self.evict_if_dead(&key, err);
        }
        result
    }
}

fn missing_binary_message(rel_path: &str, spec: &LspServerSpec) -> String {
    let ext = Path::new(rel_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_else(|| spec.language_id.to_string());

    if spec.language_id == "python" {
        format!(
            "No LSP server installed for {ext} (expected `basedpyright-langserver`, `pyright-langserver`, or `ty` on PATH)"
        )
    } else {
        format!(
            "No LSP server installed for {ext} (expected `{}` on PATH)",
            spec.binary
        )
    }
}

fn find_on_path(binary: &str) -> Option<PathBuf> {
    let candidate = Path::new(binary);
    if candidate.components().count() > 1 {
        return is_executable_file(candidate).then(|| candidate.to_path_buf());
    }

    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let full = dir.join(binary);
        if is_executable_file(&full) {
            return Some(full);
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{binary}.exe"));
            if is_executable_file(&exe) {
                return Some(exe);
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

fn extract_hover_text(result: &Value) -> String {
    let Some(contents) = result.get("contents") else {
        return String::new();
    };
    render_hover_contents(contents).trim().to_string()
}

fn render_hover_contents(contents: &Value) -> String {
    match contents {
        Value::String(s) => s.clone(),
        Value::Object(map) => {
            if let Some(val) = map.get("value").and_then(Value::as_str) {
                if let Some(lang) = map.get("language").and_then(Value::as_str)
                    && !lang.is_empty()
                {
                    format!("```{lang}\n{val}\n```")
                } else {
                    val.to_string()
                }
            } else {
                String::new()
            }
        }
        Value::Array(items) => items
            .iter()
            .map(render_hover_contents)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

fn extract_single_location(item: &Value, repo_root: &Path) -> Option<LspLocation> {
    // LocationLink: { targetUri, targetSelectionRange, targetRange }
    if let Some(target_uri) = item.get("targetUri").and_then(Value::as_str) {
        let start = item
            .get("targetSelectionRange")
            .and_then(|r| r.get("start"))
            .or_else(|| item.get("targetRange").and_then(|r| r.get("start")))?;
        let line_0 = start.get("line").and_then(Value::as_u64)?;
        let col_0 = start.get("character").and_then(Value::as_u64).unwrap_or(0);
        return Some(LspLocation {
            file: uri_to_repo_relative(target_uri, repo_root),
            line: (line_0 as u32).saturating_add(1),
            col: col_0 as u32,
        });
    }

    // Location: { uri, range }
    let uri = item.get("uri").and_then(Value::as_str)?;
    let start = item.get("range").and_then(|r| r.get("start"))?;
    let line_0 = start.get("line").and_then(Value::as_u64)?;
    let col_0 = start.get("character").and_then(Value::as_u64).unwrap_or(0);
    Some(LspLocation {
        file: uri_to_repo_relative(uri, repo_root),
        line: (line_0 as u32).saturating_add(1),
        col: col_0 as u32,
    })
}

fn extract_definition_locations(result: &Value, repo_root: &Path) -> Vec<LspLocation> {
    let mut out = Vec::new();
    match result {
        Value::Object(_) => {
            if let Some(loc) = extract_single_location(result, repo_root) {
                out.push(loc);
            }
        }
        Value::Array(items) => {
            for item in items {
                if let Some(loc) = extract_single_location(item, repo_root)
                    && !out.contains(&loc)
                {
                    out.push(loc);
                }
            }
        }
        _ => {}
    }
    out
}

fn extract_references(result: &Value, repo_root: &Path) -> Vec<LspLocation> {
    let Some(items) = result.as_array() else {
        return Vec::new();
    };

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if let Some(loc) = extract_single_location(item, repo_root)
            && !out.contains(&loc)
        {
            out.push(loc);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const MOCK_LSP_PY: &str = r#"
import json, sys

def read_msg():
    content_length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        line_str = line.decode('utf-8', errors='replace').strip()
        if not line_str:
            if content_length is not None:
                break
            continue
        if line_str.lower().startswith('content-length:'):
            content_length = int(line_str.split(':', 1)[1].strip())
    body = sys.stdin.buffer.read(content_length)
    return json.loads(body.decode('utf-8'))

def send_msg(obj):
    data = json.dumps(obj).encode('utf-8')
    header = f"Content-Length: {len(data)}\r\n\r\n".encode('ascii')
    sys.stdout.buffer.write(header + data)
    sys.stdout.buffer.flush()

docs = {}
root_uri = ""

while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        root_uri = params.get("rootUri", "")
        # Emit a server notification and a server-to-client request before answering initialize
        # to verify the client skips notifications and replies to server requests cleanly.
        send_msg({"jsonrpc": "2.0", "method": "window/logMessage", "params": {"type": 3, "message": "booting"}})
        send_msg({"jsonrpc": "2.0", "id": 999, "method": "window/workDoneProgress/create", "params": {"token": "init"}})
        send_msg({"jsonrpc": "2.0", "id": req_id, "result": {"capabilities": {"hoverProvider": True, "referencesProvider": True}}})
    elif method == "textDocument/didOpen":
        td = params["textDocument"]
        docs[td["uri"]] = (td["version"], td["text"])
    elif method == "textDocument/didChange":
        td = params["textDocument"]
        text = params["contentChanges"][0]["text"]
        docs[td["uri"]] = (td["version"], text)
    elif method == "textDocument/hover":
        uri = params["textDocument"]["uri"]
        pos = params["position"]
        ver, text = docs.get(uri, (0, ""))
        line_text = text.splitlines()[pos["line"]] if pos["line"] < len(text.splitlines()) else ""
        send_msg({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {"uri": uri, "diagnostics": []}})
        send_msg({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "contents": {
                    "kind": "markdown",
                    "value": f"```rust\n{line_text.strip()}\n```\nversion={ver} col={pos['character']}"
                }
            }
        })
    elif method == "textDocument/references":
        uri = params["textDocument"]["uri"]
        other_uri = f"{root_uri}/src/my%20module.rs"
        send_msg({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": [
                {"uri": uri, "range": {"start": {"line": 4, "character": 8}, "end": {"line": 4, "character": 14}}},
                {"uri": other_uri, "range": {"start": {"line": 11, "character": 2}, "end": {"line": 11, "character": 8}}}
            ]
        })
    elif method == "shutdown":
        send_msg({"jsonrpc": "2.0", "id": req_id, "result": None})
    elif method == "exit":
        break
"#;

    #[test]
    fn server_spec_for_path_maps_known_and_unknown_extensions() {
        let rs = server_spec_for_path("src/main.rs").unwrap();
        assert_eq!(rs.binary, "rust-analyzer");
        assert_eq!(rs.language_id, "rust");
        assert!(rs.args.is_empty());

        let tsx = server_spec_for_path("web/App.tsx").unwrap();
        assert_eq!(tsx.binary, "typescript-language-server");
        assert_eq!(tsx.args, &["--stdio"]);
        assert_eq!(tsx.language_id, "typescript");

        let jsx = server_spec_for_path("web/App.jsx").unwrap();
        assert_eq!(jsx.language_id, "javascript");

        let go = server_spec_for_path("cmd/main.go").unwrap();
        assert_eq!(go.binary, "gopls");
        assert_eq!(go.language_id, "go");

        let py = server_spec_for_path("scripts/tool.py").unwrap();
        assert_eq!(py.language_id, "python");
        assert!(matches!(
            py.binary,
            "basedpyright-langserver" | "pyright-langserver" | "ty"
        ));

        for (path, language) in [("api.pyi", "python"), ("app.mts", "typescript"), ("app.cjs", "javascript")] {
            assert_eq!(server_spec_for_path(path).unwrap().language_id, language);
        }

        let lua = server_spec_for_path("lua/init.lua").unwrap();
        assert_eq!(lua.binary, "lua-language-server");
        assert_eq!(lua.language_id, "lua");

        assert!(server_spec_for_path("Cargo.toml").is_none());
        assert!(server_spec_for_path("README").is_none());
    }

    #[test]
    fn json_rpc_framing_round_trips_multiple_messages() {
        let mut buf = Vec::new();
        let m1 = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"});
        let m2 = json!({"jsonrpc": "2.0", "id": 2, "result": {"ok": "hello café"}});
        write_lsp_message(&mut buf, &m1).unwrap();
        write_lsp_message(&mut buf, &m2).unwrap();

        let mut reader = BufReader::new(Cursor::new(buf));
        assert_eq!(read_lsp_message(&mut reader).unwrap(), Some(m1));
        assert_eq!(read_lsp_message(&mut reader).unwrap(), Some(m2));
        assert_eq!(read_lsp_message(&mut reader).unwrap(), None);
    }

    #[test]
    fn file_uri_round_trip_decodes_percent_escapes_and_relative_paths() {
        let root = Path::new("/tmp/my repo");
        let file = root.join("src/hello world.rs");
        let uri = path_to_file_uri(&file);
        assert_eq!(uri, "file:///tmp/my%20repo/src/hello%20world.rs");

        let decoded = file_uri_to_path(&uri).unwrap();
        assert_eq!(decoded, file);

        assert_eq!(
            uri_to_repo_relative(&uri, root),
            "src/hello world.rs"
        );
        assert_eq!(
            file_uri_to_path("file://localhost/tmp/a%2Bb.rs"),
            Some(PathBuf::from("/tmp/a+b.rs"))
        );
        assert!(file_uri_to_path("https://example.com/a.rs").is_none());
    }

    #[test]
    fn extract_hover_text_handles_all_lsp_shapes() {
        assert_eq!(
            extract_hover_text(&json!({
                "contents": { "kind": "markdown", "value": "fn verify() -> bool" }
            })),
            "fn verify() -> bool"
        );
        assert_eq!(
            extract_hover_text(&json!({ "contents": "plain doc" })),
            "plain doc"
        );
        assert_eq!(
            extract_hover_text(&json!({
                "contents": [
                    { "language": "rust", "value": "fn foo()" },
                    "Does foo."
                ]
            })),
            "```rust\nfn foo()\n```\n\nDoes foo."
        );
        assert_eq!(extract_hover_text(&Value::Null), "");
    }

    #[test]
    fn missing_binary_message_is_clear_and_actionable() {
        let go_spec = server_spec_for_path("main.go").unwrap();
        assert_eq!(
            missing_binary_message("main.go", &go_spec),
            "No LSP server installed for .go (expected `gopls` on PATH)"
        );

        let py_spec = PYTHON_CANDIDATES[0].clone();
        assert_eq!(
            missing_binary_message("app.py", &py_spec),
            "No LSP server installed for .py (expected `basedpyright-langserver`, `pyright-langserver`, or `ty` on PATH)"
        );

        let mut mgr = LspManager::new();
        let err = mgr
            .hover_and_references(Path::new("/tmp"), "Cargo.toml", "", 1, 0)
            .unwrap_err();
        assert!(err.to_string().contains(".toml"));
        assert_eq!(mgr.active_server_count(), 0);
    }

    #[test]
    fn real_stdio_mock_lsp_hover_didchange_references_and_clean_drop() {
        let tmp = tempfile::tempdir().unwrap();
        let python = find_on_path("python3").expect("python3 required for stdio mock LSP test");

        let mut client = LspClient::from_command(
            "mock-lsp",
            python.to_str().unwrap(),
            &["-u", "-c", MOCK_LSP_PY],
            tmp.path(),
        )
        .expect("spawn and initialize mock LSP");

        let pid = client.child_pid();
        assert_eq!(client.server_name(), "mock-lsp");

        // First call opens the document (version 1).
        let info1 = client
            .hover_and_references(
                "src/lib.rs",
                "rust",
                "pub fn alpha() {}\nfn beta() {}\n",
                1,
                7,
            )
            .expect("first hover_and_references");

        assert_eq!(info1.server_name, "mock-lsp");
        assert!(info1.signature_and_docs.contains("pub fn alpha() {}"));
        assert!(info1.signature_and_docs.contains("version=1 col=7"));
        assert_eq!(
            info1.references,
            vec![
                LspLocation {
                    file: "src/lib.rs".to_string(),
                    line: 5,
                    col: 8,
                },
                LspLocation {
                    file: "src/my module.rs".to_string(),
                    line: 12,
                    col: 2,
                },
            ]
        );

        // Second call with updated content triggers textDocument/didChange (version 2).
        let info2 = client
            .hover_and_references(
                "src/lib.rs",
                "rust",
                "pub fn alpha_v2() {}\nfn beta() {}\n",
                1,
                7,
            )
            .expect("second hover_and_references after edit");
        assert!(info2.signature_and_docs.contains("pub fn alpha_v2() {}"));
        assert!(info2.signature_and_docs.contains("version=2 col=7"));

        // Drop must terminate the child cleanly without leaving a zombie or live process.
        drop(client);
        #[cfg(unix)]
        {
            let status = Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap();
            assert!(!status.success(), "mock LSP pid {pid} should be terminated on Drop");
        }
    }

    #[test]
    fn lsp_client_degrades_gracefully_when_references_times_out() {
        let tmp = tempfile::tempdir().unwrap();
        let python = find_on_path("python3").expect("python3 required for stdio mock LSP test");

        // Responds to initialize and hover, but intentionally never replies to references.
        let slow_refs_py = r#"
import json, sys, time

def read_msg():
    cl = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        s = line.decode('utf-8', errors='replace').strip()
        if not s:
            if cl is not None:
                break
            continue
        if s.lower().startswith('content-length:'):
            cl = int(s.split(':', 1)[1].strip())
    return json.loads(sys.stdin.buffer.read(cl).decode('utf-8'))

def send_msg(obj):
    data = json.dumps(obj).encode('utf-8')
    sys.stdout.buffer.write(f"Content-Length: {len(data)}\r\n\r\n".encode('ascii') + data)
    sys.stdout.buffer.flush()

while True:
    msg = read_msg()
    if msg is None:
        break
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        send_msg({"jsonrpc": "2.0", "id": rid, "result": {"capabilities": {}}})
    elif m == "textDocument/hover":
        send_msg({"jsonrpc": "2.0", "id": rid, "result": {"contents": "fn fast_hover()"}})
    elif m == "textDocument/references":
        time.sleep(5)
    elif m == "exit":
        break
"#;

        let mut client = LspClient::from_command(
            "slow-refs",
            python.to_str().unwrap(),
            &["-u", "-c", slow_refs_py],
            tmp.path(),
        )
        .expect("spawn slow-refs mock");
        client.set_timeouts(Duration::from_millis(1000), Duration::from_millis(120));

        let info = client
            .hover_and_references("src/lib.rs", "rust", "fn fast_hover() {}\n", 1, 3)
            .expect("hover succeeds even when references times out");
        assert_eq!(info.signature_and_docs, "fn fast_hover()");
        assert!(info.references.is_empty());
    }

    #[test]
    fn extract_definition_locations_supports_all_lsp_response_shapes() {
        let root = Path::new("/repo");
        assert!(extract_definition_locations(&Value::Null, root).is_empty());

        let single_loc = json!({
            "uri": "file:///repo/src/defs.rs",
            "range": {
                "start": { "line": 9, "character": 4 },
                "end": { "line": 9, "character": 12 }
            }
        });
        assert_eq!(
            extract_definition_locations(&single_loc, root),
            vec![LspLocation {
                file: "src/defs.rs".into(),
                line: 10,
                col: 4,
            }]
        );

        let links = json!([
            {
                "targetUri": "file:///repo/src/target.rs",
                "targetRange": {
                    "start": { "line": 20, "character": 0 },
                    "end": { "line": 30, "character": 1 }
                },
                "targetSelectionRange": {
                    "start": { "line": 21, "character": 7 },
                    "end": { "line": 21, "character": 15 }
                }
            },
            {
                "targetUri": "file:///repo/src/target.rs",
                "targetSelectionRange": {
                    "start": { "line": 21, "character": 7 },
                    "end": { "line": 21, "character": 15 }
                }
            }
        ]);
        assert_eq!(
            extract_definition_locations(&links, root),
            vec![LspLocation {
                file: "src/target.rs".into(),
                line: 22,
                col: 7,
            }]
        );
    }

    #[test]
    fn real_stdio_mock_lsp_definition_location_link_and_manager() {
        let tmp = tempfile::tempdir().unwrap();
        let python = find_on_path("python3").expect("python3 required for stdio mock LSP test");

        let mock_py = r#"
import json, sys

def read_msg():
    cl = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        s = line.decode('utf-8', errors='replace').strip()
        if not s:
            if cl is not None:
                break
            continue
        if s.lower().startswith('content-length:'):
            cl = int(s.split(':', 1)[1].strip())
    return json.loads(sys.stdin.buffer.read(cl).decode('utf-8'))

def send_msg(obj):
    data = json.dumps(obj).encode('utf-8')
    sys.stdout.buffer.write(f"Content-Length: {len(data)}\r\n\r\n".encode('ascii') + data)
    sys.stdout.buffer.flush()

root_uri = ""
while True:
    msg = read_msg()
    if msg is None:
        break
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        root_uri = msg["params"]["rootUri"]
        send_msg({"jsonrpc": "2.0", "id": rid, "result": {"capabilities": {"definitionProvider": True}}})
    elif m == "textDocument/definition":
        pos = msg["params"]["position"]
        if pos["line"] == 0:
            send_msg({
                "jsonrpc": "2.0",
                "id": rid,
                "result": [{
                    "targetUri": root_uri + "/src/defs.rs",
                    "targetRange": {"start": {"line": 2, "character": 0}, "end": {"line": 5, "character": 1}},
                    "targetSelectionRange": {"start": {"line": 3, "character": 7}, "end": {"line": 3, "character": 16}}
                }]
            })
        else:
            send_msg({
                "jsonrpc": "2.0",
                "id": rid,
                "result": [
                    {"uri": root_uri + "/src/a.rs", "range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 5}}},
                    {"uri": root_uri + "/src/b.rs", "range": {"start": {"line": 8, "character": 4}, "end": {"line": 8, "character": 9}}}
                ]
            })
    elif m == "shutdown":
        send_msg({"jsonrpc": "2.0", "id": rid, "result": None})
    elif m == "exit":
        break
"#;

        let client = LspClient::from_command(
            "mock-def-lsp",
            python.to_str().unwrap(),
            &["-u", "-c", mock_py],
            tmp.path(),
        )
        .expect("spawn mock-def-lsp");
        let mut manager = LspManager::new();
        manager.insert_client_for_test("rust", tmp.path(), client);

        let single = manager
            .definition(tmp.path(), "src/main.rs", "fn main() { helper(); }\n", 1, 12)
            .expect("single LocationLink definition");
        assert_eq!(single.server_name, "mock-def-lsp");
        assert_eq!(
            single.locations,
            vec![LspLocation {
                file: "src/defs.rs".into(),
                line: 4,
                col: 7,
            }]
        );

        let multi = manager
            .definition(tmp.path(), "src/main.rs", "fn main() {\n    trait_fn();\n}\n", 2, 4)
            .expect("multi Location definition");
        assert_eq!(multi.locations.len(), 2);
        assert_eq!(multi.locations[0].file, "src/a.rs");
        assert_eq!(multi.locations[1].file, "src/b.rs");
    }
}
