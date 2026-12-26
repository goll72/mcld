//! Global server state: embedded stdlib index, workspace root and the
//! registry of open documents.

use async_lsp::lsp_types::Url;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::document::Document;
use crate::positions::PositionEncoding;

/// One open document, shared with every request handler.
///
/// LSP notification handlers are synchronous, so document mutation must be
/// possible without awaiting a lock. A plain `RwLock` gives `didChange` the
/// same ordering guarantees as `didOpen`'s synchronous registration. The
/// lock is only held for the actual document operation; async state locks
/// remain separate.
#[derive(Clone)]
pub struct SharedDoc(Arc<RwLock<Document>>);

impl SharedDoc {
    fn new(doc: Document) -> Self {
        Self(Arc::new(RwLock::new(doc)))
    }

    pub fn read(&self) -> RwLockReadGuard<'_, Document> {
        self.0
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn write(&self) -> RwLockWriteGuard<'_, Document> {
        self.0
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// True when both handles point at the same document incarnation.
    /// A close+reopen of the same URI creates a new `SharedDoc`, so
    /// in-flight work captured before the reopen can detect that its
    /// results are stale even if document version numbers coincide.
    pub fn is_same_as(&self, other: &SharedDoc) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

pub struct State {
    pub stdlib: crate::stdlib::AsyncStdlibIndex,
    /// Encoding selected during LSP initialization.
    pub position_encoding: PositionEncoding,
    pub root: Option<PathBuf>,
    /// Indexed workspace files.
    pub workspace: Arc<crate::workspace::WorkspaceIndex>,
}

impl State {
    pub fn new(stdlib: crate::stdlib::AsyncStdlibIndex) -> Self {
        Self {
            stdlib,
            position_encoding: PositionEncoding::Utf16,
            root: None,
            workspace: Arc::new(crate::workspace::WorkspaceIndex::new()),
        }
    }

    pub fn with_position_encoding(mut self, encoding: PositionEncoding) -> Self {
        self.position_encoding = encoding;
        self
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
/// Per-document access uses a plain `RwLock`: notification handlers can
/// mutate documents synchronously, while request handlers take short read
/// guards. The map lock itself is only ever held for the length of a hash
/// lookup, never across an `await`. Lock order everywhere is `state` →
/// document.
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
        let shared = SharedDoc::new(doc);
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
