//! Call-site and reference semantic lints aligned with Monocurl's runtime
//! (`executor::invoke::bind_labeled_arguments`):
//! - `&name` used on a symbol that is not param/mesh/ref-arg;
//! - ref-arguments of lambda/operator calls that are not explicit `&param`
//!   values or lists of them;
//! - argument count validation (too few, too many, missing required slot when
//!   labeled arguments are used);
//! - duplicate argument labels (ERROR for duplicate parameter labels, WARNING
//!   for duplicate alias labels).
//!
//! Note: labels that do not match a parameter name are valid *aliases* in
//! Monocurl (they bind positionally and enable attribute access like `f_inv.x_arg`
//! and `Lerp` animation), so unknown labels are intentionally not flagged.

use std::collections::HashSet;

use crate::analysis::{Analysis, DefKind, ParamInfo};
use crate::ast::*;
use crate::document::Document;
use crate::imports::ImportInfo;
use crate::lints::make_diag_code;
use crate::stdlib::{AsyncStdlibIndex, SymKind};
use async_lsp::lsp_types::{Diagnostic, DiagnosticSeverity};

const REF_SYNTAX: &str = "mcld/ref-syntax";
const ARG_COUNT: &str = "mcld/arg-count";
const ARG_DUPLICATE: &str = "mcld/arg-duplicate";

/// Result of binding call arguments to an effective parameter slice using
/// Monocurl's rules: matching labels claim their parameter slot first, then
/// unlabeled and alias-labeled arguments fill remaining free slots left to right.
#[derive(Debug, Clone)]
pub struct BoundArgs {
    /// For each parameter slot, the index into `args` that bound to it.
    pub slots: Vec<Option<usize>>,
    /// For each argument index, the parameter slot it bound to (if any).
    pub arg_to_slot: Vec<Option<usize>>,
    /// Duplicate labels encountered: `(span, label, is_param_label)`.
    pub duplicates: Vec<(Span, String, bool)>,
}

/// Bind `args` to `params` (with operator target already sliced off if needed).
pub fn bind_args(params: &[ParamInfo], args: &[CallArg]) -> BoundArgs {
    let mut slots: Vec<Option<usize>> = vec![None; params.len()];
    let mut arg_to_slot: Vec<Option<usize>> = vec![None; args.len()];
    let mut positional_pending: Vec<usize> = Vec::new();
    let mut duplicates: Vec<(Span, String, bool)> = Vec::new();
    let mut seen_aliases: HashSet<&str> = HashSet::new();

    for (arg_idx, arg) in args.iter().enumerate() {
        if let Some(label) = arg.label.as_deref() {
            if let Some(slot_idx) = params.iter().position(|p| p.name == label) {
                if slots[slot_idx].is_some() {
                    duplicates.push((arg.span, label.to_string(), true));
                } else {
                    slots[slot_idx] = Some(arg_idx);
                    arg_to_slot[arg_idx] = Some(slot_idx);
                }
            } else {
                if !seen_aliases.insert(label) {
                    duplicates.push((arg.span, label.to_string(), false));
                }
                positional_pending.push(arg_idx);
            }
        } else {
            positional_pending.push(arg_idx);
        }
    }

    let mut next_free = 0usize;
    for arg_idx in positional_pending {
        while next_free < slots.len() && slots[next_free].is_some() {
            next_free += 1;
        }
        if next_free < slots.len() {
            slots[next_free] = Some(arg_idx);
            arg_to_slot[arg_idx] = Some(next_free);
            next_free += 1;
        }
    }

    BoundArgs {
        slots,
        arg_to_slot,
        duplicates,
    }
}

