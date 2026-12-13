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
use crate::positions::{byte_range_to_lsp, position_to_byte};
use crate::stdlib::{StdlibIndex, Symbol};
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
}

pub fn goto_definition(
    stdlib: &StdlibIndex,
    doc: &Document,
    position: Position,
) -> Option<Location> {
    let byte = position_to_byte(&doc.rope, position);
    let target = target_at(stdlib, doc, byte)?;
    match target {
        Target::Local { def } => Some(Location {
            uri: doc.url.clone(),
            range: byte_range_to_lsp(&doc.rope, def.span.start..def.span.end),
        }),
        Target::Stdlib { sym } => stdlib.symbol_location(&sym),
        Target::Operator { sym } => stdlib.symbol_location(&sym),
        Target::UserFile { path, span, .. } => {
            let module = crate::imports::module_with_source(&path)?;
            let uri = async_lsp::lsp_types::Url::from_file_path(&path).ok()?;
            let range =
                crate::positions::byte_range_to_lsp_text(&module.source, span.start..span.end);
            Some(Location { uri, range })
        }
    }
}

pub fn goto_references(stdlib: &StdlibIndex, doc: &Document, position: Position) -> Vec<Location> {
    let byte = position_to_byte(&doc.rope, position);
    let analysis = doc.analysis(stdlib);
    let Some(target) = target_at(stdlib, doc, byte) else {
        return Vec::new();
    };
    let mut locs = Vec::new();
    match target {
        Target::Local { def } => {
            locs.push(Location {
                uri: doc.url.clone(),
                range: byte_range_to_lsp(&doc.rope, def.span.start..def.span.end),
            });
            // Scope-correct uses only: uses that resolve to *this*
            // definition, not every same-named use in the file.
            let def_idx = analysis
                .definitions()
                .iter()
                .position(|d| *d == def)
                .unwrap_or(usize::MAX);
            if def_idx != usize::MAX {
                for u in analysis.uses_of_def(def_idx) {
                    locs.push(Location {
                        uri: doc.url.clone(),
                        range: byte_range_to_lsp(&doc.rope, u.span.start..u.span.end),
                    });
                }
            }
            // Cross-file references: a top-level (exported) binding
            // also reports same-named uses inside imported user modules.
            let is_exported = analysis
                .definitions()
                .get(def_idx)
                .map(|d| d.scope_id == 0)
                .unwrap_or(false);
            if is_exported && def_idx != usize::MAX {
                for info in doc.imports(stdlib) {
                    let Some(path) = info.path.as_ref() else {
                        continue;
                    };
                    let Some(module) = crate::imports::module_with_source(path) else {
                        continue;
                    };
                    let uri = match async_lsp::lsp_types::Url::from_file_path(path) {
                        Ok(u) => u,
                        Err(_) => continue,
                    };
                    for span in crate::imports::use_spans(&module.ast, &def.name) {
                        locs.push(Location {
                            uri: uri.clone(),
                            range: crate::positions::byte_range_to_lsp_text(
                                &module.source,
                                span.start..span.end,
                            ),
                        });
                    }
                }
            }
        }
        Target::Stdlib { sym } => {
            if let Some(def) = stdlib.symbol_location(&sym) {
                locs.push(def);
            }
            for u in analysis.uses() {
                if u.name != sym.name {
                    continue;
                }
                // Exclude uses that resolve to a local (shadowing) binding.
                if analysis.resolve(&u.name, u.span.start).is_some() {
                    continue;
                }
                locs.push(Location {
                    uri: doc.url.clone(),
                    range: byte_range_to_lsp(&doc.rope, u.span.start..u.span.end),
                });
            }
        }
        Target::Operator { sym } => {
            // The definition (inside the stdlib module) plus every call
            // site in this document, recursing into arguments and targets.
            if let Some(def) = stdlib.symbol_location(&sym) {
                locs.push(def);
            }
            for span in cursor::operator_call_sites(&doc.ast, &sym.name) {
                locs.push(Location {
                    uri: doc.url.clone(),
                    range: byte_range_to_lsp(&doc.rope, span.start..span.end),
                });
            }
        }
        Target::UserFile { name, path, span } => {
            // The definition in the imported module plus every use in this
            // document that resolves to it (shallow: name-matched, not
            // resolving to a local).
            if let Some(module) = crate::imports::module_with_source(&path) {
                if let Ok(uri) = async_lsp::lsp_types::Url::from_file_path(&path) {
                    locs.push(Location {
                        uri,
                        range: crate::positions::byte_range_to_lsp_text(
                            &module.source,
                            span.start..span.end,
                        ),
                    });
                }
            }
            for u in analysis.uses() {
                if u.name != name || analysis.resolve(&u.name, u.span.start).is_some() {
                    continue;
                }
                locs.push(Location {
                    uri: doc.url.clone(),
                    range: byte_range_to_lsp(&doc.rope, u.span.start..u.span.end),
                });
            }
        }
    }
    dedup_and_sort(&mut locs);
    locs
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
fn target_at(stdlib: &StdlibIndex, doc: &Document, byte: usize) -> Option<Target> {
    let analysis = doc.analysis(stdlib);
    let hit = cursor::resolve(&doc.ast, byte)?;
    match hit.kind {
        HitKind::Use | HitKind::OperatorName => {
            if let Some(d) = analysis.resolve(&hit.name, byte) {
                return Some(Target::Local { def: d.clone() });
            }
            // Strict stdlib resolution: only modules imported in the file.
            if let Some(sym) = imported_stdlib_symbol(&analysis, stdlib, &hit.name) {
                return Some(if hit.kind == HitKind::OperatorName {
                    Target::Operator { sym: sym.clone() }
                } else {
                    Target::Stdlib { sym: sym.clone() }
                });
            }
            // Imported user module exporting this name.
            let imports = doc.imports(stdlib);
            let info = crate::imports::module_exporting(&imports, &hit.name)?;
            let path = info.path.clone()?;
            let module = crate::imports::parse_cached(&path)?;
            let span = crate::imports::export_span(&module, &hit.name)?;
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
        HitKind::Attribute => None,
    }
}

/// Deterministic stdlib lookup restricted to the document's imports.
fn imported_stdlib_symbol<'a>(
    analysis: &analysis::Analysis,
    stdlib: &'a StdlibIndex,
    name: &str,
) -> Option<&'a Symbol> {
    let sym = stdlib.lookup(name)?;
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
    stdlib: &StdlibIndex,
    doc: &Document,
    position: Position,
) -> Option<Occurrences> {
    let byte = position_to_byte(&doc.rope, position);
    let analysis = doc.analysis(stdlib);
    let hit = cursor::resolve(&doc.ast, byte)?;
    let mut spans: Vec<crate::ast::Span> = Vec::new();
    let (name, def_span, renameable) = match hit.kind {
        HitKind::Use | HitKind::OperatorName => {
            if let Some(d) = analysis.resolve(&hit.name, byte) {
                let def_idx = analysis
                    .definitions()
                    .iter()
                    .position(|x| x == d)
                    .unwrap_or(usize::MAX);
                spans.push(d.span);
                if def_idx != usize::MAX {
                    spans.extend(analysis.uses_of_def(def_idx).into_iter().map(|u| u.span));
                }
                (hit.name.clone(), Some(d.span), true)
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
            } else {
                return None;
            }
        }
        HitKind::Def => {
            let d = analysis
                .definition_at(hit.span)
                .or_else(|| analysis.definition_at_byte(byte))?;
            let def_idx = analysis
                .definitions()
                .iter()
                .position(|x| x == d)
                .unwrap_or(usize::MAX);
            spans.push(d.span);
            if def_idx != usize::MAX {
                spans.extend(analysis.uses_of_def(def_idx).into_iter().map(|u| u.span));
            }
            (hit.name.clone(), Some(d.span), true)
        }
        HitKind::Attribute => return None,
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
