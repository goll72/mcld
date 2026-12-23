//! Client side of the Monocurl live bridge protocol.
//!
//! The desktop app listens on localhost and advertises itself with a
//! per-process discovery file. This module discovers the newest running app,
//! speaks line-delimited JSON-RPC over TCP, keeps the connection alive across
//! app restarts, and forwards document edits from the language server while
//! relaying diagnostics and `print` transcripts back to it.
//!
//! Spec: <https://github.com/monocurl/monocurl/blob/main/docs/live-protocol.md>

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

/// Live protocol version this client speaks.
pub const PROTOCOL_VERSION: u32 = 1;

/// Set to `0` to disable the live bridge.
pub const ENV_DISABLE: &str = "MONOCURL_LIVE";
/// Override the discovery directory (must match the app's value).
pub const ENV_DIR: &str = "MONOCURL_LIVE_DIR";

const CLIENT_NAME: &str = "mcld";
const RETRY_INTERVAL: Duration = Duration::from_millis(500);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// Wire types (field names are the protocol contract)
// ---------------------------------------------------------------------------

/// A position in a document. `line` is zero-based, `character` counts UTF-16
/// code units from the start of the line, and `offset` is the UTF-8 byte
/// offset from the start of the document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Position {
    pub line: usize,
    pub character: usize,
    pub offset: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Range {
    pub start: Position,
    pub end: Position,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DocumentKind {
    Scene,
    Library,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentSummary {
    pub path: PathBuf,
    pub kind: DocumentKind,
    pub active: bool,
    pub dirty: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiagnosticSource {
    Compile,
    Runtime,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Diagnostic {
    pub severity: Severity,
    pub source: DiagnosticSource,
    pub range: Range,
    pub title: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptEntry {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<Range>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slide: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PlaybackStatus {
    Playing,
    Paused,
    RuntimeError,
    CompileError,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlideSummary {
    pub index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Playback {
    pub status: PlaybackStatus,
    pub slide: usize,
    pub time: Option<f64>,
    pub slide_count: usize,
    pub slides: Vec<SlideSummary>,
    pub loading: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncState {
    pub text_version: usize,
    pub content_hash: String,
    pub settled: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentSnapshot {
    pub document: DocumentSummary,
    pub sync: SyncState,
    pub diagnostics: Vec<Diagnostic>,
    pub transcript: Vec<TranscriptEntry>,
    pub playback: Playback,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    pub token: String,
    pub client: ClientInfo,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResult {
    pub protocol_version: u32,
    pub app_version: String,
    pub pid: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscribeParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topics: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<PathBuf>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsChanged {
    pub path: PathBuf,
    pub sync: SyncState,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptChanged {
    pub path: PathBuf,
    pub sync: SyncState,
    pub transcript: Vec<TranscriptEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentsChanged {
    pub documents: Vec<DocumentSummary>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackChanged {
    pub path: PathBuf,
    pub playback: Playback,
}

/// A notification from the app that the language server cares about.
#[derive(Clone, Debug, PartialEq)]
pub enum LiveNotification {
    Diagnostics(DiagnosticsChanged),
    Transcript(TranscriptChanged),
    Documents(DocumentsChanged),
    Playback(PlaybackChanged),
}

/// Edits and requests the language server forwards to the app.
#[derive(Debug)]
pub enum BridgeCommand {
    DidOpen {
        path: PathBuf,
        text: String,
    },
    DidChange {
        path: PathBuf,
        text: String,
    },
    DidClose {
        path: PathBuf,
    },
    /// Forward an arbitrary live-protocol request and resolve its response.
    Request {
        method: String,
        params: Value,
        respond: tokio::sync::oneshot::Sender<Result<Value, String>>,
    },
}

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Instance {
    pub protocol_version: u32,
    pub pid: u32,
    pub port: u16,
    pub token: String,
    pub app_version: String,
    /// Unix seconds.
    pub started_at: u64,
}

impl Instance {
    pub fn addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.port))
    }
}

/// Whether the live bridge is enabled; `MONOCURL_LIVE=0` turns it off.
pub fn enabled() -> bool {
    !std::env::var(ENV_DISABLE).is_ok_and(|value| value == "0")
}

/// Directory containing the app's discovery files.
pub fn live_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(ENV_DIR) {
        if !dir.is_empty() {
            return Some(PathBuf::from(dir));
        }
    }

    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join("Library/Application Support/Monocurl/live"))
    }
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join("Monocurl").join("live"))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
            if !data.is_empty() {
                return Some(PathBuf::from(data).join("Monocurl").join("live"));
            }
        }
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share/Monocurl/live"))
    }
}

fn discover_entries_in(dir: &Path) -> Vec<(PathBuf, Instance)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut instances: Vec<(PathBuf, Instance)> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .filter_map(|path| {
            let text = std::fs::read_to_string(&path).ok()?;
            let instance: Instance = serde_json::from_str(&text).ok()?;
            (instance.protocol_version == PROTOCOL_VERSION).then_some((path, instance))
        })
        .collect();
    instances.sort_by_key(|(_, instance)| std::cmp::Reverse((instance.started_at, instance.pid)));
    instances
}

/// Discovery files in `dir`, newest first. Unparseable or incompatible files
/// are ignored; stale files whose port refuses are removed when connecting.
pub fn discover_instances_in(dir: &Path) -> Vec<Instance> {
    discover_entries_in(dir)
        .into_iter()
        .map(|(_, instance)| instance)
        .collect()
}

/// Instances in the default discovery directory, newest first.
pub fn discover_instances() -> Vec<Instance> {
    live_dir()
        .map(|dir| discover_instances_in(&dir))
        .unwrap_or_default()
}

/// Lowercase hex SHA-256 of a UTF-8 buffer, matching `SyncState::contentHash`.
pub fn content_hash(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Absolute, symlink-free path where possible, so app paths and editor paths
/// compare equal.
pub fn normalize_path(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

// ---------------------------------------------------------------------------
// Async connection + reconnecting bridge task
// ---------------------------------------------------------------------------

struct Conn {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
    next_id: u64,
}

impl Conn {
    fn new(stream: TcpStream) -> Self {
        let (read_half, write_half) = stream.into_split();
        Self {
            reader: BufReader::new(read_half),
            writer: write_half,
            next_id: 1,
        }
    }

    async fn send_request(&mut self, method: &str, params: Value) -> Result<u64, String> {
        write_jsonrpc_request(&mut self.writer, &mut self.next_id, method, params).await
    }

    async fn read_value(&mut self) -> Result<Value, String> {
        let mut line = String::new();
        loop {
            line.clear();
            let read = self
                .reader
                .read_line(&mut line)
                .await
                .map_err(|error| format!("reading from app: {error}"))?;
            if read == 0 {
                return Err("app closed the live connection".into());
            }
            if !line.trim().is_empty() {
                break;
            }
        }
        serde_json::from_str(line.trim())
            .map_err(|error| format!("malformed live message: {error}"))
    }

    /// Wait for the response matching `id`, buffering any notifications that
    /// arrive in the meantime so they are not lost.
    async fn wait_response(&mut self, id: u64, pending: &mut Vec<Value>) -> Result<Value, String> {
        loop {
            let value = self.read_value().await?;
            if value.get("id").and_then(Value::as_u64) == Some(id) && value.get("method").is_none()
            {
                if let Some(error) = value.get("error") {
                    let message = error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("request failed");
                    let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
                    return Err(format!("{message} (code {code})"));
                }
                return Ok(value.get("result").cloned().unwrap_or(Value::Null));
            }
            pending.push(value);
        }
    }
}

enum ConnectError {
    /// Nothing is listening on the advertised port: the discovery file is stale.
    Refused,
    Other(String),
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused => formatter.write_str("connection refused"),
            Self::Other(error) => formatter.write_str(error),
        }
    }
}

impl From<String> for ConnectError {
    fn from(error: String) -> Self {
        Self::Other(error)
    }
}

async fn connect_to(instance: &Instance) -> Result<(Conn, Vec<Value>), ConnectError> {
    let stream =
        match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(instance.addr())).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::ConnectionRefused => {
                return Err(ConnectError::Refused);
            }
            Ok(Err(error)) => {
                return Err(ConnectError::Other(format!(
                    "connecting to 127.0.0.1:{}: {error}",
                    instance.port
                )));
            }
            Err(_) => {
                return Err(ConnectError::Other(format!(
                    "connecting to 127.0.0.1:{} timed out",
                    instance.port
                )));
            }
        };
    stream.set_nodelay(true).ok();
    let mut conn = Conn::new(stream);
    let mut pending = Vec::new();

    let init_id = conn
        .send_request(
            "initialize",
            serde_json::to_value(InitializeParams {
                token: instance.token.clone(),
                client: ClientInfo {
                    name: CLIENT_NAME.into(),
                    version: Some(env!("CARGO_PKG_VERSION").into()),
                },
            })
            .map_err(|error| error.to_string())?,
        )
        .await?;
    let init_result =
        tokio::time::timeout(HANDSHAKE_TIMEOUT, conn.wait_response(init_id, &mut pending))
            .await
            .map_err(|_| "initialize timed out".to_string())??;
    let init_result: InitializeResult = serde_json::from_value(init_result)
        .map_err(|error| format!("bad initialize result: {error}"))?;
    if init_result.protocol_version != PROTOCOL_VERSION {
        return Err(ConnectError::Other(format!(
            "unsupported live protocol version {}",
            init_result.protocol_version
        )));
    }

    let subscribe_id = conn
        .send_request(
            "subscribe",
            serde_json::to_value(SubscribeParams {
                topics: Some(vec![
                    "diagnostics".into(),
                    "transcript".into(),
                    "documents".into(),
                    "playback".into(),
                ]),
                paths: None,
            })
            .map_err(|error| error.to_string())?,
        )
        .await?;
    tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        conn.wait_response(subscribe_id, &mut pending),
    )
    .await
    .map_err(|_| "subscribe timed out".to_string())??;

    Ok((conn, pending))
}

fn apply_command(
    tracked: &mut HashMap<PathBuf, String>,
    closed: &mut HashSet<PathBuf>,
    command: BridgeCommand,
) -> Option<(PathBuf, String, bool)> {
    match command {
        BridgeCommand::DidOpen { path, text } => {
            closed.remove(&path);
            tracked.insert(path.clone(), text.clone());
            Some((path, text, false))
        }
        BridgeCommand::DidChange { path, text } => {
            closed.remove(&path);
            tracked.insert(path.clone(), text.clone());
            Some((path, text, true))
        }
        BridgeCommand::DidClose { path } => {
            if tracked.remove(&path).is_some() {
                closed.insert(path);
            }
            None
        }
        BridgeCommand::Request {
            method, respond, ..
        } => {
            let _ = respond.send(Err(format!(
                "not connected to Monocurl app (request '{method}')"
            )));
            None
        }
    }
}

async fn write_jsonrpc_request(
    writer: &mut OwnedWriteHalf,
    next_id: &mut u64,
    method: &str,
    params: Value,
) -> Result<u64, String> {
    let id = *next_id;
    *next_id += 1;
    let line = format!(
        "{}\n",
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        })
    );
    writer
        .write_all(line.as_bytes())
        .await
        .map_err(|error| format!("writing {method}: {error}"))?;
    writer
        .flush()
        .await
        .map_err(|error| format!("flushing {method}: {error}"))?;
    Ok(id)
}

