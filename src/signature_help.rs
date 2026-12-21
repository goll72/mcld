//! Signature help provider for Monocurl.
//!
//! Finds the **innermost** call containing the cursor through the shared
//! cursor pass (`crate::cursor::innermost_call`), so `Circle(Sphere(1))`
//! shows `Sphere`'s signature when the cursor is inside `Sphere(1)`, and
//! zero-argument calls (`uprank{} x`) match too (spans come from
//! `Expression::span()`). Parameter label offsets are computed by locating
//! each parameter's text inside the label string.

use crate::analysis;
use crate::ast::{Expression, IdentifierExpr};
use crate::cursor;
use crate::document::Document;
use crate::positions::position_to_byte;
use crate::stdlib::{StdlibIndex, Symbol};
use async_lsp::lsp_types::{
    Documentation, ParameterInformation, ParameterLabel, Position, SignatureHelp,
    SignatureInformation,
};

/// Provide signature help at the given position.
pub fn signature_help(
    stdlib: &StdlibIndex,
    doc: &Document,
    position: Position,
) -> Option<SignatureHelp> {
    let byte = position_to_byte(&doc.rope, position);
    let analysis = doc.analysis(stdlib);

    // Innermost call: the signature of the call the cursor is actually in.
    if let Some(call) = cursor::innermost_call(&doc.ast, byte) {
        if let Some(sym) = resolve_callee_symbol(call.callee, &analysis, stdlib) {
            return Some(build_signature_help(
                &sym,
                call.arguments.len(),
                call.active,
                call.param_offset(),
            ));
        }
    }

    // Lambda parameters at the cursor (`|x, y|`).
    if let Some((params, current_param)) = find_lambda_at(&doc.ast, byte) {
        return Some(build_lambda_signature_help(params, current_param));
    }

    None
}

