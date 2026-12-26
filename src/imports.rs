//! Import resolution: mirrors the reference compiler — paths are
//! resolved relative to the importing file's directory, then the stdlib
//! assets dir; `foo.bar` maps to `foo/bar.mcl` (`.mcs` also accepted).
//! Unresolvable imports are a diagnostic; resolvable ones contribute their
//! exported names to scope analysis.

use crate::ast::{Ast, AstItem, Pattern, Span, Statement};
use crate::stdlib::AsyncStdlibIndex;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// One resolvable import: the module name as written, the names it exports
/// and (for user modules) where it lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportInfo {
    pub module: String,
    pub symbols: Vec<String>,
    /// `None` for stdlib modules (their symbols live in the embedded index).
    pub path: Option<PathBuf>,
}

/// Candidate file names for a module path (`foo.bar` → `foo/bar`).
fn module_rel_paths(module: &str) -> Vec<String> {
    let stem = module.replace('.', "/");
    vec![format!("{stem}.mcl"), format!("{stem}.mcs")]
}

/// Resolve one import to a file on disk (user modules).
///
/// Mirrors the reference compiler's `candidate_roots`, which resolves a
/// module path against the *working directory*; the importing file's own
/// directory is tried first (mcld's long-standing behavior), then the
/// extra roots.
pub fn resolve_user_import_with_roots(
    importing_file: &Path,
    module: &str,
    roots: &[PathBuf],
) -> Option<PathBuf> {
    let rels = module_rel_paths(module);
    let dir = importing_file.parent();
    for root in dir.into_iter().chain(roots.iter().map(|p| p.as_path())) {
        for rel in &rels {
            let candidate = root.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Cached exported names and their spans, validated by modification time.
/// Import resolution only needs these top-level names, so it never builds a
/// full AST for a large imported module.
type MetaCache = Mutex<std::collections::HashMap<PathBuf, CachedMeta>>;

struct CachedMeta {
    modified: Option<std::time::SystemTime>,
    exports: Arc<Vec<(String, Span)>>,
}

fn meta_cache() -> &'static MetaCache {
    use std::sync::OnceLock;
    static CACHE: OnceLock<MetaCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// Full parsed-module cache: AST and source text, validated by modification
/// time. A cache hit never re-reads the file from disk.
type ParsedCache = Mutex<std::collections::HashMap<PathBuf, CachedModule>>;

struct CachedModule {
    modified: Option<std::time::SystemTime>,
    ast: Arc<Ast>,
    source: Arc<str>,
    comments: Arc<Vec<crate::parse::Comment>>,
}

fn parsed_cache() -> &'static ParsedCache {
    use std::sync::OnceLock;
    static CACHE: OnceLock<ParsedCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

fn file_modified(path: &Path) -> Option<Option<std::time::SystemTime>> {
    let metadata = std::fs::metadata(path).ok()?;
    Some(metadata.modified().ok())
}

/// Drop cached metadata and parsed AST/source for `path` (for explicit
/// file-change notifications where the modification time may not advance).
pub fn invalidate_path(path: &Path) {
    if let Ok(mut cache) = meta_cache().lock() {
        cache.remove(path);
    }
    if let Ok(mut cache) = parsed_cache().lock() {
        cache.remove(path);
    }
}

/// Exported names + name spans of a user module, from the lightweight
/// top-level scanner cache (no full AST parse).
pub fn module_exports(path: &Path) -> Option<Arc<Vec<(String, Span)>>> {
    let modified = file_modified(path)?;
    if let Ok(cache) = meta_cache().lock() {
        if let Some(entry) = cache.get(path) {
            if entry.modified == modified {
                return Some(Arc::clone(&entry.exports));
            }
        }
    }
    let source = std::fs::read_to_string(path).ok()?;
    let exports = Arc::new(scan_exported_names(&source));
    if let Ok(mut cache) = meta_cache().lock() {
        if let Some(entry) = cache.get(path) {
            if entry.modified == modified {
                return Some(Arc::clone(&entry.exports));
            }
        }
        cache.insert(
            path.to_path_buf(),
            CachedMeta {
                modified,
                exports: Arc::clone(&exports),
            },
        );
    }
    Some(exports)
}

/// Where in a user module the exported `name` is defined (metadata cache;
/// does not parse the module).
pub fn module_export_span(path: &Path, name: &str) -> Option<Span> {
    module_exports(path)?
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, span)| *span)
}

/// Source text of a user module, reusing the parsed cache when it is already
/// loaded but never forcing a parse.
pub fn module_source(path: &Path) -> Option<Arc<str>> {
    let modified = file_modified(path)?;
    if let Ok(cache) = parsed_cache().lock() {
        if let Some(entry) = cache.get(path) {
            if entry.modified == modified {
                return Some(Arc::clone(&entry.source));
            }
        }
    }
    let source = std::fs::read_to_string(path).ok()?;
    Some(Arc::from(source))
}

/// Parse a file (through the cache), returning its AST.
pub fn parse_cached(path: &Path) -> Option<Arc<Ast>> {
    module_with_source(path).map(|m| m.ast)
}

/// A loaded user module: AST + source text (through the mtime cache).
pub fn module_with_source(path: &Path) -> Option<LoadedModule> {
    let modified = file_modified(path)?;
    if let Ok(cache) = parsed_cache().lock() {
        if let Some(entry) = cache.get(path) {
            if entry.modified == modified {
                return Some(LoadedModule {
                    path: path.to_path_buf(),
                    ast: Arc::clone(&entry.ast),
                    source: Arc::clone(&entry.source),
                    comments: Arc::clone(&entry.comments),
                });
            }
        }
    }
    // Read, parse and build outside the lock so one huge module cannot block
    // every other module lookup.
    let source_str = std::fs::read_to_string(path).ok()?;
    let mut parser = crate::parse::MonocurlParser::new().ok()?;
    let tree = parser.parse(&source_str, None);
    let comments = Arc::new(crate::parse::comments(&tree, &source_str));
    let ast = Arc::new(crate::ast_build::build(&tree, &source_str));
    let source: Arc<str> = Arc::from(source_str);
    if let Ok(mut cache) = parsed_cache().lock() {
        if let Some(entry) = cache.get(path) {
            if entry.modified == modified {
                return Some(LoadedModule {
                    path: path.to_path_buf(),
                    ast: Arc::clone(&entry.ast),
                    source: Arc::clone(&entry.source),
                    comments: Arc::clone(&entry.comments),
                });
            }
        }
        cache.insert(
            path.to_path_buf(),
            CachedModule {
                modified,
                ast: Arc::clone(&ast),
                source: Arc::clone(&source),
                comments: Arc::clone(&comments),
            },
        );
    }
    // Keep the metadata cache in sync with the exact AST-derived names.
    let exports = Arc::new(exported_names(&ast));
    if let Ok(mut cache) = meta_cache().lock() {
        cache.insert(path.to_path_buf(), CachedMeta { modified, exports });
    }
    Some(LoadedModule {
        path: path.to_path_buf(),
        ast,
        source,
        comments,
    })
}

/// A user module on disk: its AST and source text.
pub struct LoadedModule {
    pub path: PathBuf,
    pub ast: Arc<Ast>,
    pub source: Arc<str>,
    pub comments: Arc<Vec<crate::parse::Comment>>,
}

/// Top-level exported binding names of a module (`let`/`var`/`mesh`/`param`).
pub fn exported_names(ast: &Ast) -> Vec<(String, Span)> {
    fn pattern_names(p: &Pattern, out: &mut Vec<(String, Span)>) {
        match p {
            Pattern::Identifier { span, name } => out.push((name.clone(), *span)),
            Pattern::List { items, .. } => {
                for i in items {
                    pattern_names(i, out);
                }
            }
        }
    }
    let mut out = Vec::new();
    for item in &ast.items {
        match item {
            AstItem::Statement(Statement::Let(l)) => pattern_names(&l.name, &mut out),
            AstItem::Statement(Statement::Var(v)) => pattern_names(&v.name, &mut out),
            AstItem::Statement(Statement::Mesh(m)) => {
                out.push((m.name.clone(), m.name_span.unwrap_or(m.span)))
            }
            AstItem::Statement(Statement::Param(p)) => {
                out.push((p.name.clone(), p.name_span.unwrap_or(p.span)))
            }
            AstItem::Import(_) | AstItem::Statement(_) | AstItem::Slide(_) => {}
        }
    }
    out
}

fn is_ident_start(c: char) -> bool {
    c == '_' || c.is_alphabetic()
}

fn is_ident_continue(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

/// End byte of the identifier starting at `i`, or `None`.
fn ident_end(source: &str, i: usize) -> Option<usize> {
    let mut chars = source.get(i..)?.char_indices();
    let (_, first) = chars.next()?;
    if !is_ident_start(first) {
        return None;
    }
    let mut end = i + first.len_utf8();
    for (off, c) in chars {
        if !is_ident_continue(c) {
            break;
        }
        end = i + off + c.len_utf8();
    }
    Some(end)
}

/// Skip whitespace and line comments (`#` and `##`).
fn skip_scanner_trivia(source: &str, mut i: usize) -> usize {
    let bytes = source.as_bytes();
    let len = bytes.len();
    loop {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < len && bytes[i] == b'#' {
            i += 1;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        return i;
    }
}

/// Skip a double-quoted string starting at `i` (which points at `"`).
fn skip_quoted_string(source: &str, i: usize) -> usize {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut j = i + 1;
    while j < len {
        match bytes[j] {
            b'%' => j = (j + 2).min(len),
            b'"' => return j + 1,
            b'\n' => return j,
            _ => j += 1,
        }
    }
    len
}

/// Skip a `[=[ … ]=]` multiline string starting at `i`, when present.
fn skip_multiline_string(source: &str, i: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    if bytes.get(i) != Some(&b'[') {
        return None;
    }
    let mut j = i + 1;
    let mut eq = 0usize;
    while j < len && bytes[j] == b'=' {
        eq += 1;
        j += 1;
    }
    if eq == 0 || bytes.get(j) != Some(&b'[') {
        return None;
    }
    j += 1;
    while j < len {
        if bytes[j] == b']' {
            let mut k = j + 1;
            let mut seen = 0usize;
            while k < len && seen < eq && bytes[k] == b'=' {
                seen += 1;
                k += 1;
            }
            if seen == eq && bytes.get(k) == Some(&b']') {
                return Some(k + 1);
            }
        }
        j += 1;
    }
    Some(len)
}

/// Scan a `let`/`var` binding pattern (an identifier or a nested list
/// pattern), appending its binding names and spans to `out`.
fn scan_pattern(source: &str, i: usize, out: &mut Vec<(String, Span)>) -> Option<usize> {
    let i = skip_scanner_trivia(source, i);
    let bytes = source.as_bytes();
    if bytes.get(i) == Some(&b'[') {
        let mut j = i + 1;
        loop {
            j = skip_scanner_trivia(source, j);
            match bytes.get(j).copied()? {
                b']' => return Some(j + 1),
                b',' => j += 1,
                b'[' => j = scan_pattern(source, j, out)?,
                _ => {
                    let end = ident_end(source, j)?;
                    out.push((source[j..end].to_string(), Span::new(j, end)));
                    j = end;
                }
            }
        }
    } else {
        let end = ident_end(source, i)?;
        out.push((source[i..end].to_string(), Span::new(i, end)));
        Some(end)
    }
}

/// Skip an import's dotted module path after the `import` keyword.
fn skip_import_path(source: &str, i: usize) -> usize {
    let bytes = source.as_bytes();
    let mut j = skip_scanner_trivia(source, i);
    let Some(mut end) = ident_end(source, j) else {
        return j;
    };
    j = end;
    loop {
        if bytes.get(j) != Some(&b'.') {
            break;
        }
        let dot = j + 1;
        let Some(next) = ident_end(source, dot) else {
            break;
        };
        end = next;
        j = next;
    }
    end
}

/// Lightweight top-level export-name scanner. Mirrors `exported_names`
/// without parsing the file: imports, comments, strings, multiline strings
/// and nested braces are skipped; top-level `let`/`var`/`mesh`/`param`
/// declarations are collected until the first `slide` section. Used by import
/// resolution so multi-megabyte generated data modules cost milliseconds
/// instead of a full tree-sitter parse and AST build.
pub fn scan_exported_names(source: &str) -> Vec<(String, Span)> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut brace_depth = 0usize;
    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'#' {
            i += 1;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'"' {
            i = skip_quoted_string(source, i);
            continue;
        }
        if b == b'[' {
            if let Some(end) = skip_multiline_string(source, i) {
                i = end;
                continue;
            }
            i += 1;
            continue;
        }
        if b == b'{' {
            brace_depth += 1;
            i += 1;
            continue;
        }
        if b == b'}' {
            brace_depth = brace_depth.saturating_sub(1);
            i += 1;
            continue;
        }
        let ident_candidate = b == b'_'
            || b.is_ascii_alphabetic()
            || (b >= 0x80 && source[i..].chars().next().is_some_and(is_ident_start));
        if ident_candidate {
            let end = ident_end(source, i).expect("identifier candidate");
            let word = &source[i..end];
            if brace_depth == 0 {
                match word {
                    "slide" => break,
                    "import" => {
                        i = skip_import_path(source, end);
                        continue;
                    }
                    "let" | "var" => {
                        let mut names = Vec::new();
                        if let Some(next) = scan_pattern(source, end, &mut names) {
                            out.extend(names);
                            i = next;
                            continue;
                        }
                    }
                    "mesh" | "param" => {
                        let start = skip_scanner_trivia(source, end);
                        if let Some(name_end) = ident_end(source, start) {
                            out.push((
                                source[start..name_end].to_string(),
                                Span::new(start, name_end),
                            ));
                            i = name_end;
                            continue;
                        }
                    }
                    _ => {}
                }
            }
            i = end;
            continue;
        }
        // Non-identifier character (number, punctuation, non-ASCII symbol):
        // advance a full UTF-8 scalar so slicing stays on char boundaries.
        i += if b < 0x80 {
            1
        } else {
            source[i..].chars().next().map_or(1, |c| c.len_utf8())
        };
    }
    out
}

/// Every identifier use span in a module, grouped by name (for shallow
/// cross-file references).
pub fn uses_by_name(ast: &Ast) -> std::collections::HashMap<String, Vec<Span>> {
    let mut out: std::collections::HashMap<String, Vec<Span>> = std::collections::HashMap::new();
    crate::ast::for_each_expr(ast, &mut |e| {
        if let crate::ast::Expression::Identifier(id) = e {
            let name = match &id.name {
                crate::ast::IdentifierRef::Value(n)
                | crate::ast::IdentifierRef::Reference(n)
                | crate::ast::IdentifierRef::Stateful(n) => n.clone(),
            };
            out.entry(name).or_default().push(id.span);
        }
    });
    for spans in out.values_mut() {
        spans.sort_by_key(|s| s.start);
    }
    out
}

/// All resolvable imports of a document, in source order.
pub fn resolve_imports(
    importing_file: &Path,
    ast: &Ast,
    stdlib: &AsyncStdlibIndex,
) -> Vec<ImportInfo> {
    resolve_imports_with_roots(importing_file, ast, stdlib, &[])
}

/// Cheap fingerprint of everything import resolution depends on outside the
/// importing AST: each import's resolved path and module modification time.
/// Used by `Document` to reuse its resolved import list while still noticing
/// files that appear, disappear or change on disk.
pub type ImportsFingerprint = Vec<(String, Option<PathBuf>, Option<std::time::SystemTime>)>;

pub fn imports_fingerprint(
    importing_file: &Path,
    ast: &Ast,
    stdlib: &AsyncStdlibIndex,
    roots: &[PathBuf],
) -> ImportsFingerprint {
    let mut out = Vec::new();
    for item in &ast.items {
        if let AstItem::Import(imp) = item {
            if stdlib.module_symbols(&imp.module).is_some() {
                out.push((imp.module.clone(), None, None));
                continue;
            }
            let path = resolve_user_import_with_roots(importing_file, &imp.module, roots);
            let modified = path.as_deref().and_then(file_modified).flatten();
            out.push((imp.module.clone(), path, modified));
        }
    }
    out
}

/// `resolve_imports`, with extra candidate roots for user modules (the
/// workspace roots: the reference compiler resolves relative to the
/// working directory).
pub fn resolve_imports_with_roots(
    importing_file: &Path,
    ast: &Ast,
    stdlib: &AsyncStdlibIndex,
    roots: &[PathBuf],
) -> Vec<ImportInfo> {
    let mut out = Vec::new();
    for item in &ast.items {
        if let AstItem::Import(imp) = item {
            if let Some(mi) = stdlib.module_symbols(&imp.module) {
                out.push(ImportInfo {
                    module: imp.module.clone(),
                    symbols: mi.symbols.iter().map(|s| s.name.clone()).collect(),
                    path: None,
                });
                continue;
            }
            if let Some(path) = resolve_user_import_with_roots(importing_file, &imp.module, roots) {
                let symbols = module_exports(&path)
                    .map(|exports| exports.iter().map(|(n, _)| n.clone()).collect())
                    .unwrap_or_default();
                out.push(ImportInfo {
                    module: imp.module.clone(),
                    symbols,
                    path: Some(path),
                });
            }
        }
    }
    out
}

/// Whether an import resolves at all (diagnostics).
pub fn import_resolves(importing_file: &Path, module: &str, stdlib: &AsyncStdlibIndex) -> bool {
    import_resolves_with_roots(importing_file, module, stdlib, &[])
}

pub fn import_resolves_with_roots(
    importing_file: &Path,
    module: &str,
    stdlib: &AsyncStdlibIndex,
    roots: &[PathBuf],
) -> bool {
    if stdlib.contains_module(module) {
        return true;
    }
    resolve_user_import_with_roots(importing_file, module, roots).is_some()
}

fn structured_module_docs(source: &str) -> Option<crate::stdlib::Docs> {
    let mut parser = crate::parse::MonocurlParser::new().ok()?;
    let tree = parser.parse(source, None);
    let comments = crate::parse::comments(&tree, source);
    crate::stdlib::docs::extract_module(source, &comments)
}

/// The module description for hover: the doc block at the top of a module
/// file (`##` lines), flattened to a short paragraph. `None` when the file
/// has no doc block.
pub fn module_docs(path: &Path) -> Option<String> {
    let source = std::fs::read_to_string(path).ok()?;
    module_docs_from_source(&source)
}

/// The first contiguous comment block of a module source, flattened to a paragraph.
/// Accepts `##` doc comments and plain `#` line comments. Stops at the first
/// non-comment line. Returns a flattened paragraph (used for inline summaries).
pub fn module_docs_from_source(source: &str) -> Option<String> {
    if let Some(docs) = structured_module_docs(source) {
        return docs.to_markdown();
    }
    let mut out: Vec<String> = Vec::new();

    for line in source.lines() {
        let trimmed = line.trim();

        if let Some(doc) = extract_comment_line(trimmed) {
            out.push(doc);
            continue;
        }

        // Non-comment line: stop if we've collected anything, otherwise skip leading blanks
        if !out.is_empty() {
            break;
        }
        if !trimmed.is_empty() {
            break;
        }
    }

    let text = out.join(" ").trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Extract comment text from a single-line comment (# or ##).
/// Returns None if the line is not a comment.
fn extract_comment_line(trimmed: &str) -> Option<String> {
    if let Some(rest) = trimmed.strip_prefix("##") {
        Some(rest.trim().to_string())
    } else if let Some(rest) = trimmed.strip_prefix('#') {
        Some(rest.trim().to_string())
    } else {
        None
    }
}

/// Extract the full doc comment block as structured Markdown for hover.
/// Preserves fenced code blocks (```) as Markdown code blocks so they
/// get syntax highlighted in the hover popup.
pub fn module_docs_hover(source: &str) -> Option<String> {
    if let Some(docs) = structured_module_docs(source) {
        return docs.to_markdown();
    }
    let mut out: Vec<String> = Vec::new();
    let mut in_code_fence = false;
    let mut fence_lang = String::new();

    for line in source.lines() {
        let trimmed = line.trim();

        // Check for code fence start/end
        if trimmed.starts_with("```") {
            if in_code_fence {
                // Closing fence
                out.push("```".to_string());
                in_code_fence = false;
                fence_lang.clear();
            } else {
                // Opening fence
                let lang = trimmed.strip_prefix("```").unwrap_or("").trim();
                fence_lang = lang.to_string();
                if !lang.is_empty() {
                    out.push(format!("```{lang}"));
                } else {
                    out.push("```".to_string());
                }
                in_code_fence = true;
            }
            continue;
        }

        if in_code_fence {
            out.push(line.to_string());
            continue;
        }

        // Single-line comments: # or ##
        if let Some(doc) = extract_comment_line(trimmed) {
            out.push(doc);
            continue;
        }

        if !out.is_empty() {
            break;
        }
        if !trimmed.is_empty() {
            break;
        }
    }

    if in_code_fence {
        out.push("```".to_string());
    }

    let text = out.join("\n").trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Byte offset where a new top-level `import` line goes: after the leading
/// import block, or before the first non-import statement/slide.
pub fn import_insert_byte(ast: &Ast, text: &str) -> usize {
    let mut insert = 0usize;
    for item in &ast.items {
        match item {
            AstItem::Import(imp) => {
                insert = insert.max(imp.span.end);
            }
            AstItem::Statement(st) => {
                let start = match st {
                    Statement::Expression(_)
                    | Statement::Break(_)
                    | Statement::Continue(_)
                    | Statement::Import(_) => usize::MAX,
                    _ => st.span().start,
                };
                if start != usize::MAX {
                    // First non-import statement: the import goes right
                    // before it (imports must precede all statements in
                    // the grammar). When leading imports were seen,
                    // `insert` already holds their end — keep it.
                    if insert == 0 {
                        insert = start;
                    }
                    break;
                }
            }
            AstItem::Slide(s) => {
                if insert == 0 {
                    insert = s.span.start;
                }
                break;
            }
        }
    }
    // When `insert` is the end of the last import, it sits just before
    // that import's terminating newline: step over the blank space so
    // the new import lands on its own line.
    while insert < text.len() {
        let Some(character) = text[insert..].chars().next() else {
            break;
        };
        if !character.is_whitespace() {
            break;
        }
        insert += character.len_utf8();
    }
    insert
}

/// Bounded walk of `root` for `.mcl` / `.mcs` files, skipping the same
/// directories the workspace index skips (VCS dirs, build output, hidden
/// directories).
pub fn walk_modules(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        if visited >= crate::workspace::MAX_FILES {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        children.sort();
        for path in children {
            if path.is_dir() {
                let skip = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.starts_with('.') || crate::workspace::SKIP_DIRS.contains(&n))
                    .unwrap_or(false);
                if !skip {
                    stack.push(path);
                }
            } else if visited < crate::workspace::MAX_FILES {
                visited += 1;
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("mcl") || e.eq_ignore_ascii_case("mcs"))
                    .unwrap_or(false);
                if ext {
                    out.push(path);
                }
            }
        }
    }
    out
}

/// Name a module file the way a Monocurl import spells it: the path relative
/// to the importing document's directory, with `.` separators
/// (`lib/foo.mcl` → `lib.foo`).
pub fn module_name_for_path(importing_file: &Path, module_file: &Path) -> Option<String> {
    let doc_dir = importing_file.parent()?;
    let rel = module_file.strip_prefix(doc_dir).ok()?;
    let stem = rel.with_extension("");
    let name = stem
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join(".");
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

/// Find a user module exporting `name`, returning the module path used by an
/// `import` statement. Prefers `candidate_paths` (the workspace index) and
/// falls back to a bounded walk of the importing document's directory.
pub fn find_module_exporting(
    importing_file: &Path,
    name: &str,
    candidate_paths: &[PathBuf],
) -> Option<String> {
    let mut candidates: Vec<PathBuf> = candidate_paths.to_vec();
    if candidates.is_empty() {
        if let Some(dir) = importing_file.parent() {
            candidates.extend(walk_modules(dir));
        }
    }
    let find_in = |paths: &[PathBuf]| -> Option<String> {
        paths
            .iter()
            .filter(|p| p.as_path() != importing_file)
            .filter_map(|p| {
                let exports = module_exports(p)?;
                if !exports.iter().any(|(n, _)| n == name) {
                    return None;
                }
                module_name_for_path(importing_file, p)
            })
            .min()
    };
    if let Some(found) = find_in(&candidates) {
        return Some(found);
    }
    if !candidate_paths.is_empty() {
        if let Some(dir) = importing_file.parent() {
            return find_in(&walk_modules(dir));
        }
    }
    None
}

/// The module exporting `name`, for cross-file navigation.
pub fn module_exporting<'a>(imports: &'a [ImportInfo], name: &str) -> Option<&'a ImportInfo> {
    imports.iter().find(|i| i.symbols.iter().any(|s| s == name))
}

/// Where in a module file the exported `name` is defined.
pub fn export_span(ast: &Ast, name: &str) -> Option<Span> {
    exported_names(ast)
        .into_iter()
        .find(|(n, _)| n == name)
        .map(|(_, s)| s)
}

/// Callable signature `(params, is_operator)` for a top-level `let`/`var`
/// lambda or operator binding exported by a user module. Reuses the mtime
/// parsed cache; skips uncached files larger than 512 KB to avoid stalling
/// diagnostics on generated data modules.
pub fn module_callable_params(
    path: &Path,
    name: &str,
) -> Option<(Vec<crate::analysis::ParamInfo>, bool)> {
    const MAX_UNCACHED_PARSE_BYTES: u64 = 512 * 1024;
    let is_cached = {
        let modified = file_modified(path)?;
        parsed_cache()
            .lock()
            .ok()
            .and_then(|c| c.get(path).map(|e| e.modified == modified))
            .unwrap_or(false)
    };
    if !is_cached {
        let size = std::fs::metadata(path).ok()?.len();
        if size > MAX_UNCACHED_PARSE_BYTES {
            return None;
        }
    }
    let module = module_with_source(path)?;
    for item in &module.ast.items {
        let (pat, value) = match item {
            AstItem::Statement(Statement::Let(l)) => (&l.name, &l.value),
            AstItem::Statement(Statement::Var(v)) => (&v.name, &v.value),
            _ => continue,
        };
        if let Pattern::Identifier { name: binding, .. } = pat {
            if binding == name {
                let value = crate::ast::unparen(value);
                let lambda = crate::ast::value_lambda(value)?;
                let is_operator = crate::ast::value_is_operator(value);
                let params = lambda
                    .args
                    .iter()
                    .map(|a| crate::analysis::ParamInfo {
                        name: a.name.clone(),
                        is_reference: a.is_reference,
                        has_default: a.default.is_some(),
                    })
                    .collect();
                return Some((params, is_operator));
            }
        }
    }
    None
}

/// Exported binding metadata from a user module (signature, operator flag,
/// and preceding `##` doc block), for cross-file hover.
pub struct UserSymbolMeta {
    pub signature: Option<String>,
    pub is_operator: bool,
    pub params: Vec<crate::analysis::ParamInfo>,
    pub docs: Option<crate::stdlib::Docs>,
    pub kind_label: &'static str,
}

fn pattern_binding_names(pattern: &Pattern) -> Vec<String> {
    fn collect(pattern: &Pattern, out: &mut Vec<String>) {
        match pattern {
            Pattern::Identifier { name, .. } => out.push(name.clone()),
            Pattern::List { items, .. } => {
                for item in items {
                    collect(item, out);
                }
            }
        }
    }
    let mut names = Vec::new();
    collect(pattern, &mut names);
    names
}

fn item_bindings(
    item: &AstItem,
) -> Option<(&'static str, usize, &crate::ast::Expression, Vec<String>)> {
    match item {
        AstItem::Statement(Statement::Let(l)) => Some((
            "let binding",
            l.span.start,
            &l.value,
            pattern_binding_names(&l.name),
        )),
        AstItem::Statement(Statement::Var(v)) => Some((
            "var binding",
            v.span.start,
            &v.value,
            pattern_binding_names(&v.name),
        )),
        AstItem::Statement(Statement::Mesh(m)) => {
            Some(("mesh binding", m.span.start, &m.value, vec![m.name.clone()]))
        }
        AstItem::Statement(Statement::Param(p)) => Some((
            "param binding",
            p.span.start,
            &p.value,
            vec![p.name.clone()],
        )),
        _ => None,
    }
}

fn symbol_meta_for_binding(
    module: &LoadedModule,
    name: &str,
    kind_label: &'static str,
    stmt_start: usize,
    value: &crate::ast::Expression,
    wanted: Option<&str>,
) -> Option<UserSymbolMeta> {
    if wanted.is_some_and(|wanted| wanted != name) {
        return None;
    }
    let unp = crate::ast::unparen(value);
    let is_operator = crate::ast::value_is_operator(unp);
    let (signature, params, kind_label) = if let Some(lambda) = crate::ast::value_lambda(unp) {
        let sig = if is_operator {
            crate::ast::operator_call_signature(name, lambda)
        } else {
            crate::ast::lambda_signature(lambda)
        };
        let params = lambda
            .args
            .iter()
            .map(|a| crate::analysis::ParamInfo {
                name: a.name.clone(),
                is_reference: a.is_reference,
                has_default: a.default.is_some(),
            })
            .collect();
        (
            Some(sig),
            params,
            if is_operator { "operator" } else { "function" },
        )
    } else {
        (None, Vec::new(), kind_label)
    };
    let docs = crate::stdlib::docs::extract_preceding(&module.source, &module.comments, stmt_start);
    Some(UserSymbolMeta {
        signature,
        is_operator,
        params,
        docs,
        kind_label,
    })
}

/// All exported binding metadata from a user module, in source order. The
/// module AST and comments are reused from the mtime parsed cache, so a
/// completion request parses the module at most once.
pub fn module_symbols_meta(path: &Path) -> Vec<(String, UserSymbolMeta)> {
    let Some(module) = module_with_source(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in &module.ast.items {
        let Some((kind_label, stmt_start, value, names)) = item_bindings(item) else {
            continue;
        };
        for name in names {
            if let Some(meta) =
                symbol_meta_for_binding(&module, &name, kind_label, stmt_start, value, None)
            {
                out.push((name, meta));
            }
        }
    }
    out
}

/// Look up signature and doc-comment metadata for an exported binding `name`
/// in a user module file. Reuses the mtime parsed cache.
pub fn module_symbol_meta(path: &Path, name: &str) -> Option<UserSymbolMeta> {
    let module = module_with_source(path)?;
    for item in &module.ast.items {
        let Some((kind_label, stmt_start, value, names)) = item_bindings(item) else {
            continue;
        };
        for binding in names {
            if binding == name {
                return symbol_meta_for_binding(
                    &module,
                    &binding,
                    kind_label,
                    stmt_start,
                    value,
                    Some(name),
                );
            }
        }
    }
    None
}

/// The uses of `name` in a module file, for cross-file references.
pub fn use_spans(ast: &Ast, name: &str) -> Vec<Span> {
    uses_by_name(ast).remove(name).unwrap_or_default()
}
