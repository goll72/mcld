//! Statement/expression lints aligned with the reference compiler and the
//! documented language semantics:
//! - `param` declarations disallowed in user libraries;
//! - duplicate identifiers in one destructuring pattern;
//! - effect-less expression statements (`expression unused` warning);
//! - stateful values returned from lambdas/blocks or inline lambdas;
//! - stateful placement/storage rules and `$param` references;
//! - destructuring validation (nested patterns and literal-list arity);
//! - parallel animation branches animating the same leader;
//! - unreachable statements after `return`/`break`/`continue`;
//! - free lvalue (`&x`) references in lambda default values;
//! - assignment targets that are not assignable.
//!
//! Syntax-restricted placements (`break`/`continue`/`return`/`play` and
//! nested `param`) are handled by the parser as syntax errors; see
//! `parse::syntax_errors`.

use std::collections::{HashMap, HashSet};

use async_lsp::lsp_types::{Diagnostic, DiagnosticSeverity, DiagnosticTag};

use crate::analysis::{Analysis, DefKind};
use crate::ast::*;
use crate::document::Document;
use crate::lints::make_diag_code;

const PARAM_CONTEXT: &str = "mcld/param-context";
const DUPLICATE_PATTERN: &str = "mcld/duplicate-pattern";
const DUPLICATE_ARGUMENT: &str = "mcld/duplicate-argument";
const EXPRESSION_UNUSED: &str = "mcld/expression-unused";
const STATEFUL_RETURN: &str = "mcld/stateful-return";
const STATEFUL_STORAGE: &str = "mcld/stateful-storage";
const STATEFUL_PLACEMENT: &str = "mcld/stateful-placement";
const STATEFUL_REFERENCE: &str = "mcld/stateful-reference";
const DEFAULT_LVALUE_REF: &str = "mcld/default-lvalue-ref";
const ASSIGN_TARGET: &str = "mcld/assign-target";
const DESTRUCTURING: &str = "mcld/destructuring";
const PARALLEL_LEADER: &str = "mcld/parallel-leader";
const UNREACHABLE: &str = "mcld/unreachable";
const UNKNOWN_ATTRIBUTE: &str = "mcld/unknown-attribute";
const CONSTANT_CONDITION: &str = "mcld/constant-condition";

/// A duplicate identifier within one destructuring pattern. The span is the
/// duplicate occurrence (the second or later one).
pub fn duplicate_patterns(ast: &Ast) -> Vec<(Span, String)> {
    let mut out = Vec::new();
    crate::ast::walk_events(ast, &mut |ev| {
        if let WalkEvent::Stmt(st) = ev {
            let pattern = match st {
                Statement::Let(l) => Some(&l.name),
                Statement::Var(v) => Some(&v.name),
                Statement::For(f) => Some(&f.pattern),
                _ => None,
            };
            if let Some(p) = pattern {
                let mut seen = HashSet::new();
                collect_duplicates(p, &mut seen, &mut out);
            }
        }
    });
    out
}

/// A duplicate binding in one lambda or operator argument list. The span is
/// the duplicate occurrence (the second or later one). Repeated `_` bindings
/// are intentional discard parameters and are not diagnosed.
pub fn duplicate_arguments(ast: &Ast) -> Vec<(Span, String)> {
    let mut out = Vec::new();
    crate::ast::walk_events(ast, &mut |ev| {
        if let WalkEvent::Expr(Expression::Lambda(lambda)) = ev {
            let mut seen = HashSet::new();
            for arg in &lambda.args {
                if arg.name == "_" {
                    continue;
                }
                if !seen.insert(arg.name.as_str()) {
                    out.push((arg.name_span.unwrap_or(arg.span), arg.name.clone()));
                }
            }
        }
    });
    out
}

fn collect_duplicates(
    pattern: &Pattern,
    seen: &mut HashSet<String>,
    out: &mut Vec<(Span, String)>,
) {
    match pattern {
        Pattern::Identifier { span, name } => {
            if !seen.insert(name.clone()) {
                out.push((*span, name.clone()));
            }
        }
        Pattern::List { items, .. } => {
            for item in items {
                collect_duplicates(item, seen, out);
            }
        }
    }
}

pub fn compute(ast: &Ast, doc: &Document, analysis: &Analysis) -> Vec<Diagnostic> {
    let mut out = Vec::new();

    for (span, name) in duplicate_patterns(ast) {
        out.push(make_diag_code(
            doc,
            span,
            DiagnosticSeverity::ERROR,
            format!("duplicate binding pattern identifier '{name}'"),
            DUPLICATE_PATTERN,
        ));
    }

    for (span, name) in duplicate_arguments(ast) {
        out.push(make_diag_code(
            doc,
            span,
            DiagnosticSeverity::WARNING,
            format!("duplicate argument binding '{name}'"),
            DUPLICATE_ARGUMENT,
        ));
    }

    if crate::lints::is_library_file(&doc.path) {
        crate::ast::walk_events(ast, &mut |ev| {
            if let WalkEvent::Stmt(Statement::Param(p)) = ev {
                out.push(make_diag_code(
                    doc,
                    p.span,
                    DiagnosticSeverity::ERROR,
                    "'param' declarations are not allowed in user libraries".to_string(),
                    PARAM_CONTEXT,
                ));
            }
        });
    }

    // Stateful return checks, inline-lambda statefulness, and default-value
    // lvalue references (all lambda/return forms).
    crate::ast::walk_events(ast, &mut |ev| match ev {
        WalkEvent::Stmt(Statement::Return(r)) => {
            if is_stateful(&r.value) {
                out.push(make_diag_code(
                    doc,
                    r.span,
                    DiagnosticSeverity::ERROR,
                    "cannot return a stateful value".to_string(),
                    STATEFUL_RETURN,
                ));
            }
        }
        WalkEvent::Expr(Expression::Lambda(l)) => {
            if let LambdaBody::Inline(inner) = &l.body {
                if is_stateful(inner) {
                    out.push(make_diag_code(
                        doc,
                        l.span,
                        DiagnosticSeverity::ERROR,
                        "cannot return a stateful value from an inline lambda".to_string(),
                        STATEFUL_RETURN,
                    ));
                }
            }
            for arg in &l.args {
                if let Some(default) = &arg.default {
                    let mut refs = FreeLvalueRefCollector::new(HashSet::new());
                    refs.visit_expr(default);
                    let span = arg.default_span.unwrap_or_else(|| default.span());
                    for name in refs.refs {
                        out.push(make_diag_code(
                            doc,
                            span,
                            DiagnosticSeverity::ERROR,
                            format!(
                                "default value for '{}' cannot take a lvalue reference to '{}'",
                                arg.name, name
                            ),
                            DEFAULT_LVALUE_REF,
                        ));
                    }
                }
            }
        }
        _ => {}
    });

    // Effect-less expression statements -> warning, matching the compiler's
    // `expression unused` warning (the compiler suggests `let _ =` as a fix).
    crate::ast::walk_events(ast, &mut |ev| {
        if let WalkEvent::Stmt(st @ Statement::Expression(e)) = ev {
            if !expression_has_effect(e) {
                let mut diag = make_diag_code(
                    doc,
                    st.span(),
                    DiagnosticSeverity::WARNING,
                    "expression unused".to_string(),
                    EXPRESSION_UNUSED,
                );
                diag.tags = Some(vec![DiagnosticTag::UNNECESSARY]);
                out.push(diag);
            }
        }
    });

    // Stateful placement/storage and `$` reference checks.
    check_stateful(ast, doc, analysis, &mut out);

    // Destructuring validation: nested patterns and literal-list arity.
    check_destructuring(ast, doc, &mut out);

    // Parallel animation branches mutating/animating the same leader.
    check_parallel_animations(ast, doc, analysis, &mut out);

    // Statements after an unconditional return/break/continue.
    check_unreachable(ast, doc, &mut out);

    // Unknown member/attribute access against known call labels.
    check_unknown_attributes(ast, doc, analysis, &mut out);

    // Statically constant `if`/`while` conditions.
    check_constant_conditions(ast, doc, &mut out);

    out
}

