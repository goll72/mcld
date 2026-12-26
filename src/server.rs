//! `Backend`: async-lsp `LanguageServer` implementation.
//! Notification handlers return `ControlFlow` and spawn async work onto the
//! tokio runtime; request handlers return boxed async futures.

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_lsp::lsp_types::{self as lsp_types, notification, request};
use async_lsp::{ClientSocket, ErrorCode, LanguageServer, ResponseError};
use futures::future::BoxFuture;
use serde_json::{json, Value};
use tokio::sync::{mpsc, RwLock};

use crate::complete::CompletionContext;
use crate::document::Document;
use crate::hover;
use crate::live;
use crate::positions::PositionEncoding;
use crate::semantic_tokens_legend;
use crate::state::{Docs, SharedDoc, State};
use crate::stdlib::AsyncStdlibIndex;

/// Commands exposed through `workspace/executeCommand`.
const LIVE_COMMANDS: &[&str] = &[
    "mcld.live.documents",
    "mcld.live.open",
    "mcld.live.get",
    "mcld.live.close",
    "mcld.live.play",
    "mcld.live.pause",
    "mcld.live.seek",
    "mcld.live.capture",
    "mcld.live.state",
];

const LIVE_REQUEST_TIMEOUT: Duration = Duration::from_secs(35);

/// Cached local lint diagnostics for one open document version.
struct CachedLocalDiagnostics {
    doc_version: i32,
    diagnostics: Vec<lsp_types::Diagnostic>,
}

/// Latest values the running Monocurl app reported for one path.
#[derive(Default)]
struct LiveDocumentState {
    diagnostics: Option<live::DiagnosticsChanged>,
    transcript: Option<live::TranscriptChanged>,
    playback: Option<live::Playback>,
}

/// One recorded full semantic-token stream, reusable while the document
/// version and resolved import set stay the same.
struct CachedSemanticTokens {
    result_id: String,
    tokens: Arc<Vec<lsp_types::SemanticToken>>,
    doc_version: i32,
    imports: Arc<[crate::imports::ImportInfo]>,
}

type SemanticTokensCache = HashMap<lsp_types::Url, Vec<CachedSemanticTokens>>;

/// State shared between request handlers and the live-bridge tasks.
struct Shared {
    docs: Arc<Docs>,
    /// Synchronous copy used by notification handlers such as `didOpen`,
    /// which cannot await the async state lock.
    position_encoding: Arc<std::sync::RwLock<PositionEncoding>>,
    client: ClientSocket,
    /// Local diagnostics by URI, for combining with app diagnostics.
    local_diagnostics: Mutex<HashMap<lsp_types::Url, CachedLocalDiagnostics>>,
    /// Last LSP document version seen from the editor (for publish version).
    client_versions: Mutex<HashMap<lsp_types::Url, i32>>,
    /// App diagnostics/transcript/playback keyed by normalized path.
    live_documents: Mutex<HashMap<PathBuf, LiveDocumentState>>,
    /// Latest `documents/changed` snapshot from the app.
    live_documents_list: Mutex<Vec<live::DocumentSummary>>,
    /// Commands to forward to the app; `None` until the bridge is started (or
    /// when it is disabled).
    live_tx: Mutex<Option<mpsc::UnboundedSender<live::BridgeCommand>>>,
    /// Whether the client opted into dynamic watched-file registration.
    watch_registration: AtomicBool,
    /// Monotonic counter for semantic-token `resultId` values.
    next_tokens_id: AtomicU64,
    /// Generation of the latest workspace-refresh request; superseded
    /// refresh tasks bail out instead of re-linting every document.
    workspace_refresh_generation: AtomicU64,
    /// Content hash cache for live-bridge merging, keyed by
    /// `(url, document version)`, so one edit is hashed once per cycle.
    live_hash_cache: Mutex<HashMap<(lsp_types::Url, i32), String>>,
    /// Recent full semantic-token streams per URI (bounded) for delta diffs.
    semantic_tokens_cache: Mutex<SemanticTokensCache>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn compute_diagnostics(st: &State, docs: &Docs, doc: &Document) -> Vec<lsp_types::Diagnostic> {
    let open_docs = docs.entries();
    crate::lints::compute_with_workspace(
        doc,
        &st.stdlib,
        &st.root,
        Some(st.workspace.as_ref()),
        &open_docs,
    )
}

impl Shared {
    fn send_live(&self, command: live::BridgeCommand) {
        if let Some(tx) = lock(&self.live_tx).as_ref() {
            let _ = tx.send(command);
        }
    }

    /// Forward one request to the Monocurl app and await its response.
    async fn live_request(&self, method: &str, params: Value) -> Result<Value, ResponseError> {
        let tx = lock(&self.live_tx).clone().ok_or_else(|| {
            ResponseError::new(
                ErrorCode::REQUEST_FAILED,
                "Monocurl live bridge is disabled or not initialized",
            )
        })?;
        let (response_tx, response_rx) = tokio::sync::oneshot::channel();
        tx.send(live::BridgeCommand::Request {
            method: method.to_string(),
            params,
            respond: response_tx,
        })
        .map_err(|_| {
            ResponseError::new(ErrorCode::REQUEST_FAILED, "Monocurl live bridge is stopped")
        })?;
        match tokio::time::timeout(LIVE_REQUEST_TIMEOUT, response_rx).await {
            Ok(Ok(Ok(result))) => Ok(result),
            Ok(Ok(Err(error))) => Err(ResponseError::new(
                ErrorCode::REQUEST_FAILED,
                format!("Monocurl live request '{method}' failed: {error}"),
            )),
            Ok(Err(_)) => Err(ResponseError::new(
                ErrorCode::REQUEST_FAILED,
                format!("Monocurl live request '{method}' was cancelled"),
            )),
            Err(_) => Err(ResponseError::new(
                ErrorCode::REQUEST_FAILED,
                format!("Monocurl live request '{method}' timed out"),
            )),
        }
    }

    /// Cached app document/playback snapshots received via notifications.
    fn live_state_snapshot(&self) -> Value {
        let documents = lock(&self.live_documents_list).clone();
        let map = lock(&self.live_documents);
        let mut playback: Vec<(String, &live::Playback)> = map
            .iter()
            .filter_map(|(path, state)| {
                state
                    .playback
                    .as_ref()
                    .map(|playback| (path.to_string_lossy().into_owned(), playback))
            })
            .collect();
        playback.sort_by(|a, b| a.0.cmp(&b.0));
        let playback: Vec<Value> = playback
            .into_iter()
            .map(|(path, playback)| json!({ "path": path, "playback": playback }))
            .collect();
        json!({ "documents": documents, "playback": playback })
    }

