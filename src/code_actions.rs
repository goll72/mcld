//! Code actions (quick fixes,.
//!
//! With a request context (`context.diagnostics` / `context.only`) the
//! produced fixes are keyed to the diagnostics at the cursor: the fix of
//! the diagnostic under the cursor is `is_preferred`, and each action
//! carries the diagnostic it resolves. Without a context (range-less
//! "source" requests) every candidate action in range is offered.

use std::collections::HashSet;

use crate::ast::*;
use crate::document::Document;
use crate::stdlib::StdlibIndex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    Quickfix,
    OrganizeImports,
}

impl ActionKind {
    fn lsp_kind(self) -> async_lsp::lsp_types::CodeActionKind {
        match self {
            Self::Quickfix => async_lsp::lsp_types::CodeActionKind::QUICKFIX,
            Self::OrganizeImports => async_lsp::lsp_types::CodeActionKind::SOURCE_ORGANIZE_IMPORTS,
        }
    }
}

pub struct Action {
    pub title: String,
    pub start: usize,
    pub end: usize,
    pub new_text: String,
    /// The lint code this action fixes (quickfixes only).
    pub code: Option<&'static str>,
    /// The diagnostic this action resolves, when produced for one.
    pub diagnostic: Option<async_lsp::lsp_types::Diagnostic>,
    /// Set for the fix of the diagnostic under the cursor.
    pub preferred: bool,
    /// What kind of code action this is (quickfix vs. whole-file source).
    pub kind: ActionKind,
    /// Byte span the action should be associated with for diagnostic
    /// matching. Defaults to the edit range when `None`; import insertions
    /// set it to the unknown-name use so the fix is keyed to that diagnostic
    /// even though the edit is at the top of the file.
    pub anchor: Option<crate::ast::Span>,
}

/// Request context for `compute_with`.
pub struct Context<'a> {
    pub diagnostics: &'a [async_lsp::lsp_types::Diagnostic],
    pub only: Option<&'a [async_lsp::lsp_types::CodeActionKind]>,
    /// Request range start (byte), used for `is_preferred`.
    pub cursor_byte: usize,
}

pub fn compute(doc: &Document, stdlib: &StdlibIndex) -> Vec<Action> {
    compute_with(doc, stdlib, None)
}

pub fn compute_with(doc: &Document, stdlib: &StdlibIndex, ctx: Option<&Context>) -> Vec<Action> {
    compute_with_roots(doc, stdlib, ctx, &[])
}

