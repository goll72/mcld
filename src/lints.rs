//! Diagnostics: syntax errors (always on) plus semantic lints.

use std::ops::Range as StdRange;
use std::path::Path;
use std::sync::Arc;

use async_lsp::lsp_types::{Diagnostic, DiagnosticSeverity};

use crate::analysis;
use crate::ast::{Ast, AstItem, Expression};
use crate::document::Document;
use crate::parse;
use crate::positions::byte_range_to_lsp;
use crate::stdlib::StdlibIndex;

pub fn compute(
    doc: &Document,
    stdlib: &StdlibIndex,
    _root: &Option<std::path::PathBuf>,
) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();

    // 1. Syntax errors (always on).
    diagnostics.extend(parse::syntax_errors(&doc.rope, &doc.tree));
    let has_play_placement_syntax_error = diagnostics
        .iter()
        .any(|d| d.message.contains("play can only be used"));

    // 2. Check for slide sections in library files (.mcl).
    if is_library_file(&doc.path) {
        for item in &doc.ast.items {
            if let AstItem::Slide(slide) = item {
                diagnostics.push(make_diag_code(
                    doc,
                    slide.span,
                    DiagnosticSeverity::WARNING,
                    "slide sections in library files (.mcl) are ignored".to_string(),
                    "mcld/slide-in-library",
                ));
            }
        }
    }

    let mut imports = doc.imports(stdlib);
    // go through the document's analysis cache (one analysis
    // per version, shared with the request handlers).
    let mut analysis = doc.analysis_with_modules(stdlib, imports.clone());

    // Unused explicit imports. Check against the explicit import set before
    // stdlib symbols are auto-imported below (otherwise the auto-import would
    // mask an unused explicit import).
    for item in &doc.ast.items {
        let AstItem::Import(imp) = item else {
            continue;
        };
        let Some(info) = imports.iter().find(|info| info.module == imp.module) else {
            continue; // unresolved import is reported separately
        };
        if !explicit_import_used(info, &analysis) {
            let mut d = make_diag_code(
                doc,
                imp.span,
                severity_for("mcld/unused-import"),
                format!("unused import '{}'", imp.module),
                "mcld/unused-import",
            );
            d.tags = Some(vec![async_lsp::lsp_types::DiagnosticTag::UNNECESSARY]);
            diagnostics.push(d);
        }
    }

    // Auto-import stdlib modules for stdlib symbols that are referenced
    // without an explicit import (like clangd does for headers).
    let mut changed = false;
    for u in analysis.uses() {
        let name = &u.name;
        if !analysis.is_known(name) {
            if let Some(module) = stdlib.symbol_module(name) {
                if !imports.iter().any(|i| i.module == module) {
                    imports.push(crate::imports::ImportInfo {
                        module: module.to_string(),
                        symbols: stdlib
                            .module_symbols(module)
                            .map(|mi| mi.symbols.iter().map(|s| s.name.clone()).collect())
                            .unwrap_or_default(),
                        path: None,
                    });
                    changed = true;
                }
            }
        }
    }
    if changed {
        analysis = Arc::new(analysis::analyze(&doc.ast, stdlib, &imports));
        // Store it back so subsequent handlers on this version reuse it.
        doc.set_analysis(imports.clone(), Arc::clone(&analysis));
    }

    // Scoped-walk diagnostics (param shadowing, arg ordering, captures)
    // plus reference-use, ref-alignment, and argument validation checks.
    for d in analysis.diagnostics() {
        diagnostics.push(make_diag(doc, d.span, d.message.clone(), d.code));
    }
    diagnostics.extend(crate::scope_lints::compute_with_context(
        &doc.ast,
        doc,
        &analysis,
        Some(stdlib),
        Some(&imports),
    ));
    diagnostics.extend(crate::semantic_lints::compute(&doc.ast, doc, &analysis));

    // `play` before the first slide (top-level init) is normally rejected by
    // the parser; keep an AST-level fallback for repaired/recovered trees.
    if !has_play_placement_syntax_error {
        for item in &doc.ast.items {
            if let AstItem::Statement(st @ crate::ast::Statement::Play(_)) = item {
                diagnostics.push(make_diag(
                    doc,
                    st.span(),
                    "play can only be used inside a slide or anim block".to_string(),
                    "mcld/play-context",
                ));
            }
        }
    }

    // 2. Unknown identifier (Warning), with a nearest-name suggestion.
    for u in analysis.uses() {
        let (name, span) = (&u.name, u.span);
        if !analysis.use_is_known(u) {
            let mut message = format!("unknown name '{name}'");
            if let Some(suggestion) = nearest_name(&analysis, name) {
                message.push_str(&format!("; did you mean '{suggestion}'?"));
            }
            diagnostics.push(make_diagnostic(
                doc,
                span.start..span.end,
                severity_for("mcld/unknown-name"),
                message,
                "mcld/unknown-name",
            ));
        }
    }

    // 3. Assignment to immutable binding (Error).
    check_assignments(&doc.ast, &analysis, doc, &mut diagnostics);

    // 4. Redeclaration (Warning), pointing at the first declaration.
    let duplicate_pattern_spans: std::collections::HashSet<crate::ast::Span> =
        crate::semantic_lints::duplicate_patterns(&doc.ast)
            .into_iter()
            .map(|(span, _)| span)
            .collect();
    for d in redeclaration(&analysis, doc, &duplicate_pattern_spans) {
        diagnostics.push(d);
    }

    // 5. Unused binding (Hint, tagged UNNECESSARY).
    for d in unused_binding(&analysis, doc) {
        diagnostics.push(d);
    }

    // 6. Unresolved import (Error).
    for d in unresolved_import(doc, stdlib, &None) {
        diagnostics.push(d);
    }

    // 7. Redundant parentheses (Hint, tagged UNNECESSARY). See crate::parens.
    for p in crate::parens::redundant_parens(&doc.ast) {
        let mut d = make_diag(
            doc,
            p.span,
            "unnecessary parentheses".to_string(),
            "mcld/redundant-parens",
        );
        d.tags = Some(vec![async_lsp::lsp_types::DiagnosticTag::UNNECESSARY]);
        diagnostics.push(d);
    }

    sort_diagnostics(&mut diagnostics);
    diagnostics
}

