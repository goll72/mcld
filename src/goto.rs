//! Goto definition / references.
//!
//! Resolution goes through the shared innermost-position cursor pass
//! (`crate::cursor`): the token under the cursor is found by span
//! containment first, then classified — an operator call elsewhere in the
//! file can no longer hijack the request. Stdlib symbols resolve only via
//! modules the document imports (strict), and their locations point at the
//! real declaration inside the module file. References are
//! scope-correct through `Analysis::uses_of_def`.

use crate::analysis;
use crate::cursor::{self, HitKind};
use crate::document::Document;
use crate::stdlib::{AsyncStdlibIndex, Symbol};
use async_lsp::lsp_types::{Location, Position};

/// A resolved goto target.
enum Target {
    /// A local definition (let/var/mesh/param/lambda arg/for pattern).
    Local { def: analysis::Definition },
    /// A stdlib symbol from a module the document imports.
    Stdlib { sym: Symbol },
    /// A stdlib operator name inside an `operator { … } target` call.
    Operator { sym: Symbol },
    /// A symbol exported by an imported user module.
    UserFile {
        name: String,
        path: std::path::PathBuf,
        span: crate::ast::Span,
    },
    /// The file of an imported user module (`import lib.foo`).
    ModuleFile { path: std::path::PathBuf },
    /// The file of a stdlib module (`import std.math`).
    StdlibModuleFile {
        path: std::path::PathBuf,
        module: String,
    },
    /// A slide section (`slide "..."`).
    Slide { span: crate::ast::Span },
}

pub fn goto_definition(
    stdlib: &AsyncStdlibIndex,
    doc: &Document,
    position: Position,
) -> Option<Location> {
    let byte = doc.position_to_byte(position);
    let target = target_at(stdlib, doc, byte)?;
    match target {
        Target::Local { def } if def.is_builtin => None, // no source declaration
        Target::Local { def } => Some(Location {
            uri: doc.url.clone(),
            range: doc.byte_range_to_lsp(def.span.start..def.span.end),
        }),
        Target::Stdlib { sym } => {
            stdlib.symbol_location_with_encoding(&sym, doc.position_encoding())
        }
        Target::Operator { sym } => {
            stdlib.symbol_location_with_encoding(&sym, doc.position_encoding())
        }
        Target::UserFile { path, span, .. } => {
            let source = crate::imports::module_source(&path)?;
            let uri = async_lsp::lsp_types::Url::from_file_path(&path).ok()?;
            let range = crate::positions::byte_range_to_lsp_text_with_encoding(
                &source,
                span.start..span.end,
                doc.position_encoding(),
            );
            Some(Location { uri, range })
        }
        Target::ModuleFile { path } => module_file_location(&path),
        Target::StdlibModuleFile { path, .. } => module_file_location(&path),
        Target::Slide { span } => Some(Location {
            uri: doc.url.clone(),
            range: doc.byte_range_to_lsp(span.start..span.end),
        }),
    }
}

pub fn goto_references(
    stdlib: &AsyncStdlibIndex,
    doc: &Document,
    position: Position,
) -> Vec<Location> {
    goto_references_in_workspace(stdlib, doc, position, None, &[])
}

