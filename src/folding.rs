//! Folding ranges: slides, lambda bodies, block/anim bodies,
//! if/else branches, loop bodies, multi-line list/map literals, multi-line
//! call argument lists and doc-comment blocks. All ranges already exist in
//! the AST (or, for comments, in the comment list).

use crate::ast::*;
use crate::document::Document;
use crate::positions::byte_range_to_lsp;
use async_lsp::lsp_types::FoldingRange;

/// Folding ranges for a document, sorted by start position.
pub fn folding_ranges(doc: &Document) -> Vec<FoldingRange> {
    let mut out: Vec<FoldingRange> = Vec::new();
    for item in &doc.ast.items {
        match item {
            AstItem::Import(_) => {}
            AstItem::Statement(st) => fold_stmt(st, doc, &mut out),
            AstItem::Slide(s) => {
                push(&mut out, doc, s.span, None);
                for st in &s.statements {
                    fold_stmt(st, doc, &mut out);
                }
            }
        }
    }
    // Doc-comment blocks fold as one unit.
    let mut block: Option<(usize, usize)> = None;
    for c in &doc.comments {
        if !c.is_doc {
            continue;
        }
        match block {
            None => block = Some((c.span.start, c.span.end)),
            Some((s, _)) => block = Some((s, c.span.end)),
        }
    }
    if let Some((start, end)) = block {
        push(&mut out, doc, Span::new(start, end), None);
    }
    out.sort_by_key(|r| (r.start_line, r.start_character.unwrap_or(0)));
    out
}

fn push(
    out: &mut Vec<FoldingRange>,
    doc: &Document,
    span: Span,
    kind: Option<async_lsp::lsp_types::FoldingRangeKind>,
) {
    let range = byte_range_to_lsp(&doc.rope, span.start..span.end);
    if range.end.line <= range.start.line {
        return; // single-line: nothing to fold
    }
    out.push(FoldingRange {
        start_line: range.start.line,
        start_character: Some(range.start.character),
        end_line: range.end.line,
        end_character: Some(range.end.character),
        kind,
        collapsed_text: None,
    });
}

fn fold_stmt(st: &Statement, doc: &Document, out: &mut Vec<FoldingRange>) {
    match st {
        Statement::Let(l) => fold_expr(&l.value, doc, out),
        Statement::Var(v) => fold_expr(&v.value, doc, out),
        Statement::Mesh(m) => fold_expr(&m.value, doc, out),
        Statement::Param(p) => fold_expr(&p.value, doc, out),
        Statement::Print(p) => fold_expr(&p.value, doc, out),
        Statement::Play(p) => fold_expr(&p.value, doc, out),
        Statement::Return(r) => fold_expr(&r.value, doc, out),
        Statement::Dot(d) => fold_expr(&d.value, doc, out),
        Statement::Expression(e) => fold_expr(e, doc, out),
        Statement::If(i) => {
            fold_expr(&i.condition, doc, out);
            fold_body(&i.then, i.span, doc, out);
            if let Some(es) = &i.else_branch {
                fold_body(es, i.span, doc, out);
            }
        }
        Statement::For(f) => {
            fold_expr(&f.iterable, doc, out);
            fold_body(&f.body, f.span, doc, out);
        }
        Statement::While(w) => {
            fold_expr(&w.condition, doc, out);
            fold_body(&w.body, w.span, doc, out);
        }
        Statement::Import(_) | Statement::Break(_) | Statement::Continue(_) => {}
    }
}

/// Fold a statement group (if branch / loop body) using its statements'
/// spans — the braces are not in the AST, but the marker only needs the
/// start line.
fn fold_body(stmts: &[Statement], fallback: Span, doc: &Document, out: &mut Vec<FoldingRange>) {
    let span = stmts
        .iter()
        .map(stmt_span)
        .filter(|s| s.end > s.start)
        .reduce(|a, b| Span::new(a.start.min(b.start), a.end.max(b.end)))
        .unwrap_or(fallback);
    push(out, doc, span, None);
    for s in stmts {
        fold_stmt(s, doc, out);
    }
}

fn fold_expr(e: &Expression, doc: &Document, out: &mut Vec<FoldingRange>) {
    match e {
        Expression::Lambda(l) => {
            push(out, doc, l.span, None);
            match &l.body {
                LambdaBody::Inline(inner) => fold_expr(inner, doc, out),
                LambdaBody::Block(stmts) => {
                    for s in stmts {
                        fold_stmt(s, doc, out);
                    }
                }
            }
        }
        Expression::Block(b) => {
            push(out, doc, b.span, None);
            for s in &b.body {
                fold_stmt(s, doc, out);
            }
        }
        Expression::Anim(a) => {
            push(out, doc, a.span, None);
            for s in &a.body {
                fold_stmt(s, doc, out);
            }
        }
        Expression::Literal(l) => match l {
            Literal::List { span, items, .. } => {
                push(out, doc, *span, None);
                for i in items {
                    fold_expr(i, doc, out);
                }
            }
            Literal::Map { span, entries, .. } => {
                push(out, doc, *span, None);
                for (k, v) in entries {
                    fold_expr(k, doc, out);
                    fold_expr(v, doc, out);
                }
            }
            _ => {}
        },
        Expression::Call { .. } | Expression::OperatorCall { .. } => {
            push(out, doc, e.span(), None);
        }
        Expression::Binary { lhs, rhs, .. } | Expression::Assignment { lhs, rhs, .. } => {
            fold_expr(lhs, doc, out);
            fold_expr(rhs, doc, out);
        }
        Expression::Unary { operand, .. } => fold_expr(operand, doc, out),
        Expression::Subscript { base, index, .. } => {
            fold_expr(base, doc, out);
            fold_expr(index, doc, out);
        }
        Expression::Access { base, .. } => fold_expr(base, doc, out),
        Expression::Parenthesized { inner, .. } => fold_expr(inner, doc, out),
        Expression::Operator(inner) => fold_expr(inner, doc, out),
        Expression::Identifier(_) => {}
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