    /// Start the background live-bridge task once the LSP session has
    /// initialized. Keeps `Shared` weakly referenced from the update task so
    /// dropping the backend closes the command channel and stops reconnecting.
    fn start_live(self: &Arc<Self>) {
        if !live::enabled() || tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let mut slot = lock(&self.live_tx);
        if slot.is_some() {
            return;
        }
        let (command_tx, command_rx) = mpsc::unbounded_channel();
        let (update_tx, mut update_rx) = mpsc::unbounded_channel();
        let shared = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(notification) = update_rx.recv().await {
                let Some(shared) = shared.upgrade() else {
                    break;
                };
                shared.apply_live(notification).await;
            }
        });
        live::spawn(
            command_rx,
            Arc::new(move |notification| {
                let _ = update_tx.send(notification);
            }),
        );
        *slot = Some(command_tx);
    }

    fn merge_live_diagnostics(
        &self,
        url: &lsp_types::Url,
        doc_version: i32,
        path: &Path,
        text: &str,
        doc: &Document,
    ) -> Vec<lsp_types::Diagnostic> {
        let mut diagnostics = Vec::new();
        if let Some(cached) = lock(&self.local_diagnostics).get(url) {
            if cached.doc_version == doc_version {
                diagnostics.extend(cached.diagnostics.iter().cloned());
            }
        }

        let hash = live::content_hash(text);
        let path_key = live::normalize_path(path);
        let live_state = lock(&self.live_documents).get(&path_key).map(|entry| {
            (
                entry
                    .diagnostics
                    .as_ref()
                    .filter(|changed| changed.sync.content_hash == hash)
                    .map(|changed| changed.diagnostics.clone()),
                entry
                    .transcript
                    .as_ref()
                    .filter(|changed| changed.sync.content_hash == hash)
                    .map(|changed| changed.transcript.clone()),
            )
        });
        if let Some((app_diagnostics, transcript)) = live_state {
            if let Some(app_diagnostics) = app_diagnostics {
                diagnostics.extend(
                    app_diagnostics
                        .iter()
                        .map(|diagnostic| live_diagnostic_to_lsp(diagnostic, doc)),
                );
            }
            if let Some(transcript) = transcript {
                diagnostics.extend(transcript.iter().map(|entry| transcript_to_lsp(entry, doc)));
            }
        }
        diagnostics
    }

    fn record_semantic_tokens(
        &self,
        url: &lsp_types::Url,
        tokens: Arc<Vec<lsp_types::SemanticToken>>,
        doc_version: i32,
        imports: Arc<[crate::imports::ImportInfo]>,
    ) -> String {
        const MAX_CACHED_VERSIONS: usize = 4;
        let result_id = self
            .next_tokens_id
            .fetch_add(1, Ordering::Relaxed)
            .to_string();
        let mut cache = lock(&self.semantic_tokens_cache);
        let entries = cache.entry(url.clone()).or_default();
        entries.push(CachedSemanticTokens {
            result_id: result_id.clone(),
            tokens,
            doc_version,
            imports,
        });
        if entries.len() > MAX_CACHED_VERSIONS {
            let excess = entries.len() - MAX_CACHED_VERSIONS;
            entries.drain(0..excess);
        }
        result_id
    }

    fn previous_semantic_tokens(
        &self,
        url: &lsp_types::Url,
        previous_result_id: &str,
    ) -> Option<Arc<Vec<lsp_types::SemanticToken>>> {
        let cache = lock(&self.semantic_tokens_cache);
        cache
            .get(url)?
            .iter()
            .find(|e| e.result_id == previous_result_id)
            .map(|e| Arc::clone(&e.tokens))
    }

    /// Reuse the most recent token stream when the document version and
    /// resolved import set are unchanged — the common case for repeat
    /// full/delta/range requests (e.g. viewport changes) between edits.
    /// Returns the cached entry's `result_id` alongside the tokens so
    /// callers can answer without recomputing or re-registering.
    fn cached_semantic_tokens(
        &self,
        url: &lsp_types::Url,
        doc_version: i32,
        imports: &[crate::imports::ImportInfo],
    ) -> Option<(String, Arc<Vec<lsp_types::SemanticToken>>)> {
        let cache = lock(&self.semantic_tokens_cache);
        cache.get(url)?.iter().rev().find_map(|e| {
            if e.doc_version == doc_version && e.imports.as_ref() == imports {
                Some((e.result_id.clone(), Arc::clone(&e.tokens)))
            } else {
                None
            }
        })
    }

    async fn publish_diagnostics(&self, url: lsp_types::Url, expected_version: Option<i32>) {
        let Some(shared_doc) = self.docs.get(&url) else {
            return;
        };
        // Compute the owned diagnostics under the read guard, then drop
        // it before notifying: an edit racing publication leaves the new
        // version's task to publish, and writers are not blocked across
        // the client notification. Identity + version are re-checked
        // immediately before notifying (no awaits in between).
        let (doc_version, diagnostics, client_version) = {
            let doc = shared_doc.read();
            if expected_version.is_some_and(|version| doc.version != version) {
                return;
            }
            let doc_version = doc.version;
            let path = doc.path.clone();
            let text = doc.text();
            let client_version = lock(&self.client_versions).get(&url).copied();
            let diagnostics = self.merge_live_diagnostics(&url, doc_version, &path, &text, &doc);
            (doc_version, diagnostics, client_version)
        };
        if !self
            .docs
            .get(&url)
            .is_some_and(|cur| cur.is_same_as(&shared_doc) && cur.read().version == doc_version)
        {
            return;
        }

        let params = lsp_types::PublishDiagnosticsParams {
            uri: url,
            diagnostics,
            version: client_version,
        };
        let _ = self
            .client
            .notify::<notification::PublishDiagnostics>(params);
    }

    /// Store local diagnostics unless the document was closed (and
    /// possibly reopened) since `shared` was captured. Entries are
    /// keyed by document version, so a same-incarnation edit between
    /// compute and store can only leave a dead old-version entry;
    /// a different incarnation must never be served, and version
    /// numbers alone cannot distinguish them after a reopen.
    fn store_local_diagnostics(
        &self,
        url: lsp_types::Url,
        shared: &SharedDoc,
        doc_version: i32,
        diagnostics: Vec<lsp_types::Diagnostic>,
    ) {
        if self
            .docs
            .get(&url)
            .is_some_and(|cur| cur.is_same_as(shared))
        {
            lock(&self.local_diagnostics).insert(
                url,
                CachedLocalDiagnostics {
                    doc_version,
                    diagnostics,
                },
            );
        }
    }

    /// Apply an app notification, dropping stale updates whose content hash
    /// does not match the open editor buffer.
    async fn apply_live(&self, note: live::LiveNotification) {
        match note {
            live::LiveNotification::Documents(changed) => {
                *lock(&self.live_documents_list) = changed.documents;
                return;
            }
            live::LiveNotification::Playback(changed) => {
                let key = live::normalize_path(&changed.path);
                lock(&self.live_documents).entry(key).or_default().playback =
                    Some(changed.playback);
                return;
            }
            live::LiveNotification::Diagnostics(_) | live::LiveNotification::Transcript(_) => {}
        }
        let (path, sync) = match &note {
            live::LiveNotification::Diagnostics(changed) => (&changed.path, &changed.sync),
            live::LiveNotification::Transcript(changed) => (&changed.path, &changed.sync),
            _ => unreachable!(),
        };
        let key = live::normalize_path(path);
        let candidates: Vec<(lsp_types::Url, SharedDoc)> = self
            .docs
            .entries()
            .into_iter()
            .filter(|(uri, _)| live::normalize_path(&crate::parse::document_path(uri)) == key)
            .collect();

        if candidates.is_empty() {
            // Remember state for a document the editor has not opened (yet).
            self.store_live(key, note);
            return;
        }

        let mut matching = Vec::new();
        for (uri, shared_doc) in candidates {
            let matches = {
                let doc = shared_doc.read();
                let key = (uri.clone(), doc.version);
                let hash = {
                    let mut cache = lock(&self.live_hash_cache);
                    // Drop stale entries for this url so only the latest
                    // version's hash is retained.
                    cache.retain(|(u, _), _| *u != uri);
                    if let Some(cached) = cache.get(&key) {
                        cached.clone()
                    } else {
                        let hash = live::content_hash(&doc.text());
                        cache.insert(key, hash.clone());
                        hash
                    }
                };
                hash == sync.content_hash
            };
            if matches {
                matching.push(uri);
            }
        }
        if matching.is_empty() {
            tracing::debug!(
                path = %path.display(),
                text_version = sync.text_version,
                "dropping stale live notification"
            );
            return;
        }
        self.store_live(key, note);
        for uri in matching {
            self.publish_diagnostics(uri, None).await;
        }
    }

    fn store_live(&self, key: PathBuf, note: live::LiveNotification) {
        let mut state = lock(&self.live_documents);
        let entry = state.entry(key).or_default();
        match note {
            live::LiveNotification::Diagnostics(changed) => entry.diagnostics = Some(changed),
            live::LiveNotification::Transcript(changed) => entry.transcript = Some(changed),
            live::LiveNotification::Playback(changed) => entry.playback = Some(changed.playback),
            live::LiveNotification::Documents(_) => {}
        }
    }
}

fn live_range(range: &live::Range, doc: &Document) -> lsp_types::Range {
    // The live protocol specifies UTF-16 columns independently of the LSP
    // negotiated encoding.  Go through byte offsets to avoid mixing units.
    let to_byte = |position: live::Position| {
        crate::positions::position_to_byte_with_encoding(
            &doc.rope,
            lsp_types::Position {
                line: position.line as u32,
                character: position.character as u32,
            },
            crate::positions::PositionEncoding::Utf16,
        )
    };
    doc.byte_range_to_lsp(to_byte(range.start)..to_byte(range.end))
}

fn live_diagnostic_to_lsp(diagnostic: &live::Diagnostic, doc: &Document) -> lsp_types::Diagnostic {
    let mut message = String::new();
    if diagnostic.title.is_empty() {
        message.push_str(&diagnostic.message);
    } else if diagnostic.message.is_empty() {
        message.push_str(&diagnostic.title);
    } else {
        message.push_str(&diagnostic.title);
        message.push_str(": ");
        message.push_str(&diagnostic.message);
    }
    if let Some(hint) = &diagnostic.hint {
        if !message.is_empty() {
            message.push('\n');
        }
        message.push_str("hint: ");
        message.push_str(hint);
    }

    lsp_types::Diagnostic {
        range: live_range(&diagnostic.range, doc),
        severity: Some(match diagnostic.severity {
            live::Severity::Error => lsp_types::DiagnosticSeverity::ERROR,
            live::Severity::Warning => lsp_types::DiagnosticSeverity::WARNING,
        }),
        code: Some(lsp_types::NumberOrString::String(
            match diagnostic.source {
                live::DiagnosticSource::Compile => "compile",
                live::DiagnosticSource::Runtime => "runtime",
            }
            .to_string(),
        )),
        code_description: None,
        source: Some("monocurl".to_string()),
        message,
        related_information: None,
        tags: None,
        data: None,
    }
}