/// Whether an explicit import contributes at least one used symbol. A use
/// counts when its name matches an exported symbol and it does not resolve to
/// a local definition (i.e. the import is what provides it).
pub(crate) fn explicit_import_used(
    info: &crate::imports::ImportInfo,
    analysis: &analysis::Analysis,
) -> bool {
    info.symbols.iter().any(|symbol| {
        analysis
            .uses()
            .iter()
            .any(|u| u.name == *symbol && analysis.resolve_use(u).is_none())
    })
}

/// Per-code severity table: one place to look up (and later
/// configure, e.g. `didChangeConfiguration`) the severity of each lint.
fn severity_for(code: &str) -> DiagnosticSeverity {
    match code {
        "mcld/unknown-name" => DiagnosticSeverity::WARNING,
        "mcld/redeclaration" => DiagnosticSeverity::WARNING,
        "mcld/shadow-param" => DiagnosticSeverity::ERROR,
        "mcld/lambda-capture" => DiagnosticSeverity::ERROR,
        "mcld/assign-let" => DiagnosticSeverity::ERROR,
        "mcld/ref-syntax" => DiagnosticSeverity::ERROR,
        "mcld/arg-order" => DiagnosticSeverity::ERROR,
        "mcld/arg-count" => DiagnosticSeverity::ERROR,
        "mcld/arg-duplicate" => DiagnosticSeverity::ERROR,
        "mcld/unresolved-import" => DiagnosticSeverity::ERROR,
        "mcld/slide-in-library" => DiagnosticSeverity::WARNING,
        "mcld/param-context"
        | "mcld/duplicate-pattern"
        | "mcld/stateful-return"
        | "mcld/stateful-storage"
        | "mcld/stateful-placement"
        | "mcld/stateful-reference"
        | "mcld/destructuring"
        | "mcld/parallel-leader"
        | "mcld/play-context"
        | "mcld/default-lvalue-ref"
        | "mcld/assign-target" => DiagnosticSeverity::ERROR,
        "mcld/expression-unused"
        | "mcld/unreachable"
        | "mcld/unknown-attribute"
        | "mcld/constant-condition" => DiagnosticSeverity::WARNING,
        "mcld/unused" | "mcld/unused-import" | "mcld/redundant-parens" => DiagnosticSeverity::HINT,
        _ => DiagnosticSeverity::HINT,
    }
}