// ---------------------------------------------------------------------------
// Stateful placement/storage rules and `$param` references
// ---------------------------------------------------------------------------

fn check_stateful(ast: &Ast, doc: &Document, analysis: &Analysis, out: &mut Vec<Diagnostic>) {
    // `$name` (outside `&` / plain identifier positions) must resolve to a
    // param; params are the only leader kind usable with `$`.
    crate::ast::for_each_expr(ast, &mut |e| {
        if let Expression::Identifier(id) = e {
            if let IdentifierRef::Stateful(name) = &id.name {
                if let Some(def) = analysis.resolve(name, id.span.start) {
                    if def.kind != DefKind::Param {
                        out.push(make_diag_code(
                            doc,
                            id.span,
                            DiagnosticSeverity::ERROR,
                            format!(
                                "stateful reference '${name}' can only target a param variable"
                            ),
                            STATEFUL_REFERENCE,
                        ));
                    }
                }
            }
        }
    });

    let mut checker = StatefulChecker { analysis, doc, out };
    checker.check_items(&ast.items);
}

struct StatefulChecker<'a> {
    analysis: &'a Analysis,
    doc: &'a Document,
    out: &'a mut Vec<Diagnostic>,
}

impl StatefulChecker<'_> {
    fn emit(&mut self, code: &str, span: Span, message: &str) {
        self.out.push(make_diag_code(
            self.doc,
            span,
            DiagnosticSeverity::ERROR,
            message.to_string(),
            code,
        ));
    }

    fn check_items(&mut self, items: &[AstItem]) {
        for item in items {
            match item {
                AstItem::Import(_) => {}
                AstItem::Statement(st) => self.check_stmt(st),
                AstItem::Slide(s) => self.check_stmts(&s.statements),
            }
        }
    }

    fn check_stmts(&mut self, stmts: &[Statement]) {
        for st in stmts {
            self.check_stmt(st);
        }
    }

    fn check_stmt(&mut self, st: &Statement) {
        match st {
            Statement::Import(_) | Statement::Break(_) | Statement::Continue(_) => {}
            Statement::Let(l) => {
                if is_stateful(&l.value) {
                    self.emit(
                        STATEFUL_STORAGE,
                        l.value.span(),
                        "illegal assignment of stateful value. Stateful values must only be assigned to meshes",
                    );
                    self.visit_expr(&l.value, true, true);
                } else {
                    self.visit_expr(&l.value, false, false);
                }
            }
            Statement::Var(v) => {
                if is_stateful(&v.value) {
                    self.emit(
                        STATEFUL_STORAGE,
                        v.value.span(),
                        "illegal assignment of stateful value. Stateful values must only be assigned to meshes",
                    );
                    self.visit_expr(&v.value, true, true);
                } else {
                    self.visit_expr(&v.value, false, false);
                }
            }
            Statement::Param(p) => {
                if is_stateful(&p.value) {
                    self.emit(
                        STATEFUL_STORAGE,
                        p.value.span(),
                        "stateful values can only be assigned to mesh variables",
                    );
                    self.visit_expr(&p.value, true, true);
                } else {
                    self.visit_expr(&p.value, false, false);
                }
            }
            Statement::Mesh(m) => {
                let allowed = is_stateful(&m.value)
                    && matches!(
                        unparen(&m.value),
                        Expression::Call { .. } | Expression::OperatorCall { .. }
                    );
                if is_stateful(&m.value) && !allowed {
                    self.emit(
                        STATEFUL_PLACEMENT,
                        m.value.span(),
                        "stateful values must be part of a function or operator call assigned to a mesh",
                    );
                    self.visit_expr(&m.value, false, true);
                } else {
                    self.visit_expr(&m.value, allowed, false);
                }
            }
            Statement::Print(p) => self.check_disallowed_value(&p.value),
            Statement::Play(p) => self.check_disallowed_value(&p.value),
            Statement::Dot(d) => self.check_disallowed_value(&d.value),
            Statement::Return(r) => {
                // Returned stateful values already get a dedicated diagnostic.
                self.visit_expr(&r.value, true, true);
            }
            Statement::Expression(e) => self.visit_expr(e, false, false),
            Statement::If(i) => {
                self.visit_expr(&i.condition, false, false);
                self.check_stmts(&i.then);
                if let Some(else_branch) = &i.else_branch {
                    self.check_stmts(else_branch);
                }
            }
            Statement::For(f) => {
                self.visit_expr(&f.iterable, false, false);
                self.check_stmts(&f.body);
            }
            Statement::While(w) => {
                self.visit_expr(&w.condition, false, false);
                self.check_stmts(&w.body);
            }
        }
    }

    fn check_disallowed_value(&mut self, value: &Expression) {
        if is_stateful(value) {
            self.emit(
                STATEFUL_PLACEMENT,
                value.span(),
                "stateful values must be part of a function or operator call assigned to a mesh",
            );
            self.visit_expr(value, false, true);
        } else {
            self.visit_expr(value, false, false);
        }
    }

    /// Visit an expression. `allow_stateful` means a stateful value is valid
    /// in this position (inside a valid mesh call/operator call). `reported`
    /// suppresses duplicate placement diagnostics for already-reported
    /// stateful subexpressions while still descending into lambda/block/anim
    /// bodies and assignment targets.
    fn visit_expr(&mut self, e: &Expression, allow_stateful: bool, reported: bool) {
        match e {
            Expression::Parenthesized { inner, .. } => {
                self.visit_expr(inner, allow_stateful, reported);
            }
            Expression::Identifier(_) => {
                if !allow_stateful && !reported && is_stateful(e) {
                    self.emit(
                        STATEFUL_PLACEMENT,
                        e.span(),
                        "stateful values must be part of a function or operator call assigned to a mesh",
                    );
                }
            }
            Expression::Literal(l) => {
                let mut reported_here = reported;
                if !allow_stateful && !reported && is_stateful(e) {
                    self.emit(
                        STATEFUL_PLACEMENT,
                        e.span(),
                        "stateful values must be part of a function or operator call assigned to a mesh",
                    );
                    reported_here = true;
                }
                match l {
                    Literal::List { items, .. } => {
                        for item in items {
                            self.visit_expr(item, allow_stateful, reported_here);
                        }
                    }
                    Literal::Map { entries, .. } => {
                        for (k, v) in entries {
                            self.visit_expr(k, allow_stateful, reported_here);
                            self.visit_expr(v, allow_stateful, reported_here);
                        }
                    }
                    _ => {}
                }
            }
            Expression::Lambda(l) => {
                for arg in &l.args {
                    if let Some(default) = &arg.default {
                        self.visit_expr(default, false, false);
                    }
                }
                match &l.body {
                    LambdaBody::Inline(inner) => {
                        // Stateful inline returns have their own diagnostic.
                        self.visit_expr(inner, true, true);
                    }
                    LambdaBody::Block(stmts) => self.check_stmts(stmts),
                }
            }
            Expression::Operator(inner) => self.visit_expr(inner, allow_stateful, reported),
            Expression::Block(b) => self.check_stmts(&b.body),
            Expression::Anim(a) => self.check_stmts(&a.body),
            Expression::Binary { lhs, rhs, .. } => {
                let mut reported_here = reported;
                if !allow_stateful && !reported && is_stateful(e) {
                    self.emit(
                        STATEFUL_PLACEMENT,
                        e.span(),
                        "stateful values must be part of a function or operator call assigned to a mesh",
                    );
                    reported_here = true;
                }
                self.visit_expr(lhs, allow_stateful, reported_here);
                self.visit_expr(rhs, allow_stateful, reported_here);
            }
            Expression::Assignment { lhs, rhs, .. } => {
                if is_stateful(rhs) {
                    if assignment_target_is_mesh(lhs, self.analysis) {
                        self.visit_expr(lhs, false, true);
                        self.visit_expr(rhs, true, true);
                    } else {
                        if !reported {
                            self.emit(
                                STATEFUL_STORAGE,
                                rhs.span(),
                                "illegal assignment of stateful value. Stateful values must only be assigned to meshes",
                            );
                        }
                        self.visit_expr(lhs, false, true);
                        self.visit_expr(rhs, false, true);
                    }
                } else {
                    self.visit_expr(lhs, false, true);
                    self.visit_expr(rhs, false, reported);
                }
            }
            Expression::Unary { operand, .. } => {
                let mut reported_here = reported;
                if !allow_stateful && !reported && is_stateful(e) {
                    self.emit(
                        STATEFUL_PLACEMENT,
                        e.span(),
                        "stateful values must be part of a function or operator call assigned to a mesh",
                    );
                    reported_here = true;
                }
                self.visit_expr(operand, allow_stateful, reported_here);
            }
            Expression::Subscript { base, index, .. } => {
                let mut reported_here = reported;
                if !allow_stateful && !reported && is_stateful(e) {
                    self.emit(
                        STATEFUL_PLACEMENT,
                        e.span(),
                        "stateful values must be part of a function or operator call assigned to a mesh",
                    );
                    reported_here = true;
                }
                self.visit_expr(base, allow_stateful, reported_here);
                self.visit_expr(index, allow_stateful, reported_here);
            }
            Expression::Access { base, .. } => {
                let mut reported_here = reported;
                if !allow_stateful && !reported && is_stateful(e) {
                    self.emit(
                        STATEFUL_PLACEMENT,
                        e.span(),
                        "stateful values must be part of a function or operator call assigned to a mesh",
                    );
                    reported_here = true;
                }
                self.visit_expr(base, allow_stateful, reported_here);
            }
            Expression::Call {
                function,
                arguments,
                ..
            } => {
                let mut reported_here = reported;
                if !allow_stateful && !reported && is_stateful(e) {
                    self.emit(
                        STATEFUL_PLACEMENT,
                        e.span(),
                        "stateful values must be part of a function or operator call assigned to a mesh",
                    );
                    reported_here = true;
                }
                let child_allow = allow_stateful;
                self.visit_expr(function, child_allow, reported_here);
                for arg in arguments {
                    self.visit_expr(&arg.value, child_allow, reported_here);
                }
            }
            Expression::OperatorCall {
                operator,
                arguments,
                target,
                ..
            } => {
                let mut reported_here = reported;
                if !allow_stateful && !reported && is_stateful(e) {
                    self.emit(
                        STATEFUL_PLACEMENT,
                        e.span(),
                        "stateful values must be part of a function or operator call assigned to a mesh",
                    );
                    reported_here = true;
                }
                let child_allow = allow_stateful;
                self.visit_expr(operator, child_allow, reported_here);
                for arg in arguments {
                    self.visit_expr(&arg.value, child_allow, reported_here);
                }
                self.visit_expr(target, child_allow, reported_here);
            }
        }
    }
}

