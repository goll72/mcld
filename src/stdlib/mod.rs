//! Embedded stdlib: vendored `.mcl` sources, `StdlibIndex` build, symbol &
//! docs lookup, import resolution.

use crate::ast::Span;
use crate::ast::{AstItem, Expression, IdentifierRef, Lambda, Pattern, Statement};
use crate::stdlib::docs::extract;
use arc_swap::ArcSwap;
use std::collections::HashMap;
use std::ops::Range as StdRange;
use std::sync::Arc;

pub mod docs;

pub use docs::Docs;

/// A resolved stdlib symbol.
/// A resolved stdlib symbol.
#[derive(Debug, Clone)]
pub struct Symbol {
    pub name: String,
    pub module: &'static str,
    pub kind: SymKind,
    pub signature: String,
    pub params: Vec<Param>,
    pub is_operator: bool,
    pub important: bool,
    pub docs: Docs,
    pub span_in_module: StdRange<usize>,
    /// `mesh` / `param` leader bindings: completion/hover can
    /// distinguish a mesh leader constructor from plain lets.
    pub is_mesh: bool,
    pub is_param: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SymKind {
    Function,
    Operator,
    Constructor,
    Constant,
    Variable,
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: String,
    pub default: Option<String>,
    pub is_ref: bool,
}

#[derive(Debug, Clone)]
pub struct ModuleIndex {
    pub name: &'static str,
    pub source: &'static str,
    pub path: String,
    pub symbols: Vec<Symbol>,
    pub docs: HashMap<String, Docs>,
}

/// The embedded stdlib index, built once at startup.
pub struct StdlibIndex {
    pub modules: HashMap<&'static str, Arc<ModuleIndex>>,
    /// Name index over a deterministic module order: maps a symbol
    /// name to `(module, index)` pairs in module-then-declaration order, so
    /// lookups never depend on `HashMap` iteration order.
    by_name: HashMap<String, Vec<(&'static str, usize)>>,
}

const MODULES: &[(&str, &str)] = &[
    (
        "std.anim",
        include_str!("../../submodules/monocurl/assets/std/std/anim.mcl"),
    ),
    (
        "std.color",
        include_str!("../../submodules/monocurl/assets/std/std/color.mcl"),
    ),
    (
        "std.math",
        include_str!("../../submodules/monocurl/assets/std/std/math.mcl"),
    ),
    (
        "std.mesh",
        include_str!("../../submodules/monocurl/assets/std/std/mesh.mcl"),
    ),
    (
        "std.scene",
        include_str!("../../submodules/monocurl/assets/std/std/scene.mcl"),
    ),
    (
        "std.util",
        include_str!("../../submodules/monocurl/assets/std/std/util.mcl"),
    ),
];

impl StdlibIndex {
    pub fn build() -> Self {
        let mut modules = HashMap::with_capacity(MODULES.len());

        // Deterministic module order: `MODULES` sorted by name.
        let mut ordered: Vec<(&'static str, &'static str)> = MODULES.iter().copied().collect();
        ordered.sort_by_key(|(name, _)| *name);

        for (name, source) in ordered.iter().copied() {
            let mut parser = crate::parse::MonocurlParser::new()
                .expect("failed to create parser for stdlib indexing");
            let tree = parser.parse(source, None);
            let comments = crate::parse::comments(&tree, source);
            let ast = crate::ast_build::build(&tree, source);
            let decls = declaration_spans(&ast);
            let docs = extract(source, &comments, &decls);
            let symbols = index_ast(source, &ast, name, &docs);
            let path = stdlib_file_path(name)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            modules.insert(
                name,
                Arc::new(ModuleIndex {
                    name,
                    source,
                    path,
                    symbols,
                    docs,
                }),
            );
        }

        // Name index over the same deterministic order.
        let mut by_name: HashMap<String, Vec<(&'static str, usize)>> = HashMap::new();
        for (name, _) in &ordered {
            let mi = &modules[name];
            for (idx, sym) in mi.symbols.iter().enumerate() {
                by_name
                    .entry(sym.name.clone())
                    .or_default()
                    .push((name, idx));
            }
        }

        Self { modules, by_name }
    }

    /// Symbols of module `std.x`.
    pub fn module_symbols(&self, module: &str) -> Option<Arc<ModuleIndex>> {
        self.modules.get(module).cloned()
    }

    /// All modules in deterministic (name-sorted) order.
    pub fn modules_sorted(&self) -> Vec<Arc<ModuleIndex>> {
        let mut v: Vec<Arc<ModuleIndex>> = self.modules.values().cloned().collect();
        v.sort_by_key(|m| m.name);
        v
    }

    /// All symbols across all modules.
    pub fn all_symbols(&self) -> Vec<Symbol> {
        self.modules
            .values()
            .flat_map(|m| m.symbols.iter())
            .cloned()
            .collect()
    }

    /// Deterministic lookup of a stdlib symbol by name: the first
    /// declaration in module-then-declaration order. Names are unique
    /// across the current stdlib, so this equals `all_symbols().find(...)`
    /// today without depending on `HashMap` order.
    pub fn lookup(&self, name: &str) -> Option<Symbol> {
        let (module, idx) = self.by_name.get(name)?.first()?;
        self.modules.get(module)?.symbols.get(*idx).cloned()
    }

    /// Lookup restricted to one module.
    pub fn lookup_in(&self, name: &str, module: &str) -> Option<Symbol> {
        self.modules
            .get(module)
            .and_then(|mi| mi.symbols.iter().find(|s| s.name == name))
            .cloned()
    }

    /// The module that exports the symbol with the given name, if any.
    pub fn symbol_module(&self, name: &str) -> Option<&'static str> {
        self.lookup(name).map(|s| s.module)
    }