/// Resolve a call's callee to a stdlib symbol, restricted to the modules
/// the document imports (strict, consistent with hover/goto).
fn resolve_callee_symbol(
    callee: &Expression,
    analysis: &analysis::Analysis,
    stdlib: &StdlibIndex,
) -> Option<Symbol> {
    match callee {
        Expression::Identifier(id) => {
            let name = ident_name(id);
            if analysis.resolve(name, id.span.start).is_some() {
                return None;
            }
            let sym = stdlib.lookup(name)?;
            if analysis.imported_modules().iter().any(|m| *m == sym.module) {
                Some(sym.clone())
            } else {
                None
            }
        }
        Expression::Operator(inner) => resolve_callee_symbol(inner, analysis, stdlib),
        Expression::Parenthesized { inner, .. } => resolve_callee_symbol(inner, analysis, stdlib),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Lambda-at-cursor
// ---------------------------------------------------------------------------

fn find_lambda_at(ast: &crate::ast::Ast, byte: usize) -> Option<(Vec<String>, Option<usize>)> {
    for item in &ast.items {
        if let Some(result) = find_lambda_in_item(item, byte) {
            return Some(result);
        }
    }
    None
}

fn find_lambda_in_item(
    item: &crate::ast::AstItem,
    byte: usize,
) -> Option<(Vec<String>, Option<usize>)> {
    match item {
        crate::ast::AstItem::Import(_) => None,
        crate::ast::AstItem::Statement(stmt) => find_lambda_in_stmt(stmt, byte),
        crate::ast::AstItem::Slide(slide) => {
            for stmt in &slide.statements {
                if let Some(result) = find_lambda_in_stmt(stmt, byte) {
                    return Some(result);
                }
            }
            None
        }
    }
}

fn find_lambda_in_stmt(
    stmt: &crate::ast::Statement,
    byte: usize,
) -> Option<(Vec<String>, Option<usize>)> {
    match stmt {
        crate::ast::Statement::Let(l) => find_lambda_in_expr(&l.value, byte),
        crate::ast::Statement::Var(v) => find_lambda_in_expr(&v.value, byte),
        crate::ast::Statement::Mesh(m) => find_lambda_in_expr(&m.value, byte),
        crate::ast::Statement::Param(p) => find_lambda_in_expr(&p.value, byte),
        crate::ast::Statement::Print(p) => find_lambda_in_expr(&p.value, byte),
        crate::ast::Statement::Play(p) => find_lambda_in_expr(&p.value, byte),
        crate::ast::Statement::Return(r) => find_lambda_in_expr(&r.value, byte),
        crate::ast::Statement::Dot(d) => find_lambda_in_expr(&d.value, byte),
        crate::ast::Statement::If(i) => {
            if let Some(r) = find_lambda_in_expr(&i.condition, byte) {
                return Some(r);
            }
            for s in &i.then {
                if let Some(r) = find_lambda_in_stmt(s, byte) {
                    return Some(r);
                }
            }
            if let Some(else_branch) = &i.else_branch {
                for s in else_branch {
                    if let Some(r) = find_lambda_in_stmt(s, byte) {
                        return Some(r);
                    }
                }
            }
            None
        }
        crate::ast::Statement::For(f) => {
            if let Some(r) = find_lambda_in_expr(&f.iterable, byte) {
                return Some(r);
            }
            for s in &f.body {
                if let Some(r) = find_lambda_in_stmt(s, byte) {
                    return Some(r);
                }
            }
            None
        }
        crate::ast::Statement::While(w) => {
            if let Some(r) = find_lambda_in_expr(&w.condition, byte) {
                return Some(r);
            }
            for s in &w.body {
                if let Some(r) = find_lambda_in_stmt(s, byte) {
                    return Some(r);
                }
            }
            None
        }
        crate::ast::Statement::Expression(e) => find_lambda_in_expr(e, byte),
        _ => None,
    }
}

fn find_lambda_in_expr(expr: &Expression, byte: usize) -> Option<(Vec<String>, Option<usize>)> {
    match expr {
        Expression::Lambda(l) => {
            if l.span.start <= byte && byte < l.span.end {
                let param_names: Vec<String> = l.args.iter().map(|a| a.name.clone()).collect();
                let current_param = l
                    .args
                    .iter()
                    .position(|a| a.span.start <= byte && byte < a.span.end);
                return Some((param_names, current_param));
            }
            match &l.body {
                crate::ast::LambdaBody::Inline(e) => find_lambda_in_expr(e, byte),
                crate::ast::LambdaBody::Block(stmts) => {
                    for s in stmts {
                        if let Some(r) = find_lambda_in_stmt(s, byte) {
                            return Some(r);
                        }
                    }
                    None
                }
            }
        }
        Expression::Block(b) => {
            for s in &b.body {
                if let Some(r) = find_lambda_in_stmt(s, byte) {
                    return Some(r);
                }
            }
            None
        }
        Expression::Anim(a) => {
            for s in &a.body {
                if let Some(r) = find_lambda_in_stmt(s, byte) {
                    return Some(r);
                }
            }
            None
        }
        Expression::Binary { lhs, rhs, .. } => {
            find_lambda_in_expr(lhs, byte).or_else(|| find_lambda_in_expr(rhs, byte))
        }
        Expression::Assignment { lhs, rhs, .. } => {
            find_lambda_in_expr(lhs, byte).or_else(|| find_lambda_in_expr(rhs, byte))
        }
        Expression::Unary { operand, .. } => find_lambda_in_expr(operand, byte),
        Expression::Subscript { base, index, .. } => {
            find_lambda_in_expr(base, byte).or_else(|| find_lambda_in_expr(index, byte))
        }
        Expression::Access { base, .. } => find_lambda_in_expr(base, byte),
        Expression::Parenthesized { inner, .. } => find_lambda_in_expr(inner, byte),
        Expression::Call {
            function,
            arguments,
            ..
        } => find_lambda_in_expr(function, byte).or_else(|| {
            arguments
                .iter()
                .find_map(|arg| find_lambda_in_expr(&arg.value, byte))
        }),
        Expression::OperatorCall {
            operator,
            arguments,
            target,
            ..
        } => find_lambda_in_expr(operator, byte)
            .or_else(|| {
                arguments
                    .iter()
                    .find_map(|arg| find_lambda_in_expr(&arg.value, byte))
            })
            .or_else(|| find_lambda_in_expr(target, byte)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Signature construction
// ---------------------------------------------------------------------------

fn build_signature_help(
    sym: &Symbol,
    arg_count: usize,
    current_arg_idx: Option<usize>,
    param_offset: usize,
) -> SignatureHelp {
    let active_parameter = current_arg_idx.map(|i| (i + param_offset) as u32);
    let label = if sym.signature.is_empty() {
        format!("{}(", sym.name)
    } else if sym.signature.starts_with('(') || sym.signature.starts_with('|') {
        // Signature is just a parameter list, prepend the symbol name.
        format!("{}{}", sym.name, sym.signature)
    } else {
        sym.signature.clone()
    };

    // Locate each parameter's text inside the label: the label was
    // built by joining `name` / `name = default` parts, so walk forward.
    let offsets = param_label_offsets(&label, sym);

    let mut params = Vec::new();
    for (i, param) in sym.params.iter().enumerate() {
        let name_span = offsets.get(i).copied();
        let label_field = match name_span {
            Some((start, end)) => ParameterLabel::LabelOffsets([start, end]),
            None => ParameterLabel::Simple(param.name.clone()),
        };
        params.push(ParameterInformation {
            label: label_field,
            documentation: param
                .default
                .as_ref()
                .map(|d| Documentation::String(format!("Default: {}", d))),
        });
    }

    // Add extra args beyond the declared parameters.
    let extra_start = sym.params.len().saturating_sub(param_offset);
    for arg_idx in extra_start..arg_count {
        params.push(ParameterInformation {
            label: ParameterLabel::Simple(format!("extra arg {}", arg_idx)),
            documentation: None,
        });
    }

    let sig_info = SignatureInformation {
        label,
        documentation: sym.docs.description.clone().map(Documentation::String),
        parameters: Some(params),
        active_parameter,
    };

    SignatureHelp {
        signatures: vec![sig_info],
        active_signature: Some(0),
        active_parameter,
    }
}

/// Byte offsets of every parameter's text inside `label`, by walking the
/// label forward and matching each parameter's rendered form
/// (`name` or `name = default`). Falls back to the remaining slice when a
/// parameter cannot be located.
fn param_label_offsets(label: &str, sym: &Symbol) -> Vec<(u32, u32)> {
    // The parameter list starts after the first `(` or `|`.
    let mut pos = label
        .find('(')
        .or_else(|| label.find('|'))
        .map(|i| i + 1)
        .unwrap_or(0);
    let mut out = Vec::with_capacity(sym.params.len());
    for param in &sym.params {
        let rendered = match &param.default {
            Some(d) => format!("{} = {}", param.name, d),
            None => param.name.clone(),
        };
        match label[pos..].find(&rendered) {
            Some(off) => {
                let start = pos + off;
                let end = start + rendered.len();
                out.push((start as u32, end as u32));
                pos = end;
                // Skip the ", " separator before the next parameter.
                if label[pos..].starts_with(", ") {
                    pos += ", ".len();
                }
            }
            None => {
                // Fall back: point after the label's end so the client
                // renders something rather than a wrong slice.
                let start = label.len();
                out.push((start as u32, (start + param.name.len()) as u32));
            }
        }
    }
    out
}

fn build_lambda_signature_help(params: Vec<String>, current_param: Option<usize>) -> SignatureHelp {
    let label = format!("|{}|", params.join(", "));
    let mut param_infos = Vec::new();
    for param in params {
        param_infos.push(ParameterInformation {
            label: ParameterLabel::Simple(param),
            documentation: None,
        });
    }

    let sig_info = SignatureInformation {
        label,
        documentation: None,
        parameters: Some(param_infos),
        active_parameter: current_param.map(|i| i as u32),
    };

    SignatureHelp {
        signatures: vec![sig_info],
        active_signature: Some(0),
        active_parameter: current_param.map(|i| i as u32),
    }
}

fn ident_name(id: &IdentifierExpr) -> &str {
    match &id.name {
        crate::ast::IdentifierRef::Value(n)
        | crate::ast::IdentifierRef::Reference(n)
        | crate::ast::IdentifierRef::Stateful(n) => n,
    }
}