fn transcript_to_lsp(entry: &live::TranscriptEntry, doc: &Document) -> lsp_types::Diagnostic {
    // Transcript entries from imported libraries have no source range.
    // Keep them rather than dropping the output, anchored at the top of the
    // document so editors still show it in the diagnostics list.
    let range = entry
        .range
        .as_ref()
        .map(|range| live_range(&range, doc))
        .unwrap_or_else(|| lsp_types::Range {
            start: lsp_types::Position {
                line: 0,
                character: 0,
            },
            end: lsp_types::Position {
                line: 0,
                character: 0,
            },
        });
    lsp_types::Diagnostic {
        range,
        severity: Some(lsp_types::DiagnosticSeverity::INFORMATION),
        code: Some(lsp_types::NumberOrString::String("transcript".into())),
        code_description: None,
        source: Some("monocurl".to_string()),
        message: entry.text.clone(),
        related_information: None,
        tags: None,
        data: None,
    }
}

fn watch_glob(glob: &str) -> lsp_types::FileSystemWatcher {
    lsp_types::FileSystemWatcher {
        glob_pattern: lsp_types::GlobPattern::String(glob.to_string()),
        kind: Some(
            lsp_types::WatchKind::Create
                | lsp_types::WatchKind::Change
                | lsp_types::WatchKind::Delete,
        ),
    }
}

fn file_op_filter() -> lsp_types::FileOperationRegistrationOptions {
    lsp_types::FileOperationRegistrationOptions {
        filters: vec![
            lsp_types::FileOperationFilter {
                scheme: Some("file".to_string()),
                pattern: lsp_types::FileOperationPattern {
                    glob: "**/*.mcl".to_string(),
                    matches: Some(lsp_types::FileOperationPatternKind::File),
                    options: None,
                },
            },
            lsp_types::FileOperationFilter {
                scheme: Some("file".to_string()),
                pattern: lsp_types::FileOperationPattern {
                    glob: "**/*.mcs".to_string(),
                    matches: Some(lsp_types::FileOperationPatternKind::File),
                    options: None,
                },
            },
        ],
    }
}

fn refresh_workspace_paths(
    state: Arc<RwLock<State>>,
    docs: Arc<Docs>,
    server: Arc<Shared>,
    paths: Vec<PathBuf>,
) {
    if paths.is_empty() {
        return;
    }
    // Coalesce bursts: only the newest refresh task re-lints; superseded
    // tasks still invalidate their own paths below, then bail out.
    let generation = server
        .workspace_refresh_generation
        .fetch_add(1, Ordering::Relaxed)
        + 1;
    tokio::spawn(async move {
        {
            let workspace = state.read().await.workspace.clone();
            let invalidated = paths.clone();
            let _ = tokio::task::spawn_blocking(move || workspace.invalidate(&invalidated)).await;
        }
        if server.workspace_refresh_generation.load(Ordering::Relaxed) != generation {
            return;
        }
        // Imported files may have changed, appeared, moved, or disappeared:
        // forget cached import metadata and re-lint every open document.
        let st = state.read().await;
        for (url, shared_doc) in docs.entries() {
            if server.workspace_refresh_generation.load(Ordering::Relaxed) != generation {
                return;
            }
            let doc_version = {
                let mut doc = shared_doc.write();
                doc.invalidate_imports();
                doc.version
            };
            // Do not hold a write guard while diagnostics scan other open
            // documents: that can invert lock order with a concurrent edit.
            let diagnostics = {
                let doc = shared_doc.read();
                if doc.version != doc_version {
                    continue;
                }
                compute_diagnostics(&st, &docs, &doc)
            };
            server.store_local_diagnostics(url.clone(), &shared_doc, doc_version, diagnostics);
            server.publish_diagnostics(url, Some(doc_version)).await;
        }
    });
}

fn path_argument(value: &str) -> String {
    if let Ok(url) = lsp_types::Url::parse(value) {
        if let Ok(path) = url.to_file_path() {
            return path.to_string_lossy().into_owned();
        }
    }
    value.to_string()
}

/// Normalize a single executeCommand argument into live-protocol request
/// params. A bare string is treated as `{ "path": ... }`; `file://` URIs in
/// either `path` or `uri` are converted to filesystem paths.
fn normalize_live_params(value: Value) -> Result<Value, ResponseError> {
    match value {
        Value::String(path) => Ok(json!({ "path": path_argument(&path) })),
        Value::Object(mut map) => {
            if let Some(path) = map.get("path").and_then(Value::as_str) {
                let converted = path_argument(path);
                map.insert("path".to_string(), Value::String(converted));
            }
            if let Some(uri) = map.remove("uri") {
                if !map.contains_key("path") {
                    let uri = uri.as_str().ok_or_else(|| {
                        ResponseError::new(
                            ErrorCode::INVALID_PARAMS,
                            "'uri' argument must be a string",
                        )
                    })?;
                    map.insert("path".to_string(), Value::String(path_argument(uri)));
                }
            }
            Ok(Value::Object(map))
        }
        _ => Err(ResponseError::new(
            ErrorCode::INVALID_PARAMS,
            "command argument must be a path string or JSON object",
        )),
    }
}

async fn run_live_command(
    shared: &Shared,
    command: &str,
    arguments: &[Value],
) -> Result<Value, ResponseError> {
    if command == "mcld.live.state" {
        return Ok(shared.live_state_snapshot());
    }
    let method = match command {
        "mcld.live.documents" => "documents/list",
        "mcld.live.open" => "document/open",
        "mcld.live.get" => "document/get",
        "mcld.live.close" => "document/close",
        "mcld.live.play" => "playback/play",
        "mcld.live.pause" => "playback/pause",
        "mcld.live.seek" => "playback/seek",
        "mcld.live.capture" => "viewport/capture",
        _ => {
            return Err(ResponseError::new(
                ErrorCode::INVALID_PARAMS,
                format!("unknown command '{command}'"),
            ));
        }
    };
    let params = match arguments {
        [] => json!({}),
        [single] => normalize_live_params(single.clone())?,
        _ => {
            return Err(ResponseError::new(
                ErrorCode::INVALID_PARAMS,
                format!(
                    "command '{command}' takes at most one argument (a path string or params object)"
                ),
            ));
        }
    };
    if command != "mcld.live.documents" && params.get("path").and_then(Value::as_str).is_none() {
        return Err(ResponseError::new(
            ErrorCode::INVALID_PARAMS,
            format!("command '{command}' requires a 'path' argument"),
        ));
    }
    shared.live_request(method, params).await
}

pub struct Backend {
    state: Arc<RwLock<State>>,
    /// Same registry as `state.docs`, kept here so notification handlers can
    /// register/unregister documents without awaiting (see `state::Docs`).
    docs: Arc<Docs>,
    shared: Arc<Shared>,
    client: ClientSocket,
}

/// Full semantic-token stream for `doc` (syntax pass + AST classification).
fn semantic_tokens_for<'a>(st: &'a State, doc: &'a Document) -> Vec<lsp_types::SemanticToken> {
    // Include resolved imports so identifiers exported by user modules can be
    // classified by their declaration metadata, not just as plain variables.
    let imports = doc.imports(&st.stdlib);
    let analysis = doc.analysis_with_modules(&st.stdlib, imports.as_ref());
    tracing::debug!(
        doc_version = doc.version,
        definitions = analysis.definitions().len(),
        uses = analysis.uses().len(),
        imported_modules = analysis.imported_modules().len(),
        "token inputs"
    );
    let text = doc.text();
    let syntax = crate::parse::syntax_tokens(&doc.tree, &text);
    tracing::debug!(
        syntax_tokens = syntax.len(),
        syntax_keywords = syntax
            .iter()
            .filter(|t| t.kind == crate::parse::SyntaxTokenKind::Keyword)
            .count(),
        syntax_comments = syntax
            .iter()
            .filter(|t| t.kind == crate::parse::SyntaxTokenKind::Comment)
            .count(),
        "cst syntax pass"
    );
    crate::semantic_tokens::build_semantic_tokens_with_encoding(
        &doc.ast,
        &text,
        &st.stdlib,
        &analysis,
        &syntax,
        doc.position_encoding(),
    )
}

fn full_document_range(doc: &Document) -> lsp_types::Range {
    doc.byte_range_to_lsp(0..doc.rope.len_bytes())
}

fn formatting_edits(
    doc: &Document,
    formatted: String,
    requested_range: Option<lsp_types::Range>,
) -> Vec<lsp_types::TextEdit> {
    let original = doc.text();
    if requested_range.is_none() {
        if original == formatted {
            return Vec::new();
        }
        return vec![lsp_types::TextEdit {
            range: full_document_range(doc),
            new_text: formatted,
        }];
    }
    let requested = requested_range
        .map(|range| {
            let last_line = doc.rope.len_lines().saturating_sub(1);
            let start_line = (range.start.line as usize).min(last_line);
            let end_line = (range.end.line as usize).min(last_line);
            let start = doc.rope.line_to_byte(start_line);
            let end = if range.end.character == 0 {
                doc.rope.line_to_byte(end_line)
            } else if end_line + 1 < doc.rope.len_lines() {
                doc.rope.line_to_byte(end_line + 1)
            } else {
                doc.rope.len_bytes()
            };
            start..end.max(start)
        })
        .expect("range formatting requires a range");
    crate::formatting::diff_source(&original, &formatted)
        .into_iter()
        .filter(|edit| edit.range.start >= requested.start && edit.range.end <= requested.end)
        .map(|edit| lsp_types::TextEdit {
            range: doc.byte_range_to_lsp(edit.range),
            new_text: edit.new_text,
        })
        .collect()
}