    /// Location of `sym`'s declaration in its module file, with the real
    /// declaration range — replaces the old zero-range placeholder.  This
    /// compatibility wrapper uses UTF-16 positions.
    pub fn symbol_location(&self, sym: &Symbol) -> Option<async_lsp::lsp_types::Location> {
        self.symbol_location_with_encoding(sym, crate::positions::PositionEncoding::Utf16)
    }

    pub fn symbol_location_with_encoding(
        &self,
        sym: &Symbol,
        encoding: crate::positions::PositionEncoding,
    ) -> Option<async_lsp::lsp_types::Location> {
        let mi = self.modules.get(sym.module)?;
        let uri = async_lsp::lsp_types::Url::from_file_path(&mi.path).ok()?;
        let range = crate::positions::byte_range_to_lsp_text_with_encoding(
            mi.source,
            sym.span_in_module.clone(),
            encoding,
        );
        Some(async_lsp::lsp_types::Location { uri, range })
    }
}

/// Async wrapper around `StdlibIndex` that builds in the background.
///
/// The server starts accepting connections immediately while the stdlib
/// index is parsed on a background threadpool. Until parsing completes,
/// all lookups return `None` / empty / false, so request handlers degrade
/// gracefully (plain variable classification, no stdlib hover/goto targets).
pub struct AsyncStdlibIndex {
    inner: Arc<ArcSwap<Option<Arc<StdlibIndex>>>>,
}

impl AsyncStdlibIndex {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(ArcSwap::new(Arc::new(None))),
        }
    }

