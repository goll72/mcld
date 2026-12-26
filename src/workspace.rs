//! Workspace file index: a bounded path scan of the workspace folders for
//! `*.mcl` / `*.mcs` files. Scanning only walks directories and records
//! indexable paths; parsing is lazy (on demand for workspace symbols) and
//! reuses the shared module cache. Invalidated by
//! `workspace/didChangeWatchedFiles`.

use crate::ast::Ast;
use crate::imports::resolve_user_import_with_roots;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Directories never scanned.
pub const SKIP_DIRS: &[&str] = &["target", ".git", "node_modules", "submodules"];
/// Files larger than this are skipped (stdlib copies can be large).
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// Hard cap on indexed files.
pub const MAX_FILES: usize = 2_000;

/// An indexed file: its AST and source text (parsed lazily).
pub struct IndexedFile {
    pub ast: Arc<Ast>,
    pub source: Arc<str>,
}

struct WorkspaceFiles {
    /// Indexed paths, sorted so `entries()` stays deterministic.
    paths: Vec<PathBuf>,
    /// Files parsed on demand; shared cache entries keep their AST/source.
    parsed: HashMap<PathBuf, Arc<IndexedFile>>,
    /// Reverse dependency map: imported module path -> set of importing file paths.
    /// Built lazily on first `files_importing` call; invalidated by scan/invalidate.
    reverse_deps: HashMap<PathBuf, HashSet<PathBuf>>,
    /// Whether `reverse_deps` reflects the current set of parsed files.
    reverse_deps_dirty: bool,
}

pub struct WorkspaceIndex {
    roots: Mutex<Vec<PathBuf>>,
    files: Mutex<WorkspaceFiles>,
}

impl WorkspaceIndex {
    pub fn new() -> Self {
        Self {
            roots: Mutex::new(Vec::new()),
            files: Mutex::new(WorkspaceFiles {
                paths: Vec::new(),
                parsed: HashMap::new(),
                reverse_deps: HashMap::new(),
                reverse_deps_dirty: true,
            }),
        }
    }

