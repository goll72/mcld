//! Tests for document symbols provider (W5.7: bindings only, name spans).

use async_lsp::lsp_types::{DocumentSymbol, SymbolKind, Url};
use mcld::document::Document;
use mcld::document_symbols;
use mcld::stdlib::StdlibIndex;

fn doc_for(src: &str) -> Document {
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let path = std::path::PathBuf::from("/tmp/x.mcl");
    Document::new(url, path, src)
}

fn flatten(symbols: &[DocumentSymbol], out: &mut Vec<DocumentSymbol>) {
    for s in symbols {
        out.push(s.clone());
        if let Some(children) = &s.children {
            flatten(children, out);
        }
    }
}

fn all_symbols(doc: &Document) -> Vec<DocumentSymbol> {
    let symbols = document_symbols::build_document_symbols(&doc.ast, &doc.rope);
    let mut out = Vec::new();
    flatten(&symbols, &mut out);
    out
}

#[test]
fn document_symbols_bindings_only() {
    let src = "import std.mesh\nlet x = 1\nmesh ball = center { x: 1 } circle\n\nslide \"test\"\n    let y = 2\n    print y\n";
    let doc = doc_for(src);
    let symbols = document_symbols::build_document_symbols(&doc.ast, &doc.rope);
    assert!(!symbols.is_empty());
    // Top level: the import, `x`, `ball` and the slide — no `print` noise.
    let names: Vec<&str> = symbols.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["import std.mesh", "x", "ball", "slide \"test\""],
        "outline: {names:?}"
    );
}

#[test]
fn document_symbols_no_print_or_if_noise() {
    let src = "print 1\nif true {\n  print 2\n}\n";
    let doc = doc_for(src);
    let all = all_symbols(&doc);
    assert!(
        all.is_empty(),
        "print/if without bindings produce no symbols: {:?}",
        all.iter().map(|s| s.name.clone()).collect::<Vec<_>>()
    );
}

#[test]
fn document_symbols_kinds_and_selection_ranges() {
    let src = "let x = 1\nvar y = 2\nmesh ball = Circle(1)\nparam size = 1\n";
    let doc = doc_for(src);
    let all = all_symbols(&doc);
    let x = all.iter().find(|s| s.name == "x").unwrap();
    assert_eq!(x.kind, SymbolKind::VARIABLE);
    assert_eq!(
        x.selection_range.start.character, 4,
        "selection is the name"
    );
    assert_eq!(x.selection_range.end.character, 5);
    let ball = all.iter().find(|s| s.name == "ball").unwrap();
    assert_eq!(ball.kind, SymbolKind::CLASS, "mesh leaders are classes");
    let size = all.iter().find(|s| s.name == "size").unwrap();
    assert_eq!(size.kind, SymbolKind::PROPERTY, "params are properties");
    // No deprecated flags anywhere (the field is required but unused).
    #[allow(deprecated)]
    let none_deprecated = all.iter().all(|s| s.deprecated.is_none());
    assert!(none_deprecated);
}

#[test]
fn document_symbols_lambda_params_hierarchical() {
    let src = "let f = |a, b| a + b\n";
    let doc = doc_for(src);
    let symbols = document_symbols::build_document_symbols(&doc.ast, &doc.rope);
    let f = &symbols[0];
    assert_eq!(f.name, "f");
    let children = f.children.as_ref().expect("lambda params as children");
    let names: Vec<&str> = children.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["a", "b"], "{names:?}");
}

#[test]
fn document_symbols_if_with_bindings() {
    // `if` is only valid inside a loop/block body in this grammar revision.
    let src = "let f = |x, pts| {\n  for (p in pts) {\n    if (p == 1) {\n      let a = 1\n      return a\n    }\n  }\n  return 0\n}\n";
    let doc = doc_for(src);
    let symbols = document_symbols::build_document_symbols(&doc.ast, &doc.rope);
    assert_eq!(symbols.len(), 1, "just the let binding: {symbols:?}");
    let f_children = symbols[0].children.as_ref().unwrap();
    let names: Vec<&str> = f_children.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["x", "pts", "for"], "{names:?}");
    // The `for` appears (it contains bindings), and its body's `if` too.
    let for_sym = f_children.iter().find(|c| c.name == "for").unwrap();
    let for_names: Vec<&str> = for_sym
        .children
        .as_ref()
        .unwrap()
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert!(for_names.contains(&"p"), "loop variable: {for_names:?}");
    assert!(for_names.contains(&"if"), "if with bindings: {for_names:?}");
    let if_sym = for_sym
        .children
        .as_ref()
        .unwrap()
        .iter()
        .find(|c| c.name == "if")
        .unwrap();
    assert_eq!(if_sym.children.as_ref().unwrap()[0].name, "a");
}

#[test]
fn document_symbols_slides_contain_statements() {
    let src = "slide \"s\"\n  let a = 1\n  let b = 2\n";
    let doc = doc_for(src);
    let symbols = document_symbols::build_document_symbols(&doc.ast, &doc.rope);
    assert_eq!(symbols.len(), 1);
    let children = symbols[0].children.as_ref().unwrap();
    let names: Vec<&str> = children.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["a", "b"]);
    let _ = StdlibIndex::build;
}

#[test]
fn document_symbols_include_doc_summary_in_detail() {
    let src = "## Doubles its argument.\nlet dbl = |x| x * 2\n";
    let doc = doc_for(src);
    let symbols =
        document_symbols::build_document_symbols_with_comments(&doc.ast, &doc.rope, &doc.comments);
    let detail = symbols[0].detail.as_deref().unwrap_or("");
    assert!(detail.contains("Doubles its argument."), "{detail}");
}
