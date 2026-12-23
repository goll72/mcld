//! Hover provider.
//!
//! Hover resolves the *innermost* token under the cursor through the shared
//! cursor pass (`crate::cursor`) — hovering `Sphere` inside
//! `Circle(Sphere(1))` describes `Sphere`, not `Circle`. Every hover sets
//! `range` to the hovered token's span. Stdlib symbols resolve only via
//! modules the document imports (strict), and their hover includes docs.

use crate::analysis;
use crate::ast::{Expression, IdentifierExpr, Lambda, Literal};
use crate::cursor::{self, HitKind};
use crate::document::Document;
use crate::stdlib::{StdlibIndex, Symbol};
use async_lsp::lsp_types::{Hover, HoverContents, MarkupContent, MarkupKind, Position, Range};

/// Return the code portion of a documentation example without its fences.
fn example_code(ex: &str) -> &str {
    let trimmed = ex.trim();
    if !trimmed.starts_with("```") {
        return trimmed;
    }
    let Some(opening_end) = trimmed.find('\n') else {
        return "";
    };
    let body = &trimmed[opening_end + 1..];
    let body = body.strip_suffix("```").unwrap_or(body);
    body.strip_suffix('\n').unwrap_or(body)
}

/// Whether an example can be parsed as a complete Monocurl document. Hover
/// Markdown uses the editor's tree-sitter highlighter for this case; snippets
/// that need mcld's slide-wrap fallback retain the nonstandard fence instead.
fn example_parses_cleanly(ex: &str) -> bool {
    let code = example_code(ex);
    let Ok(mut parser) = crate::parse::MonocurlParser::new() else {
        return false;
    };
    let tree = parser.parse(code, None);
    !crate::parse::syntax_errors(&ropey::Rope::from_str(code), &tree)
        .iter()
        .any(|d| d.severity == Some(async_lsp::lsp_types::DiagnosticSeverity::ERROR))
}

/// Format a doc-comment example for hover display.
///
/// The source doc-comment fences are intentionally left alone: their
/// nonstandard hints select mcld's semantic-token fallback for snippets that
/// need a slide or anim context. Hover Markdown is rendered by the editor,
/// however, so complete examples use the standard `mcl` fence that its language
/// loader recognizes. Context-dependent snippets keep the fallback hint, and
/// fences for other languages are preserved verbatim.
fn format_example(ex: &str) -> String {
    let clean = example_parses_cleanly(ex);
    if ex.trim_start().starts_with("```") {
        let first_line_end = ex.find('\n').unwrap_or(ex.len());
        let first_line = &ex[..first_line_end];
        let rest = &ex[first_line_end..];
        let hint = first_line.trim().trim_start_matches('`').trim();
        if hint.is_empty() {
            let hint = if clean { "mcl" } else { "mcl image" };
            format!("\n```{hint}{rest}\n")
        } else if clean
            && (hint.starts_with("mcl ")
                || hint.starts_with("monocurl ")
                || hint.starts_with("mcs "))
        {
            // `mcl image`/`mcl video` are documentation hints, not language
            // identifiers understood by the hover renderer.
            format!("\n```mcl{rest}\n")
        } else {
            format!("\n{ex}\n")
        }
    } else {
        let hint = if clean { "mcl" } else { "mcl image" };
        format!("\n```{hint}\n{ex}\n```\n")
    }
}