async fn send_command(
    writer: &mut OwnedWriteHalf,
    next_id: &mut u64,
    path: &Path,
    text: &str,
    changed: bool,
) -> Result<(), String> {
    let method = if changed {
        "document/setText"
    } else {
        "document/open"
    };
    let params = if changed {
        json!({ "path": path, "text": text })
    } else {
        json!({ "path": path, "focus": false })
    };
    let id = *next_id;
    *next_id += 1;
    let line = format!(
        "{}\n",
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        })
    );
    writer
        .write_all(line.as_bytes())
        .await
        .map_err(|error| format!("writing {method}: {error}"))?;
    writer
        .flush()
        .await
        .map_err(|error| format!("flushing {method}: {error}"))
}

async fn send_close(
    writer: &mut OwnedWriteHalf,
    next_id: &mut u64,
    path: &Path,
) -> Result<(), String> {
    write_jsonrpc_request(writer, next_id, "document/close", json!({ "path": path }))
        .await
        .map(|_| ())
}

fn response_result(value: &Value) -> Result<Value, String> {
    if let Some(error) = value.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("request failed");
        let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
        return Err(format!("{message} (code {code})"));
    }
    Ok(value.get("result").cloned().unwrap_or(Value::Null))
}

fn handle_incoming(value: Value, update: &Arc<dyn Fn(LiveNotification) + Send + Sync>) {
    if let Some(method) = value.get("method").and_then(Value::as_str) {
        let params = value.get("params").cloned().unwrap_or(Value::Null);
        match method {
            "diagnostics/changed" => match serde_json::from_value::<DiagnosticsChanged>(params) {
                Ok(notification) => update(LiveNotification::Diagnostics(notification)),
                Err(error) => {
                    tracing::warn!(%error, "invalid diagnostics/changed notification");
                }
            },
            "transcript/changed" => match serde_json::from_value::<TranscriptChanged>(params) {
                Ok(notification) => update(LiveNotification::Transcript(notification)),
                Err(error) => {
                    tracing::warn!(%error, "invalid transcript/changed notification");
                }
            },
            "documents/changed" => match serde_json::from_value::<DocumentsChanged>(params) {
                Ok(notification) => update(LiveNotification::Documents(notification)),
                Err(error) => {
                    tracing::warn!(%error, "invalid documents/changed notification");
                }
            },
            "playback/changed" => match serde_json::from_value::<PlaybackChanged>(params) {
                Ok(notification) => update(LiveNotification::Playback(notification)),
                Err(error) => {
                    tracing::warn!(%error, "invalid playback/changed notification");
                }
            },
            other => tracing::debug!(method = other, "ignoring live notification"),
        }
        return;
    }
    if value.get("id").is_none() {
        return;
    }
    if let Some(error) = value.get("error") {
        tracing::warn!(error = %error, "live request failed");
    }
}