    /// Start building the stdlib index in the background. Returns immediately.
    pub fn build_async(&self) {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let stdlib = Arc::new(StdlibIndex::build());
            inner.store(Arc::new(Some(stdlib)));
        });
    }

    /// Synchronously set the stdlib index (used by the CLI check command).
    pub fn set_sync(&self, stdlib: StdlibIndex) {
        self.inner.store(Arc::new(Some(Arc::new(stdlib))));
    }

    /// Create an `AsyncStdlibIndex` that is immediately ready with the given
    /// index. Useful for tests and the CLI check command.
    pub fn from_sync(stdlib: StdlibIndex) -> Self {
        let s = Self::new();
        s.set_sync(stdlib);
        s
    }

    /// True once the background build has completed.
    pub fn is_ready(&self) -> bool {
        matches!(&**self.inner.load(), Some(_))
    }

    /// Symbols of module `std.x`. Returns `None` until the index is ready.
    pub fn module_symbols(&self, module: &str) -> Option<Arc<ModuleIndex>> {
        match &**self.inner.load() {
            Some(arc) => arc.modules.get(module).cloned(),
            None => None,
        }
    }

    /// All modules in deterministic (name-sorted) order. Empty until ready.
    pub fn modules_sorted(&self) -> Vec<Arc<ModuleIndex>> {
        match &**self.inner.load() {
            Some(arc) => {
                let mut v: Vec<Arc<ModuleIndex>> = arc.modules.values().cloned().collect();
                v.sort_by_key(|m| m.name);
                v
            }
            None => Vec::new(),
        }
    }

    /// All symbols across all modules. Empty until ready.
    pub fn all_symbols(&self) -> Vec<Symbol> {
        match &**self.inner.load() {
            Some(arc) => arc
                .modules
                .values()
                .flat_map(|m| m.symbols.iter())
                .cloned()
                .collect(),
            None => Vec::new(),
        }
    }

    /// Deterministic lookup of a stdlib symbol by name. Returns `None` until ready.
    pub fn lookup(&self, name: &str) -> Option<Symbol> {
        match &**self.inner.load() {
            Some(arc) => {
                let idx = arc.by_name.get(name)?.first()?;
                arc.modules.get(idx.0)?.symbols.get(idx.1).cloned()
            }
            None => None,
        }
    }

    /// Lookup restricted to one module. Returns `None` until ready.
    pub fn lookup_in(&self, name: &str, module: &str) -> Option<Symbol> {
        match &**self.inner.load() {
            Some(arc) => arc
                .modules
                .get(module)
                .and_then(|mi| mi.symbols.iter().find(|s| s.name == name))
                .cloned(),
            None => None,
        }
    }

    /// The module that exports the symbol with the given name, if any.
    /// Returns `None` until ready.
    pub fn symbol_module(&self, name: &str) -> Option<&'static str> {
        self.lookup(name).map(|s| s.module)
    }

    /// Location of `sym`'s declaration in its module file. Returns `None` until ready.
    pub fn symbol_location(&self, sym: &Symbol) -> Option<async_lsp::lsp_types::Location> {
        self.symbol_location_with_encoding(sym, crate::positions::PositionEncoding::Utf16)
    }

    pub fn symbol_location_with_encoding(
        &self,
        sym: &Symbol,
        encoding: crate::positions::PositionEncoding,
    ) -> Option<async_lsp::lsp_types::Location> {
        match &**self.inner.load() {
            Some(arc) => {
                let mi = arc.modules.get(sym.module)?;
                let uri = async_lsp::lsp_types::Url::from_file_path(&mi.path).ok()?;
                let range = crate::positions::byte_range_to_lsp_text_with_encoding(
                    mi.source,
                    sym.span_in_module.clone(),
                    encoding,
                );
                Some(async_lsp::lsp_types::Location { uri, range })
            }
            None => None,
        }
    }

    /// True if `name` is a stdlib module name. False until ready.
    pub fn contains_module(&self, name: &str) -> bool {
        matches!(&**self.inner.load(), Some(s) if s.modules.contains_key(name))
    }

    /// True if `path` is the path of a stdlib module file. False until ready.
    pub fn is_stdlib_document_path(&self, path: &std::path::Path) -> bool {
        let Ok(canon) = std::fs::canonicalize(path) else {
            return false;
        };
        match &**self.inner.load() {
            Some(s) => s.modules.values().any(|m| {
                !m.path.is_empty()
                    && std::fs::canonicalize(std::path::Path::new(&m.path))
                        .map(|p| p == canon)
                        .unwrap_or(false)
            }),
            None => false,
        }
    }
}

impl Clone for AsyncStdlibIndex {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

/// Base directory for the materialized stdlib copies: a per-user
/// private namespace — `$MCLD_STDLIB_DIR` (explicit), else
/// `$XDG_RUNTIME_DIR/mcld-stdlib-<uid>`, else `$TMPDIR/mcld-stdlib-<uid>`.
/// Never shared between users, never pruned blindly.
fn stdlib_cache_root() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("MCLD_STDLIB_DIR") {
        return std::path::PathBuf::from(dir);
    }
    let namespace = format!("mcld-stdlib-{}", libc_getuid());
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        return std::path::PathBuf::from(runtime).join(namespace);
    }
    std::env::temp_dir().join(namespace)
}

/// The current user id (for the per-user cache namespace).
fn libc_getuid() -> u32 {
    #[cfg(unix)]
    {
        // SAFETY: getuid has no preconditions.
        unsafe { getuid_ffi() }
    }
    #[cfg(not(unix))]
    {
        0
    }
}

