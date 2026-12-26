//! Document model: ropey `Rope` (source of truth), tree-sitter `Tree`,
//! AST, comments, version, resolved file path.
//!
//! Incremental edits arrive as LSP ranges via [`Document::apply_change`].
//! Each records a tree-sitter `InputEdit`, so `reparse` (a) hands the
//! *edited* tree back to tree-sitter as `old_tree` — untouched subtrees
//! are reused, not re-parsed — and (b) rebases the cached AST
//! spans (top-level items *and* nested statements, across the edit.
//! The analysis cache holds one entry per (version, import set) so a
//! keystroke computes the scoped analysis at most once.

use arc_swap::ArcSwap;
use async_lsp::lsp_types::{Position, Range, Url};
use ropey::Rope;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tree_sitter::{InputEdit, Tree};

use crate::analysis;
use crate::ast_build;
use crate::parse::MonocurlParser;
use crate::positions::PositionEncoding;
use crate::stdlib::AsyncStdlibIndex;

pub struct Document {
    pub url: Url,
    pub path: PathBuf,
    pub rope: Rope,
    pub tree: Tree,
    pub ast: crate::ast::Ast,
    /// Comments of the current tree, cached next to the AST so doc
    /// extraction and doc-comment completion never scan raw text.
    pub comments: Vec<crate::parse::Comment>,
    pub version: i32,
    /// Negotiated LSP position encoding for this document.
    position_encoding: PositionEncoding,
    parser: MonocurlParser,
    /// AST reuse cache (top-level items *and* nested statements,,
    /// keyed by `(kind_id, byte_range)`: a hit requires the entry's
    /// pre-edit range (mapped through the pending edits) to equal the
    /// node's current range *and* its stored source-text hash to match,
    /// so a content change can never be served stale. Unconsumed entries
    /// are pruned each build. See `ast_build::build_with_cache`.
    ast_cache: HashMap<(u16, std::ops::Range<usize>), ast_build::CachedItem>,
    /// The tree superseded by the most recent reparse. Retained until the
    /// next reparse (cache entries reference its nodes' ranges).
    prev_tree: Option<Tree>,
    /// Pending InputEdits (one per applied change), consumed by the next
    /// `reparse`: they drive tree-sitter's incremental parse *and* the
    /// span rebasing of cached AST nodes.
    pending_edits: Vec<InputEdit>,
    /// Set by `replace_all` (full-sync change): the next `reparse` must do
    /// a full rebuild, not the no-op early return.
    full_rebuild: bool,
    /// Hash of the source text of every top-level AST item. Used by
    /// `analysis_with_modules` to skip re-analysis when the AST-relevant
    /// content is unchanged across versions (e.g. comment-only edits).
    ast_text_hash: u64,
    /// `map_cached_offset(s, &pending_edits)`, not a flat delta, because
    /// edits before/after/within an item affect it differently.
    cache_stats: ast_build::BuildStats,
    /// Analysis entries for recent versions: a tiny LRU of two —
    /// one for the AST-derived import set (request handlers), one for the
    /// auto-imported set (diagnostics). Lock-free reads via ArcSwap.
    analysis_cache: ArcSwap<Vec<Arc<AnalysisEntry>>>,
    /// Serializes analysis cache misses (single-flight): concurrent
    /// callers for the same key compute once, then re-check and reuse.
    analysis_compute_lock: Mutex<()>,
    /// Resolved imports for the current AST version, revalidated by a cheap
    /// path/mtime fingerprint so repeated `imports()` calls do not resolve or
    /// stat every imported module again.
    imports_cache: Mutex<Option<ImportsEntry>>,
}

/// One cached import resolution, keyed by document version and the resolved
/// module paths' modification times.
#[derive(Debug)]
struct ImportsEntry {
    version: i32,
    fingerprint: crate::imports::ImportsFingerprint,
    imports: Arc<[crate::imports::ImportInfo]>,
}