fn assignment_target_is_mesh(lhs: &Expression, analysis: &Analysis) -> bool {
    fn base_identifier(e: &Expression) -> Option<&IdentifierExpr> {
        match unparen(e) {
            Expression::Identifier(id) => Some(id),
            Expression::Subscript { base, .. } => base_identifier(base),
            Expression::Access { base, .. } => base_identifier(base),
            _ => None,
        }
    }
    let Some(id) = base_identifier(lhs) else {
        return false;
    };
    let name = match &id.name {
        IdentifierRef::Value(n) | IdentifierRef::Reference(n) | IdentifierRef::Stateful(n) => n,
    };
    analysis
        .resolve(name, id.span.start)
        .is_some_and(|d| d.kind == DefKind::Mesh)
}

// ---------------------------------------------------------------------------
// Destructuring validation
// ---------------------------------------------------------------------------

fn check_destructuring(ast: &Ast, doc: &Document, out: &mut Vec<Diagnostic>) {
    // Nested binding patterns are not supported by the reference parser.
    crate::ast::walk_events(ast, &mut |ev| {
        if let WalkEvent::Stmt(st) = ev {
            let pattern = match st {
                Statement::Let(l) => Some(&l.name),
                Statement::Var(v) => Some(&v.name),
                Statement::For(f) => Some(&f.pattern),
                _ => None,
            };
            if let Some(p) = pattern {
                check_nested_pattern(p, 0, doc, out);
            }
        }
    });

    // Binding arity against literal-list initializers and enumerate/literal
    // for-loop iterables.
    crate::ast::walk_events(ast, &mut |ev| {
        if let WalkEvent::Stmt(st) = ev {
            match st {
                Statement::Let(l) => {
                    check_pattern_arity(&l.name, &l.value, pattern_span(&l.name), doc, out);
                }
                Statement::Var(v) => {
                    check_pattern_arity(&v.name, &v.value, pattern_span(&v.name), doc, out);
                }
                Statement::For(f) => {
                    check_for_arity(&f.pattern, &f.iterable, doc, out);
                }
                _ => {}
            }
        }
    });

    // Destructuring assignment: compare literal-list LHS and literal-list RHS
    // recursively (nested literal-list assignment targets are valid).
    crate::ast::for_each_expr(ast, &mut |e| {
        if let Expression::Assignment { lhs, rhs, .. } = e {
            if let (
                Expression::Literal(Literal::List {
                    items: lhs_items, ..
                }),
                Expression::Literal(Literal::List {
                    items: rhs_items, ..
                }),
            ) = (unparen(lhs), unparen(rhs))
            {
                compare_destructuring_lists(lhs_items, lhs.span(), rhs_items, doc, out);
            }
        }
    });
}

fn check_nested_pattern(
    pattern: &Pattern,
    depth: usize,
    doc: &Document,
    out: &mut Vec<Diagnostic>,
) {
    if let Pattern::List { span, items } = pattern {
        if depth > 0 {
            out.push(make_diag_code(
                doc,
                *span,
                DiagnosticSeverity::ERROR,
                "nested destructuring patterns are not supported".to_string(),
                DESTRUCTURING,
            ));
        }
        for item in items {
            check_nested_pattern(item, depth + 1, doc, out);
        }
    }
}

fn check_pattern_arity(
    pattern: &Pattern,
    value: &Expression,
    pattern_span: Span,
    doc: &Document,
    out: &mut Vec<Diagnostic>,
) {
    let Pattern::List { items, .. } = pattern else {
        return;
    };
    if let Expression::Literal(Literal::List {
        items: rhs_items, ..
    }) = unparen(value)
    {
        if items.len() != rhs_items.len() {
            out.push(make_diag_code(
                doc,
                pattern_span,
                DiagnosticSeverity::ERROR,
                format!(
                    "list destructuring assignment error: cannot assign {} values into a list of length {}",
                    rhs_items.len(),
                    items.len()
                ),
                DESTRUCTURING,
            ));
        }
    }
}

fn check_for_arity(
    pattern: &Pattern,
    iterable: &Expression,
    doc: &Document,
    out: &mut Vec<Diagnostic>,
) {
    let Pattern::List { items, .. } = pattern else {
        return;
    };
    let lhs_len = items.len();
    let mismatch = match unparen(iterable) {
        Expression::Call { function, .. } => {
            let is_enumerate = matches!(
                unparen(function),
                Expression::Identifier(IdentifierExpr {
                    name: IdentifierRef::Value(name),
                    ..
                }) if name == "enumerate"
            );
            if is_enumerate && lhs_len != 2 {
                Some(2usize)
            } else {
                None
            }
        }
        Expression::Literal(Literal::List {
            items: elements, ..
        }) => elements.iter().find_map(|element| match unparen(element) {
            Expression::Literal(Literal::List {
                items: element_items,
                ..
            }) if element_items.len() != lhs_len => Some(element_items.len()),
            _ => None,
        }),
        _ => None,
    };
    if let Some(rhs_len) = mismatch {
        out.push(make_diag_code(
            doc,
            pattern_span(pattern),
            DiagnosticSeverity::ERROR,
            format!(
                "list destructuring assignment error: cannot assign {rhs_len} values into a list of length {lhs_len}"
            ),
            DESTRUCTURING,
        ));
    }
}

