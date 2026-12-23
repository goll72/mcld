//! Shared cursor resolution: one innermost-position pass over the
//! AST, replacing the four ad-hoc byte-blind walks in `goto`, `hover` and
//! `signature_help`.
//!
//! [`resolve`] returns the innermost *resolvable token* under the cursor
//! (an identifier use, a binding name, an operator name, an attribute),
//! classified by [`HitKind`]. [`innermost_call`] returns the innermost
//! call/operator-call whose span contains the cursor, with the index of the
//! argument under it. Both walk the AST with `Expression::span()`, so
//! containment is byte-accurate for every expression kind (including
//! zero-arg calls and literals).

use crate::ast::{
    value_lambda, Ast, AstItem, CallArg, Expression, IdentifierExpr, IdentifierRef, Lambda,
    Pattern, Span, Statement, WalkEvent,
};

/// What kind of token the cursor is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitKind {
    /// A use of a name: identifier, `&reference` or `$stateful`.
    Use,
    /// The name in a binding definition (let/var pattern, lambda argument,
    /// mesh/param leader, for-loop pattern).
    Def,
    /// The operator identifier of an `operator { … } target` call.
    OperatorName,
    /// The attribute identifier of an `a.b` access.
    Attribute,
    /// The module path of an `import std.math` statement.
    Module,
    /// The name of a `slide "..."` section.
    Slide,
}

/// The innermost resolvable token under the cursor.
#[derive(Debug, Clone)]
pub struct Hit {
    pub name: String,
    pub span: Span,
    pub kind: HitKind,
    /// Reference style of a `Use` hit (`&x` / `$x` / plain).
    pub ref_kind: Option<IdentifierRef>,
}

impl Hit {
    pub fn contains(&self, byte: usize) -> bool {
        self.span.start <= byte && byte < self.span.end
    }
}

/// A call (plain or operator) containing the cursor.
#[derive(Debug, Clone, Copy)]
pub struct CallAt<'a> {
    /// The callee: `function` for `Call`, `operator` for `OperatorCall`.
    pub callee: &'a Expression,
    pub arguments: &'a [CallArg],
    /// Index of the argument under the cursor, if any.
    pub active: Option<usize>,
    /// The target of an operator call (`shift{…} target`).
    pub target: Option<&'a Expression>,
    /// Spans of the `{` and `}` delimiters of an operator call.
    pub open_brace_span: Option<Span>,
    pub close_brace_span: Option<Span>,
}

/// The module path of an import statement, as its own token: the span of
/// the dotted name after the `import` keyword and any whitespace before it.
///
/// The grammar keeps dots immediate, so the module's byte length is also its
/// source length. Using the end of the import span avoids including the
/// whitespace between `import` and the module in navigation/link ranges.
pub fn import_module_span(import: &crate::ast::Import) -> Span {
    let source = import.span;
    let start = source.end.saturating_sub(import.module.len());
    Span::new(start, source.end)
}

impl<'a> CallAt<'a> {
    /// Operator call syntax puts the implicit first (target) parameter after
    /// the braces, so the braced arguments start at parameter index 1.
    pub fn param_offset(&self) -> usize {
        usize::from(self.target.is_some())
    }
}