/// `compute_with` with the workspace file index available for user-module
/// import suggestions. When `workspace_paths` is empty, the document's own
/// directory is scanned as a fallback.
pub fn compute_with_roots(
    doc: &Document,
    stdlib: &StdlibIndex,
    ctx: Option<&Context>,
    workspace_paths: &[std::path::PathBuf],
) -> Vec<Action> {
    let imports = doc.imports(stdlib);
    let analysis = doc.analysis_with_modules(stdlib, imports.clone());
    let used: HashSet<&str> = analysis.uses().iter().map(|u| u.name.as_str()).collect();
    let mutated = mutated_names(&doc.ast);

    let mut out = Vec::new();

    // Remove unused explicit imports.
    let import_items: Vec<&Import> = doc
        .ast
        .items
        .iter()
        .filter_map(|item| match item {
            AstItem::Import(imp) => Some(imp),
            _ => None,
        })
        .collect();
    for imp in &import_items {
        let Some(info) = imports.iter().find(|info| info.module == imp.module) else {
            continue;
        };
        if crate::lints::explicit_import_used(info, &analysis) {
            continue;
        }
        let (start, end) = import_removal_range(doc, imp.span);
        out.push(Action {
            title: format!("remove unused import '{}'", imp.module),
            start,
            end,
            new_text: String::new(),
            code: Some("mcld/unused-import"),
            diagnostic: None,
            preferred: false,
            kind: ActionKind::Quickfix,
            anchor: Some(imp.span),
        });
    }

    // Unknown name that a stdlib symbol or a user-module export can satisfy:
    // insert the missing import at the top of the file.
    for u in analysis.uses() {
        if analysis.use_is_known(u) {
            continue;
        }
        let module = stdlib
            .symbol_module(&u.name)
            .map(str::to_string)
            .or_else(|| crate::imports::find_module_exporting(&doc.path, &u.name, workspace_paths));
        let Some(module) = module else {
            continue;
        };
        if import_items.iter().any(|imp| imp.module == module) {
            continue;
        }
        let insert = crate::imports::import_insert_byte(&doc.ast, &doc.text());
        out.push(Action {
            title: format!("add import '{module}'"),
            start: insert,
            end: insert,
            new_text: format!("import {module}\n"),
            code: Some("mcld/unknown-name"),
            diagnostic: None,
            preferred: false,
            kind: ActionKind::Quickfix,
            anchor: Some(u.span),
        });
    }

    // Sort and de-duplicate the leading import block.
    if let Some(action) = organize_imports_action(&import_items) {
        out.push(action);
    }

    // var binding that is never mutated -> let.
    collect_top_statements(&doc.ast.items, &mut |st| {
        if let Statement::Var(v) = st {
            let name = match &v.name {
                Pattern::Identifier { name, .. } => name.clone(),
                _ => return,
            };
            if !mutated.contains(&name) {
                out.push(Action {
                    title: "convert var to let".to_string(),
                    start: v.span.start,
                    end: v.span.start + 3,
                    new_text: "let".to_string(),
                    code: None,
                    diagnostic: None,
                    preferred: false,
                    kind: ActionKind::Quickfix,
                    anchor: None,
                });
            }
        }
    });

    // unused binding -> prefix with '_'.
    for d in analysis.definitions() {
        if d.is_builtin {
            continue;
        }
        if !used.contains(d.name.as_str()) && !d.name.starts_with('_') {
            out.push(Action {
                title: format!("prefix unused binding '{name}' with '_'", name = d.name),
                start: d.span.start,
                end: d.span.end,
                new_text: format!("_{}", d.name),
                code: Some("mcld/unused"),
                diagnostic: None,
                preferred: false,
                kind: ActionKind::Quickfix,
                anchor: None,
            });
        }
    }

    // lambda with a single return statement -> lambda + expression.
    crate::ast::for_each_expr(&doc.ast, &mut |e| {
        if let Expression::Lambda(l) = e {
            if let LambdaBody::Block(stmts) = &l.body {
                if stmts.len() == 1 {
                    if let Statement::Return(r) = &stmts[0] {
                        if let Some(text) = expr_source_text(&r.value, &doc.text()) {
                            let src = doc.text();
                            let start = l.span.start;
                            let brace = src[start..]
                                .find('{')
                                .map(|i| start + i)
                                .unwrap_or(l.span.end);
                            let args = src[l.span.start..brace].trim_end().to_string();
                            let new_text = format!("{args} {text}");
                            out.push(Action {
                                title: "convert to expression lambda".to_string(),
                                start: l.span.start,
                                end: l.span.end,
                                new_text,
                                code: None,
                                diagnostic: None,
                                preferred: false,
                                kind: ActionKind::Quickfix,
                                anchor: None,
                            });
                        }
                    }
                }
            }
        }
    });

    // block expression that only has dot statements -> list literal.
    crate::ast::for_each_expr(&doc.ast, &mut |e| {
        if let Expression::Block(b) = e {
            if b.body.iter().all(|st| matches!(st, Statement::Dot(_))) {
                let mut texts = Vec::new();
                let mut ok = true;
                for st in &b.body {
                    if let Statement::Dot(d) = st {
                        match expr_source_text(&d.value, &doc.text()) {
                            Some(t) => texts.push(t),
                            None => {
                                ok = false;
                                break;
                            }
                        }
                    }
                }
                if ok {
                    let new_text = format!("[{}]", texts.join(", "));
                    out.push(Action {
                        title: "convert to list literal".to_string(),
                        start: b.span.start,
                        end: b.span.end,
                        new_text,
                        code: None,
                        diagnostic: None,
                        preferred: false,
                        kind: ActionKind::Quickfix,
                        anchor: None,
                    });
                }
            }
        }
    });

    // redundant parentheses -> strip one layer.
    let paren_source = doc.text();
    for p in crate::parens::redundant_parens_with_source(&doc.ast, &paren_source) {
        let src = &paren_source;
        if let Some(inner) = src.get(p.span.start + 1..p.span.end.saturating_sub(1)) {
            out.push(Action {
                title: "remove redundant parentheses".to_string(),
                start: p.span.start,
                end: p.span.end,
                new_text: inner.trim().to_string(),
                code: Some("mcld/redundant-parens"),
                diagnostic: None,
                preferred: false,
                kind: ActionKind::Quickfix,
                anchor: None,
            });
        }
    }

    // Effect-less expression statement -> `let _ = <expr>` quickfix.
    crate::ast::walk_events(&doc.ast, &mut |ev| {
        if let WalkEvent::Stmt(st @ Statement::Expression(e)) = ev {
            if crate::semantic_lints::expression_has_no_effect(e) {
                out.push(Action {
                    title: "prefix unused expression with 'let _ ='".to_string(),
                    start: st.span().start,
                    end: st.span().start,
                    new_text: "let _ = ".to_string(),
                    code: Some("mcld/expression-unused"),
                    diagnostic: None,
                    preferred: false,
                    kind: ActionKind::Quickfix,
                    anchor: None,
                });
            }
        }
    });

    // Context-driven selection: key fixes to the diagnostics in the
    // request; `is_preferred` marks the fix of the diagnostic under the
    // cursor; `only` filters by action kind.
    let Some(ctx) = ctx else {
        return out;
    };

    let mut selected: Vec<Action> = Vec::new();
    for mut a in out {
        if !kind_allowed(a.kind, ctx.only) {
            continue;
        }
        if a.kind == ActionKind::OrganizeImports {
            // Source actions apply to the whole document, regardless of the
            // requested cursor/range.
            selected.push(a);
            continue;
        }
        // Quickfix: the action fixes a diagnostic with the same code whose
        // range overlaps the action's anchor (the edit range by default).
        let anchor = a.anchor.unwrap_or(crate::ast::Span::new(a.start, a.end));
        let matching = ctx
            .diagnostics
            .iter()
            .find(|d| {
                code_of(d) == a.code
                    && a.code.is_some()
                    && ranges_overlap(d.range, anchor.start, anchor.end, doc)
            })
            .cloned();
        if let Some(d) = matching {
            a.diagnostic = Some(d);
            selected.push(a);
            continue;
        }
        // Source action: keep the whole-document actions that overlap the
        // request range (no diagnostic attached).
        if !overlaps_range(a.start, a.end, ctx.cursor_byte) && ctx.cursor_byte != usize::MAX {
            continue;
        }
        selected.push(a);
    }
    // is_preferred: the first action whose diagnostic covers the cursor.
    for a in selected.iter_mut() {
        if let Some(d) = &a.diagnostic {
            if range_contains(d.range, ctx.cursor_byte, doc) {
                a.preferred = true;
                break;
            }
        }
    }
    selected
}

