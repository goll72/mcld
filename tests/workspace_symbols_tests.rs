//! Tests for workspace symbols provider.

use async_lsp::lsp_types::Url;
use mcld::document::Document;
use mcld::stdlib::{AsyncStdlibIndex, StdlibIndex};
use mcld::workspace_symbols;
use std::path::PathBuf;

/// Open buffers in the shape `build_workspace_symbols` takes: (URI, document).
fn open_docs(docs: &[(Url, Document)]) -> Vec<(&Url, &Document)> {
    docs.iter().map(|(url, doc)| (url, doc)).collect()
}

fn doc_for_with_url(src: &str, url_str: &str) -> Document {
    let url = Url::parse(url_str).unwrap();
    let path = PathBuf::from(url.path());
    Document::new(url, path, src)
}

#[test]
fn workspace_symbols_search() {
    let src1 = "import std.mesh\nmesh ball = center { x: 1 }\n";
    let src2 = "import std.mesh\nmesh box = shift { 1r } Circle(0.5)\n";
    let doc1 = doc_for_with_url(src1, "file:///tmp/file1.mcl");
    let doc2 = doc_for_with_url(src2, "file:///tmp/file2.mcl");
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let docs = vec![(doc1.url.clone(), doc1), (doc2.url.clone(), doc2)];
    let symbols = workspace_symbols::build_workspace_symbols(
        "ball",
        &open_docs(&docs),
        &stdlib,
        &mcld::workspace::WorkspaceIndex::new(),
    );
    assert!(!symbols.is_empty(), "expected workspace symbols for 'ball'");
    assert!(
        symbols.iter().any(|s| s.name.contains("ball")),
        "ball not found"
    );
}

#[test]
fn workspace_symbols_stdlib() {
    let src = "import std.mesh\nlet x = 1\n";
    let doc = doc_for_with_url(src, "file:///tmp/file.mcl");
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let docs = vec![(doc.url.clone(), doc)];
    let symbols = workspace_symbols::build_workspace_symbols(
        "PI",
        &open_docs(&docs),
        &stdlib,
        &mcld::workspace::WorkspaceIndex::new(),
    );
    assert!(!symbols.is_empty(), "expected workspace symbols for 'PI'");
    assert!(symbols.iter().any(|s| s.name == "PI"), "PI not found");
}
/// W1.5: stdlib workspace symbols must point at a file that exists, with
/// the declaration's real range (not `…/std/std/math.mcl/std/math.mcl` with
/// a zero range).
#[test]
fn workspace_symbols_stdlib_locations_are_real() {
    let src = "import std.math\nlet x = 1\n";
    let doc = doc_for_with_url(src, "file:///tmp/file.mcl");
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let docs = vec![(doc.url.clone(), doc)];
    let symbols = workspace_symbols::build_workspace_symbols(
        "PI",
        &open_docs(&docs),
        &stdlib,
        &mcld::workspace::WorkspaceIndex::new(),
    );
    let pi = symbols.iter().find(|s| s.name == "PI").expect("PI symbol");
    let path = pi.location.uri.to_file_path();
    assert!(path.is_ok(), "uri is a file url: {}", pi.location.uri);
    assert!(
        path.unwrap().exists(),
        "stdlib location file exists: {}",
        pi.location.uri
    );
    assert!(
        pi.location.range.end > pi.location.range.start,
        "non-zero range: {:?}",
        pi.location.range
    );
    // The range must be the declaration inside the module.
    let sym = stdlib.lookup("PI").expect("PI");
    let mi = stdlib.module_symbols(sym.module).unwrap();
    let expected = mcld::positions::byte_range_to_lsp_text(mi.source, sym.span_in_module.clone());
    assert_eq!(pi.location.range, expected);
}

#[test]
fn workspace_symbols_deterministic_order() {
    let src = "import std.math\nlet x = 1\n";
    let doc = doc_for_with_url(src, "file:///tmp/file.mcl");
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let docs = vec![(doc.url.clone(), doc)];
    let first = workspace_symbols::build_workspace_symbols(
        "",
        &open_docs(&docs),
        &stdlib,
        &mcld::workspace::WorkspaceIndex::new(),
    );
    let second = workspace_symbols::build_workspace_symbols(
        "",
        &open_docs(&docs),
        &stdlib,
        &mcld::workspace::WorkspaceIndex::new(),
    );
    let names: Vec<&str> = first.iter().map(|s| s.name.as_str()).collect();
    let names2: Vec<&str> = second.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names, names2,
        "ordering must not depend on HashMap iteration"
    );
    assert!(
        names.len() > 10,
        "expected stdlib symbols, got {}",
        names.len()
    );
}