/// One cached analysis, keyed by version and the full import set
/// (module names, resolved paths, and exported symbols — everything
/// `analysis::analyze` consumes), so an imported file whose exports or
/// resolution changed invalidates even at the same document version.
#[derive(Debug)]
struct AnalysisEntry {
    version: i32,
    /// Hash of the document's top-level item source text at the time
    /// the analysis was computed. If the document's `ast_text_hash`
    /// matches this value, the cached analysis is still valid and can
    /// be reused without re-walking the AST.
    ast_text_hash: u64,
    imports: Vec<crate::imports::ImportInfo>,
    analysis: Arc<analysis::Analysis>,
}

/// Hash of the source text of every top-level AST item. Used by
/// `analysis_with_modules` to skip re-analysis when the AST-relevant
/// content is unchanged across versions (e.g. comment-only edits).
fn compute_ast_text_hash(ast: &crate::ast::Ast, source: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    for item in &ast.items {
        let span = match item {
            crate::ast::AstItem::Import(i) => i.span,
            crate::ast::AstItem::Statement(s) => s.span(),
            crate::ast::AstItem::Slide(s) => s.span,
        };
        (span.start, span.end).hash(&mut hasher);
        source[span.start..span.end].hash(&mut hasher);
    }
    hasher.finish()
}

impl Document {
    pub fn new(url: Url, path: PathBuf, text: &str) -> Self {
        let mut parser = MonocurlParser::new().expect("failed to create parser");
        let rope = Rope::from_str(text);
        let tree = parser.parse_rope(&rope, None);
        let mut ast_cache = HashMap::new();
        let mut stats = ast_build::BuildStats::default();
        let ast = ast_build::build_with_cache(&tree, text, &mut ast_cache, &[], &mut stats);
        let comments = crate::parse::comments(&tree, text);
        let ast_text_hash = compute_ast_text_hash(&ast, text);
        Self {
            url,
            path,
            rope,
            tree,
            ast,
            comments,
            version: 1,
            position_encoding: PositionEncoding::Utf16,
            parser,
            ast_cache,
            prev_tree: None,
            pending_edits: Vec::new(),
            full_rebuild: false,
            cache_stats: stats,
            ast_text_hash,
            analysis_cache: ArcSwap::from_pointee(Vec::new()),
            analysis_compute_lock: Mutex::new(()),
            imports_cache: Mutex::new(None),
        }
    }

    /// Set the negotiated encoding before this document is shared with LSP
    /// handlers.  The default is UTF-16, as required by the protocol.
    pub fn with_position_encoding(mut self, encoding: PositionEncoding) -> Self {
        self.position_encoding = encoding;
        self
    }

    pub fn position_encoding(&self) -> PositionEncoding {
        self.position_encoding
    }

    pub fn position_to_byte(&self, position: Position) -> usize {
        crate::positions::position_to_byte_with_encoding(
            &self.rope,
            position,
            self.position_encoding,
        )
    }

    pub fn byte_offset_to_position(&self, byte: usize) -> Position {
        crate::positions::byte_offset_to_position_with_encoding(
            &self.rope,
            byte,
            self.position_encoding,
        )
    }

    pub fn position_to_point(&self, position: Position) -> tree_sitter::Point {
        crate::positions::position_to_point_with_encoding(
            &self.rope,
            position,
            self.position_encoding,
        )
    }

    pub fn byte_range_to_lsp(&self, range: std::ops::Range<usize>) -> Range {
        crate::positions::byte_range_to_lsp_with_encoding(&self.rope, range, self.position_encoding)
    }

    /// Stats from the most recent AST build (cache hits/misses).
    pub fn cache_stats(&self) -> ast_build::BuildStats {
        self.cache_stats
    }

    /// Scoped analysis for the current version, derived from the AST's
    /// own imports. Computed once per version and cached behind an
    /// ArcSwap for lock-free reads.
    pub fn analysis(&self, stdlib: &AsyncStdlibIndex) -> Arc<analysis::Analysis> {
        let imports = self.imports(stdlib);
        self.analysis_with_modules(stdlib, &imports)
    }

    /// Local-only scoped analysis (no user imports resolved). Useful for
    /// features that intentionally need only local definitions and the stdlib.
    pub fn local_analysis(&self, stdlib: &AsyncStdlibIndex) -> Arc<analysis::Analysis> {
        self.analysis_with_modules(stdlib, &[])
    }

