//! Folding ranges: slides, lambda bodies, block/anim bodies,
//! if/else branches, loop bodies, multi-line list/map literals, multi-line
//! call argument lists, contiguous doc/line comment blocks, and import groups.
//! All ranges already exist in the AST (or, for comments, in the comment list).

use crate::ast::*;
use crate::document::Document;
use crate::positions::byte_range_to_lsp;
use async_lsp::lsp_types::{FoldingRange, FoldingRangeKind};

/// Folding ranges for a document, sorted by start position.
pub fn folding_ranges(doc: &Document) -> Vec<FoldingRange> {
    let mut out: Vec<FoldingRange> = Vec::new();
    let mut import_run: Option<(usize, usize)> = None;
    for item in &doc.ast.items {
        match item {
            AstItem::Import(imp) => match import_run {
                None => import_run = Some((imp.span.start, imp.span.end)),
                Some((s, _)) => import_run = Some((s, imp.span.end)),
            },
            AstItem::Statement(st) => {
                if let Some((s, e)) = import_run.take() {
                    push(
                        &mut out,
                        doc,
                        Span::new(s, e),
                        Some(FoldingRangeKind::Imports),
                    );
                }
                fold_stmt(st, doc, &mut out);
            }
            AstItem::Slide(s) => {
                if let Some((start, end)) = import_run.take() {
                    push(
                        &mut out,
                        doc,
                        Span::new(start, end),
                        Some(FoldingRangeKind::Imports),
                    );
                }
                push(&mut out, doc, s.span, None);
                for st in &s.statements {
                    fold_stmt(st, doc, &mut out);
                }
            }
        }
    }
    if let Some((s, e)) = import_run {
        push(
            &mut out,
            doc,
            Span::new(s, e),
            Some(FoldingRangeKind::Imports),
        );
    }

    // Contiguous comment blocks fold as one unit (separating doc-comment
    // blocks from ordinary `#` comment blocks and splitting across code).
    let text = doc.text();
    let mut comment_run: Option<(bool, usize, usize)> = None;
    for c in &doc.comments {
        match comment_run {
            Some((is_doc, start, prev_end))
                if is_doc == c.is_doc && only_whitespace_between(&text, prev_end, c.span.start) =>
            {
                comment_run = Some((is_doc, start, c.span.end));
            }
            Some((_, start, end)) => {
                push(
                    &mut out,
                    doc,
                    Span::new(start, end),
                    Some(FoldingRangeKind::Comment),
                );
                comment_run = Some((c.is_doc, c.span.start, c.span.end));
            }
            None => {
                comment_run = Some((c.is_doc, c.span.start, c.span.end));
            }
        }
    }
    if let Some((_, start, end)) = comment_run {
        push(
            &mut out,
            doc,
            Span::new(start, end),
            Some(FoldingRangeKind::Comment),
        );
    }

    out.sort_by_key(|r| (r.start_line, r.start_character.unwrap_or(0)));
    out
}

/// A comment run continues only across a single line break. A blank or
/// whitespace-only line starts a new run instead of being folded with it.
fn only_whitespace_between(source: &str, from: usize, to: usize) -> bool {
    source.get(from..to).is_some_and(|s| {
        s.bytes().all(|b| b.is_ascii_whitespace()) && s.bytes().filter(|&b| b == b'\n').count() <= 1
    })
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
        .map(|s| s.span())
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
