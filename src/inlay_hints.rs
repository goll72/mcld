//! Inlay hints provider (`textDocument/inlayHint`).
//!
//! Emits parameter-name hints (`InlayHintKind::PARAMETER`) for unlabeled
//! positional arguments in function calls and operator calls, resolving
//! callees against local bindings, inline lambdas, imported stdlib symbols,
//! and exported user-module functions/operators via the shared
//! `scope_lints::{resolve_call_params, bind_args}` helpers.
//!
//! To stay unobtrusive:
//! - arguments that already carry a label (`name: value` or alias) are skipped;
//! - single-argument calls whose argument expression is an identifier with the
//!   exact same name as the parameter (e.g. `Circle(radius)`) are skipped;
//! - reference parameters are prefixed with `&` (e.g. `&meshes:`) so reference
//!   status is visible right at the call site;
//! - only hints whose position falls within the requested LSP range are returned.

use async_lsp::lsp_types::{InlayHint, InlayHintKind, InlayHintLabel, Position, Range};

use crate::analysis::{Analysis, ParamInfo};
use crate::ast::{unparen, CallArg, Expression, IdentifierRef, WalkEvent};
use crate::document::Document;
use crate::imports::ImportInfo;
use crate::positions::byte_offset_to_position;
use crate::scope_lints::{bind_args, resolve_call_params};
use crate::stdlib::StdlibIndex;

/// Compute inlay hints for `doc` within `range` (inclusive of start, exclusive
/// of end line/character when outside bounds).
pub fn inlay_hints(stdlib: &StdlibIndex, doc: &Document, range: Range) -> Vec<InlayHint> {
    let imports = doc.imports(stdlib);
    let analysis = doc.analysis_with_modules(stdlib, imports.clone());
    inlay_hints_with_context(doc, &analysis, stdlib, &imports, range)
}

pub fn inlay_hints_with_context(
    doc: &Document,
    analysis: &Analysis,
    stdlib: &StdlibIndex,
    imports: &[ImportInfo],
    range: Range,
) -> Vec<InlayHint> {
    let mut hints = Vec::new();
    crate::ast::walk_events(&doc.ast, &mut |ev| {
        if let WalkEvent::Expr(e) = ev {
            match e {
                Expression::Call {
                    function,
                    arguments,
                    native,
                    ..
                } => {
                    if !native {
                        collect_call_hints(
                            doc, function, arguments, false, analysis, stdlib, imports, range,
                            &mut hints,
                        );
                    }
                }
                Expression::OperatorCall {
                    operator,
                    arguments,
                    ..
                } => {
                    collect_call_hints(
                        doc, operator, arguments, true, analysis, stdlib, imports, range,
                        &mut hints,
                    );
                }
                _ => {}
            }
        }
    });
    hints.sort_by_key(|h| (h.position.line, h.position.character));
    hints
}

#[allow(clippy::too_many_arguments)]
fn collect_call_hints(
    doc: &Document,
    callee: &Expression,
    args: &[CallArg],
    is_operator_call: bool,
    analysis: &Analysis,
    stdlib: &StdlibIndex,
    imports: &[ImportInfo],
    range: Range,
    out: &mut Vec<InlayHint>,
) {
    if args.is_empty() {
        return;
    }
    let Some((params, _is_operator_def)) =
        resolve_call_params(callee, analysis, Some(stdlib), Some(imports))
    else {
        return;
    };
    let effective: &[ParamInfo] = if is_operator_call {
        if params.is_empty() {
            return;
        }
        &params[1..]
    } else {
        &params[..]
    };
    if effective.is_empty() {
        return;
    }

    let bound = bind_args(effective, args);
    for (arg_idx, arg) in args.iter().enumerate() {
        // Already labeled (either matching parameter name or alias).
        if arg.label.is_some() {
            continue;
        }
        let Some(slot_idx) = bound.arg_to_slot[arg_idx] else {
            continue;
        };
        let param = &effective[slot_idx];
        // Skip redundant hint when the argument is already an identifier with
        // the exact same name as the parameter (e.g. `Circle(radius)`).
        if arg_matches_param_name(&arg.value, &param.name) {
            continue;
        }
        let position = byte_offset_to_position(&doc.rope, arg.span.start);
        if !position_in_range(position, range) {
            continue;
        }
        let label = if param.is_reference {
            format!("&{}:", param.name)
        } else {
            format!("{}:", param.name)
        };
        out.push(InlayHint {
            position,
            label: InlayHintLabel::String(label),
            kind: Some(InlayHintKind::PARAMETER),
            text_edits: None,
            tooltip: None,
            padding_left: None,
            padding_right: Some(true),
            data: None,
        });
    }
}

fn arg_matches_param_name(expr: &Expression, param_name: &str) -> bool {
    match unparen(expr) {
        Expression::Identifier(id) => {
            let name = match &id.name {
                IdentifierRef::Value(n)
                | IdentifierRef::Reference(n)
                | IdentifierRef::Stateful(n) => n.as_str(),
            };
            name == param_name
        }
        _ => false,
    }
}

fn position_in_range(pos: Position, range: Range) -> bool {
    let after_start = pos.line > range.start.line
        || (pos.line == range.start.line && pos.character >= range.start.character);
    let before_end = pos.line < range.end.line
        || (pos.line == range.end.line && pos.character <= range.end.character);
    after_start && before_end
}
