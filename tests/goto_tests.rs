//! Tests for goto definition and references.

use async_lsp::lsp_types::Url;
use mcld::document::Document;
use mcld::goto;
use mcld::positions::byte_offset_to_position;
use mcld::stdlib::{AsyncStdlibIndex, StdlibIndex};

fn doc_for(src: &str) -> Document {
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let path = std::path::PathBuf::from("/tmp/x.mcl");
    Document::new(url, path, src)
}

#[test]
fn goto_definition_local() {
    let src = "let x = 1\nprint x\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    let byte = src.find("print x").unwrap() + "print ".len();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let loc = goto::goto_definition(&stdlib, &doc, pos).expect("location expected");
    // The definition of x is the `x` in `let x = 1`.
    let src = doc.text();
    let def_byte = src.find("let x").unwrap() + "let ".len();
    assert!(loc.range.start.line == byte_offset_to_position(&doc.rope, def_byte).line);
}

#[test]
fn goto_definition_stdlib() {
    let src = "import std.math\nlet y = PI\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    let byte = src.find("PI").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let loc = goto::goto_definition(&stdlib, &doc, pos).expect("stdlib location expected");
    assert!(loc.uri.path().contains("math.mcl"));
}

#[test]
fn goto_references_stdlib() {
    let src = "import std.math\nlet y = PI\nlet z = PI\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    let byte = src.find("PI").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let locs = goto::goto_references(&stdlib, &doc, pos);
    assert!(
        locs.len() >= 2,
        "expected definition + uses, got {}",
        locs.len()
    );
}

#[test]
fn goto_definition_mesh_leader() {
    // Need explicit target for the operator call
    let src = "import std.mesh\nmesh ball = center { x: 1 } circle\nball.pos = 2r\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    // Hover on "ball" in the mutation
    let byte = src.find("ball.pos").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let loc = goto::goto_definition(&stdlib, &doc, pos).expect("location expected");
    let src = doc.text();
    let def_byte = src.find("mesh ball").unwrap() + "mesh ".len();
    assert!(loc.range.start.line == byte_offset_to_position(&doc.rope, def_byte).line);
}

#[test]
fn goto_definition_operator_call() {
    let src = "import std.mesh\nlet c = center { x: 1 }\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    let byte = src.find("center").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let loc = goto::goto_definition(&stdlib, &doc, pos).expect("location expected");
    // Should go to stdlib mesh.mcl where center is defined
    assert!(loc.uri.path().contains("mesh.mcl"));
}

#[test]
fn goto_references_mesh_leader() {
    // Need explicit target for the operator call
    let src =
        "import std.mesh\nmesh ball = center { x: 1 } circle\nball.pos = 2r\nball.radius = 1\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    let byte = src.find("mesh ball").unwrap() + "mesh ".len();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let locs = goto::goto_references(&stdlib, &doc, pos);
    // Should find definition + 2 uses (ball.pos, ball.radius)
    assert!(
        locs.len() >= 3,
        "expected definition + 2 uses, got {}",
        locs.len()
    );
}

#[test]
fn goto_references_operator_call() {
    let src = "import std.mesh\nlet c1 = center { x: 1 }\nlet c2 = center { x: 2 }\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    let byte = src.find("center").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let locs = goto::goto_references(&stdlib, &doc, pos);
    // Should find both uses
    assert!(
        locs.len() >= 2,
        "expected at least 2 references, got {}",
        locs.len()
    );
}

// ---------------------------------------------------------------------------
// W1.1: the audit's goto hijack repros
// ---------------------------------------------------------------------------

/// With `shift { delta: 1r } Circle(1)` present, goto on an unrelated local
/// `center` used to jump into the stdlib with a (0,0)-(0,0) range.
#[test]
fn goto_local_not_hijacked_by_operator_call() {
    let src = "import std.mesh\nshift { delta: 1r } Circle(1)\nlet center = 5\nprint center\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    let byte = src.find("print center").unwrap() + "print ".len();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let loc = goto::goto_definition(&stdlib, &doc, pos).expect("location expected");
    // Must resolve to the local `let center = 5`, in this document.
    assert_eq!(loc.uri, doc.url);
    let def_line = src.find("let center").unwrap();
    let def_line_no = src[..def_line].matches('\n').count();
    assert_eq!(
        loc.range.start.line as usize, def_line_no,
        "goto on local must land on its definition line"
    );
    // The range must be the name `center` (6 chars), not zero-width.
    assert_eq!(loc.range.end.character - loc.range.start.character, 6);
}

/// Goto on the operator itself must land at the operator's real declaration
/// (non-zero range inside the module), not the file's top-left corner.
#[test]
fn goto_operator_name_has_real_range() {
    let src = "import std.mesh\nshift { delta: 1r } Circle(1)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    let byte = src.find("shift").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let loc = goto::goto_definition(&stdlib, &doc, pos).expect("location expected");
    assert!(loc.uri.path().contains("mesh.mcl"), "uri: {}", loc.uri);
    assert!(
        loc.range.start.line > 0 || loc.range.start.character > 0,
        "operator definition range must not be (0,0): {:?}",
        loc.range
    );
    assert!(
        loc.range.end > loc.range.start,
        "non-zero range: {:?}",
        loc.range
    );

    // The range must equal the symbol's `span_in_module` converted to LSP.
    let sym = stdlib.lookup("shift").expect("shift symbol");
    let mi = stdlib.module_symbols(sym.module).unwrap();
    let range = mcld::positions::byte_range_to_lsp_text(mi.source, sym.span_in_module.clone());
    assert_eq!(loc.range, range);
}

