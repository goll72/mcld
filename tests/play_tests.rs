//! `play` statements must be first-class in the AST (W: play was silently
//! dropped by the builder, so nothing inside a `play` resolved).

use async_lsp::lsp_types::Url;
use mcld::ast::{AstItem, Statement};
use mcld::document::Document;
use mcld::parse::MonocurlParser;
use mcld::positions::byte_offset_to_position;
use mcld::stdlib::{AsyncStdlibIndex, StdlibIndex};

fn parse(src: &str) -> mcld::ast::Ast {
    let mut parser = MonocurlParser::new().unwrap();
    let tree = parser.parse(src, None);
    mcld::ast_build::build(&tree, src)
}

fn statements(ast: &mcld::ast::Ast) -> Vec<Statement> {
    let mut out = Vec::new();
    for item in &ast.items {
        match item {
            AstItem::Statement(st) => out.push(st.clone()),
            AstItem::Slide(s) => out.extend(s.statements.iter().cloned()),
            AstItem::Import(_) => {}
        }
    }
    out
}

fn plays_in(ast: &mcld::ast::Ast) -> usize {
    statements(ast)
        .iter()
        .filter(|st| matches!(st, Statement::Play(_)))
        .count()
        + statements_nested_in_expressions(ast)
}

/// `play` statements nested in anim/block/lambda bodies are reached through
/// the expression tree; count them so nested cases are covered too.
fn statements_nested_in_expressions(ast: &mcld::ast::Ast) -> usize {
    let mut count = 0;
    let mut count_expr = |e: &mcld::ast::Expression| {
        mcld::ast::for_each_expr(
            &mcld::ast::Ast {
                items: vec![AstItem::Statement(Statement::Expression(Box::new(
                    e.clone(),
                )))],
            },
            &mut |expr| {
                if let mcld::ast::Expression::Anim(a) = expr {
                    count += a
                        .body
                        .iter()
                        .filter(|st| matches!(st, Statement::Play(_)))
                        .count();
                }
                if let mcld::ast::Expression::Block(b) = expr {
                    count += b
                        .body
                        .iter()
                        .filter(|st| matches!(st, Statement::Play(_)))
                        .count();
                }
            },
        );
    };
    for item in &ast.items {
        match item {
            AstItem::Statement(st) => walk_stmt_values(st, &mut count_expr),
            AstItem::Slide(s) => {
                for st in &s.statements {
                    walk_stmt_values(st, &mut count_expr);
                }
            }
            AstItem::Import(_) => {}
        }
    }
    count
}

fn walk_stmt_values(st: &Statement, f: &mut impl FnMut(&mcld::ast::Expression)) {
    match st {
        Statement::Let(l) => f(&l.value),
        Statement::Var(v) => f(&v.value),
        Statement::Print(p) => f(&p.value),
        Statement::Play(p) => f(&p.value),
        Statement::Expression(e) => f(e),
        _ => {}
    }
}

/// A slide with a `play` statement, in the shape Monocurl scenes use
/// (unbraced body, tab-indented statements).
const PLAY_SRC: &str =
    "import std.anim\n\nslide \"foo\"\n\tlet t = Circle(2)\n\tplay Wait(Circle(1, 2))\n";

#[test]
fn play_statement_reaches_the_ast() {
    let ast = parse(PLAY_SRC);
    assert_eq!(plays_in(&ast), 1, "play statements are no longer dropped");
    // The slide keeps both statements: the `let` before it and the `play`.
    match &ast.items.last() {
        Some(AstItem::Slide(s)) => assert_eq!(s.statements.len(), 2, "{s:?}"),
        other => panic!("expected a slide, got {other:?}"),
    }
}

#[test]
fn play_inside_anim_reaches_the_ast() {
    let src = "slide \"foo\"\n\tanim {\n\t\tplay Wait(Circle(1))\n\t\tprint 1\n\t}\n";
    let ast = parse(src);
    assert_eq!(plays_in(&ast), 1, "play inside anim: {ast:?}");
}

fn doc_for(src: &str) -> Document {
    Document::new(
        Url::from_file_path(std::path::Path::new("/tmp/play.mcs")).unwrap(),
        std::path::PathBuf::from("/tmp/play.mcs"),
        src,
    )
}

#[test]
fn completion_inside_play_offers_locals() {
    // `t` is defined above the `play` statement: completing inside the play
    // value must offer it (this failed while `play` was dropped).
    let src = "slide \"foo\"\n\tlet t = Circle(2)\n\tplay Wait(t, tn)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let byte = doc.text().find("tn").unwrap() + 1;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let items = mcld::complete::CompletionContext::new(&mcld::state::State::new(stdlib), &doc, pos)
        .provide();
    assert!(
        items.iter().any(|i| i.label == "t"),
        "completion inside play: {:?}",
        items.iter().map(|i| &i.label).collect::<Vec<_>>()
    );
}

#[test]
fn hover_inside_play_resolves_the_local() {
    let src = "slide \"foo\"\n\tlet t = Circle(2)\n\tplay Wait(t)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let byte = doc.text().find("Wait(").unwrap() + "Wait(".len();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let hover = mcld::hover::hover(&stdlib, &doc, pos).expect("hover inside play");
    let value = match hover.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        other => panic!("expected markup, got {other:?}"),
    };
    assert!(value.contains('t'), "{value}");
}

#[test]
fn goto_inside_play_resolves_the_local() {
    let src = "slide \"foo\"\n\tlet t = Circle(2)\n\tplay Wait(t)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let byte = doc.text().find("Wait(").unwrap() + "Wait(".len();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let loc = mcld::goto::goto_definition(&stdlib, &doc, pos).expect("goto inside play");
    // The definition is the `let t` on the second line.
    assert_eq!(loc.range.start.line, 1, "{loc:?}");
}