/// Deterministic `resultId` for pull diagnostics based on document version
/// and the serialized diagnostics payload.
fn diagnostics_result_id(doc_version: i32, diagnostics: &[lsp_types::Diagnostic]) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    let payload = serde_json::to_vec(diagnostics).unwrap_or_default();
    for b in payload {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{doc_version}-{hash:016x}")
}

/// Minimal single-span `SemanticTokensEdit` diff between `old` and `new`
/// token streams (`start` and `delete_count` are in `u32` elements, 5 per token).
fn compute_semantic_token_edits(
    old: &[lsp_types::SemanticToken],
    new: &[lsp_types::SemanticToken],
) -> Vec<lsp_types::SemanticTokensEdit> {
    let mut prefix = 0usize;
    let min_len = old.len().min(new.len());
    while prefix < min_len && old[prefix] == new[prefix] {
        prefix += 1;
    }
    if prefix == old.len() && prefix == new.len() {
        return Vec::new();
    }
    let mut suffix = 0usize;
    while suffix < old.len() - prefix
        && suffix < new.len() - prefix
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let delete_tokens = old.len() - prefix - suffix;
    let insert_slice = &new[prefix..new.len() - suffix];
    vec![lsp_types::SemanticTokensEdit {
        start: (prefix * 5) as u32,
        delete_count: (delete_tokens * 5) as u32,
        data: if insert_slice.is_empty() {
            None
        } else {
            Some(insert_slice.to_vec())
        },
    }]
}

impl Backend {
    pub fn new(stdlib: AsyncStdlibIndex, client: ClientSocket) -> Self {
        let docs = Arc::new(Docs::default());
        let state = Arc::new(RwLock::new(State::new(stdlib)));
        let shared = Arc::new(Shared {
            docs: docs.clone(),
            position_encoding: Arc::new(std::sync::RwLock::new(PositionEncoding::Utf16)),
            client: client.clone(),
            local_diagnostics: Mutex::new(HashMap::new()),
            client_versions: Mutex::new(HashMap::new()),
            live_documents: Mutex::new(HashMap::new()),
            live_documents_list: Mutex::new(Vec::new()),
            live_tx: Mutex::new(None),
            watch_registration: AtomicBool::new(false),
            next_tokens_id: AtomicU64::new(1),
            workspace_refresh_generation: AtomicU64::new(0),
            live_hash_cache: Mutex::new(HashMap::new()),
            semantic_tokens_cache: Mutex::new(HashMap::new()),
        });
        Self {
            state,
            docs,
            shared,
            client,
        }
    }
}

impl LanguageServer for Backend {
    type Error = async_lsp::ResponseError;
    type NotifyResult = ControlFlow<async_lsp::Result<()>>;