enum ServeEnd {
    ConnectionClosed,
    Shutdown,
}

async fn serve_connection(
    conn: Conn,
    pending: Vec<Value>,
    rx: &mut mpsc::UnboundedReceiver<BridgeCommand>,
    tracked: &mut HashMap<PathBuf, String>,
    closed: &mut HashSet<PathBuf>,
    update: &Arc<dyn Fn(LiveNotification) + Send + Sync>,
) -> Result<ServeEnd, String> {
    let Conn {
        reader,
        mut writer,
        mut next_id,
    } = conn;

    for value in pending {
        handle_incoming(value, update);
    }

    // Bring the app up to date with documents already open in the editor,
    // including edits made before the first connection or while disconnected.
    for (path, text) in tracked.iter() {
        send_command(&mut writer, &mut next_id, path, text, false).await?;
        send_command(&mut writer, &mut next_id, path, text, true).await?;
    }
    // A close received while disconnected is still part of the desired
    // editor state.  Replay it so the app cannot retain a stale open tab.
    for path in closed.iter() {
        send_close(&mut writer, &mut next_id, path).await?;
    }

    let (line_tx, mut line_rx) = mpsc::unbounded_channel::<Result<String, String>>();
    let reader_task = tokio::spawn(async move {
        let mut lines = reader.lines();
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => {
                    if !line.trim().is_empty() && line_tx.send(Ok(line)).is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    let _ = line_tx.send(Err(error.to_string()));
                    break;
                }
            }
        }
    });

    let outcome = async {
        let mut pending_requests: HashMap<u64, tokio::sync::oneshot::Sender<Result<Value, String>>> =
            HashMap::new();
        loop {
            tokio::select! {
                line = line_rx.recv() => match line {
                    Some(Ok(line)) => match serde_json::from_str::<Value>(&line) {
                        Ok(value) => {
                            if let (Some(id), None) = (
                                value.get("id").and_then(Value::as_u64),
                                value.get("method"),
                            ) {
                                if let Some(respond) = pending_requests.remove(&id) {
                                    let _ = respond.send(response_result(&value));
                                    continue;
                                }
                            }
                            handle_incoming(value, update);
                        }
                        Err(error) => {
                            tracing::warn!(%error, "malformed line from live app");
                        }
                    },
                    Some(Err(error)) => return Err(error),
                    None => return Ok(ServeEnd::ConnectionClosed),
                },
                command = rx.recv() => match command {
                    Some(BridgeCommand::Request { method, params, respond }) => {
                        match write_jsonrpc_request(&mut writer, &mut next_id, &method, params).await {
                            Ok(id) => {
                                pending_requests.insert(id, respond);
                            }
                            Err(error) => {
                                let _ = respond.send(Err(error.clone()));
                                return Err(error);
                            }
                        }
                    }
                    Some(BridgeCommand::DidClose { path }) => {
                        apply_command(
                            tracked,
                            closed,
                            BridgeCommand::DidClose {
                                path: path.clone(),
                            },
                        );
                        send_close(&mut writer, &mut next_id, &path).await?;
                    }
                    Some(command) => {
                        if let Some((path, text, changed)) =
                            apply_command(tracked, closed, command)
                        {
                            send_command(&mut writer, &mut next_id, &path, &text, changed).await?;
                        }
                    }
                    None => return Ok(ServeEnd::Shutdown),
                },
            }
        }
    }
    .await;
    reader_task.abort();
    outcome
}

