//! Selection ranges: the chain of innermost enclosing spans at the
//! cursor, from the cursor pass's spans outward.

use crate::ast::*;
use crate::document::Document;
use crate::positions::byte_range_to_lsp;
use async_lsp::lsp_types::{Position, SelectionRange};

/// The innermost-enclosing-spans chain at `position`.
pub fn selection_ranges(doc: &Document, positions: &[Position]) -> Vec<SelectionRange> {
    positions
        .iter()
        .map(|pos| {
            let byte = crate::positions::position_to_byte(&doc.rope, *pos);
            let spans = enclosing_spans(&doc.ast, byte);
            // spans is ordered innermost → outermost; build the chain.
            let mut head: Option<Box<SelectionRange>> = None;
            for span in spans.into_iter().rev() {
                let range = byte_range_to_lsp(&doc.rope, span.start..span.end);
                head = Some(Box::new(SelectionRange {
                    range,
                    parent: head,
                }));
            }
            *head.unwrap_or_else(|| {
                Box::new(SelectionRange {
                    range: byte_range_to_lsp(&doc.rope, byte..byte),
                    parent: None,
                })
            })
        })
        .collect()
}

/// Every AST span that contains `byte`, innermost first.
fn enclosing_spans(ast: &Ast, byte: usize) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    for item in &ast.items {
        match item {
            AstItem::Import(i) => consider(i.span, byte, &mut out),
            AstItem::Statement(st) => enclosing_stmt(st, byte, &mut out),
            AstItem::Slide(s) => {
                consider(s.span, byte, &mut out);
                for st in &s.statements {
                    enclosing_stmt(st, byte, &mut out);
                }
            }
        }
    }
    out.sort_by_key(|s| s.end - s.start);
    out
}

fn consider(span: Span, byte: usize, out: &mut Vec<Span>) {
    if span.start <= byte && byte <= span.end && span.end > span.start {
        out.push(span);
    }
}

fn enclosing_stmt(st: &Statement, byte: usize, out: &mut Vec<Span>) {
    let span = stmt_span(st);
    if !(span.start <= byte && byte <= span.end) {
        return;
    }
    out.push(span);
    match st {
        Statement::Let(l) => {
            pattern_spans(&l.name, byte, out);
            enclosing_expr(&l.value, byte, out);
        }
        Statement::Var(v) => {
            pattern_spans(&v.name, byte, out);
            enclosing_expr(&v.value, byte, out);
        }
        Statement::Mesh(m) => enclosing_expr(&m.value, byte, out),
        Statement::Param(p) => enclosing_expr(&p.value, byte, out),
        Statement::Print(p) => enclosing_expr(&p.value, byte, out),
        Statement::Play(p) => enclosing_expr(&p.value, byte, out),
        Statement::Return(r) => enclosing_expr(&r.value, byte, out),
        Statement::Dot(d) => enclosing_expr(&d.value, byte, out),
        Statement::Expression(e) => enclosing_expr(e, byte, out),
        Statement::If(i) => {
            enclosing_expr(&i.condition, byte, out);
            for s in &i.then {
                enclosing_stmt(s, byte, out);
            }
            if let Some(es) = &i.else_branch {
                for s in es {
                    enclosing_stmt(s, byte, out);
                }
            }
        }
        Statement::For(f) => {
            pattern_spans(&f.pattern, byte, out);
            enclosing_expr(&f.iterable, byte, out);
            for s in &f.body {
                enclosing_stmt(s, byte, out);
            }
        }
        Statement::While(w) => {
            enclosing_expr(&w.condition, byte, out);
            for s in &w.body {
                enclosing_stmt(s, byte, out);
            }
        }
        Statement::Import(_) | Statement::Break(_) | Statement::Continue(_) => {}
    }
}

fn pattern_spans(p: &Pattern, byte: usize, out: &mut Vec<Span>) {
    match p {
        Pattern::Identifier { span, .. } => consider(*span, byte, out),
        Pattern::List { items, .. } => {
            for i in items {
                pattern_spans(i, byte, out);
            }
        }
    }
}

fn enclosing_expr(e: &Expression, byte: usize, out: &mut Vec<Span>) {
    let span = e.span();
    if !(span.start <= byte && byte <= span.end) {
        return;
    }
    out.push(span);
    match e {
        Expression::Literal(Literal::List { items, .. }) => {
            for i in items {
                enclosing_expr(i, byte, out);
            }
        }
        Expression::Literal(Literal::Map { entries, .. }) => {
            for (k, v) in entries {
                enclosing_expr(k, byte, out);
                enclosing_expr(v, byte, out);
            }
        }
        Expression::Identifier(_) => {}
        Expression::Lambda(l) => {
            for a in &l.args {
                consider(a.name_span.unwrap_or(a.span), byte, out);
                if let Some(d) = &a.default {
                    enclosing_expr(d, byte, out);
                }
            }
            match &l.body {
                LambdaBody::Inline(inner) => enclosing_expr(inner, byte, out),
                LambdaBody::Block(stmts) => {
                    for s in stmts {
                        enclosing_stmt(s, byte, out);
                    }
                }
            }
        }
        Expression::Operator(inner) => enclosing_expr(inner, byte, out),
        Expression::Block(b) => {
            for s in &b.body {
                enclosing_stmt(s, byte, out);
            }
        }
        Expression::Anim(a) => {
            for s in &a.body {
                enclosing_stmt(s, byte, out);
            }
        }
        Expression::Binary { lhs, rhs, .. } | Expression::Assignment { lhs, rhs, .. } => {
            enclosing_expr(lhs, byte, out);
            enclosing_expr(rhs, byte, out);
        }
        Expression::Unary { operand, .. } => enclosing_expr(operand, byte, out),
        Expression::Call {
            function,
            arguments,
            ..
        } => {
            enclosing_expr(function, byte, out);
            for a in arguments {
                enclosing_expr(&a.value, byte, out);
            }
        }
        Expression::OperatorCall {
            operator,
            arguments,
            target,
            ..
        } => {
            enclosing_expr(operator, byte, out);
            for a in arguments {
                enclosing_expr(&a.value, byte, out);
            }
            enclosing_expr(target, byte, out);
        }
        Expression::Subscript { base, index, .. } => {
            enclosing_expr(base, byte, out);
            enclosing_expr(index, byte, out);
        }
        Expression::Access { base, .. } => enclosing_expr(base, byte, out),
        Expression::Parenthesized { inner, .. } => enclosing_expr(inner, byte, out),
        Expression::Literal(_) => {}
    }
}

fn stmt_span(s: &Statement) -> Span {
    match s {
        Statement::Import(i) => i.span,
        Statement::Let(l) => l.span,
        Statement::Var(v) => v.span,
        Statement::Mesh(m) => m.span,
        Statement::Param(p) => p.span,
        Statement::Print(p) => p.span,
        Statement::Play(p) => p.span,
        Statement::Return(r) => r.span,
        Statement::Dot(d) => d.span,
        Statement::If(i) => i.span,
        Statement::For(f) => f.span,
        Statement::While(w) => w.span,
        Statement::Break(s) | Statement::Continue(s) => *s,
        Statement::Expression(_) => Span::new(0, 0),
    }
}
