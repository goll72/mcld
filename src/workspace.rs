//! Workspace file index: a bounded scan of the workspace folders
//! for `*.mcl` / `*.mcs` files, parsed once and reused. Feeds workspace
//! symbols and cross-file navigation; invalidated by
//! `workspace/didChangeWatchedFiles`.

use crate::ast::Ast;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Directories never scanned.
pub const SKIP_DIRS: &[&str] = &["target", ".git", "node_modules", "submodules"];
/// Files larger than this are skipped (stdlib copies can be large).
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// Hard cap on indexed files.
pub const MAX_FILES: usize = 2_000;

/// An indexed file: its AST and source text.
pub struct IndexedFile {
    pub ast: Arc<Ast>,
    pub source: Arc<str>,
}

pub struct WorkspaceIndex {
    roots: Mutex<Vec<PathBuf>>,
    files: Mutex<HashMap<PathBuf, Arc<IndexedFile>>>,
}

impl WorkspaceIndex {
    pub fn new() -> Self {
        Self {
            roots: Mutex::new(Vec::new()),
            files: Mutex::new(HashMap::new()),
        }
    }

    /// Set the workspace roots (from `initialize`).
    pub fn set_roots(&self, roots: Vec<PathBuf>) {
        if let Ok(mut r) = self.roots.lock() {
            *r = roots;
        }
    }

    pub fn roots(&self) -> Vec<PathBuf> {
        self.roots.lock().map(|r| r.clone()).unwrap_or_default()
    }

    /// (Re)scan the workspace roots for `.mcl` / `.mcs` files.
    pub fn scan(&self) {
        let roots = self.roots();
        let mut files: HashMap<PathBuf, Arc<IndexedFile>> = HashMap::new();
        for root in &roots {
            scan_dir(root, &mut files);
        }
        if let Ok(mut f) = self.files.lock() {
            *f = files;
        }
    }

    /// Invalidate (rescan) the given paths: changed/created files are
    /// re-parsed, deleted ones dropped.
    pub fn invalidate(&self, paths: &[PathBuf]) {
        let mut files = match self.files.lock() {
            Ok(f) => f,
            Err(_) => return,
        };
        for path in paths {
            files.remove(path);
            if is_indexable(path) {
                if let Some(ast) = parse_file(path) {
                    files.insert(path.clone(), ast);
                }
            }
        }
    }

    /// All indexed files with their ASTs and sources (sorted by path).
    pub fn entries(&self) -> Vec<(PathBuf, Arc<IndexedFile>)> {
        let mut out: Vec<(PathBuf, Arc<IndexedFile>)> = match self.files.lock() {
            Ok(f) => f.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            Err(_) => Vec::new(),
        };
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }
}

impl Default for WorkspaceIndex {
    fn default() -> Self {
        Self::new()
    }
}

fn is_indexable(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("mcl") || e.eq_ignore_ascii_case("mcs"))
        .unwrap_or(false);
    if !ext {
        return false;
    }
    match std::fs::metadata(path) {
        Ok(m) => m.is_file() && m.len() <= MAX_FILE_BYTES,
        Err(_) => false,
    }
}

fn parse_file(path: &Path) -> Option<Arc<IndexedFile>> {
    let source: Arc<str> = std::fs::read_to_string(path).ok()?.into();
    let mut parser = crate::parse::MonocurlParser::new().ok()?;
    let tree = parser.parse(&source, None);
    let ast = Arc::new(crate::ast_build::build(&tree, &source));
    Some(Arc::new(IndexedFile { ast, source }))
}

fn scan_dir(dir: &Path, out: &mut HashMap<PathBuf, Arc<IndexedFile>>) {
    if out.len() >= MAX_FILES {
        return;
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if out.len() >= MAX_FILES {
            return;
        }
        if path.is_dir() {
            let skip = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| SKIP_DIRS.contains(&n) || n.starts_with('.'))
                .unwrap_or(false);
            if !skip {
                scan_dir(&path, out);
            }
        } else if is_indexable(&path) {
            if let Some(ast) = parse_file(&path) {
                out.insert(path, ast);
            }
        }
    }
}