pub fn hover(stdlib: &StdlibIndex, doc: &Document, position: Position) -> Option<Hover> {
    let byte = doc.position_to_byte(position);
    if let Some(hover) = hover_for_directive(doc, byte) {
        return Some(hover);
    }
    let analysis = doc.analysis(stdlib);

    // 1. Innermost resolvable token.
    if let Some(hit) = cursor::resolve(&doc.ast, byte) {
        let range = doc.byte_range_to_lsp(hit.span.start..hit.span.end);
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
                            hover_for_stdlib_call(
                                &sym,
                                call.arguments.len(),
                                call.active,
                                call.param_offset(),
                            ),
                            range,
                        ));
                    }
                    let sym = sym.clone();
                    return Some(with_range(hover_for_stdlib_symbol(&sym), range));
                }
                // Imported user-module export: show signature + doc block.
                let imports = doc.imports(stdlib);
                if let Some(info) = crate::imports::module_exporting(&imports, &hit.name) {
                    if let Some(path) = info.path.as_deref() {
                        if let Some(meta) = crate::imports::module_symbol_meta(path, &hit.name) {
                            return Some(with_range(hover_for_user_export(&hit.name, meta), range));
                        }
                    }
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
            HitKind::Module => {
                // `import std.math` / `import lib.foo`: where the module
                // lives and what it documents.
                let module = doc.imports(stdlib);
                let resolved = module.iter().find(|i| i.module == hit.name);
                let mut md = format!("**module {}**\n", hit.name);
                if let Some(info) = resolved {
                    if let Some(path) = &info.path {
                        md.push_str(&format!("\n{}\n", path.display()));
                        md.push_str(&format!("\n{} symbols exported\n", info.symbols.len()));
                        if let Some(docs) = crate::imports::module_docs_hover(
                            &std::fs::read_to_string(path).unwrap_or_default(),
                        ) {
                            md.push_str(&format!("\n{docs}\n"));
                        }
                    } else {
                        md.push_str("\nstdlib module\n");
                        if let Some(mi) = stdlib.module_symbols(&hit.name) {
                            // The module's own doc block at the top of the file.
                            if let Some(docs) = crate::imports::module_docs_hover(mi.source) {
                                md.push_str(&format!("\n{docs}\n"));
                            }
                            md.push_str(&format!("\n{} symbols exported\n", mi.symbols.len()));
                        }
                    }
                } else {
                    md.push_str("\n*unresolved module*\n");
                }
                return Some(with_range(
                    Hover {
                        contents: HoverContents::Markup(MarkupContent {
                            kind: MarkupKind::Markdown,
                            value: md,
                        }),
                        range: None,
                    },
                    range,
                ));
            }
            HitKind::Slide => {
                // Slide header hover (the `slide` keyword through the optional
                // name): show the slide name and its position among all slides.
                let slides: Vec<&crate::ast::Slide> = doc
                    .ast
                    .items
                    .iter()
                    .filter_map(|item| match item {
                        crate::ast::AstItem::Slide(s) => Some(s),
                        _ => None,
                    })
                    .collect();
                let total = slides.len();
                // Slide names include the quotes from the source (e.g., "\"first\"").
                // Strip them for display.
                let display_name = hit.name.trim_matches('"');
                let index = slides
                    .iter()
                    .position(|s| s.header_span == hit.span)
                    .map(|i| i + 1)
                    .unwrap_or(0);
                let title = if display_name.is_empty() {
                    "**anonymous slide**".to_string()
                } else {
                    format!("**slide \"{}\"**", display_name)
                };
                let md = format!("{title}\n\n{index}/{total}");
                return Some(with_range(
                    Hover {
                        contents: HoverContents::Markup(MarkupContent {
                            kind: MarkupKind::Markdown,
                            value: md,
                        }),
                        range: None,
                    },
                    range,
                ));
            }
        }
    }

    // 1b. Literals whose runtime value is useful to preview (directions as
    //     vectors, degrees as radians).
    if let Some(hover) = hover_for_literal(doc, byte) {
        return Some(hover);
    }

    // 2. No token: the innermost enclosing call still explains the
    //    parameters (e.g. the cursor sits on a label or punctuation).
    //    Operator calls behave like regular calls while hovering their
    //    arguments (`op{args} target`): the arguments live before the target,
    //    so the call hover is shown up to the target expression only.
    if let Some(call) = cursor::innermost_call(&doc.ast, byte) {
        let in_call_head = match call.target {
            Some(target) if target.span().start < target.span().end => byte < target.span().start,
            _ => true,
        };
        if in_call_head {
            if let Some(sym) = resolve_callee_symbol(call.callee, &analysis, stdlib) {
                let range = call_span(doc, call.callee);
                return Some(with_range(
                    hover_for_stdlib_call(
                        &sym,
                        call.arguments.len(),
                        call.active,
                        call.param_offset(),
                    ),
                    range,
                ));
            }
        }
    }

    // 3. `let center = operator |…| …` — hovering inside the operator.
    if let Some(hover) = hover_for_operator_expression(doc, byte, stdlib) {
        return Some(hover);
    }

    // 4. anim block.
    hover_for_anim_expression(&doc.ast, byte)
}

fn span_contains(span: crate::ast::Span, byte: usize) -> bool {
    span.start <= byte && byte < span.end
}