async fn run_bridge(
    mut rx: mpsc::UnboundedReceiver<BridgeCommand>,
    update: Arc<dyn Fn(LiveNotification) + Send + Sync>,
) {
    let mut tracked: HashMap<PathBuf, String> = HashMap::new();
    let mut closed: HashSet<PathBuf> = HashSet::new();

    loop {
        let mut connected: Option<(Conn, Vec<Value>)> = None;
        let dir = match live_dir() {
            Some(dir) => dir,
            None => PathBuf::new(),
        };
        for (file, instance) in discover_entries_in(&dir) {
            match connect_to(&instance).await {
                Ok(connection) => {
                    tracing::info!(
                        pid = instance.pid,
                        port = instance.port,
                        app_version = %instance.app_version,
                        "connected to Monocurl live bridge"
                    );
                    connected = Some(connection);
                    break;
                }
                Err(ConnectError::Refused) => {
                    tracing::debug!(
                        pid = instance.pid,
                        port = instance.port,
                        file = %file.display(),
                        "removing stale live discovery file"
                    );
                    let _ = std::fs::remove_file(&file);
                }
                Err(ConnectError::Other(error)) => {
                    tracing::debug!(
                        pid = instance.pid,
                        port = instance.port,
                        %error,
                        "could not connect to live app"
                    );
                }
            }
        }

        if let Some((conn, pending)) = connected {
            // Fold edits made while disconnected into the tracked snapshot;
            // the resync below sends the newest buffer to the app.
            while let Ok(command) = rx.try_recv() {
                apply_command(&mut tracked, &mut closed, command);
            }
            match serve_connection(conn, pending, &mut rx, &mut tracked, &mut closed, &update).await
            {
                Ok(ServeEnd::Shutdown) => return,
                Ok(ServeEnd::ConnectionClosed) => tracing::debug!("live connection closed"),
                Err(error) => tracing::debug!(%error, "live connection ended"),
            }
            if rx.is_closed() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        }

        // No app yet: keep accepting edits and retry discovery shortly.
        let retry = tokio::time::sleep(RETRY_INTERVAL);
        tokio::pin!(retry);
        loop {
            tokio::select! {
                _ = &mut retry => break,
                command = rx.recv() => match command {
                    Some(command) => {
                        apply_command(&mut tracked, &mut closed, command);
                    }
                    None => return,
                },
            }
        }
    }
}