/// Scope-correct references across `doc`, any other open buffers in `open_docs`,
/// and (when provided) all indexed files in `workspace`.
pub fn goto_references_in_workspace(
    stdlib: &AsyncStdlibIndex,
    doc: &Document,
    position: Position,
    workspace: Option<&crate::workspace::WorkspaceIndex>,
    open_docs: &[(&async_lsp::lsp_types::Url, &Document)],
) -> Vec<Location> {
    let byte = doc.position_to_byte(position);
    let analysis = doc.analysis(stdlib);
    let Some(target) = target_at(stdlib, doc, byte) else {
        return Vec::new();
    };
    let mut locs = Vec::new();
    match target {
        Target::Local { def } => {
            let def_idx = analysis.def_index_of(&def);
            if !def.is_builtin {
                locs.push(Location {
                    uri: doc.url.clone(),
                    range: doc.byte_range_to_lsp(def.span.start..def.span.end),
                });
            }
            // Scope-correct uses only: uses that resolve to *this*
            // definition, not every same-named use in the file.
            if let Some(idx) = def_idx {
                for u in analysis.uses_of_def(idx) {
                    locs.push(Location {
                        uri: doc.url.clone(),
                        range: doc.byte_range_to_lsp(u.span.start..u.span.end),
                    });
                }
            }
            // Cross-file references: a top-level (exported) binding also
            // reports unshadowed uses in every workspace file (or open buffer)
            // that imports this file. Prelude builtins are never exported.
            let is_exported = !def.is_builtin
                && def_idx
                    .and_then(|i| analysis.definitions().get(i))
                    .is_some_and(|d| d.scope_id == 0);
            if is_exported {
                let extra =
                    collect_importer_uses(&doc.path, &def.name, stdlib, doc, workspace, open_docs);
                for (uri, range) in extra {
                    locs.push(Location { uri, range });
                }
            }
        }
        Target::Stdlib { sym } => {
            if let Some(def) = stdlib.symbol_location_with_encoding(&sym, doc.position_encoding()) {
                locs.push(def);
            }
            for u in analysis.uses() {
                if u.name != sym.name {
                    continue;
                }
                if analysis.resolve(&u.name, u.span.start).is_some() {
                    continue;
                }
                locs.push(Location {
                    uri: doc.url.clone(),
                    range: doc.byte_range_to_lsp(u.span.start..u.span.end),
                });
            }
            for (uri, range) in collect_stdlib_workspace_uses(
                sym.module, &sym.name, false, stdlib, doc, workspace, open_docs,
            ) {
                locs.push(Location { uri, range });
            }
        }
        Target::Operator { sym } => {
            if let Some(def) = stdlib.symbol_location_with_encoding(&sym, doc.position_encoding()) {
                locs.push(def);
            }
            for span in cursor::operator_call_sites(&doc.ast, &sym.name) {
                locs.push(Location {
                    uri: doc.url.clone(),
                    range: doc.byte_range_to_lsp(span.start..span.end),
                });
            }
            for (uri, range) in collect_stdlib_workspace_uses(
                sym.module, &sym.name, true, stdlib, doc, workspace, open_docs,
            ) {
                locs.push(Location { uri, range });
            }
        }
        Target::UserFile { name, path, span } => {
            // Definition + scope-correct uses inside the defining module
            // (preferring an open buffer if the module is currently open).
            for (uri, range) in collect_defining_module_occurrences(
                &path,
                &name,
                span,
                stdlib,
                open_docs,
                doc.position_encoding(),
            ) {
                locs.push(Location { uri, range });
            }
            // Unshadowed uses in the current document.
            for u in analysis.uses() {
                if u.name != name || analysis.resolve_use(u).is_some() {
                    continue;
                }
                locs.push(Location {
                    uri: doc.url.clone(),
                    range: doc.byte_range_to_lsp(u.span.start..u.span.end),
                });
            }
            // Unshadowed uses in every other open buffer / workspace file that
            // imports the defining module.
            for (uri, range) in
                collect_importer_uses(&path, &name, stdlib, doc, workspace, open_docs)
            {
                locs.push(Location { uri, range });
            }
        }
        Target::ModuleFile { path } => {
            if let Some(loc) = module_file_location(&path) {
                locs.push(loc);
            }
        }
        Target::StdlibModuleFile { path, module } => {
            if let Some(loc) = module_file_location(&path) {
                locs.push(loc);
            }
            for u in analysis.uses() {
                if u.name == module {
                    locs.push(Location {
                        uri: doc.url.clone(),
                        range: doc.byte_range_to_lsp(u.span.start..u.span.end),
                    });
                }
            }
        }
        Target::Slide { span } => {
            locs.push(Location {
                uri: doc.url.clone(),
                range: doc.byte_range_to_lsp(span.start..span.end),
            });
        }
    }
    dedup_and_sort(&mut locs);
    locs
}