fn pattern_span(pattern: &Pattern) -> Span {
    match pattern {
        Pattern::Identifier { span, .. } | Pattern::List { span, .. } => *span,
    }
}

fn compare_destructuring_lists(
    lhs_items: &[Expression],
    lhs_span: Span,
    rhs_items: &[Expression],
    doc: &Document,
    out: &mut Vec<Diagnostic>,
) {
    if lhs_items.len() != rhs_items.len() {
        out.push(make_diag_code(
            doc,
            lhs_span,
            DiagnosticSeverity::ERROR,
            format!(
                "list destructuring assignment error: cannot assign {} values into a list of length {}",
                rhs_items.len(),
                lhs_items.len()
            ),
            DESTRUCTURING,
        ));
        return;
    }
    for (lhs, rhs) in lhs_items.iter().zip(rhs_items.iter()) {
        if let (
            Expression::Literal(Literal::List {
                items: lhs_inner, ..
            }),
            Expression::Literal(Literal::List {
                items: rhs_inner, ..
            }),
        ) = (unparen(lhs), unparen(rhs))
        {
            compare_destructuring_lists(lhs_inner, lhs.span(), rhs_inner, doc, out);
        }
    }
}

// ---------------------------------------------------------------------------
// Parallel animation leader conflicts
// ---------------------------------------------------------------------------

fn check_parallel_animations(
    ast: &Ast,
    doc: &Document,
    analysis: &Analysis,
    out: &mut Vec<Diagnostic>,
) {
    // Map binding-name definition span starts to their initializer expression,
    // so an animation branch referring to `let move = anim { ... }` can be
    // resolved back to its body.
    let mut initializers: HashMap<usize, &Expression> = HashMap::new();
    crate::ast::walk_events(ast, &mut |ev| {
        if let WalkEvent::Stmt(Statement::Let(l)) = ev {
            if let Pattern::Identifier { span, .. } = &l.name {
                initializers.insert(span.start, &l.value);
            }
        }
    });

    crate::ast::walk_events(ast, &mut |ev| {
        let WalkEvent::Stmt(Statement::Play(p)) = ev else {
            return;
        };
        let Expression::Literal(Literal::List { items, .. }) = unparen(&p.value) else {
            return;
        };
        if items.len() < 2 {
            return;
        }
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut reported: HashSet<String> = HashSet::new();
        for (index, branch) in items.iter().enumerate() {
            let mut leaders = HashSet::new();
            let mut visiting = HashSet::new();
            collect_branch_leaders(branch, analysis, &initializers, &mut leaders, &mut visiting);
            for leader in leaders {
                if let Some(earlier) = seen.get(&leader) {
                    if *earlier != index && reported.insert(leader.clone()) {
                        out.push(make_diag_code(
                            doc,
                            branch.span(),
                            DiagnosticSeverity::ERROR,
                            format!(
                                "parallel animation branches cannot animate the same leader '{leader}'"
                            ),
                            PARALLEL_LEADER,
                        ));
                    }
                } else {
                    seen.insert(leader, index);
                }
            }
        }
    });
}

fn collect_branch_leaders(
    expr: &Expression,
    analysis: &Analysis,
    initializers: &HashMap<usize, &Expression>,
    leaders: &mut HashSet<String>,
    visiting: &mut HashSet<usize>,
) {
    match unparen(expr) {
        Expression::Literal(Literal::List { items, .. }) => {
            for item in items {
                collect_branch_leaders(item, analysis, initializers, leaders, visiting);
            }
        }
        Expression::Anim(a) => {
            collect_statement_leaders(&a.body, analysis, initializers, leaders, visiting)
        }
        Expression::Block(b) => {
            collect_statement_leaders(&b.body, analysis, initializers, leaders, visiting)
        }
        Expression::Identifier(id) => {
            if let IdentifierRef::Value(name) = &id.name {
                if let Some(def) = analysis.resolve(name, id.span.start) {
                    if visiting.insert(def.span.start) {
                        if let Some(value) = initializers.get(&def.span.start) {
                            collect_branch_leaders(
                                value,
                                analysis,
                                initializers,
                                leaders,
                                visiting,
                            );
                        }
                        visiting.remove(&def.span.start);
                    }
                }
            }
        }
        Expression::Lambda(l) => match &l.body {
            LambdaBody::Inline(inner) => {
                collect_branch_leaders(inner, analysis, initializers, leaders, visiting)
            }
            LambdaBody::Block(stmts) => {
                if let Some(returned) = find_returned_anim(stmts) {
                    collect_branch_leaders(returned, analysis, initializers, leaders, visiting);
                }
            }
        },
        _ => {}
    }
}

fn find_returned_anim(stmts: &[Statement]) -> Option<&Expression> {
    stmts.iter().find_map(|st| match st {
        Statement::Return(r) if matches!(unparen(&r.value), Expression::Anim(_)) => {
            Some(r.value.as_ref())
        }
        _ => None,
    })
}

fn collect_statement_leaders(
    stmts: &[Statement],
    analysis: &Analysis,
    initializers: &HashMap<usize, &Expression>,
    leaders: &mut HashSet<String>,
    visiting: &mut HashSet<usize>,
) {
    for st in stmts {
        match st {
            Statement::Import(_) | Statement::Break(_) | Statement::Continue(_) => {}
            Statement::Let(l) => {
                collect_expr_leaders(&l.value, analysis, initializers, leaders, visiting)
            }
            Statement::Var(v) => {
                collect_expr_leaders(&v.value, analysis, initializers, leaders, visiting)
            }
            Statement::Mesh(m) => {
                collect_expr_leaders(&m.value, analysis, initializers, leaders, visiting)
            }
            Statement::Param(p) => {
                collect_expr_leaders(&p.value, analysis, initializers, leaders, visiting)
            }
            Statement::Print(p) => {
                collect_expr_leaders(&p.value, analysis, initializers, leaders, visiting)
            }
            Statement::Play(p) => {
                collect_expr_leaders(&p.value, analysis, initializers, leaders, visiting);
                collect_leader_refs(&p.value, analysis, leaders, visiting);
            }
            Statement::Return(r) => {
                collect_expr_leaders(&r.value, analysis, initializers, leaders, visiting)
            }
            Statement::Dot(d) => {
                collect_expr_leaders(&d.value, analysis, initializers, leaders, visiting)
            }
            Statement::Expression(e) => {
                collect_expr_leaders(e, analysis, initializers, leaders, visiting)
            }
            Statement::If(i) => {
                collect_expr_leaders(&i.condition, analysis, initializers, leaders, visiting);
                collect_statement_leaders(&i.then, analysis, initializers, leaders, visiting);
                if let Some(else_branch) = &i.else_branch {
                    collect_statement_leaders(
                        else_branch,
                        analysis,
                        initializers,
                        leaders,
                        visiting,
                    );
                }
            }
            Statement::For(f) => {
                collect_expr_leaders(&f.iterable, analysis, initializers, leaders, visiting);
                collect_statement_leaders(&f.body, analysis, initializers, leaders, visiting);
            }
            Statement::While(w) => {
                collect_expr_leaders(&w.condition, analysis, initializers, leaders, visiting);
                collect_statement_leaders(&w.body, analysis, initializers, leaders, visiting);
            }
        }
    }
}

