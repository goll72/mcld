//! W2.2: comment-driven doc extraction.
//!
//! `##` lines inside strings or block comments must never attach to the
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
fn doc_line_inside_block_comment_does_not_attach() {
    // A `##` line inside a /* */ comment is not a doc comment.
    let src = "let s = 1\n/*\n## [overview]\n*/\nlet f = |x| x\n";
    let (comments, ast) = analyze(src);
    let docs = extract(src, &comments, &decls(&ast));
    assert!(
        docs.get("f").is_none(),
        "block-comment content must not attach: {:?}",
        docs.keys().collect::<Vec<_>>()
    );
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
    let stdlib = mcld::stdlib::StdlibIndex::build();
    let clamp = stdlib.lookup("clamp").expect("clamp");
    assert!(clamp.docs.overview.is_some(), "clamp overview");
    let circle = stdlib.lookup("Circle").expect("Circle");
    assert!(circle.docs.overview.is_some(), "Circle overview");
    assert!(
        !circle.docs.parameters.is_empty() || !circle.params.is_empty(),
        "Circle params or parameter docs"
    );
    let important: Vec<&str> = stdlib
        .all_symbols()
        .filter(|s| s.important)
        .map(|s| s.name.as_str())
        .collect();
    assert!(!important.is_empty(), "important flags still detected");
}
