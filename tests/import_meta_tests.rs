//! Tests for the lightweight import metadata scanner, module cache behavior,
//! and lazy workspace path scanning.

use mcld::ast_build;
use mcld::imports;
use mcld::parse::MonocurlParser;

fn parse_ast(src: &str) -> mcld::ast::Ast {
    let mut parser = MonocurlParser::new().unwrap();
    let tree = parser.parse(src, None);
    ast_build::build(&tree, src)
}

fn assert_scanner_matches_ast(src: &str) {
    let ast = parse_ast(src);
    let expected = imports::exported_names(&ast);
    let scanned = imports::scan_exported_names(src);
    assert_eq!(scanned, expected, "scanner mismatch for:\n{src}");
}

#[test]
fn scanner_matches_ast_on_tricky_top_level_declarations() {
    let cases = [
        "let unit = 1\nvar state = 2\nmesh ball = Circle(1)\nparam size = 3\n",
        "let [a, [b, c]] = [1, [2, 3]]\n",
        "import foo.bar\nimport foo.mesh\nlet x = 4\n",
        "# let fake = 1\n# also fake\n## let also_fake = 2\nlet real = 3\n",
        "let data = [\n  \"nodes\" -> [[1, 2]],\n  \"let\" -> \"not a declaration\",\n]\nlet next = 1\n",
        "let multi = [=[\nlet not_real = 1\nslide \"fake\"\n]=]\nlet after = 2\n",
        "let f = |x| {\n  let inner = x\n  inner\n}\nlet outer = 2\n",
        "if (true) {\n  let inside_if = 1\n}\nlet after_if = 2\n",
        "mesh dot = Dot([0, 0, 0])\nslide \"s\"\n  let slide_local = 1\n  mesh slide_mesh = Circle(1)\n",
        r##"let escaped = "quote %" let fake = 2"
let percent = "a%b"
let z = 1
"##,
        "let operator_value = op{x, y} x + y\nlet after = 3\n",
    ];
    for src in cases {
        assert_scanner_matches_ast(src);
    }
}

#[test]
fn module_exports_use_scanner_and_return_spans() {
    let dir = std::env::temp_dir().join(format!("mcld-import-meta-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("data.mcl");
    let src = "# generated\nlet big = [\n  \"x\" -> [1, 2, 3],\n]\nmesh m = Dot([0, 0, 0])\n";
    std::fs::write(&path, src).unwrap();
    imports::invalidate_path(&path);
    let exports = imports::module_exports(&path).expect("metadata");
    assert_eq!(
        exports.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
        vec!["big", "m"]
    );
    let span = imports::module_export_span(&path, "m").unwrap();
    assert_eq!(&src[span.start..span.end], "m");
    let resolved = imports::resolve_imports(
        &dir.join("main.mcl"),
        &parse_ast("import data\n"),
        &mcld::stdlib::AsyncStdlibIndex::from_sync(mcld::stdlib::StdlibIndex::build()),
    );
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].symbols, vec!["big", "m"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn workspace_scan_deduplicates_symlinked_directories() {
    use std::os::unix::fs::symlink;

    let dir = std::env::temp_dir().join(format!("mcld-ws-symlink-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("gen")).unwrap();
    std::fs::create_dir_all(dir.join("view")).unwrap();
    std::fs::write(dir.join("gen/a.mcl"), "let a = 1\n").unwrap();
    symlink(dir.join("gen"), dir.join("view/gen")).unwrap();
    // A cycle too — the scanner must terminate.
    symlink(&dir, dir.join("gen/loop")).unwrap();

    let index = mcld::workspace::WorkspaceIndex::new();
    index.set_roots(vec![dir.clone()]);
    index.scan();
    let paths = index.paths();
    assert_eq!(paths.len(), 1, "symlinked duplicate skipped: {paths:?}");
    assert_eq!(index.entries().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}