/// Nested operator calls must resolve at the cursor, not the outermost one.
#[test]
fn goto_nested_operator_calls_resolve_at_cursor() {
    let src = "import std.mesh\nshift { delta: 1r } center { x: 1 } Circle(1)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    // Cursor on the inner `center`.
    let byte = src.find("center").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let loc = goto::goto_definition(&stdlib, &doc, pos).expect("location expected");
    let sym = stdlib.lookup("center").expect("center symbol");
    let mi = stdlib.module_symbols(sym.module).unwrap();
    let range = mcld::positions::byte_range_to_lsp_text(mi.source, sym.span_in_module.clone());
    assert_eq!(loc.range, range, "cursor on inner operator resolves to it");

    // Cursor on the outer `shift`.
    let byte = src.find("shift").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let loc = goto::goto_definition(&stdlib, &doc, pos).expect("location expected");
    let sym = stdlib.lookup("shift").expect("shift symbol");
    let mi = stdlib.module_symbols(sym.module).unwrap();
    let range = mcld::positions::byte_range_to_lsp_text(mi.source, sym.span_in_module.clone());
    assert_eq!(loc.range, range, "cursor on outer operator resolves to it");
}

/// References on an operator include the definition plus every call site,
/// recursing into arguments and targets.
#[test]
fn references_operator_include_definition_and_sites() {
    let src = "import std.mesh\nlet a = shift { delta: 1r } Circle(1)\nlet b = shift { delta: 2r } Sphere(1)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    let byte = src.find("shift").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let locs = goto::goto_references(&stdlib, &doc, pos);
    // definition + 2 call sites
    assert_eq!(
        locs.len(),
        3,
        "expected definition + 2 call sites: {locs:?}"
    );
    assert!(locs.iter().any(|l| l.uri.path().contains("mesh.mcl")));
    assert_eq!(locs.iter().filter(|l| l.uri == doc.url).count(), 2);
}

/// W1.2: references are scope-correct — a shadowed name in a lambda is not
/// reported for the outer binding.
#[test]
fn references_scope_correct_under_shadowing() {
    let src = "let x = 1\nlet f = |x| x + 1\nprint x\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    // References on the outer `x` (in `print x`).
    let byte = src.find("print x").unwrap() + "print ".len();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let locs = goto::goto_references(&stdlib, &doc, pos);
    // definition + the single `print x` use; NOT the lambda's `x`.
    assert_eq!(locs.len(), 2, "outer x: definition + 1 use, got {locs:?}");
    let lines: Vec<u32> = locs.iter().map(|l| l.range.start.line).collect();
    assert!(lines.contains(&0), "definition on line 0: {lines:?}");
    assert!(lines.contains(&2), "use on line 2: {lines:?}");
    assert!(
        !lines.contains(&1),
        "lambda x must not be reported: {lines:?}"
    );

    // References on the lambda's `x` parameter: definition + its use only.
    let byte = src.find("|x|").unwrap() + 1;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let locs = goto::goto_references(&stdlib, &doc, pos);
    assert_eq!(locs.len(), 2, "lambda x: definition + 1 use, got {locs:?}");
    let lines: Vec<u32> = locs.iter().map(|l| l.range.start.line).collect();
    assert!(lines.iter().all(|l| *l == 1), "only line 1: {lines:?}");
}

/// Stdlib references exclude uses that resolve to a local shadow.
#[test]
fn references_stdlib_excludes_local_shadow() {
    let src = "import std.math\nlet PI = 1\nprint PI\nprint PI\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    // Goto on the first `PI` — it resolves to the local let-binding.
    let byte = src.find("print PI").unwrap() + "print ".len();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let locs = goto::goto_references(&stdlib, &doc, pos);
    assert_eq!(locs.len(), 3, "local PI: definition + 2 uses, got {locs:?}");
    assert!(locs.iter().all(|l| l.uri == doc.url));
}

/// W1.9: goto/references on a mesh leader land on the name, not the whole
/// `mesh x = …` statement.
#[test]
fn goto_mesh_leader_name_range() {
    let src = "mesh ball = Circle(1)\nlet x = ball\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    let byte = src.find("mesh ball").unwrap() + "mesh ".len();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let loc = goto::goto_definition(&stdlib, &doc, pos).expect("location expected");
    assert_eq!(loc.range.start.line, 0);
    assert_eq!(loc.range.start.character, 5, "range starts at the name");
    assert_eq!(loc.range.end.character, 9, "range covers just the name");
}

/// Strict gating: without `import std.mesh`, `Circle` does not resolve.
#[test]
fn goto_stdlib_requires_import() {
    let src = "let c = Circle(1)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    let byte = src.find("Circle").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    assert!(
        goto::goto_definition(&stdlib, &doc, pos).is_none(),
        "unimported stdlib symbol must not resolve in goto"
    );
}

/// Strict gating: an imported module resolves; a *different* module's
/// symbol does not.
#[test]
fn goto_stdlib_import_of_other_module_does_not_resolve() {
    let src = "import std.math\nlet c = Circle(1)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    let byte = src.find("Circle").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    assert!(
        goto::goto_definition(&stdlib, &doc, pos).is_none(),
        "Circle is not exported by std.math"
    );
}