/// Explain a directive or a builtin lint named by one of its arguments.
/// Directive comments are not AST expressions, so this check must happen
/// before the ordinary cursor-based hover pass.  Lint arguments take
/// precedence over the enclosing directive's own documentation.
fn hover_for_directive(doc: &Document, byte: usize) -> Option<Hover> {
    let directives = crate::directives::collect(doc);
    for directive in &directives.directives {
        if directive.name != "suppress" {
            continue;
        }
        for argument in &directive.args {
            if !argument.is_string || byte < argument.span.start || byte >= argument.span.end {
                continue;
            }
            let Some(code) = argument.value.as_deref() else {
                continue;
            };
            let Some(value) = crate::lint_codes::markdown(code) else {
                continue;
            };
            let range = doc.byte_range_to_lsp(argument.span.start..argument.span.end);
            return Some(with_range(
                Hover {
                    contents: HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value,
                    }),
                    range: None,
                },
                range,
            ));
        }
    }

    for directive in &directives.directives {
        if byte < directive.span.start || byte >= directive.span.end {
            continue;
        }
        let Some(value) = crate::directives::markdown(&directive.name) else {
            continue;
        };
        let hovered_span = if span_contains(directive.name_span, byte) {
            directive.name_span
        } else {
            directive.span
        };
        let range = doc.byte_range_to_lsp(hovered_span.start..hovered_span.end);
        return Some(with_range(
            Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value,
                }),
                range: None,
            },
            range,
        ));
    }
    None
}

fn hover_for_literal(doc: &Document, byte: usize) -> Option<Hover> {
    let mut best: Option<(crate::ast::Span, Hover)> = None;
    crate::ast::for_each_expr(&doc.ast, &mut |e| {
        let Expression::Literal(lit) = e else {
            return;
        };
        let span = lit.span();
        if !span_contains(span, byte) {
            return;
        }
        let raw = doc.rope.byte_slice(span.start..span.end).to_string();
        let (kind, value) = match lit {
            Literal::Direction {
                magnitude,
                direction,
                ..
            } => (
                "directional literal",
                format_direction_value(*magnitude, *direction),
            ),
            Literal::Float { value, .. } if raw.ends_with("dg") => {
                ("degree literal", value.to_string())
            }
            _ => return,
        };
        let hover = Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value: format!("**{raw}**\nkind: {kind}\nvalue: {value}"),
            }),
            range: None,
        };
        let range = doc.byte_range_to_lsp(span.start..span.end);
        let len = span.end.saturating_sub(span.start);
        if best
            .as_ref()
            .is_none_or(|(s, _)| len < s.end.saturating_sub(s.start))
        {
            best = Some((span, with_range(hover, range)));
        }
    });
    best.map(|(_, hover)| hover)
}

fn format_direction_value(magnitude: f64, direction: char) -> String {
    let (x, y, z) = match direction {
        'l' => (-magnitude, 0.0, 0.0),
        'r' => (magnitude, 0.0, 0.0),
        'u' => (0.0, magnitude, 0.0),
        'd' => (0.0, -magnitude, 0.0),
        'f' => (0.0, 0.0, -magnitude),
        'b' => (0.0, 0.0, magnitude),
        _ => (0.0, 0.0, 0.0),
    };
    format!(
        "[{}, {}, {}]",
        format_component(x),
        format_component(y),
        format_component(z)
    )
}

fn format_component(value: f64) -> String {
    if value == 0.0 {
        "0".to_string()
    } else {
        value.to_string()
    }
}

fn with_range(hover: Hover, range: Range) -> Hover {
    Hover {
        range: Some(range),
        ..hover
    }
}

fn call_span(doc: &Document, callee: &Expression) -> Range {
    doc.byte_range_to_lsp(callee.span().start..callee.span().end)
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
                    let range = doc.byte_range_to_lsp(id.span.start..id.span.end);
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
    arg_count: usize,
    current_arg_idx: Option<usize>,
    param_offset: usize,
) -> Hover {
    let current_param_idx = current_arg_idx.map(|i| i + param_offset);
    let mut md = format!("**{}**\n", sym.name);
    md.push_str(&format!("kind: {:?}\n", sym.kind));
    if !sym.signature.is_empty() {
        md.push_str(&format!("\nsignature: `{}`\n", sym.signature));
    }
    if !sym.params.is_empty() {
        md.push_str("\n**Parameters:**\n");
        for (i, param) in sym.params.iter().enumerate() {
            let marker = if current_param_idx == Some(i) {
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
        // Arguments beyond the declared parameters are indexed by their
        // position in the argument list (not the rendered parameter list).
        for arg_idx in 0..arg_count {
            let param_idx = arg_idx + param_offset;
            if param_idx >= sym.params.len() {
                let marker = if current_param_idx == Some(param_idx) {
                    "▶ "
                } else {
                    "  "
                };
                md.push_str(&format!("{} (extra arg {})\n", marker, arg_idx));
            }
        }
    }
    if let Some(overview) = &sym.docs.overview {
        md.push_str(&format!("\n{overview}\n"));
    }
    if let Some(desc) = &sym.docs.description {
        md.push_str(&format!("\n{desc}\n"));
    }
    for ex in &sym.docs.examples {
        md.push_str(&format_example(ex));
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
    if d.is_builtin {
        if let Some(global) = analysis::prelude_global(&d.name) {
            return Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value: format!(
                        "**{}**\nkind: builtin prelude param\n\ndefault: `{}`\n\n{}",
                        d.name, global.initializer, global.description
                    ),
                }),
                range: None,
            };
        }
    }
    // A `let f = |…|` binding is a function/operator: present it like a stdlib
    // symbol (kind + signature + parameters + preceding `##` doc block).
    let text = doc.text();
    let user_docs = crate::stdlib::docs::decl_stmt_start(&doc.ast, d.span)
        .and_then(|start| crate::stdlib::docs::extract_preceding(&text, &doc.comments, start));
    if let Some(lambda) = d
        .lambda_span
        .and_then(|span| crate::cursor::lambda_with_span(&doc.ast, span))
        .or_else(|| crate::cursor::lambda_at_span(&doc.ast, d.span))
    {
        return hover_for_lambda(d, lambda, user_docs.as_ref());
    }
    let kind = match d.kind {
        analysis::DefKind::Let => "let binding",
        analysis::DefKind::Var => "var binding",
        analysis::DefKind::Mesh => "mesh binding",
        analysis::DefKind::Param => "param binding",
        analysis::DefKind::Arg => "lambda argument",
    };
    let mut md = format!("**{}**\nkind: {kind}", d.name);
    if let Some(docs) = user_docs.as_ref() {
        append_docs_markdown(&mut md, docs);
    }
    Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: md,
        }),
        range: None,
    }
}

