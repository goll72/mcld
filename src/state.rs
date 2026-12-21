//! Global server state: embedded stdlib index, workspace root and the
//! registry of open documents.

use async_lsp::lsp_types::Url;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::document::Document;
use crate::stdlib::StdlibIndex;

/// One open document, shared with every request handler.
pub type SharedDoc = Arc<tokio::sync::RwLock<Document>>;

pub struct State {
    pub stdlib: StdlibIndex,
    pub root: Option<PathBuf>,
    /// Indexed workspace files.
    pub workspace: Arc<crate::workspace::WorkspaceIndex>,
}

impl State {
    pub fn new(stdlib: StdlibIndex) -> Self {
        Self {
            stdlib,
            root: None,
            workspace: Arc::new(crate::workspace::WorkspaceIndex::new()),
        }
    }
}

/// Registry of the open documents.
///
/// The map sits behind a plain (non-async) `Mutex` on purpose. LSP
/// notifications are handled on the main loop task, so `didOpen` has to
/// register the document *synchronously*: Mitos asks for
/// `textDocument/semanticTokens/full` ~60µs after `didOpen`, and an
/// insertion deferred to a spawned task loses that race, so the request
/// sees an unknown document and answers with no tokens — which is exactly
/// the "highlighting only works after the first edit" symptom (the first
/// `didChange` gives the spawned task time to run). Registering inside the
/// handler makes the ordering deterministic.
///
/// Per-document access still goes through an async `RwLock`, so readers
/// (hover/tokens/…) never block the executor; the map lock itself is only
/// ever held for the length of a hash lookup, never across an `await`.
/// Lock order everywhere is `state` → document.
#[derive(Default)]
pub struct Docs {
    inner: Mutex<HashMap<Url, SharedDoc>>,
}

impl Docs {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<Url, SharedDoc>> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The open document, if any.
    pub fn get(&self, uri: &Url) -> Option<SharedDoc> {
        self.map().get(uri).cloned()
    }

    /// Register a document and return its handle. Replaces any previous
    /// document for the same URI (a re-`didOpen` of a changed file).
    pub fn insert(&self, uri: Url, doc: Document) -> SharedDoc {
        let shared = Arc::new(tokio::sync::RwLock::new(doc));
        self.map().insert(uri, shared.clone());
        shared
    }

    pub fn remove(&self, uri: &Url) -> Option<SharedDoc> {
        self.map().remove(uri)
    }

    /// Every open document as a snapshot (the map lock is dropped
    /// immediately; callers lock whatever they need).
    pub fn entries(&self) -> Vec<(Url, SharedDoc)> {
        self.map()
            .iter()
            .map(|(uri, doc)| (uri.clone(), doc.clone()))
            .collect()
    }
}
