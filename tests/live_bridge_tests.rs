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
    Request { method: String, params: Value },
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
                            let params = value.get("params").cloned().unwrap_or(Value::Null);
                            if event_tx.send(FakeEvent::Request { method: method.to_string(), params }).is_err() {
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

    async fn expect_request(&mut self, expected: &str) -> Value {
        loop {
            let event = tokio::time::timeout(TIMEOUT, self.events.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for client request {expected}"))
                .expect("fake app event channel closed");
            match event {
                FakeEvent::Ready => continue,
                FakeEvent::Error(error) => panic!("fake app error: {error}"),
                FakeEvent::Request { method, params } => {
                    assert_eq!(method, expected, "unexpected client request: {params}");
                    return params;
                }
            }
        }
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
    for topic in ["diagnostics", "transcript"] {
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

async fn read_lsp_message(stdout: &mut tokio::process::ChildStdout) -> Value {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if let Some(message) = try_parse_lsp(&buf) {
            return message;
        }
        let read = stdout
            .read(&mut chunk)
            .await
            .expect("read from mcld stdout");
        if read == 0 {
            panic!(
                "mcld closed stdout; buffered: {:?}",
                String::from_utf8_lossy(&buf)
            );
        }
        buf.extend_from_slice(&chunk[..read]);
    }
}

fn try_parse_lsp(buf: &[u8]) -> Option<Value> {
    let text = String::from_utf8_lossy(buf);
    let header_end = text.find("\r\n\r\n").or_else(|| text.find("\n\n"))?;
    let header = text[..header_end].to_ascii_lowercase();
    let len: usize = header
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse().ok())?;
    let body_start = header_end
        + if text[header_end..].starts_with("\r\n\r\n") {
            4
        } else {
            2
        };
    if buf.len() < body_start + len {
        return None;
    }
    let body = String::from_utf8_lossy(&buf[body_start..body_start + len]);
    serde_json::from_str(&body).ok()
}

async fn write_lsp_message(stdin: &mut tokio::process::ChildStdin, message: Value) {
    let body = serde_json::to_string(&message).unwrap();
    let framed = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
    stdin.write_all(framed.as_bytes()).await.unwrap();
    stdin.flush().await.unwrap();
}

async fn lsp_request(
    stdin: &mut tokio::process::ChildStdin,
    stdout: &mut tokio::process::ChildStdout,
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

async fn lsp_notify(stdin: &mut tokio::process::ChildStdin, method: &str, params: Value) {
    write_lsp_message(
        stdin,
        json!({"jsonrpc":"2.0","method":method,"params":params}),
    )
    .await;
}

fn spawn_mcld(
    live_dir: &Path,
) -> (
    Child,
    tokio::process::ChildStdin,
    tokio::process::ChildStdout,
) {
    let exe = env!("CARGO_BIN_EXE_mcld");
    let mut child = Command::new(exe)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .env(
            "MCLD_STDLIB_DIR",
            std::env::temp_dir().join("mcld-integration-stdlib"),
        )
        .env("MONOCURL_LIVE_DIR", live_dir)
        .env_remove("MONOCURL_LIVE")
        .kill_on_drop(true)
        .spawn()
        .expect("spawn mcld");
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    (child, stdin, stdout)
}

async fn initialize_lsp(
    stdin: &mut tokio::process::ChildStdin,
    stdout: &mut tokio::process::ChildStdout,
) {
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
    stdout: &mut tokio::process::ChildStdout,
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