/// Nearest known name (definitions + imported symbols), Levenshtein-2.
fn nearest_name(analysis: &analysis::Analysis, name: &str) -> Option<String> {
    let mut best: Option<(usize, String)> = None;
    let consider = |candidate: &str, best: &mut Option<(usize, String)>| {
        if candidate == name || candidate.is_empty() {
            return;
        }
        let d = levenshtein(name, candidate);
        if d <= 2 && best.as_ref().map(|(bd, _)| d < *bd).unwrap_or(true) {
            *best = Some((d, candidate.to_string()));
        }
    };
    for def in analysis.definitions() {
        consider(&def.name, &mut best);
    }
    best.map(|(_, n)| n)
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = if ca == cb { 0 } else { 1 };
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Deterministic diagnostic order (line, character, code).
fn sort_diagnostics(diagnostics: &mut [Diagnostic]) {
    diagnostics.sort_by(|a, b| {
        let key = |d: &Diagnostic| {
            (
                d.range.start.line,
                d.range.start.character,
                d.range.end.line,
                d.range.end.character,
                code_str(d).to_string(),
                d.message.clone(),
            )
        };
        key(a).cmp(&key(b))
    });
}

fn code_str(d: &Diagnostic) -> &str {
    match &d.code {
        Some(async_lsp::lsp_types::NumberOrString::String(s)) => s.as_str(),
        _ => "",
    }
}

// ---------------------------------------------------------------------------
// Small utilities
// ---------------------------------------------------------------------------

fn make_diagnostic(
    doc: &Document,
    range: StdRange<usize>,
    severity: DiagnosticSeverity,
    message: String,
    code: &str,
) -> Diagnostic {
    Diagnostic {
        range: byte_range_to_lsp(&doc.rope, range),
        severity: Some(severity),
        code: Some(async_lsp::lsp_types::NumberOrString::String(
            code.to_string(),
        )),
        code_description: None,
        source: Some("mcld".to_string()),
        message,
        related_information: None,
        tags: None,
        data: None,
    }
}

/// Build a diagnostic whose severity comes from the per-code table.
fn make_diag(doc: &Document, span: crate::ast::Span, message: String, code: &str) -> Diagnostic {
    make_diagnostic(doc, span.start..span.end, severity_for(code), message, code)
}

pub(crate) fn make_diag_code(
    doc: &Document,
    span: crate::ast::Span,
    severity: DiagnosticSeverity,
    message: String,
    code: &str,
) -> Diagnostic {
    make_diagnostic(doc, span.start..span.end, severity, message, code)
}

pub(crate) fn is_library_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("mcl"))
        .unwrap_or(false)
}

fn identifier_name(id: &crate::ast::IdentifierExpr) -> String {
    match &id.name {
        crate::ast::IdentifierRef::Value(n)
        | crate::ast::IdentifierRef::Reference(n)
        | crate::ast::IdentifierRef::Stateful(n) => n.clone(),
    }
}

// ---------------------------------------------------------------------------
// Assignment to immutable binding (visitor-based: covers every position)
// ---------------------------------------------------------------------------

/// Extract the base identifier from an assignment LHS (handles identifiers, subscripts, and access).
fn assignment_lhs_base(e: &Expression) -> Option<&Expression> {
    match crate::ast::unparen(e) {
        Expression::Identifier(_) => Some(e),
        Expression::Subscript { base, .. } => collect_subscript_base(base),
        Expression::Access { base, .. } => Some(base.as_ref()),
        _ => None,
    }
}

/// Recursively find the base identifier of a subscript/access chain.
/// e.g., `arr[i][j]` -> `arr`; `obj.field.subfield` -> `obj`
/// Also unwraps parentheses.
fn collect_subscript_base(e: &Expression) -> Option<&Expression> {
    match crate::ast::unparen(e) {
        Expression::Subscript { base, .. } => collect_subscript_base(base),
        Expression::Access { base, .. } => Some(base.as_ref()),
        _ => Some(e),
    }
}

