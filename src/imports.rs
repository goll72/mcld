//! Import resolution: mirrors the reference compiler — paths are
//! resolved relative to the importing file's directory, then the stdlib
//! assets dir; `foo.bar` maps to `foo/bar.mcl` (`.mcs` also accepted).
//! Unresolvable imports are a diagnostic; resolvable ones contribute their
//! exported names to scope analysis.

use crate::ast::{Ast, AstItem, Pattern, Span, Statement};
use crate::stdlib::StdlibIndex;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// One resolvable import: the module name as written, the names it exports
/// and (for user modules) where it lives.
#[derive(Debug, Clone)]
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

/// Parsed-module cache, keyed by path, validated by modification time.
/// Imported files are parsed once and reused until they change on disk.
type ParsedCache =
    Mutex<std::collections::HashMap<PathBuf, (Option<std::time::SystemTime>, Arc<Ast>)>>;

fn parsed_cache() -> &'static ParsedCache {
    use std::sync::OnceLock;
    static CACHE: OnceLock<ParsedCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// Parse a file (through the cache), returning its AST.
pub fn parse_cached(path: &Path) -> Option<Arc<Ast>> {
    module_with_source(path).map(|m| m.ast)
}

/// A loaded user module: AST + source text (through the mtime cache).
pub fn module_with_source(path: &Path) -> Option<LoadedModule> {
    let modified = std::fs::metadata(path).ok()?.modified().ok();
    let mut cache = parsed_cache().lock().ok()?;
    if let Some((seen, ast)) = cache.get(path) {
        if *seen == modified {
            let source = std::fs::read_to_string(path).ok()?;
            return Some(LoadedModule {
                path: path.to_path_buf(),
                ast: ast.clone(),
                source: Arc::new(source),
            });
        }
    }
    let source = std::fs::read_to_string(path).ok()?;
    let mut parser = crate::parse::MonocurlParser::new().ok()?;
    let tree = parser.parse(&source, None);
    let ast = Arc::new(crate::ast_build::build(&tree, &source));
    cache.insert(path.to_path_buf(), (modified, ast.clone()));
    Some(LoadedModule {
        path: path.to_path_buf(),
        ast,
        source: Arc::new(source),
    })
}

/// A user module on disk: its AST and (lazily) exported names.
pub struct LoadedModule {
    pub path: PathBuf,
    pub ast: Arc<Ast>,
    pub source: Arc<String>,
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
pub fn resolve_imports(importing_file: &Path, ast: &Ast, stdlib: &StdlibIndex) -> Vec<ImportInfo> {
    resolve_imports_with_roots(importing_file, ast, stdlib, &[])
}

/// `resolve_imports`, with extra candidate roots for user modules (the
/// workspace roots: the reference compiler resolves relative to the
/// working directory).
pub fn resolve_imports_with_roots(
    importing_file: &Path,
    ast: &Ast,
    stdlib: &StdlibIndex,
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
                let symbols = match parse_cached(&path) {
                    Some(ast) => exported_names(&ast).into_iter().map(|(n, _)| n).collect(),
                    None => Vec::new(),
                };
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
pub fn import_resolves(importing_file: &Path, module: &str, stdlib: &StdlibIndex) -> bool {
    import_resolves_with_roots(importing_file, module, stdlib, &[])
}

pub fn import_resolves_with_roots(
    importing_file: &Path,
    module: &str,
    stdlib: &StdlibIndex,
    roots: &[PathBuf],
) -> bool {
    if stdlib.modules.contains_key(module) {
        return true;
    }
    resolve_user_import_with_roots(importing_file, module, roots).is_some()
}

/// The module description for hover: the doc block at the top of a module
/// file (`##` lines), flattened to a short paragraph. `None` when the file
/// has no doc block.
pub fn module_docs(path: &Path) -> Option<String> {
    let source = std::fs::read_to_string(path).ok()?;
    module_docs_from_source(&source)
}

/// The first contiguous comment block of a module source, flattened to a paragraph.
/// Accepts any comment style: `##` doc comments, `#` single-line comments,
/// or `/* ... */` multiline comments. Stops at the first non-comment line.
/// Returns a flattened paragraph (used for inline summaries).
pub fn module_docs_from_source(source: &str) -> Option<String> {
    let mut out: Vec<String> = Vec::new();
    let mut in_multiline = false;
    let mut multiline_buf = String::new();

    for line in source.lines() {
        let trimmed = line.trim();

        if in_multiline {
            // Inside a /* ... */ block
            if let Some(end_idx) = trimmed.find("*/") {
                multiline_buf.push_str(&trimmed[..end_idx]);
                in_multiline = false;
                let body = multiline_buf.trim();
                if !body.is_empty() {
                    out.push(body.to_string());
                }
                multiline_buf.clear();
                // Check for trailing content on the same line after */
                let after = &trimmed[end_idx + 2..];
                if !after.trim().is_empty() {
                    // Treat remaining as a new line
                    if let Some(doc) = extract_comment_line(after.trim()) {
                        out.push(doc);
                    }
                }
            } else {
                multiline_buf.push_str(trimmed);
                multiline_buf.push('\n');
            }
            continue;
        }

        // Not in multiline: check for start of comments
        if let Some(rest) = trimmed.strip_prefix("/*") {
            // Start of multiline comment
            if let Some(end_idx) = rest.find("*/") {
                // Single-line /* ... */
                let body = rest[..end_idx].trim();
                if !body.is_empty() {
                    out.push(body.to_string());
                }
            } else {
                in_multiline = true;
                multiline_buf.push_str(rest.trim());
                multiline_buf.push('\n');
            }
            continue;
        }

        // Single-line comments: # or ##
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

    // Handle unclosed multiline at EOF
    if in_multiline {
        let body = multiline_buf.trim();
        if !body.is_empty() {
            out.push(body.to_string());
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
    let mut out: Vec<String> = Vec::new();
    let mut in_multiline = false;
    let mut multiline_buf = String::new();
    let mut in_code_fence = false;
    let mut fence_lang = String::new();

    for line in source.lines() {
        let trimmed = line.trim();

        if in_multiline {
            // Inside a /* ... */ block
            if let Some(end_idx) = trimmed.find("*/") {
                multiline_buf.push_str(&trimmed[..end_idx]);
                in_multiline = false;
                let body = multiline_buf.trim();
                if !body.is_empty() {
                    out.push(body.to_string());
                }
                multiline_buf.clear();
                let after = &trimmed[end_idx + 2..];
                if !after.trim().is_empty() {
                    if let Some(doc) = extract_comment_line(after.trim()) {
                        out.push(doc);
                    }
                }
            } else {
                multiline_buf.push_str(trimmed);
                multiline_buf.push('\n');
            }
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix("/*") {
            if let Some(end_idx) = rest.find("*/") {
                let body = rest[..end_idx].trim();
                if !body.is_empty() {
                    out.push(body.to_string());
                }
            } else {
                in_multiline = true;
                multiline_buf.push_str(rest.trim());
                multiline_buf.push('\n');
            }
            continue;
        }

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

    if in_multiline {
        let body = multiline_buf.trim();
        if !body.is_empty() {
            out.push(body.to_string());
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

/// The uses of `name` in a module file, for cross-file references.
pub fn use_spans(ast: &Ast, name: &str) -> Vec<Span> {
    uses_by_name(ast).remove(name).unwrap_or_default()
}
