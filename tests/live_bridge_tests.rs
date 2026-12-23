//! End-to-end tests for the LSP side of the Monocurl live bridge, driven
//! against a fake local app implementing the line-delimited JSON-RPC protocol.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_lsp::lsp_types::{
    ClientCapabilities, DidOpenTextDocumentParams, InitializeParams, InitializedParams,
    TextDocumentItem, Url,
};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::OwnedWriteHalf;
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

const TOKEN: &str = "test-secret-token";
const TIMEOUT: Duration = Duration::from_secs(8);

type TestStdout = tokio::io::BufReader<tokio::process::ChildStdout>;

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!("mcld-live-{label}-{}-{nanos}", std::process::id()))
}

struct FakeApp {
    commands: mpsc::UnboundedSender<FakeCommand>,
    events: mpsc::UnboundedReceiver<FakeEvent>,
}

enum FakeCommand {
    Send(String),
    Close,
}

enum FakeEvent {
    Ready,
    Request {
        id: Option<Value>,
        method: String,
        params: Value,
    },
    Error(String),
}

impl FakeApp {
    async fn start(dir: &Path, pid: u32, started_at: u64) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        std::fs::write(
            dir.join(format!("{pid}.json")),
            serde_json::to_vec(&json!({
                "protocolVersion": 1,
                "pid": pid,
                "port": port,
                "token": TOKEN,
                "appVersion": "0.5.0",
                "startedAt": started_at,
            }))
            .unwrap(),
        )
        .unwrap();

        let (command_tx, mut command_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read_half, mut writer) = stream.into_split();
            let mut reader = BufReader::new(read_half);
            if let Err(error) = handshake(&mut reader, &mut writer).await {
                let _ = event_tx.send(FakeEvent::Error(error));
                return;
            }
            let _ = event_tx.send(FakeEvent::Ready);
            let mut lines = reader.lines();
            loop {
                tokio::select! {
                    line = lines.next_line() => match line {
                        Ok(Some(line)) => {
                            if line.trim().is_empty() {
                                continue;
                            }
                            let value: Value = match serde_json::from_str(&line) {
                                Ok(value) => value,
                                Err(error) => {
                                    let _ = event_tx.send(FakeEvent::Error(format!("client sent malformed JSON: {error}")));
                                    return;
                                }
                            };
                            let Some(method) = value.get("method").and_then(Value::as_str) else {
                                continue;
                            };
                            let id = value.get("id").cloned();
                            let params = value.get("params").cloned().unwrap_or(Value::Null);
                            if event_tx
                                .send(FakeEvent::Request {
                                    id,
                                    method: method.to_string(),
                                    params,
                                })
                                .is_err()
                            {
                                return;
                            }
                        }
                        Ok(None) | Err(_) => return,
                    },
                    command = command_rx.recv() => match command {
                        Some(FakeCommand::Send(line)) => {
                            if writer.write_all(line.as_bytes()).await.is_err() {
                                return;
                            }
                            let _ = writer.flush().await;
                        }
                        Some(FakeCommand::Close) | None => return,
                    }
                }
            }
        });
        Self {
            commands: command_tx,
            events: event_rx,
        }
    }

    async fn wait_ready(&mut self) {
        loop {
            let event = tokio::time::timeout(TIMEOUT, self.events.recv())
                .await
                .expect("waiting for client handshake timed out")
                .expect("fake app event channel closed");
            match event {
                FakeEvent::Ready => return,
                FakeEvent::Error(error) => panic!("fake app handshake failed: {error}"),
                FakeEvent::Request { method, .. } => {
                    panic!("unexpected client request {method} before handshake")
                }
            }
        }
    }

    async fn expect_request_with_id(&mut self, expected: &str) -> (Value, Value) {
        loop {
            let event = tokio::time::timeout(TIMEOUT, self.events.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for client request {expected}"))
                .expect("fake app event channel closed");
            match event {
                FakeEvent::Ready => continue,
                FakeEvent::Error(error) => panic!("fake app error: {error}"),
                FakeEvent::Request { id, method, params } => {
                    assert_eq!(method, expected, "unexpected client request: {params}");
                    let id = id.expect("client request without id");
                    return (id, params);
                }
            }
        }
    }

    async fn expect_request(&mut self, expected: &str) -> Value {
        self.expect_request_with_id(expected).await.1
    }

    fn respond(&self, id: Value, result: Value) {
        self.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }));
    }

    fn respond_error(&self, id: Value, code: i64, message: &str) {
        self.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": code, "message": message},
        }));
    }

    fn send(&self, message: Value) {
        let mut line = serde_json::to_string(&message).unwrap();
        line.push('\n');
        self.commands.send(FakeCommand::Send(line)).unwrap();
    }

    fn send_notification(&self, method: &str, params: Value) {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }));
    }

    fn close(&self) {
        let _ = self.commands.send(FakeCommand::Close);
    }
}