/// Spawn the reconnecting live bridge task. Returns immediately; failures to
/// find or connect to the app are retried in the background.
pub fn spawn(
    command_rx: mpsc::UnboundedReceiver<BridgeCommand>,
    update: Arc<dyn Fn(LiveNotification) + Send + Sync>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run_bridge(command_rx, update))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn now_unix_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }

    #[test]
    fn content_hash_is_lowercase_sha256() {
        assert_eq!(
            content_hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            content_hash(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn discovery_sorts_newest_first_and_filters_versions() {
        let dir = std::env::temp_dir().join(format!(
            "mcld-live-discovery-{}-{}",
            std::process::id(),
            now_unix_secs()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, instance: Value| {
            std::fs::write(dir.join(name), serde_json::to_vec(&instance).unwrap()).unwrap();
        };
        write(
            "1.json",
            json!({
                "protocolVersion": 1,
                "pid": 1,
                "port": 1001,
                "token": "old",
                "appVersion": "0.4.0",
                "startedAt": 10,
            }),
        );
        write(
            "2.json",
            json!({
                "protocolVersion": 1,
                "pid": 2,
                "port": 1002,
                "token": "new",
                "appVersion": "0.5.0",
                "startedAt": 20,
            }),
        );
        write(
            "3.json",
            json!({
                "protocolVersion": 2,
                "pid": 3,
                "port": 1003,
                "token": "future",
                "appVersion": "0.6.0",
                "startedAt": 30,
            }),
        );
        std::fs::write(dir.join("bad.json"), b"not json").unwrap();
        let instances = discover_instances_in(&dir);
        let pids: Vec<u32> = instances.iter().map(|instance| instance.pid).collect();
        assert_eq!(pids, vec![2, 1]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wire_names_match_protocol() {
        let diagnostic = Diagnostic {
            severity: Severity::Warning,
            source: DiagnosticSource::Runtime,
            range: Range {
                start: Position {
                    line: 1,
                    character: 2,
                    offset: 3,
                },
                end: Position::default(),
            },
            title: "t".into(),
            message: "m".into(),
            hint: None,
        };
        assert_eq!(
            serde_json::to_value(&diagnostic).unwrap(),
            json!({
                "severity": "warning",
                "source": "runtime",
                "range": {
                    "start": {"line": 1, "character": 2, "offset": 3},
                    "end": {"line": 0, "character": 0, "offset": 0},
                },
                "title": "t",
                "message": "m",
            })
        );
        let transcript: TranscriptChanged = serde_json::from_value(json!({
            "path": "/tmp/a.mcs",
            "sync": {"textVersion": 2, "contentHash": "abc", "settled": true},
            "transcript": [{"text": "\"hi\"", "range": null, "slide": 1}],
        }))
        .unwrap();
        assert_eq!(transcript.transcript[0].range, None);
        assert_eq!(transcript.transcript[0].slide, Some(1));
    }
}