/// Normalize a path for identity comparisons across open documents and the
/// workspace index.
fn canonical_path(path: &std::path::Path) -> std::path::PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Collect the definition and scope-correct uses of exported `name` inside its
/// defining module `def_path` (preferring an open buffer if available).
fn collect_defining_module_occurrences(
    def_path: &std::path::Path,
    name: &str,
    fallback_span: crate::ast::Span,
    stdlib: &AsyncStdlibIndex,
    open_docs: &[(&async_lsp::lsp_types::Url, &Document)],
    encoding: crate::positions::PositionEncoding,
) -> Vec<(async_lsp::lsp_types::Url, async_lsp::lsp_types::Range)> {
    let def_canon = canonical_path(def_path);
    let mut out = Vec::new();
    if let Some((uri, open_doc)) = open_docs
        .iter()
        .find(|(_, d)| canonical_path(&d.path) == def_canon)
    {
        let mod_analysis = open_doc.analysis(stdlib);
        if let Some((idx, def)) = mod_analysis
            .definitions()
            .iter()
            .enumerate()
            .find(|(_, d)| d.scope_id == 0 && !d.is_builtin && d.name == name)
        {
            out.push((
                (*uri).clone(),
                rename_range_in_rope(&open_doc.rope, def.span, encoding),
            ));
            for u in mod_analysis.uses_of_def(idx) {
                out.push((
                    (*uri).clone(),
                    rename_range_in_rope(&open_doc.rope, u.span, encoding),
                ));
            }
            return out;
        }
        out.push((
            (*uri).clone(),
            open_doc.byte_range_to_lsp(fallback_span.start..fallback_span.end),
        ));
        return out;
    }

    let Some(module) = crate::imports::module_with_source(def_path) else {
        return out;
    };
    let Ok(uri) = async_lsp::lsp_types::Url::from_file_path(def_path) else {
        return out;
    };
    let mod_imports = crate::imports::resolve_imports(def_path, &module.ast, stdlib);
    let mod_analysis = analysis::analyze(&module.ast, stdlib, &mod_imports);
    if let Some((idx, def)) = mod_analysis
        .definitions()
        .iter()
        .enumerate()
        .find(|(_, d)| d.scope_id == 0 && !d.is_builtin && d.name == name)
    {
        out.push((
            uri.clone(),
            rename_range_in_text(&module.source, def.span, encoding),
        ));
        for u in mod_analysis.uses_of_def(idx) {
            out.push((
                uri.clone(),
                rename_range_in_text(&module.source, u.span, encoding),
            ));
        }
    } else {
        out.push((
            uri,
            crate::positions::byte_range_to_lsp_text_with_encoding(
                &module.source,
                fallback_span.start..fallback_span.end,
                encoding,
            ),
        ));
    }
    out
}

/// Check whether `ast` (located at `file_path`) imports `target_canon`.
fn file_imports_module(
    file_path: &std::path::Path,
    ast: &crate::ast::Ast,
    target_canon: &std::path::Path,
    roots: &[std::path::PathBuf],
) -> bool {
    ast.items.iter().any(|item| {
        if let crate::ast::AstItem::Import(imp) = item {
            crate::imports::resolve_user_import_with_roots(file_path, &imp.module, roots)
                .is_some_and(|p| canonical_path(&p) == target_canon)
        } else {
            false
        }
    })
}

/// Collect scope-correct (unshadowed) uses of `name` across every open buffer
/// and workspace file that imports `def_path`, excluding `def_path` itself and
/// `current_doc` (callers handle both explicitly).
fn collect_importer_uses(
    def_path: &std::path::Path,
    name: &str,
    stdlib: &AsyncStdlibIndex,
    current_doc: &Document,
    workspace: Option<&crate::workspace::WorkspaceIndex>,
    open_docs: &[(&async_lsp::lsp_types::Url, &Document)],
) -> Vec<(async_lsp::lsp_types::Url, async_lsp::lsp_types::Range)> {
    let def_canon = canonical_path(def_path);
    let current_canon = canonical_path(&current_doc.path);
    let roots = workspace.map(|w| w.roots()).unwrap_or_default();
    let mut seen: std::collections::HashSet<std::path::PathBuf> = std::collections::HashSet::new();
    seen.insert(def_canon.clone());
    seen.insert(current_canon);

    let mut out = Vec::new();

    // Open documents first (buffer contents win over disk).
    for (uri, open_doc) in open_docs {
        let canon = canonical_path(&open_doc.path);
        if !seen.insert(canon) {
            continue;
        }
        if !file_imports_module(&open_doc.path, &open_doc.ast, &def_canon, &roots) {
            continue;
        }
        let other_analysis = open_doc.analysis(stdlib);
        for u in other_analysis.uses() {
            if u.name == name && other_analysis.resolve_use(u).is_none() {
                out.push((
                    (*uri).clone(),
                    open_doc.byte_range_to_lsp(u.span.start..u.span.end),
                ));
            }
        }
    }

    // Indexed workspace files not already open in the editor.
    if let Some(ws) = workspace {
        // Only inspect files that (per the reverse dependency map) actually
        // import the defining module, instead of scanning every workspace file.
        // Use the cached parsed AST when available to avoid re-parsing.
        for path in ws.files_importing(def_path) {
            let canon = canonical_path(&path);
            if !seen.insert(canon) {
                continue;
            }
            let Ok(uri) = async_lsp::lsp_types::Url::from_file_path(&path) else {
                continue;
            };
            let Some(file) = ws.parsed_file(&path) else {
                continue;
            };
            let other_imports =
                crate::imports::resolve_imports_with_roots(&path, &file.ast, stdlib, &roots);
            let other_analysis = analysis::analyze(&file.ast, stdlib, &other_imports);
            for u in other_analysis.uses() {
                if u.name == name && other_analysis.resolve_use(u).is_none() {
                    out.push((
                        uri.clone(),
                        crate::positions::byte_range_to_lsp_text_with_encoding(
                            &file.source,
                            u.span.start..u.span.end,
                            current_doc.position_encoding(),
                        ),
                    ));
                }
            }
        }
    }

    out
}