async fn handshake(
    reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
    writer: &mut OwnedWriteHalf,
) -> Result<(), String> {
    let read_value =
        async |reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>| -> Result<Value, String> {
            let mut line = String::new();
            loop {
                line.clear();
                let read = reader
                    .read_line(&mut line)
                    .await
                    .map_err(|error| error.to_string())?;
                if read == 0 {
                    return Err("client closed connection during handshake".into());
                }
                if !line.trim().is_empty() {
                    return serde_json::from_str(line.trim()).map_err(|error| error.to_string());
                }
            }
        };
    let write_value = async |writer: &mut OwnedWriteHalf, value: Value| -> Result<(), String> {
        let mut line = serde_json::to_string(&value).map_err(|error| error.to_string())?;
        line.push('\n');
        writer
            .write_all(line.as_bytes())
            .await
            .map_err(|error| error.to_string())?;
        writer.flush().await.map_err(|error| error.to_string())
    };

    let initialize = read_value(reader).await?;
    if initialize.get("method").and_then(Value::as_str) != Some("initialize") {
        return Err(format!("first request was not initialize: {initialize}"));
    }
    let params = &initialize["params"];
    if params["token"].as_str() != Some(TOKEN) {
        return Err(format!("wrong token: {params}"));
    }
    if params["client"]["name"].as_str() != Some("mcld") {
        return Err(format!("unexpected client info: {params}"));
    }
    let id = initialize["id"].clone();
    write_value(
        writer,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": 1,
                "appVersion": "0.5.0",
                "pid": 4242,
            },
        }),
    )
    .await?;

    let subscribe = read_value(reader).await?;
    if subscribe.get("method").and_then(Value::as_str) != Some("subscribe") {
        return Err(format!("second request was not subscribe: {subscribe}"));
    }
    let topics = subscribe["params"]["topics"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for topic in ["diagnostics", "transcript", "documents", "playback"] {
        if !topics.iter().any(|value| value.as_str() == Some(topic)) {
            return Err(format!("subscribe did not include {topic}: {subscribe}"));
        }
    }
    write_value(
        writer,
        json!({
            "jsonrpc": "2.0",
            "id": subscribe["id"].clone(),
            "result": {},
        }),
    )
    .await?;
    Ok(())
}

async fn read_lsp_message<R>(stdout: &mut BufReader<R>) -> Value
where
    R: tokio::io::AsyncRead + Unpin,
{
    // Keep the BufReader alive across calls.  A single OS read can contain
    // several LSP frames; returning one frame must not discard the others.
    let mut content_length = None;
    loop {
        let mut line = String::new();
        let read = stdout
            .read_line(&mut line)
            .await
            .expect("read LSP header from mcld stdout");
        assert!(read > 0, "mcld closed stdout while reading LSP headers");
        if line == "\r\n" || line == "\n" {
            break;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(value) = lower.strip_prefix("content-length:") {
            content_length = Some(value.trim().parse::<usize>().expect("LSP Content-Length"));
        }
    }
    let len = content_length.expect("LSP Content-Length header");
    let mut body = vec![0u8; len];
    stdout
        .read_exact(&mut body)
        .await
        .expect("read LSP body from mcld stdout");
    serde_json::from_slice(&body).expect("valid JSON-RPC frame")
}

async fn write_lsp_message(stdin: &mut tokio::process::ChildStdin, message: Value) {
    let body = serde_json::to_string(&message).unwrap();
    let framed = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
    stdin.write_all(framed.as_bytes()).await.unwrap();
    stdin.flush().await.unwrap();
}

async fn lsp_request(
    stdin: &mut tokio::process::ChildStdin,
    stdout: &mut TestStdout,
    id: i64,
    method: &str,
    params: Value,
) -> Value {
    write_lsp_message(
        stdin,
        json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
    )
    .await;
    loop {
        let message = read_lsp_message(stdout).await;
        if message.get("id").and_then(Value::as_i64) == Some(id) {
            return message;
        }
    }
}

async fn wait_lsp_response(stdout: &mut TestStdout, id: i64) -> Value {
    loop {
        let message = read_lsp_message(stdout).await;
        if message.get("id").and_then(Value::as_i64) == Some(id) {
            return message;
        }
    }
}

async fn lsp_notify(stdin: &mut tokio::process::ChildStdin, method: &str, params: Value) {
    write_lsp_message(
        stdin,
        json!({"jsonrpc":"2.0","method":method,"params":params}),
    )
    .await;
}

fn spawn_mcld(live_dir: &Path) -> (Child, tokio::process::ChildStdin, TestStdout) {
    spawn_mcld_with_mode(live_dir, None)
}

fn spawn_mcld_with_mode(
    live_dir: &Path,
    live_mode: Option<&str>,
) -> (Child, tokio::process::ChildStdin, TestStdout) {
    let exe = env!("CARGO_BIN_EXE_mcld");
    let mut command = Command::new(exe);
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .env(
            "MCLD_STDLIB_DIR",
            std::env::temp_dir().join("mcld-integration-stdlib"),
        )
        .env("MONOCURL_LIVE_DIR", live_dir)
        .kill_on_drop(true);
    if let Some(mode) = live_mode {
        command.env("MONOCURL_LIVE", mode);
    } else {
        command.env_remove("MONOCURL_LIVE");
    }
    let mut child = command.spawn().expect("spawn mcld");
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    (child, stdin, stdout)
}

async fn initialize_lsp(stdin: &mut tokio::process::ChildStdin, stdout: &mut TestStdout) {
    let init = lsp_request(
        stdin,
        stdout,
        1,
        "initialize",
        serde_json::to_value(InitializeParams {
            capabilities: ClientCapabilities::default(),
            ..Default::default()
        })
        .unwrap(),
    )
    .await;
    assert!(init.get("result").is_some(), "{init}");
    lsp_notify(
        stdin,
        "initialized",
        serde_json::to_value(InitializedParams {}).unwrap(),
    )
    .await;
}

async fn did_open(stdin: &mut tokio::process::ChildStdin, url: &Url, text: &str) {
    lsp_notify(
        stdin,
        "textDocument/didOpen",
        serde_json::to_value(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: url.clone(),
                language_id: "monocurl".into(),
                version: 1,
                text: text.into(),
            },
        })
        .unwrap(),
    )
    .await;
}