fn code_of(d: &async_lsp::lsp_types::Diagnostic) -> Option<&'static str> {
    match &d.code {
        Some(async_lsp::lsp_types::NumberOrString::String(s)) => match s.as_str() {
            "mcld/unknown-name" => Some("mcld/unknown-name"),
            "mcld/unused" => Some("mcld/unused"),
            "mcld/unused-import" => Some("mcld/unused-import"),
            "mcld/redundant-parens" => Some("mcld/redundant-parens"),
            "mcld/expression-unused" => Some("mcld/expression-unused"),
            _ => None,
        },
        _ => None,
    }
}

/// Whether an action of `kind` survives the request's `only` kind filter.
/// LSP kind filtering is hierarchical: `source` includes
/// `source.organizeImports`, while unrelated kinds (e.g. `refactor`) exclude
/// it.
fn kind_allowed(kind: ActionKind, only: Option<&[async_lsp::lsp_types::CodeActionKind]>) -> bool {
    let Some(only) = only else { return true };
    if only.is_empty() {
        return true;
    }
    let action = kind.lsp_kind();
    let action_str = action.as_str();
    only.iter().any(|requested| {
        let requested = requested.as_str();
        requested.is_empty()
            || action_str == requested
            || action_str
                .strip_prefix(requested)
                .is_some_and(|rest| rest.starts_with('.'))
    })
}