/// Collect unshadowed uses of a stdlib symbol across other open documents and
/// indexed workspace files that import `module`.
fn collect_stdlib_workspace_uses(
    module: &str,
    name: &str,
    is_operator: bool,
    stdlib: &AsyncStdlibIndex,
    current_doc: &Document,
    workspace: Option<&crate::workspace::WorkspaceIndex>,
    open_docs: &[(&async_lsp::lsp_types::Url, &Document)],
) -> Vec<(async_lsp::lsp_types::Url, async_lsp::lsp_types::Range)> {
    let mut seen: std::collections::HashSet<std::path::PathBuf> = std::collections::HashSet::new();
    seen.insert(canonical_path(&current_doc.path));
    let mut out = Vec::new();

    for (uri, open_doc) in open_docs {
        if !seen.insert(canonical_path(&open_doc.path)) {
            continue;
        }
        let other_analysis = open_doc.analysis(stdlib);
        if !other_analysis
            .imported_modules()
            .iter()
            .any(|m| m == module)
        {
            continue;
        }
        if is_operator {
            for span in cursor::operator_call_sites(&open_doc.ast, name) {
                if other_analysis.resolve(name, span.start).is_none() {
                    out.push((
                        (*uri).clone(),
                        open_doc.byte_range_to_lsp(span.start..span.end),
                    ));
                }
            }
        } else {
            for u in other_analysis.uses() {
                if u.name == name && other_analysis.resolve_use(u).is_none() {
                    out.push((
                        (*uri).clone(),
                        open_doc.byte_range_to_lsp(u.span.start..u.span.end),
                    ));
                }
            }
        }
    }

    if let Some(ws) = workspace {
        let roots = ws.roots();
        for (path, file) in ws.entries() {
            if !seen.insert(canonical_path(&path)) {
                continue;
            }
            let imports_module =
                file.ast.items.iter().any(
                    |item| matches!(item, crate::ast::AstItem::Import(i) if i.module == module),
                );
            if !imports_module {
                continue;
            }
            let Ok(uri) = async_lsp::lsp_types::Url::from_file_path(&path) else {
                continue;
            };
            let other_imports =
                crate::imports::resolve_imports_with_roots(&path, &file.ast, stdlib, &roots);
            let other_analysis = analysis::analyze(&file.ast, stdlib, &other_imports);
            if is_operator {
                for span in cursor::operator_call_sites(&file.ast, name) {
                    if other_analysis.resolve(name, span.start).is_none() {
                        out.push((
                            uri.clone(),
                            crate::positions::byte_range_to_lsp_text_with_encoding(
                                &file.source,
                                span.start..span.end,
                                current_doc.position_encoding(),
                            ),
                        ));
                    }
                }
            } else {
                for u in other_analysis.uses() {
                    if u.name == name && other_analysis.resolve_use(u).is_none() {
                        out.push((
                            uri.clone(),
                            crate::positions::byte_range_to_lsp_text_with_encoding(
                                &file.source,
                                u.span.start..u.span.end,
                                current_doc.position_encoding(),
                            ),
                        ));
                    }
                }
            }
        }
    }

    out
}

/// Convert a raw AST span in a rope to an LSP range (full span, including any
/// leading `&`/`$` sigil — callers that rename strip the sigil separately).
fn rename_range_in_rope(
    rope: &ropey::Rope,
    span: crate::ast::Span,
    encoding: crate::positions::PositionEncoding,
) -> async_lsp::lsp_types::Range {
    crate::positions::byte_range_to_lsp_with_encoding(rope, span.start..span.end, encoding)
}