    // `InitializeParams::root_uri` is deprecated but still the only signal
    // from clients that do not send workspace folders.
    #[allow(deprecated)]
    fn initialize(
        &mut self,
        params: lsp_types::InitializeParams,
    ) -> BoxFuture<'static, Result<lsp_types::InitializeResult, Self::Error>> {
        let state = self.state.clone();
        let dynamic_watch_registration = params
            .capabilities
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.did_change_watched_files.as_ref())
            .and_then(|watched| watched.dynamic_registration)
            .unwrap_or(false);
        let position_encoding = params
            .capabilities
            .general
            .as_ref()
            .and_then(|general| general.position_encodings.as_ref())
            .and_then(|encodings| {
                encodings
                    .iter()
                    .find(|kind| kind.as_str() == "utf-8")
                    .map(|_| PositionEncoding::Utf8)
            })
            .unwrap_or(PositionEncoding::Utf16);
        *self
            .shared
            .position_encoding
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = position_encoding;
        self.shared
            .watch_registration
            .store(dynamic_watch_registration, Ordering::Relaxed);
        Box::pin(async move {
            let mut st = state.write().await;
            st.position_encoding = position_encoding;
            let mut roots: Vec<std::path::PathBuf> = Vec::new();
            if let Some(folders) = &params.workspace_folders {
                for folder in folders {
                    if let Ok(p) = folder.uri.to_file_path() {
                        roots.push(p);
                    }
                }
                if let Some(folder) = folders.first() {
                    st.root = folder.uri.to_file_path().ok();
                }
            } else if let Some(root_uri) = &params.root_uri {
                if let Ok(p) = root_uri.to_file_path() {
                    st.root = Some(p.clone());
                    roots.push(p);
                }
            }
            if !roots.is_empty() {
                st.workspace.set_roots(roots);
            }
            Ok(lsp_types::InitializeResult {
                capabilities: lsp_types::ServerCapabilities {
                    position_encoding: Some(position_encoding.as_lsp()),
                    text_document_sync: Some(lsp_types::TextDocumentSyncCapability::Kind(
                        lsp_types::TextDocumentSyncKind::INCREMENTAL,
                    )),
                    completion_provider: Some(lsp_types::CompletionOptions {
                        resolve_provider: Some(true),
                        trigger_characters: Some(vec![
                            ".".into(),
                            "(".into(),
                            "{".into(),
                            ":".into(),
                            "#".into(),
                            "\"".into(),
                        ]),
                        ..Default::default()
                    }),
                    hover_provider: Some(lsp_types::HoverProviderCapability::Simple(true)),
                    definition_provider: Some(lsp_types::OneOf::Left(true)),
                    document_link_provider: Some(lsp_types::DocumentLinkOptions {
                        resolve_provider: Some(false),
                        work_done_progress_options: Default::default(),
                    }),
                    document_formatting_provider: Some(lsp_types::OneOf::Left(true)),
                    document_range_formatting_provider: Some(lsp_types::OneOf::Left(true)),
                    document_on_type_formatting_provider: Some(
                        lsp_types::DocumentOnTypeFormattingOptions {
                            first_trigger_character: "}".to_string(),
                            more_trigger_character: Some(vec![";".to_string()]),
                        },
                    ),
                    references_provider: Some(lsp_types::OneOf::Left(true)),
                    code_action_provider: Some(lsp_types::CodeActionProviderCapability::Options(
                        lsp_types::CodeActionOptions {
                            code_action_kinds: Some(vec![
                                lsp_types::CodeActionKind::QUICKFIX,
                                lsp_types::CodeActionKind::SOURCE_ORGANIZE_IMPORTS,
                            ]),
                            ..Default::default()
                        },
                    )),
                    document_symbol_provider: Some(lsp_types::OneOf::Left(true)),
                    code_lens_provider: Some(lsp_types::CodeLensOptions {
                        resolve_provider: Some(false),
                    }),
                    workspace_symbol_provider: Some(lsp_types::OneOf::Left(true)),
                    semantic_tokens_provider: Some(
                        lsp_types::SemanticTokensServerCapabilities::SemanticTokensOptions(
                            lsp_types::SemanticTokensOptions {
                                work_done_progress_options: Default::default(),
                                legend: semantic_tokens_legend::legend(),
                                range: Some(true),
                                full: Some(lsp_types::SemanticTokensFullOptions::Delta {
                                    delta: Some(true),
                                }),
                            },
                        ),
                    ),
                    diagnostic_provider: Some(lsp_types::DiagnosticServerCapabilities::Options(
                        lsp_types::DiagnosticOptions {
                            // Push and pull diagnostics describe the same findings.  Leaving the
                            // identifier unset keeps clients such as Mitos from storing them in
                            // separate push and pull namespaces.
                            identifier: None,
                            inter_file_dependencies: true,
                            workspace_diagnostics: false,
                            work_done_progress_options: Default::default(),
                        },
                    )),
                    signature_help_provider: Some(lsp_types::SignatureHelpOptions {
                        trigger_characters: Some(vec!["(".into(), ",".into()]),
                        retrigger_characters: Some(vec![")".into()]),
                        work_done_progress_options: Default::default(),
                    }),
                    rename_provider: Some(lsp_types::OneOf::Right(lsp_types::RenameOptions {
                        prepare_provider: Some(true),
                        work_done_progress_options: Default::default(),
                    })),
                    inlay_hint_provider: Some(lsp_types::OneOf::Left(true)),
                    document_highlight_provider: Some(lsp_types::OneOf::Left(true)),
                    folding_range_provider: Some(
                        lsp_types::FoldingRangeProviderCapability::Simple(true),
                    ),
                    selection_range_provider: Some(
                        lsp_types::SelectionRangeProviderCapability::Simple(true),
                    ),
                    execute_command_provider: Some(lsp_types::ExecuteCommandOptions {
                        commands: LIVE_COMMANDS.iter().map(|c| c.to_string()).collect(),
                        work_done_progress_options: Default::default(),
                    }),
                    workspace: Some(lsp_types::WorkspaceServerCapabilities {
                        file_operations: Some(
                            lsp_types::WorkspaceFileOperationsServerCapabilities {
                                did_create: Some(file_op_filter()),
                                did_rename: Some(file_op_filter()),
                                did_delete: Some(file_op_filter()),
                                ..Default::default()
                            },
                        ),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                server_info: Some(lsp_types::ServerInfo {
                    name: "mcld".to_string(),
                    version: Some("0.1.0".to_string()),
                }),
            })
        })
    }

    fn initialized(&mut self, _params: lsp_types::InitializedParams) -> Self::NotifyResult {
        // Connect to a running Monocurl app (if any) in the background.
        self.shared.start_live();
        // Ask the client to watch Monocurl source files when it supports
        // dynamic registration, so edits to imported modules on disk refresh
        // the workspace index and open-document diagnostics.
        if self.shared.watch_registration.load(Ordering::Relaxed) {
            let client = self.client.clone();
            tokio::spawn(async move {
                let options = lsp_types::DidChangeWatchedFilesRegistrationOptions {
                    watchers: vec![watch_glob("**/*.mcl"), watch_glob("**/*.mcs")],
                };
                let params = lsp_types::RegistrationParams {
                    registrations: vec![lsp_types::Registration {
                        id: "mcld-watched-files".to_string(),
                        method: "workspace/didChangeWatchedFiles".to_string(),
                        register_options: Some(serde_json::to_value(options).unwrap()),
                    }],
                };
                if let Err(error) = client.request::<request::RegisterCapability>(params).await {
                    tracing::debug!(
                        %error,
                        "client refused watched-file registration"
                    );
                }
            });
        }
        // Background path-only workspace scan: never blocks the initialize
        // handshake, never holds the state lock while walking, and does not
        // parse file contents until workspace symbols ask for them.
        let state = self.state.clone();
        let client = self.client.clone();
        tokio::spawn(async move {
            let workspace = state.read().await.workspace.clone();
            let _ = tokio::task::spawn_blocking(move || workspace.scan()).await;
            let _ = client;
            // Pull diagnostics for opened documents again: imports now
            // resolve against the scanned workspace.
        });
        ControlFlow::Continue(())
    }

    fn did_change_watched_files(
        &mut self,
        params: lsp_types::DidChangeWatchedFilesParams,
    ) -> Self::NotifyResult {
        let paths: Vec<PathBuf> = params
            .changes
            .iter()
            .filter_map(|c| c.uri.to_file_path().ok())
            .collect();
        refresh_workspace_paths(
            self.state.clone(),
            self.docs.clone(),
            self.shared.clone(),
            paths,
        );
        ControlFlow::Continue(())
    }

    fn did_create_files(&mut self, params: lsp_types::CreateFilesParams) -> Self::NotifyResult {
        let paths: Vec<PathBuf> = params
            .files
            .iter()
            .filter_map(|f| lsp_types::Url::parse(&f.uri).ok()?.to_file_path().ok())
            .collect();
        refresh_workspace_paths(
            self.state.clone(),
            self.docs.clone(),
            self.shared.clone(),
            paths,
        );
        ControlFlow::Continue(())
    }

    fn did_rename_files(&mut self, params: lsp_types::RenameFilesParams) -> Self::NotifyResult {
        let mut paths: Vec<PathBuf> = Vec::with_capacity(params.files.len() * 2);
        for f in &params.files {
            if let Some(old_path) = lsp_types::Url::parse(&f.old_uri)
                .ok()
                .and_then(|u| u.to_file_path().ok())
            {
                paths.push(old_path);
            }
            if let Some(new_path) = lsp_types::Url::parse(&f.new_uri)
                .ok()
                .and_then(|u| u.to_file_path().ok())
            {
                paths.push(new_path);
            }
        }
        refresh_workspace_paths(
            self.state.clone(),
            self.docs.clone(),
            self.shared.clone(),
            paths,
        );
        ControlFlow::Continue(())
    }

    fn did_delete_files(&mut self, params: lsp_types::DeleteFilesParams) -> Self::NotifyResult {
        let paths: Vec<PathBuf> = params
            .files
            .iter()
            .filter_map(|f| lsp_types::Url::parse(&f.uri).ok()?.to_file_path().ok())
            .collect();
        refresh_workspace_paths(
            self.state.clone(),
            self.docs.clone(),
            self.shared.clone(),
            paths,
        );
        ControlFlow::Continue(())
    }

    fn shutdown(
        &mut self,
        (): <request::Shutdown as lsp_types::request::Request>::Params,
    ) -> BoxFuture<'static, Result<(), Self::Error>> {
        Box::pin(async move { Ok(()) })
    }

    fn exit(
        &mut self,
        (): <notification::Exit as lsp_types::notification::Notification>::Params,
    ) -> Self::NotifyResult {
        ControlFlow::Continue(())
    }

    fn did_open(&mut self, params: lsp_types::DidOpenTextDocumentParams) -> Self::NotifyResult {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let server = self.shared.clone();
        let url = params.text_document.uri;
        let text = params.text_document.text;
        // Echo the client's own document version. Strict clients (Helix)
        // discard a publishDiagnostics whose `version` does not equal the
        // version they track for the document; mcld's internal reparse
        // counter is unrelated to the client's, so publishing it makes such
        // clients drop every notification.
        let client_version = params.text_document.version;
        tracing::info!(
            uri = %url,
            version = client_version,
            bytes = text.len(),
            "didOpen"
        );
        // Build and register the document *synchronously*. A notification
        // handler cannot await, and deferring the insert to a spawned task
        // loses the race against the request that follows it (Mitos asks for
        // semantic tokens microseconds later) — that request would then find
        // no document and answer with no tokens, i.e. no highlighting until
        // the first edit. See `crate::state::Docs`.
        let path = crate::parse::document_path(&url);
        let position_encoding = *self
            .shared
            .position_encoding
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let document = Document::new(url.clone(), path.clone(), &text)
            .with_position_encoding(position_encoding);
        let doc_version = document.version;
        let opened_shared = docs.insert(url.clone(), document);
        lock(&server.client_versions).insert(url.clone(), client_version);
        server.send_live(live::BridgeCommand::DidOpen {
            path,
            text: text.clone(),
        });
        tokio::spawn(async move {
            // Wait for the stdlib index to finish building in the background.
            // Diagnostics depend on stdlib symbols, so we must not compute them
            // until the index is ready.
            loop {
                let st = state.read().await;
                if st.stdlib.is_ready() {
                    drop(st);
                    break;
                }
                drop(st);
                tokio::time::sleep(tokio::time::Duration::from_millis(1)).await;
            }
            let st = state.read().await;
            // Use the incarnation captured at didOpen, not a re-fetch:
            // after close+reopen a re-fetch would find the new document.
            let doc_shared = opened_shared;
            {
                let doc = doc_shared.read();
                if doc.version != doc_version {
                    return;
                }
                let diagnostics = compute_diagnostics(&st, &docs, &doc);
                tracing::debug!(
                    uri = %url,
                    version = client_version,
                    diagnostics = diagnostics.len(),
                    codes = %diagnostics
                        .iter()
                        .map(|d| d
                            .code
                            .as_ref()
                            .map(|c| match c {
                                    lsp_types::NumberOrString::Number(n) => n.to_string(),
                                    lsp_types::NumberOrString::String(s) => s.clone(),
                                })
                            .unwrap_or_else(|| "?".into()))
                        .collect::<Vec<_>>()
                        .join(","),
                    "publishDiagnostics"
                );
                server.store_local_diagnostics(url.clone(), &doc_shared, doc_version, diagnostics);
            }
            drop(st);
            server.publish_diagnostics(url, Some(doc_version)).await;
        });
        ControlFlow::Continue(())
    }

    fn did_change(&mut self, params: lsp_types::DidChangeTextDocumentParams) -> Self::NotifyResult {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let server = self.shared.clone();
        let url = params.text_document.uri;
        // Echo the client's document version (see did_open): the version in
        // the notification is the one the client will compare against.
        let client_version = params.text_document.version;
        let changes = params.content_changes;
        tracing::info!(
            uri = %url,
            version = client_version,
            changes = changes.len(),
            "didChange"
        );
        for (i, change) in changes.iter().enumerate() {
            tracing::debug!(
                index = i,
                range = ?change.range,
                text_len = change.text.len(),
                "didChange event"
            );
        }
        lock(&server.client_versions).insert(url.clone(), client_version);

        // Apply and reparse synchronously. A notification handler cannot
        // await, and deferring this work lets the next request (notably a
        // semantic-token delta) observe the previous document version.
        let changed = {
            let Some(doc_shared) = docs.get(&url) else {
                tracing::warn!(uri = %url, "didChange for an unknown document");
                return ControlFlow::Continue(());
            };
            let mut doc = doc_shared.write();
            let known_before = doc.version;
            for change in changes {
                match change {
                    lsp_types::TextDocumentContentChangeEvent {
                        range: Some(range),
                        text,
                        ..
                    } => {
                        doc.apply_change(range, &text);
                    }
                    lsp_types::TextDocumentContentChangeEvent {
                        range: None, text, ..
                    } => {
                        doc.replace_all(&text);
                    }
                }
            }
            doc.reparse();
            if doc.version == known_before {
                // A no-op didChange (nothing applied, nothing pending): the
                // document is unchanged, so do not re-publish.
                None
            } else {
                tracing::debug!(
                    uri = %url,
                    doc_version_before = known_before,
                    doc_version_after = doc.version,
                    "reparsed"
                );
                server.send_live(live::BridgeCommand::DidChange {
                    path: doc.path.clone(),
                    text: doc.text(),
                });
                Some((doc.version, doc_shared.clone()))
            }
        };
        let Some((doc_version, changed_shared)) = changed else {
            return ControlFlow::Continue(());
        };

        // Diagnostics are comparatively expensive, so keep them off the
        // notification path. Requests always read the synchronously updated
        // document, regardless of when this task gets scheduled.
        tokio::spawn(async move {
            // Lock order is always state -> document (see crate::state::Docs).
            let st = state.read().await;
            // Captured incarnation, not a re-fetch by URL.
            let doc_shared = changed_shared;
            {
                let doc = doc_shared.read();
                if doc.version != doc_version {
                    return;
                }
                let diagnostics = compute_diagnostics(&st, &docs, &doc);
                tracing::debug!(
                    uri = %url,
                    version = client_version,
                    diagnostics = diagnostics.len(),
                    codes = %diagnostics
                        .iter()
                        .map(|d| d
                            .code
                            .as_ref()
                            .map(|c| match c {
                                    lsp_types::NumberOrString::Number(n) => n.to_string(),
                                    lsp_types::NumberOrString::String(s) => s.clone(),
                                })
                            .unwrap_or_else(|| "?".into()))
                        .collect::<Vec<_>>()
                        .join(","),
                    "publishDiagnostics"
                );
                let version = doc.version;
                drop(doc);
                server.store_local_diagnostics(url.clone(), &doc_shared, version, diagnostics);
            }
            drop(st);
            server.publish_diagnostics(url, Some(doc_version)).await;
        });
        ControlFlow::Continue(())
    }

    fn did_close(&mut self, params: lsp_types::DidCloseTextDocumentParams) -> Self::NotifyResult {
        let url = params.text_document.uri;
        let client = self.client.clone();
        tracing::info!(uri = %url, "didClose");
        // Synchronous, for the same reason as `did_open`: a later
        // `didOpen` of the same file must not find the stale document.
        self.docs.remove(&url);
        lock(&self.shared.local_diagnostics).remove(&url);
        lock(&self.shared.client_versions).remove(&url);
        lock(&self.shared.semantic_tokens_cache).remove(&url);
        self.shared.send_live(live::BridgeCommand::DidClose {
            path: crate::parse::document_path(&url),
        });
        tokio::spawn(async move {
            let params = lsp_types::PublishDiagnosticsParams {
                uri: url,
                diagnostics: Vec::new(),
                version: None,
            };
            let _ = client.notify::<notification::PublishDiagnostics>(params);
        });
        ControlFlow::Continue(())
    }

    fn did_save(&mut self, _params: lsp_types::DidSaveTextDocumentParams) -> Self::NotifyResult {
        ControlFlow::Continue(())
    }

    fn did_change_configuration(
        &mut self,
        _params: lsp_types::DidChangeConfigurationParams,
    ) -> Self::NotifyResult {
        ControlFlow::Continue(())
    }

    fn completion(
        &mut self,
        params: lsp_types::CompletionParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::CompletionResponse>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let uri = params.text_document_position.text_document.uri;
        let position = params.text_document_position.position;
        tracing::info!(uri = %uri, position = ?position, "completion request");
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&uri) else {
                tracing::warn!(uri = %uri, "completion for an unknown document");
                return Ok(None);
            };
            let doc = shared.read();
            tracing::debug!(
                uri = %uri,
                doc_version = doc.version,
                "completion: document known"
            );
            let ctx = CompletionContext::new(&st, &doc, position);
            let items = ctx.provide();
            tracing::debug!(
                uri = %uri,
                items = items.len(),
                labels = %items
                    .iter()
                    .take(20)
                    .map(|i| i.label.clone())
                    .collect::<Vec<_>>()
                    .join(","),
                "completion items"
            );
            Ok(Some(lsp_types::CompletionResponse::Array(items)))
        })
    }

    fn completion_item_resolve(
        &mut self,
        params: lsp_types::CompletionItem,
    ) -> BoxFuture<'static, Result<lsp_types::CompletionItem, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        Box::pin(async move {
            let st = state.read().await;
            Ok(crate::complete::resolve_completion_item(&st, &docs, params))
        })
    }

    fn document_link(
        &mut self,
        params: lsp_types::DocumentLinkParams,
    ) -> BoxFuture<'static, Result<Option<Vec<lsp_types::DocumentLink>>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let uri = params.text_document.uri;
        Box::pin(async move {
            // Wait for the stdlib index to finish building in the background.
            // Document links for stdlib imports require the index to be ready.
            loop {
                let st = state.read().await;
                if st.stdlib.is_ready() {
                    drop(st);
                    break;
                }
                drop(st);
                tokio::time::sleep(tokio::time::Duration::from_millis(1)).await;
            }
            let st = state.read().await;
            let Some(shared) = docs.get(&uri) else {
                tracing::warn!(uri = %uri, "document links for an unknown document");
                return Ok(None);
            };
            let doc = shared.read();
            Ok(Some(crate::document_links::document_links(&st, &doc)))
        })
    }

    fn formatting(
        &mut self,
        params: lsp_types::DocumentFormattingParams,
    ) -> BoxFuture<'static, Result<Option<Vec<lsp_types::TextEdit>>, Self::Error>> {
        let docs = self.docs.clone();
        let uri = params.text_document.uri;
        let options = params.options;
        Box::pin(async move {
            let Some(shared) = docs.get(&uri) else {
                return Ok(None);
            };
            let doc = shared.read();
            let options = crate::formatting::FormatOptions::from_lsp(&options);
            let source = doc.text();
            let Ok(formatted) = crate::formatting::format_with_options(&source, &options) else {
                return Ok(Some(Vec::new()));
            };
            Ok(Some(formatting_edits(&doc, formatted, None)))
        })
    }

    fn range_formatting(
        &mut self,
        params: lsp_types::DocumentRangeFormattingParams,
    ) -> BoxFuture<'static, Result<Option<Vec<lsp_types::TextEdit>>, Self::Error>> {
        let docs = self.docs.clone();
        let uri = params.text_document.uri;
        let range = params.range;
        let options = params.options;
        Box::pin(async move {
            let Some(shared) = docs.get(&uri) else {
                return Ok(None);
            };
            let doc = shared.read();
            let options = crate::formatting::FormatOptions::from_lsp(&options);
            let source = doc.text();
            let Ok(formatted) = crate::formatting::format_with_options(&source, &options) else {
                return Ok(Some(Vec::new()));
            };
            Ok(Some(formatting_edits(&doc, formatted, Some(range))))
        })
    }

    fn on_type_formatting(
        &mut self,
        params: lsp_types::DocumentOnTypeFormattingParams,
    ) -> BoxFuture<'static, Result<Option<Vec<lsp_types::TextEdit>>, Self::Error>> {
        let docs = self.docs.clone();
        let uri = params.text_document_position.text_document.uri;
        let options = params.options;
        Box::pin(async move {
            let Some(shared) = docs.get(&uri) else {
                return Ok(None);
            };
            let doc = shared.read();
            let options = crate::formatting::FormatOptions::from_lsp(&options);
            let source = doc.text();
            let Ok(formatted) = crate::formatting::format_with_options(&source, &options) else {
                return Ok(Some(Vec::new()));
            };
            Ok(Some(formatting_edits(&doc, formatted, None)))
        })
    }

    fn hover(
        &mut self,
        params: lsp_types::HoverParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::Hover>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let uri = params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;
        tracing::info!(uri = %uri, position = ?position, "hover request");
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&uri) else {
                tracing::warn!(uri = %uri, "hover for an unknown document");
                return Ok(None);
            };
            let doc = shared.read();
            tracing::debug!(uri = %uri, doc_version = doc.version, "hover: document known");
            let result = hover::hover(&st.stdlib, &doc, position);
            tracing::debug!(
                uri = %uri,
                found = result.is_some(),
                range = ?result.as_ref().and_then(|h| h.range),
                "hover result"
            );
            Ok(result)
        })
    }

    fn definition(
        &mut self,
        params: lsp_types::GotoDefinitionParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::GotoDefinitionResponse>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let pos_params = params.text_document_position_params;
        tracing::info!(
            uri = %pos_params.text_document.uri,
            position = ?pos_params.position,
            "definition request"
        );
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&pos_params.text_document.uri) else {
                tracing::warn!(
                    uri = %pos_params.text_document.uri,
                    "definition for an unknown document"
                );
                return Ok(None);
            };
            let doc = shared.read();
            tracing::debug!(
                uri = %pos_params.text_document.uri,
                doc_version = doc.version,
                "definition: document known"
            );
            let result = crate::goto::goto_definition(&st.stdlib, &doc, pos_params.position);
            tracing::debug!(
                found = result.is_some(),
                target = ?result.as_ref().map(|l| l.uri.to_string()),
                "definition result"
            );
            Ok(result.map(|l| l.into()))
        })
    }

    fn references(
        &mut self,
        params: lsp_types::ReferenceParams,
    ) -> BoxFuture<'static, Result<Option<Vec<lsp_types::Location>>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let pos_params = params.text_document_position;
        let uri = pos_params.text_document.uri;
        let position = pos_params.position;
        Box::pin(async move {
            let st = state.read().await;
            let open = docs.entries();
            let mut locked: Vec<(lsp_types::Url, std::sync::RwLockReadGuard<'_, Document>)> =
                Vec::with_capacity(open.len());
            for (u, shared) in &open {
                locked.push((u.clone(), shared.read()));
            }
            let Some((_, doc)) = locked.iter().find(|(u, _)| u == &uri) else {
                return Ok(None);
            };
            let borrowed: Vec<(&lsp_types::Url, &Document)> =
                locked.iter().map(|(u, d)| (u, &**d)).collect();
            let locs = crate::goto::goto_references_in_workspace(
                &st.stdlib,
                doc,
                position,
                Some(&st.workspace),
                &borrowed,
            );
            Ok(Some(locs))
        })
    }

    fn code_action(
        &mut self,
        params: lsp_types::CodeActionParams,
    ) -> BoxFuture<
        'static,
        Result<Option<Vec<async_lsp::lsp_types::CodeActionOrCommand>>, Self::Error>,
    > {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let text_document = params.text_document;
        let range = params.range;
        let context = params.context;
        Box::pin(async move {
            let st = state.read().await;
            let open = docs.entries();
            let mut locked: Vec<(lsp_types::Url, std::sync::RwLockReadGuard<'_, Document>)> =
                Vec::with_capacity(open.len());
            for (uri, shared) in &open {
                locked.push((uri.clone(), shared.read()));
            }
            let Some((_, doc)) = locked.iter().find(|(uri, _)| uri == &text_document.uri) else {
                return Ok(None);
            };
            let borrowed: Vec<(&lsp_types::Url, &Document)> =
                locked.iter().map(|(uri, doc)| (uri, &**doc)).collect();
            let cursor_byte = doc.position_to_byte(range.start);
            let ctx = crate::code_actions::Context {
                diagnostics: &context.diagnostics,
                only: context.only.as_deref(),
                cursor_byte,
            };
            let workspace_paths = st.workspace.paths();
            let actions = crate::code_actions::compute_with_roots_and_workspace(
                doc,
                &st.stdlib,
                Some(&ctx),
                &workspace_paths,
                Some(&st.workspace),
                &borrowed,
            );
            let result = crate::code_actions::to_lsp_actions(doc, actions);
            Ok(Some(result))
        })
    }

    fn code_lens(
        &mut self,
        params: lsp_types::CodeLensParams,
    ) -> BoxFuture<'static, Result<Option<Vec<lsp_types::CodeLens>>, Self::Error>> {
        let docs = self.docs.clone();
        let uri = params.text_document.uri;
        Box::pin(async move {
            let Some(shared) = docs.get(&uri) else {
                return Ok(None);
            };
            let doc = shared.read();
            Ok(Some(crate::code_lens::slide_previews(&doc)))
        })
    }

    fn document_symbol(
        &mut self,
        params: lsp_types::DocumentSymbolParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::DocumentSymbolResponse>, Self::Error>> {
        let docs = self.docs.clone();
        let uri = params.text_document.uri;
        Box::pin(async move {
            let Some(shared) = docs.get(&uri) else {
                return Ok(None);
            };
            let doc = shared.read();
            let symbols =
                crate::document_symbols::build_document_symbols_with_comments_and_encoding(
                    &doc.ast,
                    &doc.rope,
                    &doc.comments,
                    doc.position_encoding(),
                );
            Ok(Some(lsp_types::DocumentSymbolResponse::Nested(symbols)))
        })
    }

    fn symbol(
        &mut self,
        params: lsp_types::WorkspaceSymbolParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::WorkspaceSymbolResponse>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let query = params.query;
        Box::pin(async move {
            let st = state.read().await;
            // Snapshot the open documents and lock each one: the registry's
            // own lock is never held across an await.
            let open = docs.entries();
            let mut locked: Vec<(lsp_types::Url, std::sync::RwLockReadGuard<'_, Document>)> =
                Vec::new();
            for (uri, shared) in &open {
                locked.push((uri.clone(), shared.read()));
            }
            let borrowed: Vec<(&lsp_types::Url, &Document)> =
                locked.iter().map(|(uri, doc)| (uri, &**doc)).collect();
            let symbols = crate::workspace_symbols::build_workspace_symbols_with_encoding(
                &query,
                &borrowed,
                &st.stdlib,
                &st.workspace,
                st.position_encoding,
            );
            Ok(Some(lsp_types::WorkspaceSymbolResponse::Flat(symbols)))
        })
    }

    fn document_diagnostic(
        &mut self,
        params: lsp_types::DocumentDiagnosticParams,
    ) -> BoxFuture<'static, Result<lsp_types::DocumentDiagnosticReportResult, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let server = self.shared.clone();
        let uri = params.text_document.uri;
        let previous_result_id = params.previous_result_id;
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&uri) else {
                return Ok(lsp_types::DocumentDiagnosticReportResult::Report(
                    lsp_types::DocumentDiagnosticReport::Full(
                        lsp_types::RelatedFullDocumentDiagnosticReport {
                            related_documents: None,
                            full_document_diagnostic_report:
                                lsp_types::FullDocumentDiagnosticReport {
                                    result_id: None,
                                    items: Vec::new(),
                                },
                        },
                    ),
                ));
            };
            let doc = shared.read();
            let doc_version = doc.version;
            let path = doc.path.clone();
            let text = doc.text();
            let has_fresh_local = lock(&server.local_diagnostics)
                .get(&uri)
                .is_some_and(|c| c.doc_version == doc_version);
            if !has_fresh_local {
                let local = compute_diagnostics(&st, &docs, &doc);
                lock(&server.local_diagnostics).insert(
                    uri.clone(),
                    CachedLocalDiagnostics {
                        doc_version,
                        diagnostics: local,
                    },
                );
            }
            let diagnostics = server.merge_live_diagnostics(&uri, doc_version, &path, &text, &doc);
            let result_id = diagnostics_result_id(doc_version, &diagnostics);
            drop(doc);
            drop(st);
            if previous_result_id.as_deref() == Some(result_id.as_str()) {
                return Ok(lsp_types::DocumentDiagnosticReportResult::Report(
                    lsp_types::DocumentDiagnosticReport::Unchanged(
                        lsp_types::RelatedUnchangedDocumentDiagnosticReport {
                            related_documents: None,
                            unchanged_document_diagnostic_report:
                                lsp_types::UnchangedDocumentDiagnosticReport { result_id },
                        },
                    ),
                ));
            }
            Ok(lsp_types::DocumentDiagnosticReportResult::Report(
                lsp_types::DocumentDiagnosticReport::Full(
                    lsp_types::RelatedFullDocumentDiagnosticReport {
                        related_documents: None,
                        full_document_diagnostic_report: lsp_types::FullDocumentDiagnosticReport {
                            result_id: Some(result_id),
                            items: diagnostics,
                        },
                    },
                ),
            ))
        })
    }

    fn semantic_tokens_full(
        &mut self,
        params: lsp_types::SemanticTokensParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::SemanticTokensResult>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let server = self.shared.clone();
        let uri = params.text_document.uri;
        tracing::info!(uri = %uri, "semanticTokens/full request");
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&uri) else {
                tracing::warn!(uri = %uri, "semanticTokens/full for an unknown document");
                return Ok(None);
            };
            let doc = shared.read();
            tracing::debug!(uri = %uri, doc_version = doc.version, "semanticTokens/full: document known");
            let imports = doc.imports(&st.stdlib);
            let doc_version = doc.version;
            let tokens = if let Some((result_id, cached)) =
                server.cached_semantic_tokens(&uri, doc_version, &imports)
            {
                tracing::debug!(uri = %uri, "semanticTokens/full: cache hit");
                return Ok(Some(lsp_types::SemanticTokensResult::Tokens(
                    lsp_types::SemanticTokens {
                        result_id: Some(result_id),
                        data: (*cached).clone(),
                    },
                )));
            } else {
                semantic_tokens_for(&st, &doc)
            };
            let result_id =
                server.record_semantic_tokens(&uri, tokens.clone().into(), doc_version, imports);
            tracing::debug!(
                uri = %uri,
                doc_version = doc.version,
                tokens = tokens.len(),
                "semanticTokens/full result"
            );
            Ok(Some(lsp_types::SemanticTokensResult::Tokens(
                lsp_types::SemanticTokens {
                    result_id: Some(result_id),
                    data: tokens,
                },
            )))
        })
    }

    fn semantic_tokens_full_delta(
        &mut self,
        params: lsp_types::SemanticTokensDeltaParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::SemanticTokensFullDeltaResult>, Self::Error>>
    {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let server = self.shared.clone();
        let uri = params.text_document.uri;
        let previous_result_id = params.previous_result_id;
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&uri) else {
                return Ok(None);
            };
            let doc = shared.read();
            let imports = doc.imports(&st.stdlib);
            let doc_version = doc.version;
            let tokens = if let Some((_result_id, cached)) =
                server.cached_semantic_tokens(&uri, doc_version, &imports)
            {
                tracing::debug!(uri = %uri, "semanticTokens/full/delta: cache hit");
                (*cached).clone()
            } else {
                semantic_tokens_for(&st, &doc)
            };
            let previous = server.previous_semantic_tokens(&uri, &previous_result_id);
            let result_id =
                server.record_semantic_tokens(&uri, tokens.clone().into(), doc_version, imports);
            if let Some(prev) = previous {
                let edits = compute_semantic_token_edits(&prev, &tokens);
                return Ok(Some(lsp_types::SemanticTokensFullDeltaResult::TokensDelta(
                    lsp_types::SemanticTokensDelta {
                        result_id: Some(result_id),
                        edits,
                    },
                )));
            }
            Ok(Some(lsp_types::SemanticTokensFullDeltaResult::Tokens(
                lsp_types::SemanticTokens {
                    result_id: Some(result_id),
                    data: tokens,
                },
            )))
        })
    }

    fn semantic_tokens_range(
        &mut self,
        params: lsp_types::SemanticTokensRangeParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::SemanticTokensRangeResult>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let server = self.shared.clone();
        let uri = params.text_document.uri;
        let range = params.range;
        tracing::info!(uri = %uri, range = ?range, "semanticTokens/range request");
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&uri) else {
                tracing::warn!(uri = %uri, "semanticTokens/range for an unknown document");
                return Ok(None);
            };
            let doc = shared.read();
            tracing::debug!(
                uri = %uri,
                doc_version = doc.version,
                "semanticTokens/range: document known"
            );
            let imports = doc.imports(&st.stdlib);
            let doc_version = doc.version;
            let all_tokens = if let Some((_result_id, cached)) =
                server.cached_semantic_tokens(&uri, doc_version, &imports)
            {
                tracing::debug!(uri = %uri, "semanticTokens/range: cache hit");
                (*cached).clone()
            } else {
                semantic_tokens_for(&st, &doc)
            };
            let filtered = crate::semantic_tokens::filter_range(
                &all_tokens,
                range.start.line,
                range.start.character,
                range.end.line,
                range.end.character,
            );
            tracing::debug!(
                uri = %uri,
                total = all_tokens.len(),
                kept = filtered.len(),
                "semanticTokens/range result"
            );
            Ok(Some(lsp_types::SemanticTokensRangeResult::Tokens(
                lsp_types::SemanticTokens {
                    result_id: None,
                    data: filtered,
                },
            )))
        })
    }

    fn signature_help(
        &mut self,
        params: lsp_types::SignatureHelpParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::SignatureHelp>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let pos_params = params.text_document_position_params;
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&pos_params.text_document.uri) else {
                return Ok(None);
            };
            let doc = shared.read();
            let result =
                crate::signature_help::signature_help(&st.stdlib, &doc, pos_params.position);
            Ok(result)
        })
    }

    fn inlay_hint(
        &mut self,
        params: lsp_types::InlayHintParams,
    ) -> BoxFuture<'static, Result<Option<Vec<lsp_types::InlayHint>>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let uri = params.text_document.uri;
        let range = params.range;
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&uri) else {
                return Ok(None);
            };
            let doc = shared.read();
            let hints = crate::inlay_hints::inlay_hints(&st.stdlib, &doc, range);
            Ok(Some(hints))
        })
    }

    fn rename(
        &mut self,
        params: lsp_types::RenameParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::WorkspaceEdit>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let uri = params.text_document_position.text_document.uri;
        let position = params.text_document_position.position;
        let new_name = params.new_name;
        Box::pin(async move {
            if let Err(msg) = crate::rename::validate_new_name(&new_name) {
                return Err(ResponseError::new(ErrorCode::INVALID_PARAMS, msg));
            }
            let st = state.read().await;
            let open = docs.entries();
            let mut locked: Vec<(lsp_types::Url, std::sync::RwLockReadGuard<'_, Document>)> =
                Vec::with_capacity(open.len());
            for (u, shared) in &open {
                locked.push((u.clone(), shared.read()));
            }
            let Some((_, doc)) = locked.iter().find(|(u, _)| u == &uri) else {
                return Ok(None);
            };
            let borrowed: Vec<(&lsp_types::Url, &Document)> =
                locked.iter().map(|(u, d)| (u, &**d)).collect();
            match crate::rename::rename_in_workspace_result(
                &st.stdlib,
                doc,
                position,
                &new_name,
                Some(&st.workspace),
                &borrowed,
            ) {
                Ok(edit) => Ok(edit),
                Err(message) => Err(ResponseError::new(ErrorCode::INVALID_PARAMS, message)),
            }
        })
    }

    fn prepare_rename(
        &mut self,
        params: lsp_types::TextDocumentPositionParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::PrepareRenameResponse>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let uri = params.text_document.uri;
        let position = params.position;
        Box::pin(async move {
            let st = state.read().await;
            let open = docs.entries();
            let mut locked: Vec<(lsp_types::Url, std::sync::RwLockReadGuard<'_, Document>)> =
                Vec::with_capacity(open.len());
            for (u, shared) in &open {
                locked.push((u.clone(), shared.read()));
            }
            let Some((_, doc)) = locked.iter().find(|(u, _)| u == &uri) else {
                return Ok(None);
            };
            let borrowed: Vec<(&lsp_types::Url, &Document)> =
                locked.iter().map(|(u, d)| (u, &**d)).collect();
            Ok(crate::rename::prepare_rename_in_workspace(
                &st.stdlib,
                doc,
                position,
                Some(&st.workspace),
                &borrowed,
            )
            .map(lsp_types::PrepareRenameResponse::Range))
        })
    }

    fn document_highlight(
        &mut self,
        params: lsp_types::DocumentHighlightParams,
    ) -> BoxFuture<'static, Result<Option<Vec<lsp_types::DocumentHighlight>>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let pos_params = params.text_document_position_params;
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&pos_params.text_document.uri) else {
                return Ok(None);
            };
            let doc = shared.read();
            Ok(crate::highlight::document_highlight(
                &st.stdlib,
                &doc,
                pos_params.position,
            ))
        })
    }

    fn folding_range(
        &mut self,
        params: lsp_types::FoldingRangeParams,
    ) -> BoxFuture<'static, Result<Option<Vec<lsp_types::FoldingRange>>, Self::Error>> {
        let docs = self.docs.clone();
        let uri = params.text_document.uri;
        Box::pin(async move {
            let Some(shared) = docs.get(&uri) else {
                return Ok(None);
            };
            let doc = shared.read();
            Ok(Some(crate::folding::folding_ranges(&doc)))
        })
    }

    fn selection_range(
        &mut self,
        params: lsp_types::SelectionRangeParams,
    ) -> BoxFuture<'static, Result<Option<Vec<lsp_types::SelectionRange>>, Self::Error>> {
        let docs = self.docs.clone();
        let uri = params.text_document.uri;
        let positions = params.positions;
        Box::pin(async move {
            let Some(shared) = docs.get(&uri) else {
                return Ok(None);
            };
            let doc = shared.read();
            Ok(Some(crate::selection_range::selection_ranges(
                &doc, &positions,
            )))
        })
    }

    fn execute_command(
        &mut self,
        params: lsp_types::ExecuteCommandParams,
    ) -> BoxFuture<'static, Result<Option<Value>, Self::Error>> {
        let shared = self.shared.clone();
        let command = params.command;
        let arguments = params.arguments;
        Box::pin(async move {
            let result = run_live_command(&shared, &command, &arguments).await?;
            Ok(Some(result))
        })
    }
}