fn organize_imports_action(imports: &[&Import]) -> Option<Action> {
    if imports.is_empty() {
        return None;
    }
    let current: Vec<&str> = imports.iter().map(|i| i.module.as_str()).collect();
    let mut sorted = current.clone();
    sorted.sort_unstable();
    sorted.dedup();
    if current == sorted {
        return None;
    }
    let start = imports.iter().map(|i| i.span.start).min()?;
    let end = imports.iter().map(|i| i.span.end).max()?;
    let new_text = sorted
        .iter()
        .map(|module| format!("import {module}"))
        .collect::<Vec<_>>()
        .join("\n");
    Some(Action {
        title: "organize imports".to_string(),
        start,
        end,
        new_text,
        code: None,
        diagnostic: None,
        preferred: false,
        kind: ActionKind::OrganizeImports,
        anchor: None,
    })
}

/// Range to delete for removing an unused import: the whole line including
/// its terminating newline (and a trailing comment on that line), so the
/// quickfix does not leave behind an empty line or comment fragment.
fn import_removal_range(doc: &Document, span: crate::ast::Span) -> (usize, usize) {
    let text = doc.text();
    let bytes = text.as_bytes();
    let mut end = span.end;
    while end < bytes.len() && matches!(bytes[end], b' ' | b'\t' | b'\r') {
        end += 1;
    }
    if end < bytes.len() && bytes[end] == b'#' {
        while end < bytes.len() && bytes[end] != b'\n' {
            end += 1;
        }
    }
    if end < bytes.len() && bytes[end] == b'\n' {
        end += 1;
    }
    (span.start, end)
}

fn ranges_overlap(
    range: async_lsp::lsp_types::Range,
    start: usize,
    end: usize,
    doc: &Document,
) -> bool {
    let rs = crate::positions::position_to_byte(&doc.rope, range.start);
    let re = crate::positions::position_to_byte(&doc.rope, range.end);
    if start == end {
        // Insertion point overlaps a diagnostic that covers it.
        return rs <= start && start <= re;
    }
    start < re && rs < end
}

fn range_contains(range: async_lsp::lsp_types::Range, byte: usize, doc: &Document) -> bool {
    let rs = crate::positions::position_to_byte(&doc.rope, range.start);
    let re = crate::positions::position_to_byte(&doc.rope, range.end);
    rs <= byte && byte <= re
}

/// A source action overlaps the request when the request (a single byte at
/// the cursor, or anything when the range is unknown) intersects its span.
fn overlaps_range(start: usize, end: usize, cursor_byte: usize) -> bool {
    cursor_byte == usize::MAX || (start <= cursor_byte && cursor_byte <= end)
}

fn expr_source_text(e: &Expression, src: &str) -> Option<String> {
    // `Expression::span()` is total: one slice serves every kind, so
    // the "lambda with single return" and "block of dots → list" actions
    // now work on every expression kind.
    let span = e.span();
    src.get(span.start..span.end).map(|s| s.trim().to_string())
}

/// Get the set of mutated variable names in the AST.
pub fn mutated_names(ast: &Ast) -> HashSet<String> {
    let mut out = HashSet::new();
    collect_mutated(ast, &mut out);
    out
}

fn collect_top_statements(items: &[AstItem], f: &mut dyn FnMut(&Statement)) {
    for item in items {
        match item {
            AstItem::Statement(st) => f(st),
            AstItem::Slide(s) => {
                for st in &s.statements {
                    f(st);
                }
            }
            _ => {}
        }
    }
}

fn collect_mutated(ast: &Ast, out: &mut HashSet<String>) {
    for item in &ast.items {
        match item {
            AstItem::Statement(st) => collect_mutated_stmt(st, out),
            AstItem::Slide(s) => {
                for st in &s.statements {
                    collect_mutated_stmt(st, out);
                }
            }
            _ => {}
        }
    }
}

