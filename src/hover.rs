//! Hover provider.
//!
//! Hover resolves the *innermost* token under the cursor through the shared
//! cursor pass (`crate::cursor`) — hovering `Sphere` inside
//! `Circle(Sphere(1))` describes `Sphere`, not `Circle`. Every hover sets
//! `range` to the hovered token's span. Stdlib symbols resolve only via
//! modules the document imports (strict), and their hover includes docs.

use crate::analysis;
use crate::ast::{CallArg, Expression, IdentifierExpr, Lambda};
use crate::cursor::{self, HitKind};
use crate::document::Document;
use crate::positions::{byte_range_to_lsp, position_to_byte};
use crate::stdlib::{StdlibIndex, Symbol};
use async_lsp::lsp_types::{Hover, HoverContents, MarkupContent, MarkupKind, Position, Range};

pub fn hover(stdlib: &StdlibIndex, doc: &Document, position: Position) -> Option<Hover> {
    let byte = position_to_byte(&doc.rope, position);
    let analysis = doc.analysis(stdlib);

    // 1. Innermost resolvable token.
    if let Some(hit) = cursor::resolve(&doc.ast, byte) {
        let range = byte_range_to_lsp(&doc.rope, hit.span.start..hit.span.end);
        match hit.kind {
            HitKind::Use | HitKind::OperatorName => {
                if let Some(d) = analysis.resolve(&hit.name, byte) {
                    return Some(with_range(hover_for_definition(d, doc), range));
                }
                if let Some(sym) = imported_stdlib_symbol(&analysis, stdlib, &hit.name) {
                    // Call-aware hover when the token is a callee: show the
                    // signature, parameters and the active argument.
                    if let Some(call) = cursor::call_for_callee(&doc.ast, hit.span) {
                        let sym = sym.clone();
                        return Some(with_range(
                            hover_for_stdlib_call(&sym, call.arguments, call.active),
                            range,
                        ));
                    }
                    let sym = sym.clone();
                    return Some(with_range(hover_for_stdlib_symbol(&sym), range));
                }
                return Some(with_range(
                    Hover {
                        contents: HoverContents::Markup(MarkupContent {
                            kind: MarkupKind::PlainText,
                            value: format!("unknown name '{}'", hit.name),
                        }),
                        range: None,
                    },
                    range,
                ));
            }
            HitKind::Def => {
                if let Some(d) = analysis.definition_at(hit.span) {
                    return Some(with_range(hover_for_definition(d, doc), range));
                }
                if let Some(d) = analysis.definition_at_byte(byte) {
                    return Some(with_range(hover_for_definition(d, doc), range));
                }
                return None;
            }
            HitKind::Attribute => {
                // Attributes are not in the model yet: hover the property
                // name itself as documentation of the access.
                return Some(with_range(
                    Hover {
                        contents: HoverContents::Markup(MarkupContent {
                            kind: MarkupKind::PlainText,
                            value: format!("property '{}'", hit.name),
                        }),
                        range: None,
                    },
                    range,
                ));
            }
        }
    }

    // 2. No token: the innermost enclosing call still explains the
    //    parameters (e.g. the cursor sits on a label or punctuation).
    if let Some(call) = cursor::innermost_call(&doc.ast, byte) {
        if let Some(sym) = resolve_callee_symbol(call.callee, &analysis, stdlib) {
            let range = call_span(doc, call.callee);
            return Some(with_range(
                hover_for_stdlib_call(&sym, call.arguments, call.active),
                range,
            ));
        }
    }

    // 3. `let center = operator |…| …` — hovering inside the operator.
    if let Some(hover) = hover_for_operator_expression(doc, byte, stdlib) {
        return Some(hover);
    }

    // 4. anim block.
    hover_for_anim_expression(&doc.ast, byte)
}

fn with_range(hover: Hover, range: Range) -> Hover {
    Hover {
        range: Some(range),
        ..hover
    }
}