    /// Build an index for an explicit set of files. This is useful for
    /// callers that already have a workspace file list but no root index.
    pub fn from_paths(paths: Vec<PathBuf>) -> Self {
        let roots = paths
            .iter()
            .filter_map(|path| path.parent().map(Path::to_path_buf))
            .collect();
        let index = Self::new();
        index.set_roots(roots);
        if let Ok(mut files) = index.files.lock() {
            files.paths = paths
                .into_iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
        }
        index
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

    /// (Re)scan the workspace roots for `.mcl` / `.mcs` files. This only walks
    /// directories and stats candidates: no file is read or parsed here.
    /// Parsed entries for files that remain indexed are retained; entries for
    /// deleted files are dropped. The reverse dependency map is marked dirty
    /// and rebuilt lazily on the next `files_importing` call.
    pub fn scan(&self) {
        let roots = self.roots();
        let mut paths = BTreeSet::new();
        let mut seen_dirs = HashSet::new();
        for root in &roots {
            scan_dir(root, &mut seen_dirs, &mut paths);
        }
        if let Ok(mut files) = self.files.lock() {
            let new_paths: Vec<PathBuf> = paths.into_iter().collect();
            // Drop parsed entries for files no longer indexed, but retain
            // entries for unchanged files (avoids re-parsing on rescan).
            files
                .parsed
                .retain(|path, _| new_paths.binary_search(path).is_ok());
            files.paths = new_paths;
            files.reverse_deps_dirty = true;
        }
    }

    /// Invalidate (rescan) the given paths: changed/created files are
    /// re-indexed lazily, deleted ones dropped.
    pub fn invalidate(&self, paths: &[PathBuf]) {
        for path in paths {
            crate::imports::invalidate_path(path);
        }
        let mut files = match self.files.lock() {
            Ok(f) => f,
            Err(_) => return,
        };
        for path in paths {
            files.parsed.remove(path);
            // Remove this path from reverse_deps values (it may be an importer
            // of other modules) and as a key (it may be an imported module).
            files.reverse_deps.retain(|_, importers| {
                importers.remove(path);
                !importers.is_empty()
            });
            files.reverse_deps.remove(path);
            if let Ok(pos) = files.paths.binary_search(path) {
                files.paths.remove(pos);
            }
            if is_indexable(path) {
                if let Err(pos) = files.paths.binary_search(path) {
                    files.paths.insert(pos, path.clone());
                }
            }
        }
        files.reverse_deps_dirty = true;
    }

    /// Every indexed path (sorted), without reading or parsing any file.
    pub fn paths(&self) -> Vec<PathBuf> {
        match self.files.lock() {
            Ok(f) => f.paths.clone(),
            Err(_) => Vec::new(),
        }
    }

    /// All indexed files with their ASTs and sources (sorted by path). Files
    /// are parsed lazily here on first access and reused afterwards.
    pub fn entries(&self) -> Vec<(PathBuf, Arc<IndexedFile>)> {
        let paths = self.paths();
        let mut out = Vec::with_capacity(paths.len());
        for path in paths {
            if let Some(file) = self.parsed_file(&path) {
                out.push((path, file));
            }
        }
        out
    }

    /// Return the cached parsed file for `path`, parsing it lazily if needed
    /// and not already indexed. Returns `None` if `path` is not an indexed path.
    pub fn parsed_file(&self, path: &Path) -> Option<Arc<IndexedFile>> {
        if let Ok(files) = self.files.lock() {
            if let Some(file) = files.parsed.get(path) {
                return Some(Arc::clone(file));
            }
        }
        // Parse outside the lock through the shared module cache.
        let loaded = crate::imports::module_with_source(path)?;
        let file = Arc::new(IndexedFile {
            ast: loaded.ast,
            source: loaded.source,
        });
        if let Ok(mut files) = self.files.lock() {
            let indexed = files.paths.binary_search(&path.to_path_buf()).is_ok();
            if indexed {
                files.parsed.insert(path.to_path_buf(), Arc::clone(&file));
            }
        }
        Some(file)
    }

    /// Build the reverse dependency map from all currently indexed files.
    /// Parses each indexed file (through the shared mtime cache) to scan its
    /// imports. Called under `files` lock with `roots` already cloned
    /// (lock order: roots -> files).
    fn build_reverse_deps_locked(files: &mut WorkspaceFiles, roots: &[PathBuf]) {
        files.reverse_deps.clear();
        for path in &files.paths {
            let loaded = match crate::imports::module_with_source(path) {
                Some(l) => l,
                None => continue,
            };
            for item in &loaded.ast.items {
                if let crate::ast::AstItem::Import(imp) = item {
                    let resolved = resolve_user_import_with_roots(path, &imp.module, roots);
                    if let Some(resolved) = resolved {
                        let canon = Self::canonicalize_path(&resolved);
                        files
                            .reverse_deps
                            .entry(canon)
                            .or_default()
                            .insert(path.clone());
                    }
                }
            }
        }
        files.reverse_deps_dirty = false;
    }

    /// Return the indexed file paths that import `target` (a canonicalized
    /// module path). Builds the reverse dependency map lazily on first call
    /// and after any scan/invalidate.
    pub fn files_importing(&self, target: &Path) -> Vec<PathBuf> {
        let target_canon = Self::canonicalize_path(target);
        let roots = self.roots().clone();
        let mut files = match self.files.lock() {
            Ok(f) => f,
            Err(_) => return Vec::new(),
        };
        if files.reverse_deps_dirty {
            Self::build_reverse_deps_locked(&mut files, &roots);
        }
        files
            .reverse_deps
            .get(&target_canon)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .collect()
    }

    /// Canonicalize a path for identity comparisons.
    fn canonicalize_path(path: &Path) -> PathBuf {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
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

fn scan_dir(dir: &Path, seen_dirs: &mut HashSet<PathBuf>, out: &mut BTreeSet<PathBuf>) {
    if out.len() >= MAX_FILES {
        return;
    }
    // Follow symlinks once: `visualization/gen -> ../gen` must not index the
    // same directory's files twice, and symlink cycles must terminate.
    let canonical = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !seen_dirs.insert(canonical) {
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
                scan_dir(&path, seen_dirs, out);
            }
        } else if is_indexable(&path) {
            out.insert(path);
        }
    }
}