fn collect_leader_refs(
    expr: &Expression,
    analysis: &Analysis,
    leaders: &mut HashSet<String>,
    visiting: &mut HashSet<usize>,
) {
    crate::ast::walk_events(
        &Ast {
            items: vec![AstItem::Statement(Statement::Expression(Box::new(
                expr.clone(),
            )))],
        },
        &mut |ev| {
            if let WalkEvent::Expr(Expression::Identifier(id)) = ev {
                if let IdentifierRef::Reference(name) = &id.name {
                    if let Some(def) = analysis.resolve(name, id.span.start) {
                        if matches!(def.kind, DefKind::Mesh | DefKind::Param)
                            && visiting.insert(def.span.start)
                        {
                            leaders.insert(name.clone());
                        }
                    }
                }
            }
        },
    );
}

fn collect_expr_leaders(
    expr: &Expression,
    analysis: &Analysis,
    initializers: &HashMap<usize, &Expression>,
    leaders: &mut HashSet<String>,
    visiting: &mut HashSet<usize>,
) {
    match expr {
        Expression::Assignment { lhs, rhs, .. } => {
            if let Some(id) = assignment_base_identifier(lhs) {
                let name = match &id.name {
                    IdentifierRef::Value(n)
                    | IdentifierRef::Reference(n)
                    | IdentifierRef::Stateful(n) => n,
                };
                if let Some(def) = analysis.resolve(name, id.span.start) {
                    if matches!(def.kind, DefKind::Mesh | DefKind::Param) {
                        leaders.insert(name.clone());
                    }
                }
            }
            collect_expr_leaders(lhs, analysis, initializers, leaders, visiting);
            collect_expr_leaders(rhs, analysis, initializers, leaders, visiting);
        }
        Expression::Literal(Literal::List { items, .. }) => {
            for item in items {
                collect_expr_leaders(item, analysis, initializers, leaders, visiting);
            }
        }
        Expression::Literal(Literal::Map { entries, .. }) => {
            for (k, v) in entries {
                collect_expr_leaders(k, analysis, initializers, leaders, visiting);
                collect_expr_leaders(v, analysis, initializers, leaders, visiting);
            }
        }
        Expression::Literal(_) => {}
        Expression::Binary { lhs, rhs, .. } => {
            collect_expr_leaders(lhs, analysis, initializers, leaders, visiting);
            collect_expr_leaders(rhs, analysis, initializers, leaders, visiting);
        }
        Expression::Unary { operand, .. } => {
            collect_expr_leaders(operand, analysis, initializers, leaders, visiting)
        }
        Expression::Subscript { base, index, .. } => {
            collect_expr_leaders(base, analysis, initializers, leaders, visiting);
            collect_expr_leaders(index, analysis, initializers, leaders, visiting);
        }
        Expression::Access { base, .. } => {
            collect_expr_leaders(base, analysis, initializers, leaders, visiting)
        }
        Expression::Call {
            function,
            arguments,
            ..
        } => {
            collect_expr_leaders(function, analysis, initializers, leaders, visiting);
            for arg in arguments {
                collect_expr_leaders(&arg.value, analysis, initializers, leaders, visiting);
            }
        }
        Expression::OperatorCall {
            operator,
            arguments,
            target,
            ..
        } => {
            collect_expr_leaders(operator, analysis, initializers, leaders, visiting);
            for arg in arguments {
                collect_expr_leaders(&arg.value, analysis, initializers, leaders, visiting);
            }
            collect_expr_leaders(target, analysis, initializers, leaders, visiting);
        }
        Expression::Lambda(_) | Expression::Operator(_) => {}
        Expression::Block(b) => {
            collect_statement_leaders(&b.body, analysis, initializers, leaders, visiting);
        }
        Expression::Anim(a) => {
            collect_statement_leaders(&a.body, analysis, initializers, leaders, visiting);
        }
        Expression::Parenthesized { inner, .. } => {
            collect_expr_leaders(inner, analysis, initializers, leaders, visiting)
        }
        Expression::Identifier(_) => {}
    }
}