fn call_span(doc: &Document, callee: &Expression) -> Range {
    byte_range_to_lsp(&doc.rope, callee.span().start..callee.span().end)
}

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
            imported_stdlib_symbol(analysis, stdlib, name).cloned()
        }
        Expression::Operator(inner) => resolve_callee_symbol(inner, analysis, stdlib),
        Expression::Parenthesized { inner, .. } => resolve_callee_symbol(inner, analysis, stdlib),
        _ => None,
    }
}

fn imported_stdlib_symbol<'a>(
    analysis: &analysis::Analysis,
    stdlib: &'a StdlibIndex,
    name: &str,
) -> Option<&'a Symbol> {
    let sym = stdlib.lookup(name)?;
    if analysis.imported_modules().iter().any(|m| *m == sym.module) {
        Some(sym)
    } else {
        None
    }
}

fn hover_for_operator_expression(
    doc: &Document,
    byte: usize,
    stdlib: &StdlibIndex,
) -> Option<Hover> {
    // `let center = operator |target| …` — the cursor is inside the wrapped
    // lambda, whose leading identifier names the stdlib operator.
    let mut result: Option<Hover> = None;
    crate::ast::for_each_expr(&doc.ast, &mut |e| {
        if result.is_some() {
            return;
        }
        if let Expression::Operator(inner) = e {
            if let Expression::Identifier(id) = inner.as_ref() {
                let name = ident_name(id);
                if id.span.start <= byte && byte < id.span.end {
                    return; // handled as an identifier hit above
                }
                if let Some(sym) = stdlib.lookup(name).filter(|s| s.is_operator) {
                    let range = byte_range_to_lsp(&doc.rope, id.span.start..id.span.end);
                    result = Some(with_range(hover_for_stdlib_operator(sym), range));
                }
            }
        }
    });
    result
}

fn hover_for_anim_expression(ast: &crate::ast::Ast, byte: usize) -> Option<Hover> {
    let mut result: Option<Hover> = None;
    crate::ast::for_each_expr(ast, &mut |e| {
        if result.is_some() {
            return;
        }
        if let Expression::Anim(a) = e {
            if a.span.start <= byte && byte < a.span.end {
                result = Some(Hover {
                    contents: HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value: "**anim block**\n\nAnimation block that can contain statements and play commands.".to_string(),
                    }),
                    range: None,
                });
            }
        }
    });
    result
}

fn hover_for_stdlib_call(
    sym: &Symbol,
    arguments: &[CallArg],
    current_arg_idx: Option<usize>,
) -> Hover {
    let mut md = format!("**{}**\n", sym.name);
    md.push_str(&format!("kind: {:?}\n", sym.kind));
    if !sym.signature.is_empty() {
        md.push_str(&format!("\nsignature: `{}`\n", sym.signature));
    }
    if !sym.params.is_empty() {
        md.push_str("\n**Parameters:**\n");
        for (i, param) in sym.params.iter().enumerate() {
            let marker = if current_arg_idx == Some(i) {
                "▶ "
            } else {
                "  "
            };
            let default = param
                .default
                .as_ref()
                .map(|d| format!(" = {}", d))
                .unwrap_or_default();
            let ref_mark = if param.is_ref { "&" } else { "" };
            md.push_str(&format!(
                "{} `{}{}{}`{}\n",
                marker, ref_mark, param.name, default, ""
            ));
        }
        // If more args than params, show extra
        if arguments.len() > sym.params.len() {
            for (i, _) in arguments.iter().enumerate().skip(sym.params.len()) {
                let marker = if current_arg_idx == Some(i) {
                    "▶ "
                } else {
                    "  "
                };
                md.push_str(&format!("{} (extra arg {})\n", marker, i));
            }
        }
    }
    if let Some(desc) = &sym.docs.description {
        md.push_str(&format!("\n{desc}\n"));
    }
    if let Some(o) = &sym.docs.overview {
        md.push_str(&format!("\n{o}\n"));
    }
    for ex in &sym.docs.examples {
        md.push_str(&format!("\n```\n{ex}\n```"));
    }
    Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: md,
        }),
        range: None,
    }
}