fn collect_mutated_stmt(st: &Statement, out: &mut HashSet<String>) {
    match st {
        Statement::Expression(e) => collect_mutated_expr(e, out),
        Statement::Let(l) => collect_mutated_expr(&l.value, out),
        Statement::Var(v) => collect_mutated_expr(&v.value, out),
        Statement::Mesh(m) => collect_mutated_expr(&m.value, out),
        Statement::Param(p) => collect_mutated_expr(&p.value, out),
        Statement::Print(p) => collect_mutated_expr(&p.value, out),
        Statement::Play(p) => collect_mutated_expr(&p.value, out),
        Statement::Return(r) => collect_mutated_expr(&r.value, out),
        Statement::Dot(d) => collect_mutated_expr(&d.value, out),
        Statement::If(If {
            then, else_branch, ..
        }) => {
            for st in then {
                collect_mutated_stmt(st, out);
            }
            if let Some(es) = else_branch {
                for st in es {
                    collect_mutated_stmt(st, out);
                }
            }
        }
        Statement::For(For { iterable, body, .. }) => {
            collect_mutated_expr(iterable, out);
            for st in body {
                collect_mutated_stmt(st, out);
            }
        }
        Statement::While(While { body, .. }) => {
            for st in body {
                collect_mutated_stmt(st, out);
            }
        }
        _ => {}
    }
}

/// Collect mutated variable names from an expression.
pub fn collect_mutated_expr(e: &Expression, out: &mut HashSet<String>) {
    match e {
        Expression::Assignment { lhs, .. } => {
            // Unwrap parentheses to find the actual target identifier
            let unwrapped_lhs = unparen(lhs);
            collect_mutated_ident(&unwrapped_lhs, out);
            // Also handle indirect assignment via subscript/access
            collect_mutated_base_of_access(&unwrapped_lhs, out);
        }
        Expression::Binary { lhs, rhs, .. } => {
            collect_mutated_expr(lhs, out);
            collect_mutated_expr(rhs, out);
        }
        Expression::Unary { operand, .. } => collect_mutated_expr(operand, out),
        Expression::Parenthesized { inner, .. } => collect_mutated_expr(inner, out),
        Expression::Call {
            function,
            arguments,
            ..
        } => {
            collect_mutated_expr(function, out);
            for a in arguments {
                collect_mutated_expr(&a.value, out);
            }
        }
        Expression::OperatorCall {
            operator,
            arguments,
            target,
            ..
        } => {
            collect_mutated_expr(operator, out);
            for a in arguments {
                collect_mutated_expr(&a.value, out);
            }
            collect_mutated_expr(target, out);
        }
        Expression::Subscript { base, index, .. } => {
            collect_mutated_expr(base, out);
            collect_mutated_expr(index, out);
        }
        Expression::Access { base, .. } => collect_mutated_expr(base, out),
        _ => {}
    }
}

/// Extract the base identifier from access/subscript expressions for mutation tracking.
/// e.g., `arr[i] = 5` -> `arr` is mutated; `obj.field = 5` -> `obj` is mutated.
fn collect_mutated_base_of_access(e: &Expression, out: &mut HashSet<String>) {
    match e {
        Expression::Subscript { base, .. } => collect_mutated_ident(base, out),
        Expression::Access { base, .. } => collect_mutated_ident(base, out),
        _ => {}
    }
}

fn collect_mutated_ident(e: &Expression, out: &mut HashSet<String>) {
    // Unwrap parentheses to find the actual identifier
    let e = unparen(e);
    if let Expression::Identifier(id) = e {
        if let crate::ast::IdentifierRef::Value(n) = &id.name {
            out.insert(n.clone());
        }
    }
}

/// Convert computed actions into LSP `CodeAction` objects.
pub fn to_lsp_actions(
    doc: &Document,
    actions: Vec<Action>,
) -> Vec<async_lsp::lsp_types::CodeActionOrCommand> {
    use async_lsp::lsp_types::{CodeAction, TextEdit, WorkspaceEdit};
    actions
        .into_iter()
        .map(|a| {
            let range = crate::positions::byte_range_to_lsp(&doc.rope, a.start..a.end);
            let edit = TextEdit {
                range,
                new_text: a.new_text,
            };
            let mut changes = std::collections::HashMap::new();
            changes.insert(doc.url.clone(), vec![edit]);
            let edit = WorkspaceEdit {
                changes: Some(changes),
                document_changes: None,
                change_annotations: None,
            };
            let action = CodeAction {
                title: a.title,
                edit: Some(edit),
                command: None,
                is_preferred: if a.preferred { Some(true) } else { None },
                disabled: None,
                data: None,
                kind: Some(a.kind.lsp_kind()),
                diagnostics: a.diagnostic.map(|d| vec![d]),
            };
            async_lsp::lsp_types::CodeActionOrCommand::CodeAction(action)
        })
        .collect()
}
