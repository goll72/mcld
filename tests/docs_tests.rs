//! W2.2: comment-driven doc extraction.
//!
//! `##` lines inside strings or ordinary comments must never attach to the
//! following declaration; real doc blocks still do (parity with the old
//! text scanner on the stdlib corpus).

use mcld::ast::Ast;
use mcld::ast_build;
use mcld::parse::{self, MonocurlParser};
use mcld::stdlib::docs::extract;

fn analyze(src: &str) -> (Vec<parse::Comment>, Ast) {
    let mut parser = MonocurlParser::new().unwrap();
    let tree = parser.parse(src, None);
    let comments = parse::comments(&tree, src);
    let ast = ast_build::build(&tree, src);
    (comments, ast)
}

/// Declaration list (name, statement start) like `stdlib` builds it.
fn decls(ast: &Ast) -> Vec<(String, usize)> {
    fn pattern(p: &mcld::ast::Pattern, start: usize, out: &mut Vec<(String, usize)>) {
        match p {
            mcld::ast::Pattern::Identifier { name, .. } => out.push((name.clone(), start)),
            mcld::ast::Pattern::List { items, .. } => {
                for i in items {
                    pattern(i, start, out);
                }
            }
        }
    }
    let mut out = Vec::new();
    for item in &ast.items {
        match item {
            mcld::ast::AstItem::Statement(mcld::ast::Statement::Let(l)) => {
                pattern(&l.name, l.span.start, &mut out)
            }
            mcld::ast::AstItem::Statement(mcld::ast::Statement::Var(v)) => {
                pattern(&v.name, v.span.start, &mut out)
            }
            mcld::ast::AstItem::Statement(mcld::ast::Statement::Mesh(m)) => {
                out.push((m.name.clone(), m.span.start))
            }
            mcld::ast::AstItem::Statement(mcld::ast::Statement::Param(p)) => {
                out.push((p.name.clone(), p.span.start))
            }
            _ => {}
        }
    }
    out.sort_by_key(|(_, s)| *s);
    out
}

#[test]
fn doc_block_attaches_to_following_declaration() {
    let src = "## [overview]\n## Summary.\n## [description]\n## Long text.\nlet f = |x| x\n";
    let (comments, ast) = analyze(src);
    let docs = extract(src, &comments, &decls(&ast));
    let f = docs.get("f").expect("f has docs");
    assert_eq!(f.overview.as_deref(), Some("Summary."));
    assert_eq!(f.description.as_deref(), Some("Long text."));
}

#[test]
fn crlf_doc_comments_keep_cr_in_spans_but_not_documentation() {
    let src = "## [overview]\r\n## Summary.\r\nlet f = |x| x\r\n";
    let (comments, ast) = analyze(src);
    assert!(comments.iter().all(|comment| comment.text.ends_with('\r')));
    let docs = extract(src, &comments, &decls(&ast));
    assert_eq!(
        docs.get("f").and_then(|docs| docs.overview.as_deref()),
        Some("Summary.")
    );
}

#[test]
fn doc_line_inside_multiline_string_does_not_attach() {
    // The `## [overview]` line is string content, not a comment.
    let src = "let s = [==[\nx\n## [overview] ]==]\nlet f = |x| x\n";
    let (comments, ast) = analyze(src);
    let docs = extract(src, &comments, &decls(&ast));
    assert!(
        docs.get("f").is_none(),
        "f must not inherit string content: {:?}",
        docs.keys().collect::<Vec<_>>()
    );
    assert!(docs.get("s").is_none());
}

#[test]
fn plain_hash_comment_does_not_attach() {
    let src = "# just a comment\nlet f = |x| x\n";
    let (comments, ast) = analyze(src);
    let docs = extract(src, &comments, &decls(&ast));
    assert!(docs.get("f").is_none());
}

#[test]
fn doc_block_followed_by_code_is_dropped() {
    // The declaration is not directly below the doc block: no attachment.
    let src = "## [overview]\n## Summary.\nlet g = 1\nlet f = |x| x\n";
    let (comments, ast) = analyze(src);
    let docs = extract(src, &comments, &decls(&ast));
    assert_eq!(
        docs.get("g").and_then(|d| d.overview.clone()).as_deref(),
        Some("Summary.")
    );
    assert!(
        docs.get("f").is_none(),
        "docs stay with the directly-following declaration"
    );
}

