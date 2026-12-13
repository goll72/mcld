//! Document highlight: the same occurrence set as references,
//! tagged Text / Read / Write (a use that is an assignment's left-hand
//! side is a Write).

use crate::ast::{AssignOp, Expression, IdentifierRef, Statement};
use crate::document::Document;
use crate::goto;
use crate::positions::{byte_range_to_lsp, position_to_byte};
use crate::stdlib::StdlibIndex;
use async_lsp::lsp_types::{DocumentHighlight, Position, Range};

pub fn document_highlight(
    stdlib: &StdlibIndex,
    doc: &Document,
    position: Position,
) -> Option<Vec<DocumentHighlight>> {
    let occ = goto::occurrences(stdlib, doc, position)?;
    let assigned = assignment_targets(&doc.ast);
    let out = occ
        .spans
        .iter()
        .map(|span| {
            let span = *span;
            DocumentHighlight {
                range: byte_range_to_lsp(&doc.rope, span.start..span.end),
                kind: Some(if assigned.contains(&span) {
                    async_lsp::lsp_types::DocumentHighlightKind::WRITE
                } else if occ.def_span == Some(span) {
                    async_lsp::lsp_types::DocumentHighlightKind::TEXT
                } else {
                    async_lsp::lsp_types::DocumentHighlightKind::READ
                }),
            }
        })
        .collect();
    Some(out)
}

/// Spans of identifier expressions used as an assignment's left-hand side.
fn assignment_targets(ast: &crate::ast::Ast) -> std::collections::HashSet<crate::ast::Span> {
    let mut out = std::collections::HashSet::new();
    crate::ast::for_each_expr(ast, &mut |e| match e {
        Expression::Assignment { lhs, op, .. } => {
            let target = crate::ast::unparen(lhs);
            if let Expression::Identifier(id) = target {
                // Only plain assignment moves the whole binding; `.=`
                // mutates in place, which reads and writes.
                let _ = matches!(op, AssignOp::Assign);
                out.insert(id.span);
            }
        }
        _ => {}
    });
    // Stateful references (`$x`) also write.
    crate::ast::for_each_expr(ast, &mut |e| {
        if let Expression::Identifier(id) = e {
            if matches!(id.name, IdentifierRef::Stateful(_)) {
                out.insert(id.span);
            }
        }
    });
    out
}

/// Convenience for tests/rename: ranges of all occurrences.
pub fn highlight_ranges(stdlib: &StdlibIndex, doc: &Document, position: Position) -> Vec<Range> {
    document_highlight(stdlib, doc, position)
        .unwrap_or_default()
        .into_iter()
        .map(|h| h.range)
        .collect()
}

/// Statement walk kept for symmetry with other providers.
#[allow(dead_code)]
fn walk_stmt(st: &Statement) {
    let _ = st;
}

/// Byte of a position (re-export for callers).
pub fn byte_of(doc: &Document, position: Position) -> usize {
    position_to_byte(&doc.rope, position)
}