fn rename_range_in_text(
    source: &str,
    span: crate::ast::Span,
    encoding: crate::positions::PositionEncoding,
) -> async_lsp::lsp_types::Range {
    crate::positions::byte_range_to_lsp_text_with_encoding(source, span.start..span.end, encoding)
}

/// Cross-file rename target resolution for `rename` / `prepare_rename`.
pub struct RenameTarget {
    pub name: String,
    /// Token under the cursor (for `prepare_rename`).
    pub token: async_lsp::lsp_types::Range,
    /// Every `(uri, range)` occurrence to replace (full span; `rename` strips
    /// leading `&`/`$` sigils so reference/stateful syntax is preserved).
    pub locations: Vec<(async_lsp::lsp_types::Url, async_lsp::lsp_types::Range)>,
    /// Source location of the definition being renamed. This lets the rename
    /// validator analyze the defining module even when the request came from
    /// an importing document.
    pub definition_path: std::path::PathBuf,
    pub definition_span: crate::ast::Span,
}

/// Resolve a renameable target at `position`, spanning the workspace when
/// renaming a top-level exported binding or a use of an imported user-module
/// export. Returns `None` for non-renameable targets (stdlib, builtins,
/// slides, attributes, module paths).
pub fn rename_target_in_workspace(
    stdlib: &AsyncStdlibIndex,
    doc: &Document,
    position: Position,
    workspace: Option<&crate::workspace::WorkspaceIndex>,
    open_docs: &[(&async_lsp::lsp_types::Url, &Document)],
) -> Option<RenameTarget> {
    let byte = doc.position_to_byte(position);
    let hit = cursor::resolve(&doc.ast, byte)?;
    let target = target_at(stdlib, doc, byte)?;
    let analysis = doc.analysis(stdlib);
    match target {
        Target::Local { def } => {
            if def.is_builtin {
                return None;
            }
            let def_idx = analysis.def_index_of(&def);
            let mut locations = vec![(
                doc.url.clone(),
                doc.byte_range_to_lsp(def.span.start..def.span.end),
            )];
            if let Some(idx) = def_idx {
                for u in analysis.uses_of_def(idx) {
                    locations.push((
                        doc.url.clone(),
                        doc.byte_range_to_lsp(u.span.start..u.span.end),
                    ));
                }
            }
            let is_exported = def_idx
                .and_then(|i| analysis.definitions().get(i))
                .is_some_and(|d| d.scope_id == 0);
            if is_exported {
                locations.extend(collect_importer_uses(
                    &doc.path, &def.name, stdlib, doc, workspace, open_docs,
                ));
            }
            Some(RenameTarget {
                name: def.name,
                token: doc.byte_range_to_lsp(hit.span.start..hit.span.end),
                locations,
                definition_path: doc.path.clone(),
                definition_span: def.span,
            })
        }
        Target::UserFile { name, path, span } => {
            let mut locations = collect_defining_module_occurrences(
                &path,
                &name,
                span,
                stdlib,
                open_docs,
                doc.position_encoding(),
            );
            for u in analysis.uses() {
                if u.name == name && analysis.resolve_use(u).is_none() {
                    locations.push((
                        doc.url.clone(),
                        doc.byte_range_to_lsp(u.span.start..u.span.end),
                    ));
                }
            }
            locations.extend(collect_importer_uses(
                &path, &name, stdlib, doc, workspace, open_docs,
            ));
            Some(RenameTarget {
                name,
                token: doc.byte_range_to_lsp(hit.span.start..hit.span.end),
                locations,
                definition_path: path.clone(),
                definition_span: span,
            })
        }
        Target::Stdlib { .. }
        | Target::Operator { .. }
        | Target::ModuleFile { .. }
        | Target::StdlibModuleFile { .. }
        | Target::Slide { .. } => None,
    }
}

/// Deduplicate identical locations and order deterministically (by URI,
/// then line, then character).
fn dedup_and_sort(locs: &mut Vec<Location>) {
    locs.sort_by_key(|l| {
        (
            l.uri.to_string(),
            l.range.start.line,
            l.range.start.character,
            l.range.end.line,
            l.range.end.character,
        )
    });
    locs.dedup_by(|a, b| {
        a.uri == b.uri && a.range.start == b.range.start && a.range.end == b.range.end
    });
}