/// The innermost resolvable token whose span contains `byte`.
pub fn resolve(ast: &Ast, byte: usize) -> Option<Hit> {
    let mut best: Option<Hit> = None;
    crate::ast::walk_events(ast, &mut |ev| match ev {
        WalkEvent::Item(AstItem::Import(i)) => {
            let span = import_module_span(i);
            if span.start <= byte && byte < span.end {
                offer(&mut best, i.module.clone(), span, HitKind::Module, None);
            }
        }
        WalkEvent::Item(AstItem::Slide(s)) => {
            let header = s.header_span;
            if header.start <= byte && byte < header.end {
                offer(&mut best, s.name.clone(), header, HitKind::Slide, None);
            }
        }
        WalkEvent::Item(_) => {}
        WalkEvent::Stmt(st) => match st {
            Statement::Mesh(m) => {
                if let Some(ns) = m.name_span {
                    if ns.start <= byte && byte < ns.end {
                        offer(&mut best, m.name.clone(), ns, HitKind::Def, None);
                    }
                } else if m.span.start <= byte && byte < m.span.start + m.name.len() {
                    offer(
                        &mut best,
                        m.name.clone(),
                        Span::new(m.span.start, m.span.start + m.name.len()),
                        HitKind::Def,
                        None,
                    );
                }
            }
            Statement::Param(p) => {
                if let Some(ns) = p.name_span {
                    if ns.start <= byte && byte < ns.end {
                        offer(&mut best, p.name.clone(), ns, HitKind::Def, None);
                    }
                } else if p.span.start <= byte && byte < p.span.start + p.name.len() {
                    offer(
                        &mut best,
                        p.name.clone(),
                        Span::new(p.span.start, p.span.start + p.name.len()),
                        HitKind::Def,
                        None,
                    );
                }
            }
            _ => {}
        },
        WalkEvent::Expr(e) => match e {
            Expression::Identifier(id) => {
                if id.span.start <= byte && byte < id.span.end {
                    offer(
                        &mut best,
                        ident_ref_name(id),
                        id.span,
                        HitKind::Use,
                        Some(id.name.clone()),
                    );
                }
            }
            Expression::Access {
                attribute,
                attribute_span,
                ..
            } => {
                if let Some(span) = attribute_span {
                    if span.start <= byte && byte < span.end {
                        offer(
                            &mut best,
                            attribute.clone(),
                            *span,
                            HitKind::Attribute,
                            None,
                        );
                    }
                }
            }
            _ => {}
        },
        WalkEvent::Pattern(p) => {
            if let Pattern::Identifier { span, name } = p {
                if span.start <= byte && byte < span.end {
                    offer(&mut best, name.clone(), *span, HitKind::Def, None);
                }
            }
        }
        WalkEvent::LambdaArg(a) => {
            let name_span = a.name_span.unwrap_or(a.span);
            if name_span.start <= byte && byte < name_span.end {
                offer(&mut best, a.name.clone(), name_span, HitKind::Def, None);
            }
        }
        WalkEvent::OperatorName(id) => {
            if id.span.start <= byte && byte < id.span.end {
                offer(
                    &mut best,
                    ident_ref_name(id),
                    id.span,
                    HitKind::OperatorName,
                    Some(id.name.clone()),
                );
            }
        }
        WalkEvent::CallArg(_) => {}
    });
    best
}

fn better(cand: &Hit, best: &Option<Hit>) -> bool {
    match best {
        None => true,
        Some(b) => {
            let cl = cand.span.end.saturating_sub(cand.span.start);
            let bl = b.span.end.saturating_sub(b.span.start);
            cl < bl || (cl == bl && cand.span.start > b.span.start)
        }
    }
}

fn offer(
    best: &mut Option<Hit>,
    name: String,
    span: Span,
    kind: HitKind,
    ref_kind: Option<IdentifierRef>,
) {
    if span.start <= span.end {
        let cand = Hit {
            name,
            span,
            kind,
            ref_kind,
        };
        if better(&cand, best) {
            *best = Some(cand);
        }
    }
}

fn ident_ref_name(id: &IdentifierExpr) -> String {
    match &id.name {
        IdentifierRef::Value(n) | IdentifierRef::Reference(n) | IdentifierRef::Stateful(n) => {
            n.clone()
        }
    }
}

