//! Diagnostics: syntax errors (always on) plus semantic lints.

use std::collections::HashSet;
use std::ops::Range as StdRange;
use std::path::{Path, PathBuf};

use async_lsp::lsp_types::{Diagnostic, DiagnosticSeverity, Url};

use crate::analysis;
use crate::ast::{Ast, AstItem, Expression};
use crate::document::Document;
use crate::parse;
use crate::state::SharedDoc;
use crate::stdlib::StdlibIndex;

pub fn compute(doc: &Document, stdlib: &StdlibIndex, root: &Option<PathBuf>) -> Vec<Diagnostic> {
    // Direct/check callers only have a root path. Build a path-only index so
    // cross-module unused-export checks work without requiring an LSP session.
    let workspace = root.as_ref().map(|root| {
        let workspace = crate::workspace::WorkspaceIndex::new();
        workspace.set_roots(vec![root.clone()]);
        workspace.scan();
        workspace
    });
    compute_with_workspace(doc, stdlib, root, workspace.as_ref(), &[])
}

/// Compute diagnostics with explicit workspace and open-buffer context.
/// Open buffers take precedence over indexed files with the same path.
pub fn compute_with_workspace(
    doc: &Document,
    stdlib: &StdlibIndex,
    _root: &Option<PathBuf>,
    workspace: Option<&crate::workspace::WorkspaceIndex>,
    open_docs: &[(Url, SharedDoc)],
) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();

    // 1. Syntax errors (always on).
    diagnostics.extend(parse::syntax_errors_with_encoding(
        &doc.rope,
        &doc.tree,
        doc.position_encoding(),
    ));
    if !is_stdlib_document(doc, stdlib) {
        diagnostics.extend(line_width_diagnostics(doc));
    }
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

    let imports = doc.imports(stdlib);
    // go through the document's analysis cache (one analysis
    // per version, shared with the request handlers).
    let mut analysis = doc.analysis_with_modules(stdlib, &imports);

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
    let mut added: Vec<crate::imports::ImportInfo> = Vec::new();
    for u in analysis.uses() {
        let name = &u.name;
        if !analysis.is_known(name) {
            if let Some(module) = stdlib.symbol_module(name) {
                if !imports.iter().any(|i| i.module == module)
                    && !added.iter().any(|i| i.module == module)
                {
                    added.push(crate::imports::ImportInfo {
                        module: module.to_string(),
                        symbols: stdlib
                            .module_symbols(module)
                            .map(|mi| mi.symbols.iter().map(|s| s.name.clone()).collect())
                            .unwrap_or_default(),
                        path: None,
                    });
                }
            }
        }
    }
    // Only materialize the extended set when auto-imports actually
    // changed it; the extended analysis goes through the document cache
    // (keyed by the full import set) so it is reused, not recomputed.
    let extended_imports: Vec<crate::imports::ImportInfo>;
    let imports_slice: &[crate::imports::ImportInfo] = if added.is_empty() {
        &imports
    } else {
        let mut v = imports.to_vec();
        v.extend(added);
        extended_imports = v;
        analysis = doc.analysis_with_modules(stdlib, &extended_imports);
        &extended_imports
    };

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
        Some(imports_slice),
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

    // 4. Redeclaration (Warning), pointing at the first declaration. Duplicate
    // patterns and argument bindings have more specific diagnostics below;
    // don't also report them as generic redeclarations.
    let duplicate_binding_spans: std::collections::HashSet<crate::ast::Span> =
        crate::semantic_lints::duplicate_patterns(&doc.ast)
            .into_iter()
            .chain(crate::semantic_lints::duplicate_arguments(&doc.ast))
            .map(|(span, _)| span)
            .collect();
    for d in redeclaration(&analysis, doc, &duplicate_binding_spans) {
        diagnostics.push(d);
    }

    // 5. Unused binding (Hint, tagged UNNECESSARY).
    for d in unused_binding(&analysis, doc, stdlib, _root, workspace, open_docs) {
        diagnostics.push(d);
    }

    // Underscore-prefixed bindings are intentionally unused. If one is
    // referenced, report the use so the binding can be renamed instead.
    diagnostics.extend(underscore_binding_uses(&analysis, doc));

    // 6. Unresolved import (Error).
    for d in unresolved_import(doc, stdlib, _root) {
        diagnostics.push(d);
    }

    // 7. Redundant parentheses (Hint, tagged UNNECESSARY). See crate::parens.
    let paren_source = doc.text();
    for p in crate::parens::redundant_parens_with_source(&doc.ast, &paren_source) {
        let mut d = make_diag(
            doc,
            p.span,
            "redundant parentheses".to_string(),
            "mcld/redundant-parens",
        );
        d.tags = Some(vec![async_lsp::lsp_types::DiagnosticTag::UNNECESSARY]);
        diagnostics.push(d);
    }

    // Directives are a separate diagnostic layer: validate them first, then
    // filter ordinary lint results using the same target spans.  Keeping the
    // directive diagnostics out of the suppression pass ensures that a bad
    // `suppress` directive cannot hide its own error.
    let directive_set = crate::directives::collect(doc);
    diagnostics.retain(|diagnostic| {
        let Some(code) = diagnostic.code.as_ref().and_then(|code| match code {
            async_lsp::lsp_types::NumberOrString::String(code) => Some(code.as_str()),
            _ => None,
        }) else {
            return true;
        };
        let span = crate::ast::Span::new(
            doc.position_to_byte(diagnostic.range.start),
            doc.position_to_byte(diagnostic.range.end),
        );
        !directive_set.is_suppressed(code, span)
    });
    diagnostics.extend(directive_set.diagnostics().into_iter().map(|error| {
        make_diag_code(
            doc,
            error.span,
            DiagnosticSeverity::WARNING,
            error.message,
            error.code,
        )
    }));

    sort_diagnostics(&mut diagnostics);
    diagnostics
}