#[test]
fn doc_parameters_and_options_parse() {
    let src = "## [parameters]\n## x: the input\n## y: the output\n## [options]\n## important: true\nlet f = |x, y| x\n";
    let (comments, ast) = analyze(src);
    let docs = extract(src, &comments, &decls(&ast));
    let f = docs.get("f").expect("f docs");
    assert_eq!(
        f.parameters,
        vec![
            ("x".to_string(), "the input".to_string()),
            ("y".to_string(), "the output".to_string())
        ]
    );
    assert_eq!(f.options.get("important").map(|s| s.as_str()), Some("true"));
}

#[test]
fn doc_examples_parse() {
    let src =
        "## [overview]\n## Sum.\n## [example]\n## ```\n## let opacity = 1\n## ```\nlet f = |x| x\n";
    let (comments, ast) = analyze(src);
    let docs = extract(src, &comments, &decls(&ast));
    let f = docs.get("f").expect("f docs");
    assert_eq!(f.examples.len(), 1, "one example fence: {:?}", f.examples);
    assert!(f.examples[0].contains("let opacity = 1"));
    assert_eq!(f.overview.as_deref(), Some("Sum."));
}

/// The embedded stdlib still extracts identically (parity guard).
#[test]
fn stdlib_docs_still_extract() {
    let stdlib = mcld::stdlib::AsyncStdlibIndex::from_sync(mcld::stdlib::StdlibIndex::build());
    let clamp = stdlib.lookup("clamp").expect("clamp");
    assert!(clamp.docs.overview.is_some(), "clamp overview");
    let circle = stdlib.lookup("Circle").expect("Circle");
    assert!(circle.docs.overview.is_some(), "Circle overview");
    assert!(
        !circle.docs.parameters.is_empty() || !circle.params.is_empty(),
        "Circle params or parameter docs"
    );
    let important: Vec<String> = stdlib
        .all_symbols()
        .into_iter()
        .filter(|s| s.important)
        .map(|s| s.name)
        .collect();
    assert!(!important.is_empty(), "important flags still detected");
}

#[test]
fn doc_style_directive_does_not_break_doc_block_attachment() {
    let src = "## [overview]\n## Summary.\n##[suppress(\"mcld/unused\")]\nlet f = |x| x\n";
    let (comments, ast) = analyze(src);
    let docs = extract(src, &comments, &decls(&ast));
    let f = docs
        .get("f")
        .expect("directive must not detach the doc block");
    assert_eq!(f.overview.as_deref(), Some("Summary."));
}

#[test]
fn plain_doc_comment_attaches_as_overview() {
    let src = "## Compute the square.\nlet sq = |x| x * x\n";
    let (comments, ast) = analyze(src);
    let docs = extract(src, &comments, &decls(&ast));
    let sq = docs.get("sq").expect("sq has plain doc overview");
    assert_eq!(sq.overview.as_deref(), Some("Compute the square."));
}

#[test]
fn plain_text_before_overview_header_is_preserved() {
    let src = "## Plain introduction.\n## [overview]\n## Explicit summary.\nlet f = |x| x\n";
    let (comments, ast) = analyze(src);
    let docs = extract(src, &comments, &decls(&ast));
    let f = docs.get("f").expect("f has docs");
    assert_eq!(
        f.overview.as_deref(),
        Some("Plain introduction.\nExplicit summary.")
    );
}

#[test]
fn unknown_doc_section_is_ignored() {
    let src = "## [overview]\n## Visible.\n## [internal]\n## hidden\nlet f = |x| x\n";
    let (comments, ast) = analyze(src);
    let docs = extract(src, &comments, &decls(&ast));
    let f = docs.get("f").expect("f has docs");
    assert_eq!(f.overview.as_deref(), Some("Visible."));
    assert!(!f.to_markdown().unwrap().contains("hidden"));
}

#[test]
fn module_docs_mixed_leading_comments_are_structured() {
    let source = "# Copyright\n## [overview]\n## Module summary.\nlet f = |x| x\n";
    let docs = mcld::imports::module_docs_from_source(source).expect("module docs");
    assert!(docs.contains("Module summary."), "{docs}");
    assert!(!docs.contains("[overview]"), "{docs}");
}

#[test]
fn trailing_doc_comment_does_not_attach_to_next_declaration() {
    let src = "let value = 1 ## trailing comment\nlet f = |x| x\n";
    let (comments, ast) = analyze(src);
    let docs = extract(src, &comments, &decls(&ast));
    assert!(
        docs.get("f").is_none(),
        "a trailing comment must not document the following declaration: {:?}",
        docs.keys().collect::<Vec<_>>()
    );
}