    /// The document's resolvable imports (stdlib + user modules), shared
    /// as an `Arc` slice so hits clone nothing. The filesystem
    /// fingerprint is computed once, outside the cache mutex; the lock
    /// is held only to compare and clone the `Arc`.
    pub fn imports(&self, stdlib: &AsyncStdlibIndex) -> Arc<[crate::imports::ImportInfo]> {
        let fingerprint = crate::imports::imports_fingerprint(&self.path, &self.ast, stdlib, &[]);
        if let Ok(cache) = self.imports_cache.lock() {
            if let Some(entry) = cache
                .as_ref()
                .filter(|e| e.version == self.version && e.fingerprint == fingerprint)
            {
                return Arc::clone(&entry.imports);
            }
        }
        let imports: Arc<[crate::imports::ImportInfo]> = Arc::from(
            crate::imports::resolve_imports(&self.path, &self.ast, stdlib),
        );
        if let Ok(mut cache) = self.imports_cache.lock() {
            *cache = Some(ImportsEntry {
                version: self.version,
                fingerprint,
                imports: Arc::clone(&imports),
            });
        }
        imports
    }

    fn cached_analysis(
        &self,
        imported: &[crate::imports::ImportInfo],
    ) -> Option<Arc<analysis::Analysis>> {
        let cached = self.analysis_cache.load();
        cached
            .iter()
            .find(|e| {
                e.version == self.version
                    && e.imports.as_slice() == imported
                    && e.ast_text_hash == self.ast_text_hash
            })
            .map(|e| Arc::clone(&e.analysis))
    }

    /// Insert/replace one entry, retaining the other same-version entry
    /// (the AST-derived and auto-imported sets must not evict each
    /// other) and dropping old-version entries, which can never hit
    /// again. The cache is bounded at two same-version sets.
    fn store_analysis(&self, entry: Arc<AnalysisEntry>) {
        let cached = self.analysis_cache.load();
        let mut next = vec![entry.clone()];
        for e in cached.iter() {
            if e.version == self.version && e.imports != entry.imports && next.len() < 2 {
                next.push(e.clone());
            }
        }
        self.analysis_cache.store(Arc::new(next));
    }

    /// Scoped analysis for a specific import set. The cache holds
    /// up to two entries — the AST-derived set (request handlers) and the
    /// auto-imported set (diagnostics) — so one keystroke triggers at most
    /// one analysis per import set. Misses are single-flight: concurrent
    /// callers serialize on a compute lock and reuse the first result.
    pub fn analysis_with_modules(
        &self,
        stdlib: &AsyncStdlibIndex,
        imported: &[crate::imports::ImportInfo],
    ) -> Arc<analysis::Analysis> {
        if let Some(a) = self.cached_analysis(imported) {
            return a;
        }
        let _guard = self
            .analysis_compute_lock
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(a) = self.cached_analysis(imported) {
            return a;
        }
        let a = Arc::new(analysis::analyze(&self.ast, stdlib, imported));
        self.store_analysis(Arc::new(AnalysisEntry {
            version: self.version,
            ast_text_hash: self.ast_text_hash,
            imports: imported.to_vec(),
            analysis: Arc::clone(&a),
        }));
        a
    }

    /// Store a freshly computed analysis for the current version (used by
    /// the auto-import pass in `lints` so request handlers reuse it).
    pub fn set_analysis(
        &self,
        imported: &[crate::imports::ImportInfo],
        a: Arc<analysis::Analysis>,
    ) {
        self.store_analysis(Arc::new(AnalysisEntry {
            version: self.version,
            ast_text_hash: self.ast_text_hash,
            imports: imported.to_vec(),
            analysis: a,
        }));
    }

    /// Forget resolved imports and cached analyses after an imported file
    /// changed on disk, then force the next lint pass to rebuild. Bumps the
    /// internal document version so cached diagnostics are not reused; the
    /// editor-visible text and client document version are unchanged.
    pub fn invalidate_imports(&mut self) {
        self.version += 1;
        if let Ok(mut cache) = self.imports_cache.lock() {
            *cache = None;
        }
        self.analysis_cache.store(Arc::new(Vec::new()));
    }