fn assignment_base_identifier(e: &Expression) -> Option<&IdentifierExpr> {
    match unparen(e) {
        Expression::Identifier(id) => Some(id),
        Expression::Subscript { base, .. } => assignment_base_identifier(base),
        Expression::Access { base, .. } => assignment_base_identifier(base),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Unreachable statements
// ---------------------------------------------------------------------------

fn check_unreachable(ast: &Ast, doc: &Document, out: &mut Vec<Diagnostic>) {
    for item in &ast.items {
        match item {
            AstItem::Import(_) => {}
            AstItem::Statement(st) => check_unreachable_stmt(st, doc, out),
            AstItem::Slide(s) => check_unreachable_stmts(&s.statements, doc, out),
        }
    }
}

fn check_unreachable_stmts(stmts: &[Statement], doc: &Document, out: &mut Vec<Diagnostic>) {
    let mut terminated = false;
    for st in stmts {
        if terminated {
            out.push(make_diag_code(
                doc,
                st.span(),
                DiagnosticSeverity::WARNING,
                "unreachable statement".to_string(),
                UNREACHABLE,
            ));
            continue;
        }
        check_unreachable_stmt(st, doc, out);
        if matches!(
            st,
            Statement::Return(_) | Statement::Break(_) | Statement::Continue(_)
        ) {
            terminated = true;
        }
    }
}

fn check_unreachable_stmt(st: &Statement, doc: &Document, out: &mut Vec<Diagnostic>) {
    match st {
        Statement::Import(_) | Statement::Break(_) | Statement::Continue(_) => {}
        Statement::Let(l) => check_unreachable_expr(&l.value, doc, out),
        Statement::Var(v) => check_unreachable_expr(&v.value, doc, out),
        Statement::Mesh(m) => check_unreachable_expr(&m.value, doc, out),
        Statement::Param(p) => check_unreachable_expr(&p.value, doc, out),
        Statement::Print(p) => check_unreachable_expr(&p.value, doc, out),
        Statement::Play(p) => check_unreachable_expr(&p.value, doc, out),
        Statement::Return(r) => check_unreachable_expr(&r.value, doc, out),
        Statement::Dot(d) => check_unreachable_expr(&d.value, doc, out),
        Statement::Expression(e) => check_unreachable_expr(e, doc, out),
        Statement::If(i) => {
            check_unreachable_expr(&i.condition, doc, out);
            check_unreachable_stmts(&i.then, doc, out);
            if let Some(else_branch) = &i.else_branch {
                check_unreachable_stmts(else_branch, doc, out);
            }
        }
        Statement::For(f) => {
            check_unreachable_expr(&f.iterable, doc, out);
            check_unreachable_stmts(&f.body, doc, out);
        }
        Statement::While(w) => {
            check_unreachable_expr(&w.condition, doc, out);
            check_unreachable_stmts(&w.body, doc, out);
        }
    }
}

fn check_unreachable_expr(e: &Expression, doc: &Document, out: &mut Vec<Diagnostic>) {
    match e {
        Expression::Lambda(l) => match &l.body {
            LambdaBody::Inline(inner) => check_unreachable_expr(inner, doc, out),
            LambdaBody::Block(stmts) => check_unreachable_stmts(stmts, doc, out),
        },
        Expression::Operator(inner) => check_unreachable_expr(inner, doc, out),
        Expression::Block(b) => check_unreachable_stmts(&b.body, doc, out),
        Expression::Anim(a) => check_unreachable_stmts(&a.body, doc, out),
        Expression::Literal(Literal::List { items, .. }) => {
            for item in items {
                check_unreachable_expr(item, doc, out);
            }
        }
        Expression::Literal(Literal::Map { entries, .. }) => {
            for (k, v) in entries {
                check_unreachable_expr(k, doc, out);
                check_unreachable_expr(v, doc, out);
            }
        }
        Expression::Literal(_) => {}
        Expression::Binary { lhs, rhs, .. } | Expression::Assignment { lhs, rhs, .. } => {
            check_unreachable_expr(lhs, doc, out);
            check_unreachable_expr(rhs, doc, out);
        }
        Expression::Unary { operand, .. } => check_unreachable_expr(operand, doc, out),
        Expression::Subscript { base, index, .. } => {
            check_unreachable_expr(base, doc, out);
            check_unreachable_expr(index, doc, out);
        }
        Expression::Access { base, .. } => check_unreachable_expr(base, doc, out),
        Expression::Call {
            function,
            arguments,
            ..
        } => {
            check_unreachable_expr(function, doc, out);
            for arg in arguments {
                check_unreachable_expr(&arg.value, doc, out);
            }
        }
        Expression::OperatorCall {
            operator,
            arguments,
            target,
            ..
        } => {
            check_unreachable_expr(operator, doc, out);
            for arg in arguments {
                check_unreachable_expr(&arg.value, doc, out);
            }
            check_unreachable_expr(target, doc, out);
        }
        Expression::Parenthesized { inner, .. } => check_unreachable_expr(inner, doc, out),
        Expression::Identifier(_) => {}
    }
}

fn is_stateful(e: &Expression) -> bool {
    match e {
        Expression::Identifier(id) => matches!(id.name, IdentifierRef::Stateful(_)),
        Expression::Literal(_) => false,
        Expression::Binary { lhs, rhs, .. } | Expression::Assignment { lhs, rhs, .. } => {
            is_stateful(lhs) || is_stateful(rhs)
        }
        Expression::Unary { operand, .. } => is_stateful(operand),
        Expression::Subscript { base, index, .. } => is_stateful(base) || is_stateful(index),
        Expression::Access { base, .. } => is_stateful(base),
        Expression::Call {
            function,
            arguments,
            native,
            ..
        } => (!*native && is_stateful(function)) || arguments.iter().any(|a| is_stateful(&a.value)),
        Expression::OperatorCall {
            operator,
            arguments,
            target,
            ..
        } => {
            is_stateful(operator)
                || arguments.iter().any(|a| is_stateful(&a.value))
                || is_stateful(target)
        }
        Expression::Lambda(_)
        | Expression::Operator(_)
        | Expression::Block(_)
        | Expression::Anim(_) => false,
        Expression::Parenthesized { inner, .. } => is_stateful(inner),
    }
}

// ---------------------------------------------------------------------------
// Free lvalue reference collection (mirrors compiler
// `free_lvalue_refs_expr`, used for lambda default values)
// ---------------------------------------------------------------------------

struct FreeLvalueRefCollector {
    defined: HashSet<String>,
    refs: Vec<String>,
    seen: HashSet<String>,
}

impl FreeLvalueRefCollector {
    fn new(predefined: HashSet<String>) -> Self {
        Self {
            defined: predefined,
            refs: Vec::new(),
            seen: HashSet::new(),
        }
    }

    fn define(&mut self, name: &str) {
        self.defined.insert(name.to_string());
    }

    fn define_pattern(&mut self, pattern: &Pattern) {
        match pattern {
            Pattern::Identifier { name, .. } => self.define(name),
            Pattern::List { items, .. } => {
                for item in items {
                    self.define_pattern(item);
                }
            }
        }
    }

    fn add(&mut self, name: &str) {
        if !self.defined.contains(name) && self.seen.insert(name.to_string()) {
            self.refs.push(name.to_string());
        }
    }

    fn visit_stmts(&mut self, stmts: &[Statement]) {
        for st in stmts {
            self.visit_stmt(st);
        }
    }

    fn visit_stmt(&mut self, st: &Statement) {
        match st {
            Statement::Import(_) | Statement::Break(_) | Statement::Continue(_) => {}
            Statement::Let(l) => {
                self.visit_expr(&l.value);
                self.define_pattern(&l.name);
            }
            Statement::Var(v) => {
                self.visit_expr(&v.value);
                self.define_pattern(&v.name);
            }
            Statement::Mesh(m) => {
                self.visit_expr(&m.value);
                self.define(&m.name);
            }
            Statement::Param(p) => {
                self.visit_expr(&p.value);
                self.define(&p.name);
            }
            Statement::Print(p) => self.visit_expr(&p.value),
            Statement::Play(p) => self.visit_expr(&p.value),
            Statement::Return(r) => self.visit_expr(&r.value),
            Statement::Dot(d) => self.visit_expr(&d.value),
            Statement::Expression(e) => self.visit_expr(e),
            Statement::If(i) => {
                self.visit_expr(&i.condition);
                self.visit_stmts(&i.then);
                if let Some(else_branch) = &i.else_branch {
                    self.visit_stmts(else_branch);
                }
            }
            Statement::For(f) => {
                self.visit_expr(&f.iterable);
                self.define_pattern(&f.pattern);
                self.visit_stmts(&f.body);
            }
            Statement::While(w) => {
                self.visit_expr(&w.condition);
                self.visit_stmts(&w.body);
            }
        }
    }

    fn visit_expr(&mut self, e: &Expression) {
        match e {
            Expression::Identifier(id) => {
                if let IdentifierRef::Reference(name) = &id.name {
                    self.add(name);
                }
            }
            Expression::Literal(l) => match l {
                Literal::List { items, .. } => {
                    for item in items {
                        self.visit_expr(item);
                    }
                }
                Literal::Map { entries, .. } => {
                    for (k, v) in entries {
                        self.visit_expr(k);
                        self.visit_expr(v);
                    }
                }
                _ => {}
            },
            Expression::Binary { lhs, rhs, .. } | Expression::Assignment { lhs, rhs, .. } => {
                self.visit_expr(lhs);
                self.visit_expr(rhs);
            }
            Expression::Unary { operand, .. } => self.visit_expr(operand),
            Expression::Subscript { base, index, .. } => {
                self.visit_expr(base);
                self.visit_expr(index);
            }
            Expression::Access { base, .. } => self.visit_expr(base),
            Expression::Call {
                function,
                arguments,
                native,
                ..
            } => {
                if !*native {
                    self.visit_expr(function);
                }
                for arg in arguments {
                    self.visit_expr(&arg.value);
                }
            }
            Expression::OperatorCall {
                operator,
                arguments,
                target,
                ..
            } => {
                self.visit_expr(operator);
                for arg in arguments {
                    self.visit_expr(&arg.value);
                }
                self.visit_expr(target);
            }
            Expression::Lambda(l) => {
                // Defaults are evaluated in the enclosing scope.
                for arg in &l.args {
                    if let Some(default) = &arg.default {
                        self.visit_expr(default);
                    }
                }
                let mut predefined: HashSet<String> =
                    l.args.iter().map(|a| a.name.clone()).collect();
                if matches!(l.body, LambdaBody::Block(_)) {
                    predefined.insert("_".to_string());
                }
                let mut inner = FreeLvalueRefCollector::new(predefined);
                match &l.body {
                    LambdaBody::Inline(inner_expr) => inner.visit_expr(inner_expr),
                    LambdaBody::Block(stmts) => inner.visit_stmts(stmts),
                }
                for name in inner.refs {
                    self.add(&name);
                }
            }
            Expression::Operator(inner) => self.visit_expr(inner),
            Expression::Block(b) => {
                let mut inner = FreeLvalueRefCollector::new(HashSet::from(["_".to_string()]));
                inner.visit_stmts(&b.body);
                for name in inner.refs {
                    self.add(&name);
                }
            }
            Expression::Anim(a) => {
                let mut inner = FreeLvalueRefCollector::new(HashSet::new());
                inner.visit_stmts(&a.body);
                for name in inner.refs {
                    self.add(&name);
                }
            }
            Expression::Parenthesized { inner, .. } => self.visit_expr(inner),
        }
    }
}

// ---------------------------------------------------------------------------
// Effect analysis (mirrors compiler `warnings.rs`)
// ---------------------------------------------------------------------------

pub fn expression_has_no_effect(e: &Expression) -> bool {
    !expression_has_effect(e)
}

fn statements_have_effect(stmts: &[Statement]) -> bool {
    stmts.iter().any(statement_has_effect)
}

fn statement_has_effect(st: &Statement) -> bool {
    match st {
        Statement::Import(_) | Statement::Break(_) | Statement::Continue(_) => false,
        Statement::Let(l) => expression_has_effect(&l.value),
        Statement::Var(v) => expression_has_effect(&v.value),
        Statement::Mesh(m) => expression_has_effect(&m.value),
        Statement::Param(p) => expression_has_effect(&p.value),
        Statement::Print(_) | Statement::Play(_) | Statement::Dot(_) => true,
        Statement::Return(r) => expression_has_effect(&r.value),
        Statement::Expression(e) => expression_has_effect(e),
        Statement::If(i) => {
            expression_has_effect(&i.condition)
                || statements_have_effect(&i.then)
                || i.else_branch
                    .as_ref()
                    .is_some_and(|es| statements_have_effect(es))
        }
        Statement::For(f) => expression_has_effect(&f.iterable) || statements_have_effect(&f.body),
        Statement::While(w) => {
            expression_has_effect(&w.condition) || statements_have_effect(&w.body)
        }
    }
}

fn expression_has_effect(e: &Expression) -> bool {
    match e {
        Expression::Literal(l) => match l {
            Literal::List { items, .. } => items.iter().any(expression_has_effect),
            Literal::Map { entries, .. } => entries
                .iter()
                .any(|(k, v)| expression_has_effect(k) || expression_has_effect(v)),
            _ => false,
        },
        Expression::Identifier(id) => matches!(id.name, IdentifierRef::Reference(_)),
        Expression::Lambda(_) | Expression::Operator(_) | Expression::Anim(_) => false,
        Expression::Block(b) => statements_have_effect(&b.body),
        Expression::Assignment { .. } => true,
        Expression::Binary { lhs, rhs, .. } => {
            expression_has_effect(lhs) || expression_has_effect(rhs)
        }
        Expression::Unary { operand, .. } => expression_has_effect(operand),
        Expression::Call {
            function,
            arguments,
            ..
        } => {
            expression_has_effect(function)
                || arguments.iter().any(|a| expression_has_effect(&a.value))
        }
        Expression::OperatorCall {
            operator,
            arguments,
            target,
            ..
        } => {
            expression_has_effect(operator)
                || arguments.iter().any(|a| expression_has_effect(&a.value))
                || expression_has_effect(target)
        }
        Expression::Subscript { base, index, .. } => {
            expression_has_effect(base) || expression_has_effect(index)
        }
        Expression::Access { base, .. } => expression_has_effect(base),
        Expression::Parenthesized { inner, .. } => expression_has_effect(inner),
    }
}

/// Assignment targets the compiler accepts: identifiers, subscripts,
/// attribute accesses, and list literals (destructuring assignment).
/// Recursively returns the spans of sub-expressions that cannot be assigned
/// to, mirroring `compile_expr(definitely_mutable = true)` in the reference
/// compiler (list elements, subscript bases and attribute bases are checked
/// too).
pub fn unassignable_targets(e: &Expression) -> Vec<Span> {
    let mut out = Vec::new();
    collect_unassignable_targets(e, &mut out);
    out
}

fn collect_unassignable_targets(e: &Expression, out: &mut Vec<Span>) {
    match crate::ast::unparen(e) {
        Expression::Identifier(_) => {}
        Expression::Subscript { base, .. } | Expression::Access { base, .. } => {
            collect_unassignable_targets(base, out);
        }
        Expression::Literal(Literal::List { items, .. }) => {
            for item in items {
                collect_unassignable_targets(item, out);
            }
        }
        other => out.push(other.span()),
    }
}

pub fn assign_target_code() -> &'static str {
    ASSIGN_TARGET
}

// ---------------------------------------------------------------------------
// Unknown member/attribute names (call-label-aware)
// ---------------------------------------------------------------------------

/// Statically known closed set of labeled arguments exposed by `expr`,
/// mirroring Monocurl's `read_function_attr` / `read_operator_attr`:
/// - a `Call` with at least one label exposes strictly those labels;
/// - an `OperatorCall` with at least one label exposes its own labels unioned
///   with its target's known labels (when the target's set is also closed).
/// Unlabeled calls and opaque expressions return `None` to avoid false
/// positives.
fn expr_known_attrs(
    expr: &Expression,
    analysis: &Analysis,
    binding_attrs: &HashMap<Span, Option<HashSet<String>>>,
) -> Option<HashSet<String>> {
    match unparen(expr) {
        Expression::Call {
            arguments, native, ..
        } => {
            // Native calls can return ordinary values with their own
            // properties; their labeled-call representation is not a closed
            // attribute set.
            if *native {
                return None;
            }
            let labels: HashSet<String> =
                arguments.iter().filter_map(|a| a.label.clone()).collect();
            (!labels.is_empty()).then_some(labels)
        }
        Expression::OperatorCall {
            arguments, target, ..
        } => {
            let own: HashSet<String> = arguments.iter().filter_map(|a| a.label.clone()).collect();
            let target_attrs = expr_known_attrs(target, analysis, binding_attrs);
            match (own.is_empty(), target_attrs) {
                // With no operator labels, attribute lookup falls through to
                // the target. If that target is closed, its set is closed too.
                (true, Some(target)) => Some(target),
                // With labels, lookup tries the operator first and then falls
                // through to the target. Both sets must be known before we can
                // diagnose an unknown name.
                (false, Some(mut target)) => {
                    target.extend(own);
                    Some(target)
                }
                _ => None,
            }
        }
        Expression::Identifier(id) => {
            let name = match &id.name {
                IdentifierRef::Value(n)
                | IdentifierRef::Reference(n)
                | IdentifierRef::Stateful(n) => n,
            };
            analysis
                .resolve(name, id.span.start)
                .and_then(|d| binding_attrs.get(&d.span))
                .and_then(|attrs| attrs.clone())
        }
        _ => None,
    }
}

fn check_unknown_attributes(
    ast: &Ast,
    doc: &Document,
    analysis: &Analysis,
    out: &mut Vec<Diagnostic>,
) {
    // Collect closed attribute sets for bindings keyed by definition span.
    // A bare reassignment (`x = ...`) to a variable invalidates its closed set
    // unless the new RHS also produces a known closed set (in which case we
    // union conservatively).
    let mut binding_attrs: HashMap<Span, Option<HashSet<String>>> = HashMap::new();
    crate::ast::walk_events(ast, &mut |ev| {
        if let WalkEvent::Stmt(st) = ev {
            match st {
                Statement::Let(l) => {
                    if let Pattern::Identifier { span, .. } = &l.name {
                        if let Some(attrs) = expr_known_attrs(&l.value, analysis, &binding_attrs) {
                            binding_attrs.insert(*span, Some(attrs));
                        }
                    }
                }
                Statement::Var(v) => {
                    if let Pattern::Identifier { span, .. } = &v.name {
                        if let Some(attrs) = expr_known_attrs(&v.value, analysis, &binding_attrs) {
                            binding_attrs.insert(*span, Some(attrs));
                        }
                    }
                }
                Statement::Mesh(m) => {
                    if let Some(attrs) = expr_known_attrs(&m.value, analysis, &binding_attrs) {
                        binding_attrs.insert(m.name_span.unwrap_or(m.span), Some(attrs));
                    }
                }
                Statement::Param(p) => {
                    if let Some(attrs) = expr_known_attrs(&p.value, analysis, &binding_attrs) {
                        binding_attrs.insert(p.name_span.unwrap_or(p.span), Some(attrs));
                    }
                }
                _ => {}
            }
        }
    });

    // Track bare reassignments (`x = rhs`).
    crate::ast::for_each_expr(ast, &mut |e| {
        if let Expression::Assignment { lhs, rhs, .. } = e {
            if let Expression::Identifier(id) = unparen(lhs) {
                let name = match &id.name {
                    IdentifierRef::Value(n)
                    | IdentifierRef::Reference(n)
                    | IdentifierRef::Stateful(n) => n,
                };
                if let Some(def) = analysis.resolve(name, id.span.start) {
                    let new_attrs = expr_known_attrs(rhs, analysis, &binding_attrs);
                    if let Some(entry) = binding_attrs.get_mut(&def.span) {
                        match (entry.as_mut(), new_attrs) {
                            (Some(existing), Some(new_attrs)) => existing.extend(new_attrs),
                            _ => *entry = None,
                        }
                    }
                }
            }
        }
    });

    crate::ast::for_each_expr(ast, &mut |e| {
        let Expression::Access {
            base,
            attribute,
            attribute_span,
        } = e
        else {
            return;
        };
        if attribute.is_empty() {
            return;
        }
        let known = expr_known_attrs(base, analysis, &binding_attrs);
        if let Some(attrs) = known {
            if !attrs.contains(attribute) {
                let span = attribute_span.unwrap_or_else(|| e.span());
                out.push(make_diag_code(
                    doc,
                    span,
                    DiagnosticSeverity::WARNING,
                    format!("no labeled argument '{attribute}'"),
                    UNKNOWN_ATTRIBUTE,
                ));
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Constant-condition diagnostics
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum ConstCond {
    Bool(bool),
    Invalid(&'static str),
}

fn eval_const_num(expr: &Expression) -> Option<f64> {
    match unparen(expr) {
        Expression::Literal(Literal::Int { value, .. }) => Some(*value as f64),
        Expression::Literal(Literal::Float { value, .. }) => Some(*value),
        Expression::Unary {
            op: UnaryOp::Negate,
            operand,
            ..
        } => Some(-eval_const_num(operand)?),
        Expression::Binary { lhs, op, rhs } => {
            let l = eval_const_num(lhs)?;
            let r = eval_const_num(rhs)?;
            match op {
                BinaryOp::Add => Some(l + r),
                BinaryOp::Subtract => Some(l - r),
                BinaryOp::Multiply => Some(l * r),
                BinaryOp::Divide if r != 0.0 => Some(l / r),
                _ => None,
            }
        }
        _ => None,
    }
}

fn eval_const_condition(expr: &Expression) -> Option<ConstCond> {
    match unparen(expr) {
        Expression::Literal(Literal::Int { value, .. }) => Some(ConstCond::Bool(*value != 0)),
        Expression::Literal(Literal::Float { value, .. }) => Some(ConstCond::Bool(*value != 0.0)),
        Expression::Literal(Literal::Imaginary { value, .. }) => {
            Some(ConstCond::Bool(*value != 0.0))
        }
        Expression::Literal(Literal::Nil { .. }) => Some(ConstCond::Invalid("nil")),
        Expression::Literal(Literal::String { .. } | Literal::MultilineString { .. }) => {
            Some(ConstCond::Invalid("string"))
        }
        Expression::Literal(Literal::List { .. }) => Some(ConstCond::Invalid("list")),
        Expression::Literal(Literal::Map { .. }) => Some(ConstCond::Invalid("map")),
        Expression::Unary {
            op: UnaryOp::Not,
            operand,
            ..
        } => match eval_const_condition(operand)? {
            ConstCond::Bool(b) => Some(ConstCond::Bool(!b)),
            invalid @ ConstCond::Invalid(_) => Some(invalid),
        },
        Expression::Unary {
            op: UnaryOp::Negate,
            operand,
            ..
        } => eval_const_num(operand).map(|n| ConstCond::Bool(-n != 0.0)),
        Expression::Binary { lhs, op, rhs } => match op {
            BinaryOp::And => match (eval_const_condition(lhs), eval_const_condition(rhs)) {
                // `and` returns zero without evaluating the RHS when the LHS
                // is falsy, but an invalid LHS is still an invalid condition.
                (Some(ConstCond::Bool(false)), _) => Some(ConstCond::Bool(false)),
                (Some(invalid @ ConstCond::Invalid(_)), _) => Some(invalid),
                (Some(ConstCond::Bool(true)), Some(ConstCond::Bool(b))) => Some(ConstCond::Bool(b)),
                (Some(ConstCond::Bool(true)), Some(invalid @ ConstCond::Invalid(_))) => {
                    Some(invalid)
                }
                _ => None,
            },
            BinaryOp::Or => match (eval_const_condition(lhs), eval_const_condition(rhs)) {
                // `or` returns one without evaluating the RHS when the LHS is
                // truthy; otherwise the RHS determines the condition.
                (Some(ConstCond::Bool(true)), _) => Some(ConstCond::Bool(true)),
                (Some(invalid @ ConstCond::Invalid(_)), _) => Some(invalid),
                (Some(ConstCond::Bool(false)), Some(ConstCond::Bool(b))) => {
                    Some(ConstCond::Bool(b))
                }
                (Some(ConstCond::Bool(false)), Some(invalid @ ConstCond::Invalid(_))) => {
                    Some(invalid)
                }
                _ => None,
            },
            BinaryOp::Eq => Some(ConstCond::Bool(
                eval_const_num(lhs)? == eval_const_num(rhs)?,
            )),
            BinaryOp::Ne => Some(ConstCond::Bool(
                eval_const_num(lhs)? != eval_const_num(rhs)?,
            )),
            BinaryOp::Lt => Some(ConstCond::Bool(eval_const_num(lhs)? < eval_const_num(rhs)?)),
            BinaryOp::Le => Some(ConstCond::Bool(
                eval_const_num(lhs)? <= eval_const_num(rhs)?,
            )),
            BinaryOp::Gt => Some(ConstCond::Bool(eval_const_num(lhs)? > eval_const_num(rhs)?)),
            BinaryOp::Ge => Some(ConstCond::Bool(
                eval_const_num(lhs)? >= eval_const_num(rhs)?,
            )),
            _ => eval_const_num(expr).map(|n| ConstCond::Bool(n != 0.0)),
        },
        _ => None,
    }
}

fn check_constant_conditions(ast: &Ast, doc: &Document, out: &mut Vec<Diagnostic>) {
    crate::ast::walk_events(ast, &mut |ev| {
        if let WalkEvent::Stmt(st) = ev {
            match st {
                Statement::If(i) => match eval_const_condition(&i.condition) {
                    Some(ConstCond::Bool(val)) => {
                        out.push(make_diag_code(
                            doc,
                            i.condition.span(),
                            DiagnosticSeverity::WARNING,
                            format!("condition is always {val}"),
                            CONSTANT_CONDITION,
                        ));
                    }
                    Some(ConstCond::Invalid(ty)) => {
                        out.push(make_diag_code(
                            doc,
                            i.condition.span(),
                            DiagnosticSeverity::ERROR,
                            format!("invalid condition type '{ty}': expected a number"),
                            CONSTANT_CONDITION,
                        ));
                    }
                    None => {}
                },
                Statement::While(w) => match eval_const_condition(&w.condition) {
                    // Allow `while (1)` as a deliberate loop-until-break pattern.
                    Some(ConstCond::Bool(false)) => {
                        out.push(make_diag_code(
                            doc,
                            w.condition.span(),
                            DiagnosticSeverity::WARNING,
                            "condition is always false".to_string(),
                            CONSTANT_CONDITION,
                        ));
                    }
                    Some(ConstCond::Invalid(ty)) => {
                        out.push(make_diag_code(
                            doc,
                            w.condition.span(),
                            DiagnosticSeverity::ERROR,
                            format!("invalid condition type '{ty}': expected a number"),
                            CONSTANT_CONDITION,
                        ));
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    });
}