fn hover_for_definition(d: &analysis::Definition, doc: &Document) -> Hover {
    // A `let f = |…|` binding is a function: present it like a stdlib
    // function (kind + signature + parameters) instead of a plain binding.
    if let Some(lambda) = crate::cursor::lambda_at_span(&doc.ast, d.span) {
        return hover_for_lambda(d, lambda);
    }
    let kind = match d.kind {
        analysis::DefKind::Let => "let binding",
        analysis::DefKind::Var => "var binding",
        analysis::DefKind::Mesh => "mesh binding",
        analysis::DefKind::Param => "param binding",
        analysis::DefKind::Arg => "lambda argument",
    };
    Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: format!("**{}**\nkind: {kind}", d.name),
        }),
        range: None,
    }
}

fn hover_for_lambda(d: &analysis::Definition, lambda: &Lambda) -> Hover {
    let mut md = format!("**{}**\n", d.name);
    md.push_str("kind: function\n");
    let sig = crate::ast::lambda_signature(lambda);
    md.push_str(&format!("\nsignature: `{sig}`\n"));
    if !lambda.args.is_empty() {
        md.push_str("\n**Parameters:**\n");
        for a in &lambda.args {
            let ref_mark = if a.is_reference { "&" } else { "" };
            let default = a
                .default
                .as_ref()
                .map(|d| format!(" = {}", crate::ast::literal_default_text(d)))
                .unwrap_or_default();
            md.push_str(&format!("  `{ref_mark}{}{default}`\n", a.name));
        }
    }
    Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: md,
        }),
        range: None,
    }
}

fn hover_for_stdlib_symbol(sym: &Symbol) -> Hover {
    let mut md = format!("**{}**\n", sym.name);
    md.push_str(&format!("kind: {:?}", sym.kind));
    if !sym.signature.is_empty() {
        md.push_str(&format!("\nsignature: {}", sym.signature));
    }
    if !sym.params.is_empty() {
        let params: Vec<String> = sym.params.iter().map(|p| p.name.clone()).collect();
        md.push_str(&format!("\nparams: {}", params.join(", ")));
    }
    if let Some(o) = &sym.docs.overview {
        md.push_str(&format!("\n\n{o}"));
    }
    if let Some(d) = &sym.docs.description {
        md.push_str(&format!("\n\n{d}"));
    }
    for ex in &sym.docs.examples {
        md.push_str(&format!("\n\n```\n{ex}\n```"));
    }
    Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: md,
        }),
        range: None,
    }
}

fn hover_for_stdlib_operator(sym: &Symbol) -> Hover {
    let mut md = format!("**{}** (operator)\n", sym.name);
    if !sym.signature.is_empty() {
        md.push_str(&format!("\nsignature: `{}`\n", sym.signature));
    }
    if !sym.params.is_empty() {
        md.push_str("\n**Parameters:**\n");
        for param in &sym.params {
            let default = param
                .default
                .as_ref()
                .map(|d| format!(" = {}", d))
                .unwrap_or_default();
            let ref_mark = if param.is_ref { "&" } else { "" };
            md.push_str(&format!(
                "  `{}{}{}`{}\n",
                ref_mark, param.name, default, ""
            ));
        }
    }
    if let Some(o) = &sym.docs.overview {
        md.push_str(&format!("\n{o}\n"));
    }
    if let Some(d) = &sym.docs.description {
        md.push_str(&format!("\n{d}\n"));
    }
    for ex in &sym.docs.examples {
        md.push_str(&format!("\n```\n{ex}\n```"));
    }
    Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: md,
        }),
        range: None,
    }
}

fn ident_name(id: &IdentifierExpr) -> &str {
    match &id.name {
        crate::ast::IdentifierRef::Value(n)
        | crate::ast::IdentifierRef::Reference(n)
        | crate::ast::IdentifierRef::Stateful(n) => n,
    }
}