pub fn innermost_call<'a>(ast: &'a Ast, byte: usize) -> Option<CallAt<'a>> {
    let mut best: Option<(usize, CallAt<'a>)> = None;
    crate::ast::walk_events(ast, &mut |ev| {
        if let WalkEvent::Expr(e) = ev {
            match e {
                Expression::Call {
                    function,
                    arguments,
                    ..
                } => {
                    let span = e.span();
                    if span.start <= byte && byte < span.end {
                        let len = span.end - span.start;
                        if call_better(len, &best) {
                            best = Some((
                                len,
                                CallAt {
                                    callee: function,
                                    arguments,
                                    active: arg_at(arguments, byte),
                                    target: None,
                                    open_brace_span: None,
                                    close_brace_span: None,
                                },
                            ));
                        }
                    }
                }
                Expression::OperatorCall {
                    operator,
                    arguments,
                    target,
                    open_brace_span,
                    close_brace_span,
                } => {
                    let span = e.span();
                    if span.start <= byte && byte < span.end {
                        let len = span.end - span.start;
                        if call_better(len, &best) {
                            best = Some((
                                len,
                                CallAt {
                                    callee: operator,
                                    arguments,
                                    active: arg_at(arguments, byte),
                                    target: Some(target),
                                    open_brace_span: *open_brace_span,
                                    close_brace_span: *close_brace_span,
                                },
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
    });
    best.map(|(_, c)| c)
}

fn call_better(len: usize, best: &Option<(usize, CallAt)>) -> bool {
    match best {
        None => true,
        Some((bl, _)) => len < *bl,
    }
}

fn arg_at(arguments: &[CallArg], byte: usize) -> Option<usize> {
    arguments
        .iter()
        .position(|a| a.span.start <= byte && byte < a.span.end)
}
pub fn call_for_callee<'a>(ast: &'a Ast, span: Span) -> Option<CallAt<'a>> {
    let mut best: Option<(usize, CallAt<'a>)> = None;
    crate::ast::walk_events(ast, &mut |ev| {
        if let WalkEvent::Expr(e) = ev {
            match e {
                Expression::Call {
                    function,
                    arguments,
                    ..
                } => {
                    if !callee_matches(function, span) {
                        return;
                    }
                    let s = e.span();
                    let len = s.end.saturating_sub(s.start);
                    if call_better(len, &best) {
                        best = Some((
                            len,
                            CallAt {
                                callee: function,
                                arguments,
                                active: arg_at(arguments, span.start),
                                target: None,
                                open_brace_span: None,
                                close_brace_span: None,
                            },
                        ));
                    }
                }
                Expression::OperatorCall {
                    operator,
                    arguments,
                    target,
                    open_brace_span,
                    close_brace_span,
                } => {
                    if !callee_matches(operator, span) {
                        return;
                    }
                    let s = e.span();
                    let len = s.end.saturating_sub(s.start);
                    if call_better(len, &best) {
                        best = Some((
                            len,
                            CallAt {
                                callee: operator,
                                arguments,
                                active: arg_at(arguments, span.start),
                                target: Some(target),
                                open_brace_span: *open_brace_span,
                                close_brace_span: *close_brace_span,
                            },
                        ));
                    }
                }
                _ => {}
            }
        }
    });
    best.map(|(_, c)| c)
}

fn callee_matches(callee: &Expression, span: Span) -> bool {
    match callee {
        Expression::Identifier(id) => id.span == span,
        Expression::Parenthesized { inner, .. } => callee_matches(inner, span),
        Expression::Operator(inner) => callee_matches(inner, span),
        _ => false,
    }
}
pub fn operator_call_sites<'a>(ast: &'a Ast, name: &str) -> Vec<Span> {
    let mut out = Vec::new();
    crate::ast::walk_events(ast, &mut |ev| {
        if let WalkEvent::OperatorName(id) = ev {
            if ident_ref_name(id) == name {
                out.push(id.span);
            }
        }
    });
    out
}

/// Find any lambda by its source span, including nested/returned lambdas.
pub fn lambda_with_span<'a>(ast: &'a Ast, span: Span) -> Option<&'a Lambda> {
    let mut found = None;
    crate::ast::walk_events(ast, &mut |event| {
        if found.is_some() {
            return;
        }
        if let crate::ast::WalkEvent::Expr(Expression::Lambda(lambda)) = event {
            if lambda.span == span {
                found = Some(lambda);
            }
        }
    });
    found
}

pub fn lambda_at_span<'a>(ast: &'a Ast, span: Span) -> Option<&'a Lambda> {
    let mut found = None;
    crate::ast::walk_events(ast, &mut |event| {
        if found.is_some() {
            return;
        }
        let crate::ast::WalkEvent::Stmt(st) = event else {
            return;
        };
        let (pattern, value) = match st {
            Statement::Let(l) => (&l.name, &l.value),
            Statement::Var(v) => (&v.name, &v.value),
            _ => return,
        };
        if let Pattern::Identifier {
            span: name_span, ..
        } = pattern
        {
            if *name_span == span {
                found = value_lambda(value);
            }
        }
    });
    found
}
