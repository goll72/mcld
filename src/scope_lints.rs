//! Reference-related semantic lints (the scoped walk itself — shadowing,
//! arg ordering, captures — now lives in `crate::analysis`):
//! - `&name` used on a symbol that is not param/mesh/ref-arg;
//! - ref-arguments of lambda calls that are not explicit `&param` values
//!   or lists of them (checked for inline lambdas *and* identifier-bound
//!   lambdas, via `Analysis::lambda_params_at`).

use crate::analysis::{Analysis, DefKind};
use crate::ast::*;
use crate::document::Document;
use crate::lints::make_diag_code;
use async_lsp::lsp_types::{Diagnostic, DiagnosticSeverity};

pub fn compute(ast: &Ast, doc: &Document, analysis: &Analysis) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    crate::ast::for_each_expr(ast, &mut |e| match e {
        Expression::Identifier(id) => {
            if let IdentifierRef::Reference(n) = &id.name {
                if let Some(d) = analysis.resolve(n, id.span.start) {
                    if !matches!(d.kind, DefKind::Param | DefKind::Mesh) && !analysis.is_ref_arg(n)
                    {
                        out.push(diag(
                            doc,
                            id.span,
                            DiagnosticSeverity::ERROR,
                            format!("cannot reference '{n}' as it is not a mesh or param variable"),
                        ));
                    }
                }
            }
        }
        Expression::Call {
            function,
            arguments,
            ..
        } => {
            check_call_alignment(function, arguments, analysis, doc, &mut out);
        }
        Expression::OperatorCall {
            operator,
            arguments,
            ..
        } => {
            check_call_alignment(operator, arguments, analysis, doc, &mut out);
        }
        _ => {}
    });
    out
}

fn check_call_alignment(
    callee: &Expression,
    args: &[CallArg],
    analysis: &Analysis,
    doc: &Document,
    out: &mut Vec<Diagnostic>,
) {
    let params: Option<Vec<(String, bool)>> = match callee {
        Expression::Lambda(l) => Some(
            l.args
                .iter()
                .map(|a| (a.name.clone(), a.is_reference))
                .collect(),
        ),
        Expression::Identifier(id) => {
            // `let f = |&x| ...; f(1)` — resolve f to its definition; if the
            // definition is a lambda, use its recorded parameters.
            let name = match &id.name {
                IdentifierRef::Value(n)
                | IdentifierRef::Reference(n)
                | IdentifierRef::Stateful(n) => n,
            };
            analysis
                .resolve(name, id.span.start)
                .and_then(|d| analysis.lambda_params_at(d.span.start).map(|p| p.to_vec()))
        }
        _ => None,
    };
    let Some(params) = params else { return };
    check_lambda_args_alignment(&params, args, doc, out);
}

fn check_lambda_args_alignment(
    params: &[(String, bool)],
    args: &[CallArg],
    doc: &Document,
    out: &mut Vec<Diagnostic>,
) {
    for (i, arg) in args.iter().enumerate() {
        let target_ref = match arg
            .label
            .as_deref()
            .and_then(|lbl| params.iter().find(|(n, _)| n == lbl))
        {
            Some((_, r)) => *r,
            None => params.get(i).map(|(_, r)| *r).unwrap_or(false),
        };
        if target_ref && !is_reference_arg_value(&arg.value) {
            out.push(diag(
                doc,
                arg.span,
                DiagnosticSeverity::ERROR,
                "reference arguments must be explicit &param, &mesh, &reference values, or list literals of references".to_string(),
            ));
        }
    }
}

fn is_reference_arg_value(v: &Expression) -> bool {
    match v {
        Expression::Identifier(id) => matches!(id.name, IdentifierRef::Reference(_)),
        Expression::Literal(Literal::List { items: elems, .. }) => {
            elems.iter().all(is_reference_arg_value)
        }
        _ => false,
    }
}

fn diag(doc: &Document, span: Span, severity: DiagnosticSeverity, message: String) -> Diagnostic {
    make_diag_code(doc, span, severity, message, "mcld/ref-syntax")
}