fn hover_for_lambda(
    d: &analysis::Definition,
    lambda: &Lambda,
    docs: Option<&crate::stdlib::Docs>,
) -> Hover {
    let mut md = format!("**{}**\n", d.name);
    if d.is_operator {
        md.push_str("kind: operator\n");
        let sig = crate::ast::operator_call_signature(&d.name, lambda);
        md.push_str(&format!("\nsignature: `{sig}`\n"));
    } else {
        md.push_str("kind: function\n");
        let sig = crate::ast::lambda_signature(lambda);
        md.push_str(&format!("\nsignature: `{sig}`\n"));
    }
    if !lambda.args.is_empty() {
        md.push_str("\n**Parameters:**\n");
        for a in &lambda.args {
            let ref_mark = if a.is_reference { "&" } else { "" };
            let default = a
                .default
                .as_ref()
                .map(|d| format!(" = {}", crate::ast::literal_default_text(d)))
                .unwrap_or_default();
            let param_doc = docs
                .and_then(|ds| ds.parameters.iter().find(|(n, _)| n == &a.name))
                .map(|(_, desc)| format!(" — {desc}"))
                .unwrap_or_default();
            md.push_str(&format!("  `{ref_mark}{}{default}`{param_doc}\n", a.name));
        }
    }
    if let Some(docs) = docs {
        append_docs_body_markdown(&mut md, docs);
    }
    Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: md,
        }),
        range: None,
    }
}

fn hover_for_user_export(name: &str, meta: crate::imports::UserSymbolMeta) -> Hover {
    let mut md = format!("**{name}**\nkind: {}\n", meta.kind_label);
    if let Some(sig) = &meta.signature {
        md.push_str(&format!("\nsignature: `{sig}`\n"));
    }
    if !meta.params.is_empty() {
        md.push_str("\n**Parameters:**\n");
        for p in &meta.params {
            let ref_mark = if p.is_reference { "&" } else { "" };
            let param_doc = meta
                .docs
                .as_ref()
                .and_then(|ds| ds.parameters.iter().find(|(n, _)| n == &p.name))
                .map(|(_, desc)| format!(" — {desc}"))
                .unwrap_or_default();
            md.push_str(&format!("  `{ref_mark}{}`{param_doc}\n", p.name));
        }
    }
    if let Some(docs) = meta.docs.as_ref() {
        append_docs_body_markdown(&mut md, docs);
    }
    Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: md,
        }),
        range: None,
    }
}

fn append_docs_markdown(md: &mut String, docs: &crate::stdlib::Docs) {
    if let Some(rendered) = docs.to_markdown() {
        md.push_str(&format!("\n\n{rendered}"));
    }
}

fn append_docs_body_markdown(md: &mut String, docs: &crate::stdlib::Docs) {
    if let Some(o) = &docs.overview {
        md.push_str(&format!("\n{o}\n"));
    }
    if let Some(d) = &docs.description {
        md.push_str(&format!("\n{d}\n"));
    }
    if let Some(options) = docs.options_markdown() {
        md.push_str(&format!("\n{options}\n"));
    }
    for ex in &docs.examples {
        md.push_str(&format_example(ex));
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
        md.push_str(&format_example(ex));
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
        md.push_str(&format_example(ex));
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