    /// Apply one LSP change event (range + replacement text) to the rope
    /// and record its `InputEdit` + delta for the next `reparse`.
    /// Ranges are interpreted against the document *as of this call*
    /// (sequential semantics, per LSP `didChange`).
    pub fn apply_change(&mut self, range: Range, text: &str) {
        let start_byte = self.position_to_byte(range.start);
        let end_byte = self.position_to_byte(range.end);
        let start_char = self.rope.byte_to_char(start_byte);
        let end_char = self.rope.byte_to_char(end_byte);
        let start_position = crate::positions::position_to_point_with_encoding(
            &self.rope,
            range.start,
            self.position_encoding,
        );
        let old_end_position = crate::positions::position_to_point_with_encoding(
            &self.rope,
            range.end,
            self.position_encoding,
        );

        self.rope.remove(start_char..end_char);
        self.rope.insert(start_char, text);

        // New end position: start of the range advanced by the inserted
        // text (count newlines; last line's byte length is the column).
        let new_end_position = {
            let mut row = start_position.row;
            let mut col = start_position.column;
            for ch in text.chars() {
                if ch == '\n' {
                    row += 1;
                    col = 0;
                } else {
                    col += ch.len_utf8();
                }
            }
            tree_sitter::Point { row, column: col }
        };

        self.pending_edits.push(InputEdit {
            start_byte,
            old_end_byte: end_byte,
            new_end_byte: start_byte + text.len(),
            start_position,
            old_end_position,
            new_end_position,
        });
    }

    /// Replace the whole document (full-sync change / no-range event).
    /// Marks the document for a full rebuild on the next `reparse` — the
    /// incremental machinery does not apply to a wholesale replacement.
    pub fn replace_all(&mut self, text: &str) {
        self.rope = Rope::from_str(text);
        self.ast_cache.clear();
        self.pending_edits.clear();
        self.full_rebuild = true;
    }

    pub fn reparse(&mut self) {
        // nothing applied and nothing missing — a no-op must not bump
        // the version (which would invalidate the analysis cache and
        // re-emit diagnostics for unchanged content). A pending full
        // replacement (`replace_all`) still needs its rebuild.
        if self.pending_edits.is_empty() && !self.full_rebuild {
            return;
        }
        if self.full_rebuild {
            self.full_rebuild = false;
            let text = self.rope.to_string();
            let tree = self.parser.parse_rope(&self.rope, None);
            let mut cache = HashMap::new();
            let mut stats = ast_build::BuildStats::default();
            let ast = ast_build::build_with_cache(&tree, &text, &mut cache, &[], &mut stats);
            self.comments = crate::parse::comments(&tree, &text);
            self.prev_tree = Some(std::mem::replace(&mut self.tree, tree));
            self.ast = ast;
            self.ast_text_hash = compute_ast_text_hash(&self.ast, &text);
            self.ast_cache = cache;
            self.cache_stats = stats;
            self.version += 1;
            return;
        }

        // Use parse_rope to avoid allocating a full String for the parser.
        // We still need the text as a String for AST building (build_with_cache).
        let text = self.rope.to_string();

        let edits = std::mem::take(&mut self.pending_edits);
        for e in &edits {
            self.tree.edit(e);
        }
        // hand the edited tree as `old_tree` so tree-sitter reuses
        // untouched subtrees instead of re-parsing the whole document.
        let new_tree = self.parser.parse_rope(&self.rope, Some(&self.tree));
        let old_tree = std::mem::replace(&mut self.tree, new_tree);
        // The old tree stays alive until the next reparse; the cache entries
        // reference its nodes' pre-edit ranges.
        let tree = &self.tree;
        let mut stats = ast_build::BuildStats::default();
        let ast = ast_build::build_with_cache(tree, &text, &mut self.ast_cache, &edits, &mut stats);
        self.prev_tree = Some(old_tree);
        self.comments = crate::parse::comments(tree, &text);
        self.ast = ast;
        self.ast_text_hash = compute_ast_text_hash(&self.ast, &text);
        self.cache_stats = stats;
        self.version += 1;
    }

    pub fn text(&self) -> String {
        self.rope.to_string()
    }
}