/// Resolve the token under `byte` to a goto target.
fn module_file_location(path: &std::path::Path) -> Option<Location> {
    let uri = async_lsp::lsp_types::Url::from_file_path(path).ok()?;
    // Point at the top of the module file (the document opens on its first line).
    Some(Location {
        uri,
        range: async_lsp::lsp_types::Range::default(),
    })
}

fn target_at(stdlib: &AsyncStdlibIndex, doc: &Document, byte: usize) -> Option<Target> {
    let analysis = doc.analysis(stdlib);
    let hit = cursor::resolve(&doc.ast, byte)?;
    match hit.kind {
        HitKind::Use | HitKind::OperatorName => {
            if let Some(def_idx) = analysis.use_at(byte).and_then(|usage| usage.def_idx) {
                if let Some(definition) = analysis.definitions().get(def_idx) {
                    return Some(Target::Local {
                        def: definition.clone(),
                    });
                }
            }
            if let Some(d) = analysis.resolve(&hit.name, byte) {
                return Some(Target::Local { def: d.clone() });
            }
            // Strict stdlib resolution: only modules imported in the file.
            if let Some(sym) = imported_stdlib_symbol(&analysis, stdlib, &hit.name) {
                return Some(if hit.kind == HitKind::OperatorName {
                    Target::Operator { sym }
                } else {
                    Target::Stdlib { sym }
                });
            }
            // Imported user module exporting this name.
            let imports = doc.imports(stdlib);
            let info = crate::imports::module_exporting(&imports, &hit.name)?;
            let path = info.path.clone()?;
            let span = crate::imports::module_export_span(&path, &hit.name)?;
            Some(Target::UserFile {
                name: hit.name.clone(),
                path,
                span,
            })
        }
        HitKind::Def => {
            // A binding name: exact name-span match first, then containment.
            let d = analysis
                .definition_at(hit.span)
                .or_else(|| analysis.definition_at_byte(byte))?;
            Some(Target::Local { def: d.clone() })
        }
        HitKind::Module => {
            // `import std.math` / `import lib.foo`: jump to the module file.
            let imports = doc.imports(stdlib);
            if let Some(mi) = stdlib.module_symbols(hit.name.as_str()) {
                // Stdlib module: use its embedded file path.
                let path = std::path::PathBuf::from(&mi.path);
                return Some(Target::StdlibModuleFile {
                    path,
                    module: hit.name.clone(),
                });
            }
            let info = imports.iter().find(|i| i.module == hit.name)?;
            let path = info.path.clone()?;
            Some(Target::ModuleFile { path })
        }
        HitKind::Slide => {
            // Go to the slide definition.
            let slides: Vec<&crate::ast::Slide> = doc
                .ast
                .items
                .iter()
                .filter_map(|item| match item {
                    crate::ast::AstItem::Slide(s) => Some(s),
                    _ => None,
                })
                .collect();
            let slide = slides.iter().find(|s| s.header_span == hit.span)?;
            Some(Target::Slide {
                span: slide.header_span,
            })
        }
        HitKind::Attribute => None,
    }
}

