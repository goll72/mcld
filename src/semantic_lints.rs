//! Statement/expression lints aligned with the reference compiler and the
//! documented language semantics:
//! - `param` declarations disallowed in user libraries;
//! - duplicate identifiers in one destructuring pattern;
//! - effect-less expression statements (`expression unused` warning);
//! - stateful values returned from lambdas/blocks or inline lambdas;
//! - free lvalue (`&x`) references in lambda default values;
//! - assignment targets that are not assignable.
//!
//! Syntax-restricted placements (`break`/`continue`/`return`/`play` and
//! nested `param`) are handled by the parser as syntax errors; see
//! `parse::syntax_errors`.

use std::collections::HashSet;

use async_lsp::lsp_types::{Diagnostic, DiagnosticSeverity, DiagnosticTag};

use crate::ast::*;
use crate::document::Document;
use crate::lints::make_diag_code;

const PARAM_CONTEXT: &str = "mcld/param-context";
const DUPLICATE_PATTERN: &str = "mcld/duplicate-pattern";
const EXPRESSION_UNUSED: &str = "mcld/expression-unused";
const STATEFUL_RETURN: &str = "mcld/stateful-return";
const DEFAULT_LVALUE_REF: &str = "mcld/default-lvalue-ref";
const ASSIGN_TARGET: &str = "mcld/assign-target";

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

pub fn compute(ast: &Ast, doc: &Document) -> Vec<Diagnostic> {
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

    out
}

// ---------------------------------------------------------------------------
// Stateful-value detection (mirrors compiler `stateful::is_stateful`)
// ---------------------------------------------------------------------------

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