/// Read publishDiagnostics frames until one satisfies `found`, returning that
/// frame's diagnostics and every diagnostics array seen for the URI along the
/// way (so stale updates can be asserted absent).
async fn wait_for_diagnostics(
    stdout: &mut TestStdout,
    uri: &Url,
    found: impl Fn(&[Value]) -> bool,
) -> (Vec<Value>, Vec<Vec<Value>>) {
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for diagnostics for {uri}"
        );
        let message = tokio::time::timeout(remaining, read_lsp_message(stdout))
            .await
            .expect("timed out reading LSP message");
        if message["method"] != "textDocument/publishDiagnostics"
            || message["params"]["uri"].as_str() != Some(uri.as_str())
        {
            continue;
        }
        let diagnostics = message["params"]["diagnostics"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        seen.push(diagnostics.clone());
        if found(&diagnostics) {
            return (diagnostics, seen);
        }
    }
}

fn pos(line: usize, character: usize, offset: usize) -> Value {
    json!({"line": line, "character": character, "offset": offset})
}

fn range(start: Value, end: Value) -> Value {
    json!({"start": start, "end": end})
}

#[tokio::test]
async fn lsp_reader_preserves_coalesced_frames() {
    let (mut writer, reader) = tokio::io::duplex(4096);
    let first = json!({"jsonrpc":"2.0", "id":1, "result":null});
    let second = json!({"jsonrpc":"2.0", "method":"textDocument/publishDiagnostics", "params":{}});
    let mut framed = Vec::new();
    for message in [&first, &second] {
        let body = serde_json::to_vec(message).unwrap();
        framed.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
        framed.extend_from_slice(&body);
    }
    writer.write_all(&framed).await.unwrap();
    drop(writer);
    let mut reader = BufReader::new(reader);
    assert_eq!(read_lsp_message(&mut reader).await, first);
    assert_eq!(read_lsp_message(&mut reader).await, second);
}