/// Deterministic stdlib lookup restricted to the document's imports.
fn imported_stdlib_symbol(
    analysis: &analysis::Analysis,
    stdlib: &AsyncStdlibIndex,
    name: &str,
) -> Option<Symbol> {
    let sym = stdlib.lookup(name)?.clone();
    if analysis.imported_modules().iter().any(|m| *m == sym.module) {
        Some(sym)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Shared occurrence sets (document highlight + rename,
// ---------------------------------------------------------------------------

/// The token under the cursor plus every occurrence of the *same binding*
/// in this document, sorted by position and deduplicated.
#[derive(Debug, Clone)]
pub struct Occurrences {
    /// The name under the cursor.
    pub name: String,
    /// The token the cursor is on.
    pub token: crate::ast::Span,
    /// The definition's name span, when the token is (or resolves to) a
    /// local binding. `None` for stdlib symbols (not renameable here).
    pub def_span: Option<crate::ast::Span>,
    /// Definition (first) followed by every use, sorted, deduplicated.
    pub spans: Vec<crate::ast::Span>,
    /// Renameable: local bindings only (stdlib symbols live in another file).
    pub renameable: bool,
}

/// Occurrences of the binding under `position` in the current document.
pub fn occurrences(
    stdlib: &AsyncStdlibIndex,
    doc: &Document,
    position: Position,
) -> Option<Occurrences> {
    let byte = doc.position_to_byte(position);
    let analysis = doc.analysis(stdlib);
    let hit = cursor::resolve(&doc.ast, byte)?;

    // Find the use in the analysis that matches the hit's span to get its def_idx
    let hit_use = analysis.uses().iter().find(|u| {
        u.span.start == hit.span.start && u.span.end == hit.span.end && u.name == hit.name
    });
    let def_idx = hit_use.and_then(|u| u.def_idx);

    let mut spans: Vec<crate::ast::Span> = Vec::new();
    let (name, def_span, renameable) = match hit.kind {
        HitKind::Use | HitKind::OperatorName => {
            if let Some(def_idx) = def_idx {
                // Found the use, use its recorded def_idx
                let d = &analysis.definitions()[def_idx];
                if d.is_builtin {
                    spans.extend(analysis.uses_of_def(def_idx).into_iter().map(|u| u.span));
                    (hit.name.clone(), None, false)
                } else {
                    spans.push(d.span);
                    spans.extend(analysis.uses_of_def(def_idx).into_iter().map(|u| u.span));
                    (hit.name.clone(), Some(d.span), true)
                }
            } else if let Some(d) = analysis.resolve(&hit.name, byte) {
                // Fallback: resolve at current position (for cases where use wasn't recorded)
                let def_idx = analysis.def_index_of(d);
                if d.is_builtin {
                    if let Some(def_idx) = def_idx {
                        spans.extend(analysis.uses_of_def(def_idx).into_iter().map(|u| u.span));
                    }
                    (hit.name.clone(), None, false)
                } else {
                    spans.push(d.span);
                    if let Some(def_idx) = def_idx {
                        spans.extend(analysis.uses_of_def(def_idx).into_iter().map(|u| u.span));
                    }
                    (hit.name.clone(), Some(d.span), true)
                }
            } else if let Some(sym) = imported_stdlib_symbol(&analysis, stdlib, &hit.name) {
                if hit.kind == HitKind::OperatorName {
                    spans = cursor::operator_call_sites(&doc.ast, &sym.name);
                } else {
                    spans = analysis
                        .uses()
                        .iter()
                        .filter(|u| u.name == sym.name)
                        .filter(|u| analysis.resolve(&u.name, u.span.start).is_none())
                        .map(|u| u.span)
                        .collect();
                }
                (hit.name.clone(), None, false)
            } else if let Some(_) =
                crate::imports::module_exporting(&doc.imports(stdlib), &hit.name)
            {
                // Imported user-module symbol: highlight all uses in the
                // current document that reference this imported symbol
                // (not a local definition). The definition lives in another
                // file and cannot be highlighted here (its byte offsets are
                // in a different document's coordinate system).
                spans.extend(
                    analysis
                        .uses()
                        .iter()
                        .filter(|u| u.name == hit.name)
                        .filter(|u| analysis.resolve_use(u).is_none())
                        .map(|u| u.span),
                );
                (hit.name.clone(), None, false)
            } else {
                return None;
            }
        }
        HitKind::Def => {
            let d = analysis
                .definition_at(hit.span)
                .or_else(|| analysis.definition_at_byte(byte))?;
            let def_idx = analysis.def_index_of(d);
            spans.push(d.span);
            if let Some(def_idx) = def_idx {
                spans.extend(analysis.uses_of_def(def_idx).into_iter().map(|u| u.span));
            }
            (hit.name.clone(), Some(d.span), true)
        }
        HitKind::Slide => {
            // Find all references to this slide (just the definition for now).
            let slides: Vec<&crate::ast::Slide> = doc
                .ast
                .items
                .iter()
                .filter_map(|item| match item {
                    crate::ast::AstItem::Slide(s) => Some(s),
                    _ => None,
                })
                .collect();
            let slide = slides.iter().find(|s| s.header_span == hit.span)?;
            let name_span = slide.header_span;
            spans.push(name_span);
            (hit.name.clone(), Some(name_span), false)
        }
        HitKind::Attribute | HitKind::Module => return None,
    };
    spans.sort_by_key(|s| (s.start, s.end));
    spans.dedup();
    Some(Occurrences {
        name,
        token: hit.span,
        def_span,
        spans,
        renameable,
    })
}
