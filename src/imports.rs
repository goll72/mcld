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
fn resolve_user_import(importing_file: &Path, module: &str) -> Option<PathBuf> {
    let dir = importing_file.parent()?;
    for rel in module_rel_paths(module) {
        let candidate = dir.join(rel);
        if candidate.is_file() {
            return Some(candidate);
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
            if let Some(path) = resolve_user_import(importing_file, &imp.module) {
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
    if stdlib.modules.contains_key(module) {
        return true;
    }
    resolve_user_import(importing_file, module).is_some()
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
