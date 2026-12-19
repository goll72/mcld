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
    LambdaArg, LambdaBody, Literal, Pattern, Span, Statement,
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
}

/// The innermost resolvable token whose span contains `byte`.
pub fn resolve(ast: &Ast, byte: usize) -> Option<Hit> {
    let mut best: Option<Hit> = None;
    for item in &ast.items {
        walk_item(item, byte, &mut best);
    }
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

fn walk_item(item: &AstItem, byte: usize, best: &mut Option<Hit>) {
    match item {
        AstItem::Import(i) => walk_import(i, byte, best),
        AstItem::Statement(st) => walk_stmt(st, byte, best),
        AstItem::Slide(s) => {
            // Check if cursor is on the slide name
            if let Some(ns) = s.name_span {
                if ns.start <= byte && byte < ns.end {
                    offer(best, s.name.clone(), ns, HitKind::Slide, None);
                }
            }
            for st in &s.statements {
                walk_stmt(st, byte, best);
            }
        }
    }
}

/// The module path of an import statement, as its own token: the span of
/// the dotted name after the `import` keyword.
pub fn import_module_span(import: &crate::ast::Import) -> Span {
    let source = import.span;
    let start = source.start + "import".len();
    Span::new(start, source.end)
}

fn walk_import(i: &crate::ast::Import, byte: usize, best: &mut Option<Hit>) {
    let span = import_module_span(i);
    if span.start <= byte && byte < span.end {
        offer(best, i.module.clone(), span, HitKind::Module, None);
    }
}

fn walk_stmt(st: &Statement, byte: usize, best: &mut Option<Hit>) {
    match st {
        Statement::Import(i) => walk_import(i, byte, best),
        Statement::Let(l) => {
            walk_pattern(&l.name, byte, best);
            walk_expr(&l.value, byte, best);
        }
        Statement::Var(v) => {
            walk_pattern(&v.name, byte, best);
            walk_expr(&v.value, byte, best);
        }
        Statement::Mesh(m) => {
            if let Some(ns) = m.name_span {
                if ns.start <= byte && byte < ns.end {
                    offer(best, m.name.clone(), ns, HitKind::Def, None);
                }
            } else if m.span.start <= byte && byte < m.span.start + m.name.len() {
                offer(
                    best,
                    m.name.clone(),
                    Span::new(m.span.start, m.span.start + m.name.len()),
                    HitKind::Def,
                    None,
                );
            }
            walk_expr(&m.value, byte, best);
        }
        Statement::Param(p) => {
            if let Some(ns) = p.name_span {
                if ns.start <= byte && byte < ns.end {
                    offer(best, p.name.clone(), ns, HitKind::Def, None);
                }
            } else if p.span.start <= byte && byte < p.span.start + p.name.len() {
                offer(
                    best,
                    p.name.clone(),
                    Span::new(p.span.start, p.span.start + p.name.len()),
                    HitKind::Def,
                    None,
                );
            }
            walk_expr(&p.value, byte, best);
        }
        Statement::Print(p) => walk_expr(&p.value, byte, best),
        Statement::Play(p) => walk_expr(&p.value, byte, best),
        Statement::Return(r) => walk_expr(&r.value, byte, best),
        Statement::Dot(d) => walk_expr(&d.value, byte, best),
        Statement::Expression(e) => walk_expr(e, byte, best),
        Statement::If(i) => {
            walk_expr(&i.condition, byte, best);
            for s in &i.then {
                walk_stmt(s, byte, best);
            }
            if let Some(es) = &i.else_branch {
                for s in es {
                    walk_stmt(s, byte, best);
                }
            }
        }
        Statement::For(f) => {
            walk_pattern(&f.pattern, byte, best);
            walk_expr(&f.iterable, byte, best);
            for s in &f.body {
                walk_stmt(s, byte, best);
            }
        }
        Statement::While(w) => {
            walk_expr(&w.condition, byte, best);
            for s in &w.body {
                walk_stmt(s, byte, best);
            }
        }
        Statement::Break(_) | Statement::Continue(_) => {}
    }
}

fn walk_pattern(p: &Pattern, byte: usize, best: &mut Option<Hit>) {
    match p {
        Pattern::Identifier { span, name } => {
            if span.start <= byte && byte < span.end {
                offer(best, name.clone(), *span, HitKind::Def, None);
            }
        }
        Pattern::List { items, .. } => {
            for item in items {
                walk_pattern(item, byte, best);
            }
        }
    }
}

fn walk_lambda_arg(a: &LambdaArg, byte: usize, best: &mut Option<Hit>) {
    let name_span = a.name_span.unwrap_or(a.span);
    if name_span.start <= byte && byte < name_span.end {
        offer(best, a.name.clone(), name_span, HitKind::Def, None);
    }
    if let Some(d) = &a.default {
        walk_expr(d, byte, best);
    }
}

fn walk_expr(e: &Expression, byte: usize, best: &mut Option<Hit>) {
    match e {
        Expression::Identifier(id) => {
            if id.span.start <= byte && byte < id.span.end {
                offer(
                    best,
                    ident_ref_name(id),
                    id.span,
                    HitKind::Use,
                    Some(id.name.clone()),
                );
            }
        }
        Expression::Literal(l) => walk_literal(l, byte, best),
        Expression::Lambda(l) => {
            for a in &l.args {
                walk_lambda_arg(a, byte, best);
            }
            match &l.body {
                LambdaBody::Inline(inner) => walk_expr(inner, byte, best),
                LambdaBody::Block(stmts) => {
                    for s in stmts {
                        walk_stmt(s, byte, best);
                    }
                }
            }
        }
        Expression::Operator(inner) => walk_expr(inner, byte, best),
        Expression::Block(b) => {
            for s in &b.body {
                walk_stmt(s, byte, best);
            }
        }
        Expression::Anim(a) => {
            for s in &a.body {
                walk_stmt(s, byte, best);
            }
        }
        Expression::Binary { lhs, rhs, .. } | Expression::Assignment { lhs, rhs, .. } => {
            walk_expr(lhs, byte, best);
            walk_expr(rhs, byte, best);
        }
        Expression::Unary { operand, .. } => walk_expr(operand, byte, best),
        Expression::Call {
            function,
            arguments,
            ..
        } => {
            walk_expr(function, byte, best);
            for a in arguments {
                walk_expr(&a.value, byte, best);
            }
        }
        Expression::OperatorCall {
            operator,
            arguments,
            target,
        } => {
            // The operator identifier is a distinct token: `shift{…} target`.
            if let Expression::Identifier(id) = operator.as_ref() {
                if id.span.start <= byte && byte < id.span.end {
                    offer(
                        best,
                        ident_ref_name(id),
                        id.span,
                        HitKind::OperatorName,
                        Some(id.name.clone()),
                    );
                }
            } else {
                walk_expr(operator, byte, best);
            }
            for a in arguments {
                walk_expr(&a.value, byte, best);
            }
            walk_expr(target, byte, best);
        }
        Expression::Subscript { base, index, .. } => {
            walk_expr(base, byte, best);
            walk_expr(index, byte, best);
        }
        Expression::Access {
            base,
            attribute,
            attribute_span,
        } => {
            walk_expr(base, byte, best);
            if let Some(span) = attribute_span {
                if span.start <= byte && byte < span.end {
                    offer(best, attribute.clone(), *span, HitKind::Attribute, None);
                }
            }
        }
        Expression::Parenthesized { inner, .. } => walk_expr(inner, byte, best),
    }
}

fn walk_literal(l: &Literal, byte: usize, best: &mut Option<Hit>) {
    match l {
        Literal::List { items, .. } => {
            for i in items {
                walk_expr(i, byte, best);
            }
        }
        Literal::Map { entries, .. } => {
            for (k, v) in entries {
                walk_expr(k, byte, best);
                walk_expr(v, byte, best);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Innermost call
// ---------------------------------------------------------------------------

/// The innermost call (plain or operator) whose span contains `byte`.
pub fn innermost_call<'a>(ast: &'a Ast, byte: usize) -> Option<CallAt<'a>> {
    let mut best: Option<(usize, CallAt<'a>)> = None;
    for item in &ast.items {
        walk_call_item(item, byte, &mut best);
    }
    best.map(|(_, c)| c)
}

fn call_better(len: usize, best: &Option<(usize, CallAt)>) -> bool {
    match best {
        None => true,
        Some((bl, _)) => len < *bl,
    }
}

fn walk_call_item<'a>(item: &'a AstItem, byte: usize, best: &mut Option<(usize, CallAt<'a>)>) {
    match item {
        AstItem::Import(_) => {}
        AstItem::Statement(st) => walk_call_stmt(st, byte, best),
        AstItem::Slide(s) => {
            for st in &s.statements {
                walk_call_stmt(st, byte, best);
            }
        }
    }
}

fn walk_call_stmt<'a>(st: &'a Statement, byte: usize, best: &mut Option<(usize, CallAt<'a>)>) {
    match st {
        Statement::Import(_) | Statement::Break(_) | Statement::Continue(_) => {}
        Statement::Let(l) => walk_call_expr(&l.value, byte, best),
        Statement::Var(v) => walk_call_expr(&v.value, byte, best),
        Statement::Mesh(m) => walk_call_expr(&m.value, byte, best),
        Statement::Param(p) => walk_call_expr(&p.value, byte, best),
        Statement::Print(p) => walk_call_expr(&p.value, byte, best),
        Statement::Play(p) => walk_call_expr(&p.value, byte, best),
        Statement::Return(r) => walk_call_expr(&r.value, byte, best),
        Statement::Dot(d) => walk_call_expr(&d.value, byte, best),
        Statement::Expression(e) => walk_call_expr(e, byte, best),
        Statement::If(i) => {
            walk_call_expr(&i.condition, byte, best);
            for s in &i.then {
                walk_call_stmt(s, byte, best);
            }
            if let Some(es) = &i.else_branch {
                for s in es {
                    walk_call_stmt(s, byte, best);
                }
            }
        }
        Statement::For(f) => {
            walk_call_expr(&f.iterable, byte, best);
            for s in &f.body {
                walk_call_stmt(s, byte, best);
            }
        }
        Statement::While(w) => {
            walk_call_expr(&w.condition, byte, best);
            for s in &w.body {
                walk_call_stmt(s, byte, best);
            }
        }
    }
}

fn walk_call_expr<'a>(e: &'a Expression, byte: usize, best: &mut Option<(usize, CallAt<'a>)>) {
    match e {
        Expression::Call {
            function,
            arguments,
            ..
        } => {
            let span = e.span();
            if span.start <= byte && byte < span.end {
                let len = span.end - span.start;
                if call_better(len, best) {
                    *best = Some((
                        len,
                        CallAt {
                            callee: function,
                            arguments,
                            active: arg_at(arguments, byte),
                            target: None,
                        },
                    ));
                }
            }
            walk_call_expr(function, byte, best);
            for a in arguments {
                walk_call_expr(&a.value, byte, best);
            }
        }
        Expression::OperatorCall {
            operator,
            arguments,
            target,
        } => {
            let span = e.span();
            if span.start <= byte && byte < span.end {
                let len = span.end - span.start;
                if call_better(len, best) {
                    *best = Some((
                        len,
                        CallAt {
                            callee: operator,
                            arguments,
                            active: arg_at(arguments, byte),
                            target: Some(target),
                        },
                    ));
                }
            }
            walk_call_expr(operator, byte, best);
            for a in arguments {
                walk_call_expr(&a.value, byte, best);
            }
            walk_call_expr(target, byte, best);
        }
        Expression::Literal(l) => match l {
            Literal::List { items, .. } => {
                for i in items {
                    walk_call_expr(i, byte, best);
                }
            }
            Literal::Map { entries, .. } => {
                for (k, v) in entries {
                    walk_call_expr(k, byte, best);
                    walk_call_expr(v, byte, best);
                }
            }
            _ => {}
        },
        Expression::Identifier(_) => {}
        Expression::Lambda(l) => match &l.body {
            LambdaBody::Inline(inner) => walk_call_expr(inner, byte, best),
            LambdaBody::Block(stmts) => {
                for s in stmts {
                    walk_call_stmt(s, byte, best);
                }
            }
        },
        Expression::Operator(inner) => walk_call_expr(inner, byte, best),
        Expression::Block(b) => {
            for s in &b.body {
                walk_call_stmt(s, byte, best);
            }
        }
        Expression::Anim(a) => {
            for s in &a.body {
                walk_call_stmt(s, byte, best);
            }
        }
        Expression::Binary { lhs, rhs, .. } | Expression::Assignment { lhs, rhs, .. } => {
            walk_call_expr(lhs, byte, best);
            walk_call_expr(rhs, byte, best);
        }
        Expression::Unary { operand, .. } => walk_call_expr(operand, byte, best),
        Expression::Subscript { base, index, .. } => {
            walk_call_expr(base, byte, best);
            walk_call_expr(index, byte, best);
        }
        Expression::Access { base, .. } => walk_call_expr(base, byte, best),
        Expression::Parenthesized { inner, .. } => walk_call_expr(inner, byte, best),
    }
}

fn arg_at(arguments: &[CallArg], byte: usize) -> Option<usize> {
    arguments
        .iter()
        .position(|a| a.span.start <= byte && byte < a.span.end)
}

/// The call whose callee token is exactly `span` (for call-aware hover:
/// hovering a call's name describes that call's parameters).
pub fn call_for_callee<'a>(ast: &'a Ast, span: Span) -> Option<CallAt<'a>> {
    let mut best: Option<(usize, CallAt<'a>)> = None;
    for item in &ast.items {
        walk_callee_item(item, span, &mut best);
    }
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

fn walk_callee_item<'a>(item: &'a AstItem, span: Span, best: &mut Option<(usize, CallAt<'a>)>) {
    match item {
        AstItem::Import(_) => {}
        AstItem::Statement(st) => walk_callee_stmt(st, span, best),
        AstItem::Slide(s) => {
            for st in &s.statements {
                walk_callee_stmt(st, span, best);
            }
        }
    }
}

fn walk_callee_stmt<'a>(st: &'a Statement, span: Span, best: &mut Option<(usize, CallAt<'a>)>) {
    match st {
        Statement::Import(_) | Statement::Break(_) | Statement::Continue(_) => {}
        Statement::Let(l) => walk_callee_expr(&l.value, span, best),
        Statement::Var(v) => walk_callee_expr(&v.value, span, best),
        Statement::Mesh(m) => walk_callee_expr(&m.value, span, best),
        Statement::Param(p) => walk_callee_expr(&p.value, span, best),
        Statement::Print(p) => walk_callee_expr(&p.value, span, best),
        Statement::Play(p) => walk_callee_expr(&p.value, span, best),
        Statement::Return(r) => walk_callee_expr(&r.value, span, best),
        Statement::Dot(d) => walk_callee_expr(&d.value, span, best),
        Statement::Expression(e) => walk_callee_expr(e, span, best),
        Statement::If(i) => {
            walk_callee_expr(&i.condition, span, best);
            for s in &i.then {
                walk_callee_stmt(s, span, best);
            }
            if let Some(es) = &i.else_branch {
                for s in es {
                    walk_callee_stmt(s, span, best);
                }
            }
        }
        Statement::For(f) => {
            walk_callee_expr(&f.iterable, span, best);
            for s in &f.body {
                walk_callee_stmt(s, span, best);
            }
        }
        Statement::While(w) => {
            walk_callee_expr(&w.condition, span, best);
            for s in &w.body {
                walk_callee_stmt(s, span, best);
            }
        }
    }
}

fn walk_callee_expr<'a>(e: &'a Expression, span: Span, best: &mut Option<(usize, CallAt<'a>)>) {
    let try_record = |e: &'a Expression,
                      callee: &'a Expression,
                      args: &'a [CallArg],
                      target: Option<&'a Expression>,
                      best: &mut Option<(usize, CallAt<'a>)>| {
        if !callee_matches(callee, span) {
            return;
        }
        let s = e.span();
        let len = s.end.saturating_sub(s.start);
        if call_better(len, best) {
            *best = Some((
                len,
                CallAt {
                    callee,
                    arguments: args,
                    active: arg_at(args, span.start),
                    target,
                },
            ));
        }
    };
    match e {
        Expression::Call {
            function,
            arguments,
            ..
        } => {
            try_record(e, function, arguments, None, best);
            walk_callee_expr(function, span, best);
            for a in arguments {
                walk_callee_expr(&a.value, span, best);
            }
        }
        Expression::OperatorCall {
            operator,
            arguments,
            target,
        } => {
            try_record(e, operator, arguments, Some(target), best);
            walk_callee_expr(operator, span, best);
            for a in arguments {
                walk_callee_expr(&a.value, span, best);
            }
            walk_callee_expr(target, span, best);
        }
        Expression::Literal(l) => match l {
            Literal::List { items, .. } => {
                for i in items {
                    walk_callee_expr(i, span, best);
                }
            }
            Literal::Map { entries, .. } => {
                for (k, v) in entries {
                    walk_callee_expr(k, span, best);
                    walk_callee_expr(v, span, best);
                }
            }
            _ => {}
        },
        Expression::Identifier(_) => {}
        Expression::Lambda(l) => match &l.body {
            LambdaBody::Inline(inner) => walk_callee_expr(inner, span, best),
            LambdaBody::Block(stmts) => {
                for s in stmts {
                    walk_callee_stmt(s, span, best);
                }
            }
        },
        Expression::Operator(inner) => walk_callee_expr(inner, span, best),
        Expression::Block(b) => {
            for s in &b.body {
                walk_callee_stmt(s, span, best);
            }
        }
        Expression::Anim(a) => {
            for s in &a.body {
                walk_callee_stmt(s, span, best);
            }
        }
        Expression::Binary { lhs, rhs, .. } | Expression::Assignment { lhs, rhs, .. } => {
            walk_callee_expr(lhs, span, best);
            walk_callee_expr(rhs, span, best);
        }
        Expression::Unary { operand, .. } => walk_callee_expr(operand, span, best),
        Expression::Subscript { base, index, .. } => {
            walk_callee_expr(base, span, best);
            walk_callee_expr(index, span, best);
        }
        Expression::Access { base, .. } => walk_callee_expr(base, span, best),
        Expression::Parenthesized { inner, .. } => walk_callee_expr(inner, span, best),
    }
}

/// Every `operator_call` in the AST whose operator identifier matches
/// `name` (for references on operators,.
pub fn operator_call_sites<'a>(ast: &'a Ast, name: &str) -> Vec<Span> {
    let mut out = Vec::new();
    for item in &ast.items {
        op_sites_item(item, name, &mut out);
    }
    out
}

fn op_sites_item<'a>(item: &'a AstItem, name: &str, out: &mut Vec<Span>) {
    match item {
        AstItem::Import(_) => {}
        AstItem::Statement(st) => op_sites_stmt(st, name, out),
        AstItem::Slide(s) => {
            for st in &s.statements {
                op_sites_stmt(st, name, out);
            }
        }
    }
}

fn op_sites_stmt<'a>(st: &'a Statement, name: &str, out: &mut Vec<Span>) {
    match st {
        Statement::Import(_) | Statement::Break(_) | Statement::Continue(_) => {}
        Statement::Let(l) => op_sites_expr(&l.value, name, out),
        Statement::Var(v) => op_sites_expr(&v.value, name, out),
        Statement::Mesh(m) => op_sites_expr(&m.value, name, out),
        Statement::Param(p) => op_sites_expr(&p.value, name, out),
        Statement::Print(p) => op_sites_expr(&p.value, name, out),
        Statement::Play(p) => op_sites_expr(&p.value, name, out),
        Statement::Return(r) => op_sites_expr(&r.value, name, out),
        Statement::Dot(d) => op_sites_expr(&d.value, name, out),
        Statement::Expression(e) => op_sites_expr(e, name, out),
        Statement::If(i) => {
            op_sites_expr(&i.condition, name, out);
            for s in &i.then {
                op_sites_stmt(s, name, out);
            }
            if let Some(es) = &i.else_branch {
                for s in es {
                    op_sites_stmt(s, name, out);
                }
            }
        }
        Statement::For(f) => {
            op_sites_expr(&f.iterable, name, out);
            for s in &f.body {
                op_sites_stmt(s, name, out);
            }
        }
        Statement::While(w) => {
            op_sites_expr(&w.condition, name, out);
            for s in &w.body {
                op_sites_stmt(s, name, out);
            }
        }
    }
}

fn op_sites_expr<'a>(e: &'a Expression, name: &str, out: &mut Vec<Span>) {
    match e {
        Expression::OperatorCall {
            operator,
            arguments,
            target,
        } => {
            if let Expression::Identifier(id) = operator.as_ref() {
                if ident_ref_name(id) == name {
                    out.push(id.span);
                }
            }
            for a in arguments {
                op_sites_expr(&a.value, name, out);
            }
            op_sites_expr(target, name, out);
        }
        Expression::Call {
            function,
            arguments,
            ..
        } => {
            op_sites_expr(function, name, out);
            for a in arguments {
                op_sites_expr(&a.value, name, out);
            }
        }
        Expression::Literal(l) => match l {
            Literal::List { items, .. } => {
                for i in items {
                    op_sites_expr(i, name, out);
                }
            }
            Literal::Map { entries, .. } => {
                for (k, v) in entries {
                    op_sites_expr(k, name, out);
                    op_sites_expr(v, name, out);
                }
            }
            _ => {}
        },
        Expression::Identifier(_) => {}
        Expression::Lambda(l) => match &l.body {
            LambdaBody::Inline(inner) => op_sites_expr(inner, name, out),
            LambdaBody::Block(stmts) => {
                for s in stmts {
                    op_sites_stmt(s, name, out);
                }
            }
        },
        Expression::Operator(inner) => op_sites_expr(inner, name, out),
        Expression::Block(b) => {
            for s in &b.body {
                op_sites_stmt(s, name, out);
            }
        }
        Expression::Anim(a) => {
            for s in &a.body {
                op_sites_stmt(s, name, out);
            }
        }
        Expression::Binary { lhs, rhs, .. } | Expression::Assignment { lhs, rhs, .. } => {
            op_sites_expr(lhs, name, out);
            op_sites_expr(rhs, name, out);
        }
        Expression::Unary { operand, .. } => op_sites_expr(operand, name, out),
        Expression::Subscript { base, index, .. } => {
            op_sites_expr(base, name, out);
            op_sites_expr(index, name, out);
        }
        Expression::Access { base, .. } => op_sites_expr(base, name, out),
        Expression::Parenthesized { inner, .. } => op_sites_expr(inner, name, out),
    }
}

/// The lambda behind the binding whose *name token* is `span`
/// (`let f = |a| …`), for function-aware hover.
pub fn lambda_at_span<'a>(ast: &'a Ast, span: Span) -> Option<&'a Lambda> {
    fn stmt_lambda<'a>(st: &'a Statement, span: Span) -> Option<&'a Lambda> {
        match st {
            Statement::Let(l) => match &l.name {
                Pattern::Identifier { span: ns, .. } if *ns == span => value_lambda(&l.value),
                _ => None,
            },
            Statement::Var(v) => match &v.name {
                Pattern::Identifier { span: ns, .. } if *ns == span => value_lambda(&v.value),
                _ => None,
            },
            _ => None,
        }
    }
    for item in &ast.items {
        match item {
            AstItem::Statement(st) => {
                if let Some(l) = stmt_lambda(st, span) {
                    return Some(l);
                }
            }
            AstItem::Slide(s) => {
                for st in &s.statements {
                    if let Some(l) = stmt_lambda(st, span) {
                        return Some(l);
                    }
                }
            }
            AstItem::Import(_) => {}
        }
    }
    None
}
