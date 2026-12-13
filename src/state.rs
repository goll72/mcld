//! Global server state: open documents, embedded stdlib index, workspace
//! root.

use async_lsp::lsp_types::Url;
use std::collections::HashMap;
use std::path::PathBuf;

use crate::document::Document;
use crate::stdlib::StdlibIndex;

pub struct State {
    pub docs: HashMap<Url, Document>,
    pub stdlib: StdlibIndex,
    pub root: Option<PathBuf>,
    /// Indexed workspace files.
    pub workspace: crate::workspace::WorkspaceIndex,
}

impl State {
    pub fn new(stdlib: StdlibIndex) -> Self {
        Self {
            docs: HashMap::new(),
            stdlib,
            root: None,
            workspace: crate::workspace::WorkspaceIndex::new(),
        }
    }
}