fn check_assignments(
    ast: &Ast,
    analysis: &analysis::Analysis,
    doc: &Document,
    out: &mut Vec<Diagnostic>,
) {
    crate::ast::for_each_expr(ast, &mut |e| {
        if let Expression::Assignment { lhs, .. } = e {
            let lhs = crate::ast::unparen(lhs);
            for span in crate::semantic_lints::unassignable_targets(lhs) {
                out.push(make_diag_code(
                    doc,
                    span,
                    DiagnosticSeverity::ERROR,
                    "expression is not assignable".to_string(),
                    crate::semantic_lints::assign_target_code(),
                ));
            }
            // Get the base identifier being assigned to (handles identifiers, subscripts, access)
            let base = assignment_lhs_base(lhs);
            if let Some(Expression::Identifier(id)) = base {
                let name = identifier_name(id);
                if let Some(d) = analysis.resolve(&name, id.span.start) {
                    if matches!(d.kind, crate::analysis::DefKind::Let) {
                        out.push(make_diag_code(
                            doc,
                            lhs.span(),
                            DiagnosticSeverity::ERROR,
                            format!("cannot assign to let-bound '{name}'"),
                            "mcld/assign-let",
                        ));
                    }
                }
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Redeclaration (same scope only; nested shadowing is not redeclaration)
// ---------------------------------------------------------------------------

fn redeclaration(
    analysis: &analysis::Analysis,
    doc: &Document,
    duplicate_pattern_spans: &std::collections::HashSet<crate::ast::Span>,
) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let mut seen: std::collections::HashSet<(usize, &str)> = std::collections::HashSet::new();
    for d in analysis.definitions() {
        // `_` is a wildcard/discard binding: repeated `let _ = ...` (notably
        // the unused-expression quickfix) is intentional, not a redeclaration.
        if d.is_builtin || d.name == "_" || duplicate_pattern_spans.contains(&d.span) {
            continue;
        }
        if !seen.insert((d.scope_id, d.name.as_str())) {
            let mut diag = make_diag(
                doc,
                d.span,
                format!("redeclaration of '{}'", d.name),
                "mcld/redeclaration",
            );
            // Point at the first declaration in the same scope.
            if let Some(first) = analysis
                .definitions()
                .iter()
                .find(|f| f.scope_id == d.scope_id && f.name == d.name)
            {
                if first.span != d.span {
                    diag.related_information =
                        Some(vec![async_lsp::lsp_types::DiagnosticRelatedInformation {
                            location: async_lsp::lsp_types::Location {
                                uri: doc.url.clone(),
                                range: byte_range_to_lsp(
                                    &doc.rope,
                                    first.span.start..first.span.end,
                                ),
                            },
                            message: "first declaration here".to_string(),
                        }]);
                }
            }
            out.push(diag);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Unused binding (resolution-based: no use resolves to this definition)
// ---------------------------------------------------------------------------

fn unused_binding(analysis: &analysis::Analysis, doc: &Document) -> Vec<Diagnostic> {
    let used = analysis.used_def_indices();
    let mut out = Vec::new();
    for (i, d) in analysis.definitions().iter().enumerate() {
        if d.is_builtin || d.name.starts_with('_') {
            continue;
        }
        if !used.contains(&i) {
            let mut diag = make_diag(doc, d.span, format!("unused '{}'", d.name), "mcld/unused");
            diag.tags = Some(vec![async_lsp::lsp_types::DiagnosticTag::UNNECESSARY]);
            out.push(diag);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Unresolved import
// ---------------------------------------------------------------------------

fn unresolved_import(
    doc: &Document,
    stdlib: &StdlibIndex,
    _root: &Option<std::path::PathBuf>,
) -> Vec<Diagnostic> {
    // user modules resolve relative to the importing file (then the
    // stdlib assets dir); only genuinely unresolvable imports are errors.
    let mut out = Vec::new();
    for item in &doc.ast.items {
        if let crate::ast::AstItem::Import(imp) = item {
            if !crate::imports::import_resolves(&doc.path, &imp.module, stdlib) {
                out.push(make_diag_code(
                    doc,
                    imp.span,
                    DiagnosticSeverity::ERROR,
                    format!(
                        "unresolved import '{}': searched {} and the stdlib assets directory",
                        imp.module,
                        doc.path
                            .parent()
                            .map(|d| d.display().to_string())
                            .unwrap_or_else(|| ".".to_string())
                    ),
                    "mcld/unresolved-import",
                ));
            }
        }
    }
    out
}