fn is_stdlib_document(doc: &Document, stdlib: &StdlibIndex) -> bool {
    let path = canonical_path(&doc.path);
    stdlib.modules.values().any(|module| {
        !module.path.is_empty() && canonical_path(std::path::Path::new(&module.path)) == path
    })
}

/// Physical-line width lint. Width is measured in Unicode scalar values, not
/// bytes, and line endings are excluded. The formatter uses the same 120-column
/// budget, including indentation.
fn line_width_diagnostics(doc: &Document) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for (index, line) in doc.rope.lines().enumerate() {
        let line_text = line.to_string();
        let content = line_text.trim_end_matches(['\n', '\r']);
        let width = content.chars().count();
        if width <= crate::formatting::DEFAULT_MAX_LINE_WIDTH {
            continue;
        }
        let start = doc.rope.line_to_byte(index);
        let end = start + content.len();
        out.push(make_diagnostic(
            doc,
            start..end,
            DiagnosticSeverity::WARNING,
            format!(
                "line is {width} characters long (maximum {})",
                crate::formatting::DEFAULT_MAX_LINE_WIDTH
            ),
            "mcld/line-too-long",
        ));
    }
    out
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
        "mcld/line-too-long" => DiagnosticSeverity::WARNING,
        "mcld/redeclaration" => DiagnosticSeverity::WARNING,
        "mcld/duplicate-argument" => DiagnosticSeverity::WARNING,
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
        "mcld/underscore-used" => DiagnosticSeverity::WARNING,
        "mcld/underscore-prefix-used" => DiagnosticSeverity::INFORMATION,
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
        range: doc.byte_range_to_lsp(range),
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
    duplicate_binding_spans: &std::collections::HashSet<crate::ast::Span>,
) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let mut seen: std::collections::HashSet<(usize, &str)> = std::collections::HashSet::new();
    for d in analysis.definitions() {
        // `_` is a wildcard/discard binding: repeated `let _ = ...` (notably
        // the unused-expression quickfix) is intentional, not a redeclaration.
        if d.is_builtin || d.name == "_" || duplicate_binding_spans.contains(&d.span) {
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
                                range: doc.byte_range_to_lsp(first.span.start..first.span.end),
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
// Uses of intentionally-unused underscore bindings
// ---------------------------------------------------------------------------

/// Report references to local bindings whose names mark them as intentionally
/// unused. Resolution through `Use::def_idx` is important here: a same-named
/// binding in a sibling or nested scope must not be blamed for this use.
fn underscore_binding_uses(analysis: &analysis::Analysis, doc: &Document) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for usage in analysis.uses() {
        let Some(def_idx) = usage.def_idx else {
            continue;
        };
        let Some(def) = analysis.definitions().get(def_idx) else {
            continue;
        };
        if def.is_builtin || !def.name.starts_with('_') {
            continue;
        }
        let (code, message) = if def.name == "_" {
            (
                "mcld/underscore-used",
                "binding '_' is used; rename the discard binding".to_string(),
            )
        } else {
            (
                "mcld/underscore-prefix-used",
                format!(
                    "underscore-prefixed binding '{}' is used; rename the binding",
                    def.name
                ),
            )
        };
        out.push(make_diag(doc, usage.span, message, code));
    }
    out
}

// ---------------------------------------------------------------------------
// Unused binding (resolution-based: no use resolves to this definition)
// ---------------------------------------------------------------------------

fn unused_binding(
    analysis: &analysis::Analysis,
    doc: &Document,
    stdlib: &StdlibIndex,
    root: &Option<PathBuf>,
    workspace: Option<&crate::workspace::WorkspaceIndex>,
    open_docs: &[(Url, SharedDoc)],
) -> Vec<Diagnostic> {
    let used = analysis.used_def_indices();
    let exported = crate::imports::exported_names(&doc.ast);
    let exported_spans: HashSet<crate::ast::Span> =
        exported.iter().map(|(_, span)| *span).collect();
    let mut candidate_names = HashSet::new();
    for (i, d) in analysis.definitions().iter().enumerate() {
        if !d.is_builtin
            && !d.name.starts_with('_')
            && !used.contains(&i)
            && exported_spans.contains(&d.span)
        {
            candidate_names.insert(d.name.clone());
        }
    }
    // Workspace parsing is only necessary when there is an exported binding
    // that could be used by another module.
    let external_uses = if candidate_names.is_empty() {
        HashSet::new()
    } else {
        collect_external_uses(doc, stdlib, root, workspace, open_docs, &candidate_names)
    };

    let mut out = Vec::new();
    for (i, d) in analysis.definitions().iter().enumerate() {
        if d.is_builtin || d.name.starts_with('_') {
            continue;
        }
        if !used.contains(&i) {
            if exported_spans.contains(&d.span) && external_uses.contains(&d.name) {
                continue;
            }
            let mut diag = make_diag(doc, d.span, format!("unused '{}'", d.name), "mcld/unused");
            diag.tags = Some(vec![async_lsp::lsp_types::DiagnosticTag::UNNECESSARY]);
            out.push(diag);
        }
    }
    out
}

/// Names of exported bindings in `current` that have an unshadowed use in
/// another module importing it. Both open buffers and indexed files are
/// considered, with open buffers winning over their on-disk counterparts.
fn collect_external_uses(
    current: &Document,
    stdlib: &StdlibIndex,
    root: &Option<PathBuf>,
    workspace: Option<&crate::workspace::WorkspaceIndex>,
    open_docs: &[(Url, SharedDoc)],
    wanted_names: &HashSet<String>,
) -> HashSet<String> {
    if workspace.is_none() && open_docs.is_empty() {
        return HashSet::new();
    }
    let current_path = canonical_path(&current.path);
    let mut roots = workspace
        .map(|workspace| workspace.roots())
        .unwrap_or_default();
    if roots.is_empty() {
        roots.extend(root.clone());
    }
    let mut seen = HashSet::new();
    seen.insert(current_path.clone());
    let mut out = HashSet::new();

    for (url, shared) in open_docs {
        // In particular, do not try to read the current document while its
        // write guard is held by the workspace-refresh notification path.
        if url == &current.url {
            continue;
        }
        let other = shared.read();
        if !seen.insert(canonical_path(&other.path)) {
            continue;
        }
        collect_external_uses_from_file(
            &other.path,
            &other.ast,
            &current_path,
            stdlib,
            &roots,
            wanted_names,
            &mut out,
        );
        if wanted_names.iter().all(|name| out.contains(name)) {
            return out;
        }
    }

    if let Some(workspace) = workspace {
        // Only inspect files that (per the reverse dependency map) actually
        // import the current module, instead of scanning every workspace file.
        for path in workspace.files_importing(&current_path) {
            if !seen.insert(canonical_path(&path)) {
                continue;
            }
            let Some(module) = crate::imports::module_with_source(&path) else {
                continue;
            };
            collect_external_uses_from_file(
                &path,
                module.ast.as_ref(),
                &current_path,
                stdlib,
                &roots,
                wanted_names,
                &mut out,
            );
            if wanted_names.iter().all(|name| out.contains(name)) {
                return out;
            }
        }
    }
    out
}

fn collect_external_uses_from_file(
    path: &Path,
    ast: &Ast,
    current_path: &Path,
    stdlib: &StdlibIndex,
    roots: &[PathBuf],
    wanted_names: &HashSet<String>,
    out: &mut HashSet<String>,
) {
    let imports = crate::imports::resolve_imports_with_roots(path, ast, stdlib, roots);
    let imports_current = imports.iter().any(|info| {
        info.path
            .as_deref()
            .is_some_and(|path| canonical_path(path) == current_path)
    });
    if !imports_current {
        return;
    }
    let other_analysis = analysis::analyze(ast, stdlib, &imports);
    for usage in other_analysis.uses() {
        if wanted_names.contains(&usage.name) && other_analysis.resolve_use(usage).is_none() {
            out.insert(usage.name.clone());
        }
    }
}

fn canonical_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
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