/// Resolve a callee expression to its parameter list and whether it is an
/// operator definition (whose first parameter is the trailing target).
pub fn resolve_call_params(
    callee: &Expression,
    analysis: &Analysis,
    stdlib: Option<&AsyncStdlibIndex>,
    imports: Option<&[ImportInfo]>,
) -> Option<(Vec<ParamInfo>, bool)> {
    match unparen(callee) {
        Expression::Lambda(l) => Some((
            l.args
                .iter()
                .map(|a| ParamInfo {
                    name: a.name.clone(),
                    is_reference: a.is_reference,
                    has_default: a.default.is_some(),
                })
                .collect(),
            false,
        )),
        Expression::Operator(inner) => {
            if let Expression::Lambda(l) = unparen(inner) {
                Some((
                    l.args
                        .iter()
                        .map(|a| ParamInfo {
                            name: a.name.clone(),
                            is_reference: a.is_reference,
                            has_default: a.default.is_some(),
                        })
                        .collect(),
                    true,
                ))
            } else {
                None
            }
        }
        Expression::Identifier(id) => {
            let name = match &id.name {
                IdentifierRef::Value(n)
                | IdentifierRef::Reference(n)
                | IdentifierRef::Stateful(n) => n,
            };
            // Local binding (shadows stdlib and user-module imports).
            if let Some(d) = analysis.resolve(name, id.span.start) {
                return d.params.clone().map(|p| (p, d.is_operator));
            }
            // Stdlib symbol from an imported module.
            if let Some(stdlib) = stdlib {
                if let Some(sym) = stdlib.lookup(name) {
                    let imported = analysis.imported_modules().iter().any(|m| *m == sym.module);
                    if imported && matches!(sym.kind, SymKind::Function | SymKind::Operator) {
                        let params = sym
                            .params
                            .iter()
                            .map(|p| ParamInfo {
                                name: p.name.clone(),
                                is_reference: p.is_ref,
                                has_default: p.default.is_some(),
                            })
                            .collect();
                        return Some((params, sym.is_operator));
                    }
                }
            }
            // Exported callable from an imported user module.
            if let Some(imports) = imports {
                if let Some(info) = crate::imports::module_exporting(imports, name) {
                    if let Some(path) = info.path.as_deref() {
                        return crate::imports::module_callable_params(path, name);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

pub fn compute(ast: &Ast, doc: &Document, analysis: &Analysis) -> Vec<Diagnostic> {
    compute_with_context(ast, doc, analysis, None, None)
}

pub fn compute_with_context(
    ast: &Ast,
    doc: &Document,
    analysis: &Analysis,
    stdlib: Option<&AsyncStdlibIndex>,
    imports: Option<&[ImportInfo]>,
) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    crate::ast::for_each_expr(ast, &mut |e| match e {
        Expression::Identifier(id) => {
            if let IdentifierRef::Reference(n) = &id.name {
                if let Some(d) = analysis.resolve(n, id.span.start) {
                    if !matches!(d.kind, DefKind::Param | DefKind::Mesh)
                        && !analysis.is_ref_arg_at(n, id.span.start)
                    {
                        out.push(make_diag_code(
                            doc,
                            id.span,
                            DiagnosticSeverity::ERROR,
                            format!("cannot reference '{n}' as it is not a mesh or param variable"),
                            REF_SYNTAX,
                        ));
                    }
                }
            }
        }
        Expression::Call {
            function,
            arguments,
            native,
            ..
        } => {
            if !native {
                check_call(
                    function,
                    arguments,
                    false,
                    e.span(),
                    analysis,
                    stdlib,
                    imports,
                    doc,
                    &mut out,
                );
            }
        }
        Expression::OperatorCall {
            operator,
            arguments,
            ..
        } => {
            check_call(
                operator,
                arguments,
                true,
                e.span(),
                analysis,
                stdlib,
                imports,
                doc,
                &mut out,
            );
        }
        _ => {}
    });
    out
}

#[allow(clippy::too_many_arguments)]
fn check_call(
    callee: &Expression,
    args: &[CallArg],
    is_operator_call: bool,
    call_span: Span,
    analysis: &Analysis,
    stdlib: Option<&AsyncStdlibIndex>,
    imports: Option<&[ImportInfo]>,
    doc: &Document,
    out: &mut Vec<Diagnostic>,
) {
    let Some((params, _is_operator_def)) = resolve_call_params(callee, analysis, stdlib, imports)
    else {
        return;
    };
    let effective = if is_operator_call {
        if params.is_empty() {
            return;
        }
        &params[1..]
    } else {
        &params[..]
    };

    let bound = bind_args(effective, args);

    // 1. Reference argument alignment (using the slot each arg actually binds to).
    for (arg_idx, arg) in args.iter().enumerate() {
        let target_ref = bound.arg_to_slot[arg_idx]
            .and_then(|s| effective.get(s))
            .is_some_and(|p| p.is_reference);
        if target_ref && !is_reference_arg_value(&arg.value) {
            out.push(make_diag_code(
                doc,
                arg.span,
                DiagnosticSeverity::ERROR,
                "reference arguments must be explicit &param, &mesh, &reference values, or list literals of references".to_string(),
                REF_SYNTAX,
            ));
        }
    }

    // 2. Duplicate labels.
    for (span, label, is_param_label) in bound.duplicates {
        let (severity, msg) = if is_param_label {
            (
                DiagnosticSeverity::ERROR,
                format!("argument '{label}' given more than once"),
            )
        } else {
            (
                DiagnosticSeverity::WARNING,
                format!("duplicate argument label '{label}'"),
            )
        };
        out.push(make_diag_code(doc, span, severity, msg, ARG_DUPLICATE));
    }

    // Skip arity / missing-required checks if the callee's own parameter list
    // violates required-before-default ordering (already flagged as arg-order).
    if has_arg_order_violation(effective) {
        return;
    }

    let min_args = effective.iter().filter(|p| !p.has_default).count();
    let max_args = effective.len();

    // 3. Too many / too few arguments.
    if args.len() > max_args {
        let span = args.get(max_args).map(|a| a.span).unwrap_or(call_span);
        let msg = if is_operator_call {
            format!(
                "too many arguments for operator: expected at most {max_args}, got {}",
                args.len()
            )
        } else {
            format!(
                "too many arguments: expected at most {max_args}, got {}",
                args.len()
            )
        };
        out.push(make_diag_code(
            doc,
            span,
            DiagnosticSeverity::ERROR,
            msg,
            ARG_COUNT,
        ));
    } else if args.len() < min_args {
        let msg = if is_operator_call {
            format!(
                "too few arguments for operator: expected at least {min_args}, got {}",
                args.len()
            )
        } else {
            format!(
                "too few arguments: expected at least {min_args}, got {}",
                args.len()
            )
        };
        out.push(make_diag_code(
            doc,
            call_span,
            DiagnosticSeverity::ERROR,
            msg,
            ARG_COUNT,
        ));
    } else {
        // 4. Required parameter left unfilled when labeled arguments jump ahead.
        for (slot_idx, param) in effective.iter().enumerate() {
            if !param.has_default && bound.slots[slot_idx].is_none() {
                out.push(make_diag_code(
                    doc,
                    call_span,
                    DiagnosticSeverity::ERROR,
                    format!("missing required argument '{}'", param.name),
                    ARG_COUNT,
                ));
            }
        }
    }
}

fn has_arg_order_violation(params: &[ParamInfo]) -> bool {
    let mut saw_default = false;
    for p in params {
        if p.has_default {
            saw_default = true;
        } else if saw_default {
            return true;
        }
    }
    false
}

fn is_reference_arg_value(v: &Expression) -> bool {
    match unparen(v) {
        Expression::Identifier(id) => matches!(id.name, IdentifierRef::Reference(_)),
        Expression::Literal(Literal::List { items: elems, .. }) => {
            elems.iter().all(is_reference_arg_value)
        }
        _ => false,
    }
}
