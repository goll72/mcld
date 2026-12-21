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
    stdlib: &StdlibIndex,
    doc: &Document,
    position: Position,
) -> Option<Location> {
    let byte = position_to_byte(&doc.rope, position);
    let target = target_at(stdlib, doc, byte)?;
    match target {
        Target::Local { def } if def.is_builtin => None, // no source declaration
        Target::Local { def } => Some(Location {
            uri: doc.url.clone(),
            range: byte_range_to_lsp(&doc.rope, def.span.start..def.span.end),
        }),
        Target::Stdlib { sym } => stdlib.symbol_location(&sym),
        Target::Operator { sym } => stdlib.symbol_location(&sym),
        Target::UserFile { path, span, .. } => {
            let source = crate::imports::module_source(&path)?;
            let uri = async_lsp::lsp_types::Url::from_file_path(&path).ok()?;
            let range = crate::positions::byte_range_to_lsp_text(&source, span.start..span.end);
            Some(Location { uri, range })
        }
        Target::ModuleFile { path } => module_file_location(&path),
        Target::StdlibModuleFile { path, .. } => module_file_location(&path),
        Target::Slide { span } => Some(Location {
            uri: doc.url.clone(),
            range: byte_range_to_lsp(&doc.rope, span.start..span.end),
        }),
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
            if !def.is_builtin {
                locs.push(Location {
                    uri: doc.url.clone(),
                    range: byte_range_to_lsp(&doc.rope, def.span.start..def.span.end),
                });
            }
            // Scope-correct uses only: uses that resolve to *this*
            // definition, not every same-named use in the file.
            let def_idx = analysis.def_index_of(&def);
            if let Some(idx) = def_idx {
                for u in analysis.uses_of_def(idx) {
                    locs.push(Location {
                        uri: doc.url.clone(),
                        range: byte_range_to_lsp(&doc.rope, u.span.start..u.span.end),
                    });
                }
            }
            // Cross-file references: a top-level (exported) binding
            // also reports same-named uses inside imported user modules.
            // Prelude builtins are not exported by this document.
            let is_exported = !def.is_builtin
                && def_idx
                    .and_then(|i| analysis.definitions().get(i))
                    .map(|d| d.scope_id == 0)
                    .unwrap_or(false);
            if is_exported {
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
        Target::ModuleFile { path } => {
            // The module file itself — the import statement is the only
            // "reference" there is.
            if let Some(loc) = module_file_location(&path) {
                locs.push(loc);
            }
        }
        Target::StdlibModuleFile { path, module } => {
            // The stdlib module file itself.
            if let Some(loc) = module_file_location(&path) {
                locs.push(loc);
            }
            // Also include the import statement(s) in this document.
            for u in analysis.uses() {
                if u.name == module {
                    locs.push(Location {
                        uri: doc.url.clone(),
                        range: byte_range_to_lsp(&doc.rope, u.span.start..u.span.end),
                    });
                }
            }
        }
        Target::Slide { span } => {
            // Reference to the slide definition.
            locs.push(Location {
                uri: doc.url.clone(),
                range: byte_range_to_lsp(&doc.rope, span.start..span.end),
            });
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
fn module_file_location(path: &std::path::Path) -> Option<Location> {
    let uri = async_lsp::lsp_types::Url::from_file_path(path).ok()?;
    // Point at the top of the module file (the document opens on its first line).
    Some(Location {
        uri,
        range: async_lsp::lsp_types::Range::default(),
    })
}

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