#[tokio::test]
async fn live_bridge_forwards_documents_and_publishes_app_results() {
    let base = unique_temp_dir("bridge");
    let live_dir = base.join("live");
    std::fs::create_dir_all(&live_dir).unwrap();
    let source_path = base.join("scene.mcs");
    let initial = "import std.math\nprint PI\n";
    std::fs::write(&source_path, initial).unwrap();
    let initial_hash = mcld::live::content_hash(initial);

    let mut app = FakeApp::start(&live_dir, 4242, now_unix_secs()).await;

    let (_child, mut stdin, mut stdout) = spawn_mcld(&live_dir);
    initialize_lsp(&mut stdin, &mut stdout).await;
    app.wait_ready().await;

    let url = Url::from_file_path(&source_path).unwrap();
    did_open(&mut stdin, &url, initial).await;

    let open = app.expect_request("document/open").await;
    assert_eq!(
        mcld::live::normalize_path(Path::new(open["path"].as_str().unwrap())),
        mcld::live::normalize_path(&source_path)
    );
    assert_eq!(open["focus"], false);

    // The app reports a runtime error for the open buffer.
    app.send_notification(
        "diagnostics/changed",
        json!({
            "path": source_path,
            "sync": {"textVersion": 1, "contentHash": initial_hash, "settled": true},
            "diagnostics": [{
                "severity": "error",
                "source": "runtime",
                "range": range(pos(1, 0, 20), pos(1, 4, 24)),
                "title": "Runtime Error",
                "message": "index 5 is out of bounds for a list of length 2",
                "hint": "valid indices are 0 to 1",
            }],
        }),
    );
    let (diagnostics, _) = wait_for_diagnostics(&mut stdout, &url, |diagnostics| {
        diagnostics.iter().any(|diagnostic| {
            diagnostic["message"]
                .as_str()
                .is_some_and(|m| m.contains("index 5"))
        })
    })
    .await;
    let runtime = diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic["message"]
                .as_str()
                .is_some_and(|message| message.contains("index 5"))
        })
        .unwrap();
    assert_eq!(runtime["source"], "monocurl");
    assert_eq!(runtime["severity"], 1);
    assert_eq!(runtime["code"], "runtime");
    assert_eq!(runtime["range"]["start"]["line"], 1);
    assert_eq!(runtime["range"]["start"]["character"], 0);
    assert_eq!(runtime["range"]["end"]["character"], 4);
    assert!(runtime["message"]
        .as_str()
        .unwrap()
        .contains("valid indices are 0 to 1"));

    // An edit is forwarded to the app as document/setText.
    let edited = "import std.math\nlet x = PI\nprint x\n";
    lsp_notify(
        &mut stdin,
        "textDocument/didChange",
        json!({
            "textDocument": {"uri": url, "version": 2},
            "contentChanges": [{"text": edited}],
        }),
    )
    .await;
    let set_text = app.expect_request("document/setText").await;
    assert_eq!(
        mcld::live::normalize_path(Path::new(set_text["path"].as_str().unwrap())),
        mcld::live::normalize_path(&source_path)
    );
    assert_eq!(set_text["text"], edited);

    // The app reports print output at the print call in the new buffer.
    let edited_hash = mcld::live::content_hash(edited);
    app.send_notification(
        "transcript/changed",
        json!({
            "path": source_path,
            "sync": {"textVersion": 2, "contentHash": edited_hash, "settled": true},
            "transcript": [{
                "text": "3.141592653589793",
                "range": range(pos(2, 0, 30), pos(2, 7, 37)),
                "slide": 1,
            }],
        }),
    );
    let (transcript_diagnostics, _) = wait_for_diagnostics(&mut stdout, &url, |diagnostics| {
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic["message"] == "3.141592653589793")
    })
    .await;
    let transcript = transcript_diagnostics
        .iter()
        .find(|diagnostic| diagnostic["message"] == "3.141592653589793")
        .unwrap();
    assert_eq!(transcript["severity"], 3);
    assert_eq!(transcript["source"], "monocurl");
    assert_eq!(transcript["code"], "transcript");
    assert_eq!(transcript["range"]["start"]["line"], 2);
    assert_eq!(transcript["range"]["end"]["character"], 7);

    // A stale notification (old hash) is dropped; a fresh one succeeds.
    app.send_notification(
        "diagnostics/changed",
        json!({
            "path": source_path,
            "sync": {"textVersion": 1, "contentHash": initial_hash, "settled": true},
            "diagnostics": [{
                "severity": "error",
                "source": "compile",
                "range": range(pos(0, 0, 0), pos(0, 1, 1)),
                "title": "Stale",
                "message": "stale diagnostic should be dropped",
            }],
        }),
    );
    app.send_notification(
        "diagnostics/changed",
        json!({
            "path": source_path,
            "sync": {"textVersion": 2, "contentHash": edited_hash, "settled": true},
            "diagnostics": [{
                "severity": "error",
                "source": "compile",
                "range": range(pos(1, 0, 17), pos(1, 11, 28)),
                "title": "Compile Error",
                "message": "fresh compile problem",
            }],
        }),
    );
    let (diagnostics, seen) = wait_for_diagnostics(&mut stdout, &url, |diagnostics| {
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic["message"] == "Compile Error: fresh compile problem")
    })
    .await;
    assert!(diagnostics
        .iter()
        .any(|diagnostic| diagnostic["code"] == "compile"));
    assert!(
        seen.iter().flatten().all(|diagnostic| {
            !diagnostic["message"]
                .as_str()
                .is_some_and(|message| message.contains("stale diagnostic"))
        }),
        "stale app update was published: {seen:?}"
    );

    app.close();
    drop(stdin);
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn live_bridge_reconnects_to_new_app_instance() {
    let base = unique_temp_dir("reconnect");
    let live_dir = base.join("live");
    std::fs::create_dir_all(&live_dir).unwrap();
    let source_path = base.join("scene.mcs");
    let text = "import std.math\nlet x = PI\nprint x\n";
    std::fs::write(&source_path, text).unwrap();

    let started = now_unix_secs();
    let mut first = FakeApp::start(&live_dir, 1111, started).await;

    let (_child, mut stdin, mut stdout) = spawn_mcld(&live_dir);
    initialize_lsp(&mut stdin, &mut stdout).await;
    first.wait_ready().await;
    let url = Url::from_file_path(&source_path).unwrap();
    did_open(&mut stdin, &url, text).await;
    let _ = first.expect_request("document/open").await;

    // The first app disappears; a newer instance appears with a new port.
    first.close();
    let mut second = FakeApp::start(&live_dir, 2222, started + 10).await;
    second.wait_ready().await;

    // The bridge reconnects and resynchronizes the open document.
    let open = second.expect_request("document/open").await;
    assert_eq!(open["focus"], false);
    let set_text = second.expect_request("document/setText").await;
    assert_eq!(set_text["text"], text);

    second.send_notification(
        "diagnostics/changed",
        json!({
            "path": source_path,
            "sync": {
                "textVersion": 5,
                "contentHash": mcld::live::content_hash(text),
                "settled": true,
            },
            "diagnostics": [{
                "severity": "warning",
                "source": "compile",
                "range": range(pos(1, 0, 17), pos(1, 11, 28)),
                "title": "Compile Warning",
                "message": "after reconnect",
            }],
        }),
    );
    let (diagnostics, _) = wait_for_diagnostics(&mut stdout, &url, |diagnostics| {
        diagnostics.iter().any(|diagnostic| {
            diagnostic["message"] == "Compile Warning: after reconnect"
                && diagnostic["severity"] == 2
        })
    })
    .await;
    assert!(diagnostics
        .iter()
        .any(|diagnostic| diagnostic["severity"] == 2));

    second.close();
    drop(stdin);
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn live_bridge_replays_close_received_while_disconnected() {
    let base = unique_temp_dir("close-reconnect");
    let live_dir = base.join("live");
    std::fs::create_dir_all(&live_dir).unwrap();
    let source_path = base.join("scene.mcs");
    let text = "print 1\n";
    std::fs::write(&source_path, text).unwrap();
    let url = Url::from_file_path(&source_path).unwrap();
    let started = now_unix_secs();

    let mut first = FakeApp::start(&live_dir, 8111, started).await;
    let (_child, mut stdin, mut stdout) = spawn_mcld(&live_dir);
    initialize_lsp(&mut stdin, &mut stdout).await;
    first.wait_ready().await;
    did_open(&mut stdin, &url, text).await;
    let _ = first.expect_request("document/open").await;

    first.close();
    lsp_notify(
        &mut stdin,
        "textDocument/didClose",
        json!({"textDocument": {"uri": url}}),
    )
    .await;

    let mut second = FakeApp::start(&live_dir, 8222, started + 10).await;
    second.wait_ready().await;
    let (app_id, params) = second.expect_request_with_id("document/close").await;
    assert_eq!(
        mcld::live::normalize_path(Path::new(params["path"].as_str().unwrap())),
        mcld::live::normalize_path(&source_path)
    );
    second.respond(app_id, json!({}));

    second.close();
    drop(stdin);
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn live_bridge_resyncs_edits_made_before_app_connects() {
    let base = unique_temp_dir("preconnect");
    let live_dir = base.join("live");
    std::fs::create_dir_all(&live_dir).unwrap();
    let source_path = base.join("scene.mcs");
    let on_disk = "import std.math\nprint 1\n";
    std::fs::write(&source_path, on_disk).unwrap();
    // Contains a syntax error so the local diagnostic publish is a clear
    // signal that the edit has been applied before the app appears.
    let edited = "import std.math\nlet x = (\n";

    let (_child, mut stdin, mut stdout) = spawn_mcld(&live_dir);
    initialize_lsp(&mut stdin, &mut stdout).await;
    let url = Url::from_file_path(&source_path).unwrap();
    did_open(&mut stdin, &url, on_disk).await;
    lsp_notify(
        &mut stdin,
        "textDocument/didChange",
        json!({
            "textDocument": {"uri": url, "version": 2},
            "contentChanges": [{"text": edited}],
        }),
    )
    .await;
    wait_for_diagnostics(&mut stdout, &url, |diagnostics| !diagnostics.is_empty()).await;

    // The app starts after the editor already has newer unsaved text. The
    // first connection must open the file and push the editor's buffer.
    let mut app = FakeApp::start(&live_dir, 3333, now_unix_secs()).await;
    app.wait_ready().await;
    let open = app.expect_request("document/open").await;
    assert_eq!(open["focus"], false);
    let set_text = app.expect_request("document/setText").await;
    assert_eq!(set_text["text"], edited);

    app.close();
    drop(stdin);
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn live_bridge_removes_stale_discovery_files() {
    let base = unique_temp_dir("stale");
    let live_dir = base.join("live");
    std::fs::create_dir_all(&live_dir).unwrap();

    // Hold the port while starting the real app so it cannot be reused.
    let stale_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let stale_port = stale_listener.local_addr().unwrap().port();
    let stale_file = live_dir.join("9999.json");
    std::fs::write(
        &stale_file,
        serde_json::to_vec(&json!({
            "protocolVersion": 1,
            "pid": 9999,
            "port": stale_port,
            "token": "stale",
            "appVersion": "0.5.0",
            "startedAt": now_unix_secs() + 100,
        }))
        .unwrap(),
    )
    .unwrap();

    let mut app = FakeApp::start(&live_dir, 4444, now_unix_secs()).await;
    drop(stale_listener);

    let (_child, mut stdin, mut stdout) = spawn_mcld(&live_dir);
    initialize_lsp(&mut stdin, &mut stdout).await;
    app.wait_ready().await;

    assert!(!stale_file.exists(), "stale discovery file was not removed");

    app.close();
    drop(stdin);
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn live_bridge_execute_commands_forward_to_app() {
    let base = unique_temp_dir("commands");
    let live_dir = base.join("live");
    std::fs::create_dir_all(&live_dir).unwrap();
    let source_path = base.join("scene.mcs");
    std::fs::write(&source_path, "print 1\n").unwrap();
    let url = Url::from_file_path(&source_path).unwrap();

    let mut app = FakeApp::start(&live_dir, 5555, now_unix_secs()).await;
    let (_child, mut stdin, mut stdout) = spawn_mcld(&live_dir);
    initialize_lsp(&mut stdin, &mut stdout).await;
    app.wait_ready().await;

    // documents/list round-trip.
    write_lsp_message(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "workspace/executeCommand",
            "params": {"command": "mcld.live.documents", "arguments": []},
        }),
    )
    .await;
    let (app_id, params) = app.expect_request_with_id("documents/list").await;
    assert_eq!(params, json!({}));
    app.respond(
        app_id,
        json!({
            "documents": [{
                "path": source_path,
                "kind": "scene",
                "active": true,
                "dirty": false,
            }],
        }),
    );
    let response = wait_lsp_response(&mut stdout, 10).await;
    assert!(response.get("error").is_none(), "{response}");
    assert_eq!(
        response["result"]["documents"][0]["kind"],
        Value::String("scene".into())
    );

    // A file URI argument is converted to a filesystem path for document/open.
    write_lsp_message(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "workspace/executeCommand",
            "params": {"command": "mcld.live.open", "arguments": [url.to_string()]},
        }),
    )
    .await;
    let (app_id, params) = app.expect_request_with_id("document/open").await;
    assert_eq!(
        mcld::live::normalize_path(Path::new(params["path"].as_str().unwrap())),
        mcld::live::normalize_path(&source_path)
    );
    app.respond(
        app_id,
        json!({
            "path": source_path,
            "kind": "scene",
            "active": true,
            "dirty": false,
        }),
    );
    let response = wait_lsp_response(&mut stdout, 11).await;
    assert!(response.get("error").is_none(), "{response}");

    // Params objects pass through unchanged to playback/seek.
    write_lsp_message(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "workspace/executeCommand",
            "params": {
                "command": "mcld.live.seek",
                "arguments": [{"path": source_path, "slide": 2}],
            },
        }),
    )
    .await;
    let (app_id, params) = app.expect_request_with_id("playback/seek").await;
    assert_eq!(params["slide"], 2);
    assert_eq!(
        mcld::live::normalize_path(Path::new(params["path"].as_str().unwrap())),
        mcld::live::normalize_path(&source_path)
    );
    app.respond(app_id, json!({}));
    let response = wait_lsp_response(&mut stdout, 12).await;
    assert!(response.get("error").is_none(), "{response}");

    // App errors are reported back as LSP request errors.
    write_lsp_message(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "workspace/executeCommand",
            "params": {
                "command": "mcld.live.get",
                "arguments": [{"path": source_path}],
            },
        }),
    )
    .await;
    let (app_id, _) = app.expect_request_with_id("document/get").await;
    app.respond_error(app_id, -32002, "path is not open in the app");
    let response = wait_lsp_response(&mut stdout, 13).await;
    let error = response.get("error").expect("error response");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|message| message.contains("path is not open")),
        "{response}"
    );

    // Locally rejected commands never reach the app.
    write_lsp_message(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 14,
            "method": "workspace/executeCommand",
            "params": {"command": "mcld.live.nope", "arguments": []},
        }),
    )
    .await;
    let response = wait_lsp_response(&mut stdout, 14).await;
    assert!(response.get("error").is_some(), "{response}");

    app.close();
    drop(stdin);
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn live_bridge_converts_utf16_app_ranges_for_utf8_clients() {
    let base = unique_temp_dir("utf8-ranges");
    let live_dir = base.join("live");
    std::fs::create_dir_all(&live_dir).unwrap();
    let source_path = base.join("scene.mcs");
    let text = "let s = 1\nprint \"😀\" + s\n";
    std::fs::write(&source_path, text).unwrap();
    let url = Url::from_file_path(&source_path).unwrap();
    let line = text.lines().nth(1).unwrap();
    let byte_column = line.find(" + s").unwrap() + 3;
    let utf16_column = line[..byte_column].encode_utf16().count();
    let line_start = text.find("\nprint").unwrap() + 1;
    let offset = line_start + byte_column;

    let mut app = FakeApp::start(&live_dir, 9111, now_unix_secs()).await;
    let (_child, mut stdin, mut stdout) = spawn_mcld(&live_dir);
    let init = lsp_request(
        &mut stdin,
        &mut stdout,
        1,
        "initialize",
        json!({"capabilities": {"general": {"positionEncodings": ["utf-8"]}}}),
    )
    .await;
    assert_eq!(init["result"]["capabilities"]["positionEncoding"], "utf-8");
    lsp_notify(&mut stdin, "initialized", json!({})).await;
    app.wait_ready().await;
    did_open(&mut stdin, &url, text).await;
    let _open = app.expect_request("document/open").await;

    app.send_notification(
        "diagnostics/changed",
        json!({
            "path": source_path,
            "sync": {"textVersion": 1, "contentHash": mcld::live::content_hash(text), "settled": true},
            "diagnostics": [{
                "severity": "error",
                "source": "runtime",
                "range": range(
                    pos(1, utf16_column, offset),
                    pos(1, utf16_column + 1, offset + 1)
                ),
                "title": "Unicode range",
                "message": "range conversion",
            }],
        }),
    );
    let (diagnostics, _) = wait_for_diagnostics(&mut stdout, &url, |diagnostics| {
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic["message"] == "Unicode range: range conversion")
    })
    .await;
    let diagnostic = diagnostics
        .iter()
        .find(|diagnostic| diagnostic["message"] == "Unicode range: range conversion")
        .unwrap();
    assert_eq!(diagnostic["range"]["start"]["character"], byte_column);
    assert_eq!(diagnostic["range"]["end"]["character"], byte_column + 1);

    app.close();
    drop(stdin);
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn live_bridge_disabled_mode_rejects_commands() {
    let base = unique_temp_dir("disabled");
    let live_dir = base.join("live");
    std::fs::create_dir_all(&live_dir).unwrap();
    let (_child, mut stdin, mut stdout) = spawn_mcld_with_mode(&live_dir, Some("0"));
    initialize_lsp(&mut stdin, &mut stdout).await;

    let response = lsp_request(
        &mut stdin,
        &mut stdout,
        10,
        "workspace/executeCommand",
        json!({"command": "mcld.live.documents", "arguments": []}),
    )
    .await;
    let message = response["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("disabled or not initialized"),
        "{response}"
    );

    drop(stdin);
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn live_bridge_disconnected_commands_return_an_error() {
    let base = unique_temp_dir("disconnected");
    let live_dir = base.join("live");
    std::fs::create_dir_all(&live_dir).unwrap();
    let (_child, mut stdin, mut stdout) = spawn_mcld(&live_dir);
    initialize_lsp(&mut stdin, &mut stdout).await;

    let response = lsp_request(
        &mut stdin,
        &mut stdout,
        11,
        "workspace/executeCommand",
        json!({"command": "mcld.live.documents", "arguments": []}),
    )
    .await;
    let message = response["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("not connected"), "{response}");

    drop(stdin);
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn live_bridge_did_close_closes_app_document_and_clears_diagnostics() {
    let base = unique_temp_dir("close");
    let live_dir = base.join("live");
    std::fs::create_dir_all(&live_dir).unwrap();
    let source_path = base.join("scene.mcs");
    let text = "print 1\n";
    std::fs::write(&source_path, text).unwrap();
    let url = Url::from_file_path(&source_path).unwrap();
    let hash = mcld::live::content_hash(text);

    let mut app = FakeApp::start(&live_dir, 7777, now_unix_secs()).await;
    let (_child, mut stdin, mut stdout) = spawn_mcld(&live_dir);
    initialize_lsp(&mut stdin, &mut stdout).await;
    app.wait_ready().await;
    did_open(&mut stdin, &url, text).await;
    let _open = app.expect_request("document/open").await;

    app.send_notification(
        "diagnostics/changed",
        json!({
            "path": source_path,
            "sync": {"textVersion": 1, "contentHash": hash, "settled": true},
            "diagnostics": [{
                "severity": "warning",
                "source": "compile",
                "range": range(pos(0, 0, 0), pos(0, 1, 1)),
                "title": "Close test",
                "message": "diagnostic before close",
            }],
        }),
    );
    wait_for_diagnostics(&mut stdout, &url, |diagnostics| {
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic["message"] == "Close test: diagnostic before close")
    })
    .await;

    lsp_notify(
        &mut stdin,
        "textDocument/didClose",
        json!({"textDocument": {"uri": url}}),
    )
    .await;
    let (app_id, params) = app.expect_request_with_id("document/close").await;
    assert_eq!(
        mcld::live::normalize_path(Path::new(params["path"].as_str().unwrap())),
        mcld::live::normalize_path(&source_path)
    );
    app.respond(app_id, json!({}));
    wait_for_diagnostics(&mut stdout, &url, |diagnostics| diagnostics.is_empty()).await;

    app.close();
    drop(stdin);
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn slide_code_lens_requests_and_executes_preview_seek() {
    let base = unique_temp_dir("code-lens");
    let live_dir = base.join("live");
    std::fs::create_dir_all(&live_dir).unwrap();
    let source_path = base.join("scene.mcs");
    let text = "let x = 1\nslide \"one\"\nprint x\nslide \"two\"\nprint x\n";
    std::fs::write(&source_path, text).unwrap();
    let url = Url::from_file_path(&source_path).unwrap();

    let mut app = FakeApp::start(&live_dir, 6666, now_unix_secs()).await;
    let (_child, mut stdin, mut stdout) = spawn_mcld(&live_dir);
    initialize_lsp(&mut stdin, &mut stdout).await;
    app.wait_ready().await;
    did_open(&mut stdin, &url, text).await;
    let _open = app.expect_request("document/open").await;

    let response = lsp_request(
        &mut stdin,
        &mut stdout,
        20,
        "textDocument/codeLens",
        json!({"textDocument": {"uri": url}}),
    )
    .await;
    let lenses = response["result"].as_array().expect("code lens array");
    assert_eq!(lenses.len(), 2, "{response}");
    assert_eq!(lenses[0]["range"]["start"]["line"], 1);
    assert_eq!(lenses[1]["range"]["start"]["line"], 3);
    let command = lenses[0]["command"].clone();
    assert_eq!(command["command"], "mcld.live.seek");
    assert_eq!(command["arguments"][0]["slide"], 1);

    write_lsp_message(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "workspace/executeCommand",
            "params": {"command": command["command"], "arguments": command["arguments"]},
        }),
    )
    .await;
    let (app_id, params) = app.expect_request_with_id("playback/seek").await;
    assert_eq!(params["slide"], 1);
    assert_eq!(
        mcld::live::normalize_path(Path::new(params["path"].as_str().unwrap())),
        mcld::live::normalize_path(&source_path)
    );
    app.respond(app_id, json!({}));
    let executed = wait_lsp_response(&mut stdout, 21).await;
    assert!(executed.get("error").is_none(), "{executed}");

    app.close();
    drop(stdin);
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn live_bridge_tracks_notifications_and_rangeless_transcript() {
    let base = unique_temp_dir("notifications");
    let live_dir = base.join("live");
    std::fs::create_dir_all(&live_dir).unwrap();
    let source_path = base.join("scene.mcs");
    let text = "import std.math\nprint PI\n";
    std::fs::write(&source_path, text).unwrap();

    let mut app = FakeApp::start(&live_dir, 6666, now_unix_secs()).await;
    let (_child, mut stdin, mut stdout) = spawn_mcld(&live_dir);
    initialize_lsp(&mut stdin, &mut stdout).await;
    app.wait_ready().await;

    let url = Url::from_file_path(&source_path).unwrap();
    did_open(&mut stdin, &url, text).await;
    let _ = app.expect_request("document/open").await;

    // Notifications are processed in order on the bridge; the transcript
    // publish below is therefore only visible after the earlier documents
    // and playback notifications have been applied.
    app.send_notification(
        "documents/changed",
        json!({
            "documents": [{
                "path": source_path,
                "kind": "scene",
                "active": true,
                "dirty": true,
            }],
        }),
    );
    app.send_notification(
        "playback/changed",
        json!({
            "path": source_path,
            "playback": {
                "status": "paused",
                "slide": 2,
                "time": 0.5,
                "slideCount": 4,
                "slides": [{"index": 1, "name": "Area", "duration": 1.7}],
                "loading": false,
            },
        }),
    );
    app.send_notification(
        "transcript/changed",
        json!({
            "path": source_path,
            "sync": {
                "textVersion": 1,
                "contentHash": mcld::live::content_hash(text),
                "settled": true,
            },
            "transcript": [{"text": "from an imported library", "slide": 1}],
        }),
    );
    let (diagnostics, _) = wait_for_diagnostics(&mut stdout, &url, |diagnostics| {
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic["message"] == "from an imported library")
    })
    .await;
    let transcript = diagnostics
        .iter()
        .find(|diagnostic| diagnostic["message"] == "from an imported library")
        .expect("rangeless transcript entry was dropped");
    assert_eq!(transcript["code"], "transcript");
    assert_eq!(transcript["range"]["start"]["line"], 0);
    assert_eq!(transcript["range"]["start"]["character"], 0);

    write_lsp_message(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "workspace/executeCommand",
            "params": {"command": "mcld.live.state", "arguments": []},
        }),
    )
    .await;
    let response = wait_lsp_response(&mut stdout, 20).await;
    assert!(response.get("error").is_none(), "{response}");
    let state = &response["result"];
    assert_eq!(state["documents"][0]["active"], true);
    assert_eq!(state["documents"][0]["dirty"], true);
    assert_eq!(
        mcld::live::normalize_path(Path::new(state["playback"][0]["path"].as_str().unwrap())),
        mcld::live::normalize_path(&source_path)
    );
    assert_eq!(state["playback"][0]["playback"]["slide"], 2);
    assert_eq!(state["playback"][0]["playback"]["status"], "paused");

    app.close();
    drop(stdin);
    let _ = std::fs::remove_dir_all(&base);
}