#[cfg(unix)]
unsafe fn getuid_ffi() -> u32 {
    unsafe extern "C" {
        fn getuid() -> u32;
    }
    // SAFETY: plain libc call.
    unsafe { getuid() }
}

/// Our own Monocurl assets directory (the env var the reference compiler
/// uses). When it points at a real checkout, stdlib locations can use the
/// real files and no materialization is needed.
fn assets_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("MONOCURL_ASSETS_DIR")
        .map(std::path::PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

/// The module file inside the assets dir (`<assets>/std/<file>.mcl`).
fn assets_module_path(module: &str) -> Option<std::path::PathBuf> {
    let dir = assets_dir()?;
    let file = module_file_name(module)?;
    let path = dir.join("std").join(file);
    path.exists().then_some(path)
}

/// The repo's own submodule checkout (dev builds).
fn submodule_module_path(module: &str) -> Option<std::path::PathBuf> {
    let file = module_file_name(module)?;
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("submodules/monocurl/assets/std/std")
        .join(file);
    path.exists().then_some(path)
}

fn module_file_name(module: &str) -> Option<String> {
    match module {
        "std.anim" | "std.color" | "std.math" | "std.mesh" | "std.scene" | "std.util" => {
            Some(format!("{}.mcl", module.trim_start_matches("std.")))
        }
        _ => None,
    }
}

/// Resolve where a stdlib module's file lives, in order:
/// 1. the real Monocurl assets dir (`MONOCURL_ASSETS_DIR`, no copy needed);
/// 2. the embedded submodule checkout next to these sources (dev);
/// 3. our materialized copy under the per-user cache root.
pub fn stdlib_file_path(module: &str) -> Option<std::path::PathBuf> {
    if let Some(p) = assets_module_path(module) {
        return Some(p);
    }
    if let Some(p) = submodule_module_path(module) {
        return Some(p);
    }
    materialized_module_path(module)
}

/// Path of a materialized module copy (writing it if needed).
fn materialized_module_path(module: &str) -> Option<std::path::PathBuf> {
    use std::io::Write;
    let name = MODULES.iter().find(|(m, _)| *m == module)?;
    let source = name.1;
    // Content hash over all module sources (FNV-1a).
    let mut hash: u64 = 0xcbf29ce484222325;
    for (_, src) in MODULES {
        for b in src.bytes() {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    let base = stdlib_cache_root().join(format!("{hash:016x}"));
    if std::fs::create_dir_all(&base).is_ok() {
        let file = module_file_name(module)?;
        let dest = base.join(&file);
        let needs = std::fs::read_to_string(&dest)
            .map(|cur| cur != source)
            .unwrap_or(true);
        if needs {
            // Atomic: write a per-process temp file, then rename (never
            // O_TRUNC over a path another process may be reading).
            let tmp = base.join(format!(".{file}.{}.tmp", std::process::id()));
            if std::fs::File::create(&tmp)
                .and_then(|mut f| f.write_all(source.as_bytes()))
                .is_ok()
            {
                let _ = std::fs::rename(&tmp, &dest);
            }
        }
        prune_stale_hashes(&base);
        return Some(dest);
    }
    None
}

/// Prune only stale hash dirs inside *our own* namespace (never siblings,
/// never anything outside it), and only older than 7 days.
fn prune_stale_hashes(current: &std::path::Path) {
    let Some(parent) = current.parent() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(7 * 24 * 3600);
    for entry in entries.flatten() {
        let path = entry.path();
        if path == current {
            continue;
        }
        let fresh = entry
            .metadata()
            .and_then(|m| m.modified())
            .map(|m| m > cutoff)
            .unwrap_or(true);
        if !fresh {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

/// Every `let`/`var`/`mesh`/`param` declaration in the AST, as
/// (name, name-span-start), in source order — the targets a doc block can
/// attach to.
fn declaration_spans(ast: &crate::ast::Ast) -> Vec<(String, usize)> {
    fn pattern_spans(p: &Pattern, stmt_start: usize, out: &mut Vec<(String, usize)>) {
        match p {
            Pattern::Identifier { name, .. } => out.push((name.clone(), stmt_start)),
            Pattern::List { items, .. } => {
                for i in items {
                    pattern_spans(i, stmt_start, out);
                }
            }
        }
    }
    fn stmt_spans(s: &Statement, out: &mut Vec<(String, usize)>) {
        match s {
            Statement::Let(l) => pattern_spans(&l.name, l.span.start, out),
            Statement::Var(v) => pattern_spans(&v.name, v.span.start, out),
            Statement::Mesh(m) => out.push((m.name.clone(), m.span.start)),
            Statement::Param(p) => out.push((p.name.clone(), p.span.start)),
            Statement::If(i) => {
                for s in &i.then {
                    stmt_spans(s, out);
                }
                if let Some(es) = &i.else_branch {
                    for s in es {
                        stmt_spans(s, out);
                    }
                }
            }
            Statement::For(f) => {
                pattern_spans(&f.pattern, f.span.start, out);
                for s in &f.body {
                    stmt_spans(s, out);
                }
            }
            Statement::While(w) => {
                for s in &w.body {
                    stmt_spans(s, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    for item in &ast.items {
        match item {
            AstItem::Statement(s) => stmt_spans(s, &mut out),
            AstItem::Slide(s) => {
                for st in &s.statements {
                    stmt_spans(st, &mut out);
                }
            }
            AstItem::Import(_) => {}
        }
    }
    // Nested declarations (inside lambdas/blocks) are collected through
    // their expressions too.
    fn expr_spans(e: &Expression, out: &mut Vec<(String, usize)>) {
        match e {
            Expression::Lambda(l) => {
                for a in &l.args {
                    out.push((a.name.clone(), l.span.start));
                }
                match &l.body {
                    crate::ast::LambdaBody::Inline(inner) => expr_spans(inner, out),
                    crate::ast::LambdaBody::Block(stmts) => {
                        for s in stmts {
                            stmt_spans(s, out);
                        }
                    }
                }
            }
            Expression::Block(b) => {
                for s in &b.body {
                    stmt_spans(s, out);
                }
            }
            Expression::Anim(a) => {
                for s in &a.body {
                    stmt_spans(s, out);
                }
            }
            Expression::Binary { lhs, rhs, .. } | Expression::Assignment { lhs, rhs, .. } => {
                expr_spans(lhs, out);
                expr_spans(rhs, out);
            }
            Expression::Unary { operand, .. } => expr_spans(operand, out),
            Expression::Call {
                function,
                arguments,
                ..
            } => {
                expr_spans(function, out);
                for a in arguments {
                    expr_spans(&a.value, out);
                }
            }
            Expression::OperatorCall {
                operator,
                arguments,
                target,
                ..
            } => {
                expr_spans(operator, out);
                for a in arguments {
                    expr_spans(&a.value, out);
                }
                expr_spans(target, out);
            }
            Expression::Subscript { base, index, .. } => {
                expr_spans(base, out);
                expr_spans(index, out);
            }
            Expression::Access { base, .. } => expr_spans(base, out),
            Expression::Parenthesized { inner, .. } => expr_spans(inner, out),
            Expression::Operator(inner) => expr_spans(inner, out),
            _ => {}
        }
    }
    for item in &ast.items {
        let value = match item {
            AstItem::Statement(Statement::Let(l)) => Some(&l.value),
            AstItem::Statement(Statement::Var(v)) => Some(&v.value),
            AstItem::Statement(Statement::Mesh(m)) => Some(&m.value),
            AstItem::Statement(Statement::Param(p)) => Some(&p.value),
            _ => None,
        };
        if let Some(v) = value {
            expr_spans(v, &mut out);
        }
    }
    out.sort_by_key(|(_, start)| *start);
    out
}

/// Record a `Symbol` per top-level binding.
fn index_ast(
    source: &str,
    ast: &crate::ast::Ast,
    module: &'static str,
    docs: &HashMap<String, Docs>,
) -> Vec<Symbol> {
    let mut symbols = Vec::new();
    for item in &ast.items {
        // Top-level bindings only: let / var / mesh / param.
        let (name, value, span, is_mesh, is_param) = match item {
            AstItem::Statement(Statement::Let(l)) => match &l.name {
                Pattern::Identifier { name, .. } => (name.clone(), &l.value, l.span, false, false),
                _ => continue,
            },
            AstItem::Statement(Statement::Var(v)) => match &v.name {
                Pattern::Identifier { name, .. } => (name.clone(), &v.value, v.span, false, false),
                _ => continue,
            },
            AstItem::Statement(Statement::Mesh(m)) => (
                m.name.clone(),
                &m.value,
                m.name_span.unwrap_or(m.span),
                true,
                false,
            ),
            AstItem::Statement(Statement::Param(p)) => (
                p.name.clone(),
                &p.value,
                p.name_span.unwrap_or(p.span),
                false,
                true,
            ),
            _ => continue,
        };
        if let Some(sym) =
            symbol_from_binding(source, &name, value, span, module, docs, is_mesh, is_param)
        {
            symbols.push(sym);
        }
    }
    symbols
}

fn symbol_from_binding(
    source: &str,
    name: &str,
    value: &Expression,
    span: Span,
    module: &'static str,
    docs: &HashMap<String, Docs>,
    is_mesh: bool,
    is_param: bool,
) -> Option<Symbol> {
    // Classify from the statement kind first: a `mesh`/`param`
    // leader is a mesh binding, a lambda is a function, an `operator` wraps
    // a lambda; the value shape only decides constructor vs. constant.
    let (kind, is_operator, signature, params) = match value {
        Expression::Lambda(l) => (
            SymKind::Function,
            false,
            lambda_signature(source, l),
            lambda_params(source, l),
        ),
        Expression::Operator(inner) => {
            // operator |...| { ... } wraps a lambda - extract its params
            if let Expression::Lambda(l) = &**inner {
                (
                    SymKind::Operator,
                    true,
                    lambda_signature(source, l),
                    lambda_params(source, l),
                )
            } else {
                (
                    SymKind::Operator,
                    true,
                    format!("operator {name}"),
                    Vec::new(),
                )
            }
        }
        Expression::Call { function, .. } => {
            let is_constructor = match &**function {
                Expression::Identifier(id) => matches!(
                    &id.name,
                    IdentifierRef::Value(n) if n.chars().next().is_some_and(|c| c.is_uppercase())
                ),
                _ => false,
            };
            (
                if is_constructor {
                    SymKind::Constructor
                } else {
                    SymKind::Constant
                },
                false,
                "call".to_string(),
                Vec::new(),
            )
        }
        Expression::Literal(_) => (SymKind::Constant, false, String::new(), Vec::new()),
        _ => (SymKind::Variable, false, String::new(), Vec::new()),
    };

    let important = docs
        .get(name)
        .and_then(|d| d.options.get("important"))
        .map(|v| v == "true")
        .unwrap_or(false);
    let symbol_docs = docs.get(name).cloned().unwrap_or_default();

    Some(Symbol {
        name: name.to_string(),
        module,
        kind,
        signature,
        params,
        is_operator,
        important,
        docs: symbol_docs,
        span_in_module: span.start..span.end,
        is_mesh,
        is_param,
    })
}

fn span_text(source: &str, span: Span) -> String {
    source.get(span.start..span.end).unwrap_or("").to_string()
}

fn lambda_params(source: &str, lambda: &Lambda) -> Vec<Param> {
    lambda
        .args
        .iter()
        .map(|a| Param {
            name: a.name.clone(),
            default: a.default_span.map(|s| span_text(source, s)),
            is_ref: a.is_reference,
        })
        .collect()
}

fn lambda_signature(source: &str, lambda: &Lambda) -> String {
    let params = lambda_params(source, lambda);
    let parts: Vec<String> = params
        .iter()
        .map(|p| match &p.default {
            Some(d) => format!("{} = {d}", p.name),
            None => p.name.clone(),
        })
        .collect();
    format!("({})", parts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stdlib_builds_all_modules() {
        let index = StdlibIndex::build();
        assert_eq!(index.modules.len(), 6);
        for m in [
            "std.anim",
            "std.color",
            "std.math",
            "std.mesh",
            "std.scene",
            "std.util",
        ] {
            assert!(index.modules.contains_key(m), "module {m} missing");
        }
    }

    #[test]
    fn math_symbols_and_docs() {
        let index = StdlibIndex::build();
        let math = index.modules.get("std.math").unwrap();
        let names: Vec<&str> = math.symbols.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"PI"));
        assert!(names.contains(&"E"));
        let pi = math.symbols.iter().find(|s| s.name == "PI").unwrap();
        assert_eq!(pi.kind, SymKind::Constant);
    }

    #[test]
    fn mesh_circle_signature() {
        let index = StdlibIndex::build();
        let mesh = index.modules.get("std.mesh").unwrap();
        let circle = mesh
            .symbols
            .iter()
            .find(|s| s.name == "Circle")
            .expect("Circle symbol");
        assert_eq!(circle.kind, SymKind::Function);
        assert!(circle.signature.contains("radius"));
        assert!(circle.signature.contains("samples = 64"));
        assert!(!circle.docs.overview.is_none());
    }

    #[test]
    fn lambda_default_source_text() {
        let index = StdlibIndex::build();
        let mesh = index.modules.get("std.mesh").unwrap();
        let arc = mesh
            .symbols
            .iter()
            .find(|s| s.name == "Arc")
            .expect("Arc symbol");
        assert!(
            arc.signature.contains("theta = [0, 3.14159265358979]"),
            "signature: {}",
            arc.signature
        );
        let theta = arc
            .params
            .iter()
            .find(|p| p.name == "theta")
            .expect("theta param");
        assert_eq!(theta.default.as_deref(), Some("[0, 3.14159265358979]"));
    }

    #[test]
    fn docs_extraction() {
        let index = StdlibIndex::build();
        let math = index.modules.get("std.math").unwrap();
        let pi = math.symbols.iter().find(|s| s.name == "PI").unwrap();
        assert!(pi.docs.overview.is_some(), "PI should have an overview doc");
    }

    #[test]
    fn important_flags_parsed() {
        let index = StdlibIndex::build();
        let important: Vec<String> = index
            .all_symbols()
            .into_iter()
            .filter(|s| s.important)
            .map(|s| s.name)
            .collect();
        assert!(
            !important.is_empty(),
            "expected at least one important symbol"
        );
    }
}

#[cfg(test)]
mod w34_tests {
    use super::*;

    #[test]
    fn mesh_and_param_symbols_flagged() {
        let source = "mesh m = Circle(1)\nparam p = 2\nlet f = |x| x\n";
        let mut parser = crate::parse::MonocurlParser::new().unwrap();
        let tree = parser.parse(source, None);
        let ast = crate::ast_build::build(&tree, source);
        let comments = crate::parse::comments(&tree, source);
        let decls = declaration_spans(&ast);
        let docs = extract(source, &comments, &decls);
        let symbols = index_ast(source, &ast, "std.mesh", &docs);
        let names: Vec<&str> = symbols.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["m", "p", "f"]);
        assert!(symbols[0].is_mesh, "mesh binding flagged");
        assert!(symbols[1].is_param, "param binding flagged");
        assert!(
            !symbols[2].is_mesh && !symbols[2].is_param,
            "let binding is neither"
        );
        // Name spans (not whole-statement spans) are recorded.
        let span = &symbols[0].span_in_module;
        assert_eq!(&source[span.clone()], "m", "mesh symbol span is the name");
        let _ = ast;
    }

    #[test]
    fn lambda_binding_has_params() {
        let source = "let f = |a, b = 2| a\n";
        let mut parser = crate::parse::MonocurlParser::new().unwrap();
        let tree = parser.parse(source, None);
        let ast = crate::ast_build::build(&tree, source);
        let comments = crate::parse::comments(&tree, source);
        let decls = declaration_spans(&ast);
        let docs = extract(source, &comments, &decls);
        let symbols = index_ast(source, &ast, "std.math", &docs);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "f");
        assert_eq!(symbols[0].kind, SymKind::Function);
        assert_eq!(symbols[0].params.len(), 2);
        assert_eq!(symbols[0].params[1].default.as_deref(), Some("2"));
    }

    #[test]
    fn operator_binding_keeps_signature() {
        // Covered via the embedded stdlib: `slow` is `operator |target, factor = 2|`.
        let idx = StdlibIndex::build();
        let slow = idx.lookup("slow").expect("slow");
        assert_eq!(slow.kind, SymKind::Operator);
        assert!(
            slow.signature.contains("target"),
            "signature: {}",
            slow.signature
        );
        assert!(
            slow.signature.contains("factor = 2"),
            "signature: {}",
            slow.signature
        );
    }
}
