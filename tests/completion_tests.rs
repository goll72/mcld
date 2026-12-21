//! Tests for completion provider.

use async_lsp::lsp_types::{CompletionItemKind, Url};
use mcld::complete;
use mcld::document::Document;
use mcld::positions::byte_offset_to_position;
use mcld::state::State;
use mcld::stdlib::StdlibIndex;

fn doc_for(src: &str) -> Document {
    // Use a path in a clean directory to avoid picking up test artifacts.
    let url = Url::from_file_path(std::path::Path::new("/tmp/clean/x.mcl")).unwrap();
    let path = std::path::PathBuf::from("/tmp/clean/x.mcl");
    Document::new(url, path, src)
}

fn make_state(stdlib: StdlibIndex) -> State {
    State::new(stdlib)
}

#[test]
fn completion_mesh_constructors() {
    let src = "import std.mesh\nlet c = Cir\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("Cir").unwrap() + 3;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let state = make_state(stdlib);
    let ctx = complete::CompletionContext::new(&state, &doc, pos);
    let items = ctx.provide();
    let labels: Vec<_> = items.iter().map(|i| i.label.clone()).collect();
    assert!(
        labels.iter().any(|l| l.contains("Circle")),
        "Circle not in {:?}",
        labels
    );
}

#[test]
fn completion_operators() {
    let src = "import std.mesh\nlet c = center { x: 1 } shi\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("shi").unwrap() + 3;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let state = make_state(stdlib);
    let ctx = complete::CompletionContext::new(&state, &doc, pos);
    let items = ctx.provide();
    let labels: Vec<_> = items.iter().map(|i| i.label.clone()).collect();
    assert!(
        labels.iter().any(|l| l.contains("shift")),
        "shift not in {:?}",
        labels
    );
}

#[test]
fn completion_animations() {
    let src = "import std.anim\nlet c = Ler\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("Ler").unwrap() + 3;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let state = make_state(stdlib);
    let ctx = complete::CompletionContext::new(&state, &doc, pos);
    let items = ctx.provide();
    let labels: Vec<_> = items.iter().map(|i| i.label.clone()).collect();
    assert!(
        labels.iter().any(|l| l.contains("Lerp")),
        "Lerp not in {:?}",
        labels
    );
}

#[test]
fn completion_directions() {
    let src = "import std.mesh\nlet c = center { x: 1r, y: 1\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("1").unwrap() + 1; // after "1"
    let pos = byte_offset_to_position(&doc.rope, byte);
    let state = make_state(stdlib);
    let ctx = complete::CompletionContext::new(&state, &doc, pos);
    let items = ctx.provide();
    let labels: Vec<_> = items.iter().map(|i| i.label.clone()).collect();
    // Completion returns full direction literals like "1r", "1l", etc.
    assert!(
        labels.iter().any(|l| l == "1r" || l == "1u" || l == "1l"),
        "direction not in {:?}",
        labels
    );
}

#[test]
fn completion_constants() {
    let src = "import std.math\nlet x = P\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("P").unwrap() + 1;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let state = make_state(stdlib);
    let ctx = complete::CompletionContext::new(&state, &doc, pos);
    let items = ctx.provide();
    let labels: Vec<_> = items.iter().map(|i| i.label.clone()).collect();
    assert!(labels.iter().any(|l| l == "PI"), "PI not in {:?}", labels);
}
// ---------------------------------------------------------------------------
// W3.1: stdlib-derived items, auto-import, keyword cleanup
// ---------------------------------------------------------------------------

/// Every stdlib symbol is offered (permissive completion) exactly once,
/// with its signature in `detail` and an import edit when unimported.
#[test]
fn completion_stdlib_symbols_derived_from_index() {
    let src = "let c = Cir\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("Cir").unwrap() + 3;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let state = make_state(stdlib);
    let ctx = complete::CompletionContext::new(&state, &doc, pos);
    let items = ctx.provide();
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    // Offered without `import std.mesh` (permissive) …
    assert!(labels.contains(&"Circle"), "Circle offered: {labels:?}");
    // … exactly once.
    assert_eq!(
        labels.iter().filter(|l| **l == "Circle").count(),
        1,
        "no duplicates: {labels:?}"
    );
    // … with a signature in detail …
    let circle = items.iter().find(|i| i.label == "Circle").unwrap();
    assert!(
        circle.detail.as_deref().unwrap_or("").contains("radius"),
        "detail carries the signature: {:?}",
        circle.detail
    );
    // … and an auto-import edit adding `import std.mesh`.
    let edits = circle
        .additional_text_edits
        .as_ref()
        .expect("auto-import edit");
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].new_text, "import std.mesh\n");
}

/// An already-imported module's symbols carry no import edit.
#[test]
fn completion_no_auto_import_when_imported() {
    let src = "import std.mesh\nlet c = Cir\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("Cir").unwrap() + 3;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let state = make_state(stdlib);
    let ctx = complete::CompletionContext::new(&state, &doc, pos);
    let items = ctx.provide();
    let circle = items.iter().find(|i| i.label == "Circle").unwrap();
    assert!(
        circle.additional_text_edits.is_none(),
        "no import edit when the module is already imported"
    );
}

/// Operators still complete at `{`-style positions.
#[test]
fn completion_operators_from_index() {
    let src = "import std.mesh\nlet c = center { x: 1 } shi\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("shi").unwrap() + 3;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let state = make_state(stdlib);
    let ctx = complete::CompletionContext::new(&state, &doc, pos);
    let items = ctx.provide();
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    assert!(labels.contains(&"shift"), "shift: {labels:?}");
}

/// Operator completion detail shows call syntax: the target is the trailing
/// operand after the braces, not a parenthesized first parameter.
#[test]
fn completion_operator_signature_moves_target_after_braces() {
    let src = "import std.mesh\nlet c = cent\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("cent").unwrap() + 4;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let state = make_state(stdlib);
    let ctx = complete::CompletionContext::new(&state, &doc, pos);
    let items = ctx.provide();
    let center = items
        .iter()
        .find(|i| i.label == "center")
        .expect("center item");
    assert_eq!(
        center.detail.as_deref(),
        Some("center{center, filter = nil} foo")
    );
}

/// A user-defined operator gets the same call syntax in its local
/// completion detail: `let op = operator |target, x, y|` → `op{x, y} foo`.
#[test]
fn completion_local_operator_signature_moves_target_after_braces() {
    let src = "let op = operator |target, x, y| [target, x, y]\nprint o\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("print o").unwrap() + "print o".len();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let state = make_state(stdlib);
    let ctx = complete::CompletionContext::new(&state, &doc, pos);
    let items = ctx.provide();
    let op = items.iter().find(|i| i.label == "op").expect("local op");
    assert_eq!(op.kind, Some(CompletionItemKind::OPERATOR));
    assert_eq!(op.detail.as_deref(), Some("op{x, y} foo"));
}

/// `1r` direction suffixes are still offered (gated on a leading digit) but
/// bare `r` is not a symbol any more.
#[test]
fn completion_direction_suffixes() {
    let src = "let x = 1\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("1").unwrap() + 1;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let state = make_state(stdlib);
    let ctx = complete::CompletionContext::new(&state, &doc, pos);
    let labels: Vec<String> = ctx.provide().into_iter().map(|i| i.label).collect();
    assert!(
        labels
            .iter()
            .any(|l| l == "1r" || l.ends_with('r') && l.starts_with('1')),
        "direction suffix: {labels:?}"
    );
}

/// Non-keyword contextual tokens (`dot`, `slide` as non-keywords) are gone
/// from the keyword list; real keywords remain.
#[test]
fn completion_keywords_are_real_keywords() {
    let src = "le\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("le").unwrap() + 2;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let state = make_state(stdlib);
    let ctx = complete::CompletionContext::new(&state, &doc, pos);
    let labels: Vec<String> = ctx.provide().into_iter().map(|i| i.label).collect();
    assert!(labels.contains(&"let".to_string()), "let: {labels:?}");
    assert!(
        !labels.contains(&"dot".to_string()),
        "dot is not a keyword: {labels:?}"
    );
    assert!(
        !labels.contains(&"true".to_string()),
        "true is not a Monocurl keyword: {labels:?}"
    );
}

// ---------------------------------------------------------------------------
// W5.4: scoped locals
// ---------------------------------------------------------------------------

/// A definition *after* the cursor is not offered; same-named definitions
/// in sibling scopes are not offered either.
#[test]
fn completion_locals_scoped_to_cursor() {
    let src = "let a = 1\nprint a\nlet b = 2\nprint b\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    // Cursor on the first `print a`.
    let byte = src.find("print a").unwrap() + 6;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let state = make_state(stdlib);
    let ctx = complete::CompletionContext::new(&state, &doc, pos);
    let items = ctx.provide();
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    assert!(labels.contains(&"a"), "visible local a: {labels:?}");
    assert!(
        !labels.contains(&"b"),
        "later definition b must not be offered: {labels:?}"
    );
}

#[test]
fn completion_member_after_dot() {
    let src = "let b = ball.pos\nprint b\nlet x = c.";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("c.").unwrap() + 2;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let state = make_state(stdlib);
    let ctx = complete::CompletionContext::new(&state, &doc, pos);
    let items = ctx.provide();
    // The base is `c`, which has no accesses anywhere: nothing heuristic to
    // offer (but no crash either).
    assert!(items.iter().all(|i| !i.label.is_empty()));
}

/// W2.2: `## [parameters]` completion offers the following declaration's
/// real lambda parameters (incl. `&ref` and defaults), minus documented.
#[test]
fn completion_doc_parameters_from_ast() {
    let src = "## [parameters]\n## a: the first\n## \nlet f = |a, &b = 2| a + b\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("## \n").unwrap() + 3;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let state = make_state(stdlib);
    let ctx = complete::CompletionContext::new(&state, &doc, pos);
    let items = ctx.provide();
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    assert!(
        labels.contains(&"b:"),
        "undocumented param b offered: {labels:?}"
    );
    assert!(
        !labels.contains(&"a:"),
        "documented param a not offered again: {labels:?}"
    );
    // Section headers + skeleton are still offered in a doc context.
    assert!(labels.contains(&"[overview]"), "headers: {labels:?}");
    assert!(labels.contains(&"## skeleton"), "skeleton: {labels:?}");
}

/// Auto-import must insert at the top of the file (before the first
/// statement), not after it — imports must precede all statements.
#[test]
fn auto_import_inserts_at_top_of_file() {
    // No leading imports: the import belongs at byte 0.
    let src = "let x = 1\nlet c = Cir\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("Cir").unwrap() + 3;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let state = make_state(stdlib);
    let ctx = complete::CompletionContext::new(&state, &doc, pos);
    let items = ctx.provide();
    let circle = items.iter().find(|i| i.label == "Circle").unwrap();
    let edits = circle
        .additional_text_edits
        .as_ref()
        .expect("auto-import edit");
    assert_eq!(edits[0].new_text, "import std.mesh\n");
    assert_eq!(
        (edits[0].range.start.line, edits[0].range.start.character),
        (0, 0),
        "import inserted at the file start, got {:?}",
        edits[0].range.start
    );
}

/// With leading imports, the new import goes after the last one.
#[test]
fn auto_import_appends_to_leading_import_block() {
    let src = "import std.math\nlet x = 1\nlet c = Cir\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("Cir").unwrap() + 3;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let state = make_state(stdlib);
    let ctx = complete::CompletionContext::new(&state, &doc, pos);
    let items = ctx.provide();
    let circle = items.iter().find(|i| i.label == "Circle").unwrap();
    let edits = circle
        .additional_text_edits
        .as_ref()
        .expect("auto-import edit");
    assert_eq!(
        (edits[0].range.start.line, edits[0].range.start.character),
        (1, 0),
        "import inserted after the leading import block"
    );
}

/// A lambda-bound local is offered as a function with its signature as
/// detail, like stdlib functions.
#[test]
fn completion_lambda_local_is_a_function() {
    let src = "let f = |a| a\nprint f\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("print f").unwrap() + "print ".len();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let state = make_state(stdlib);
    let ctx = complete::CompletionContext::new(&state, &doc, pos);
    let items = ctx.provide();
    let f = items.iter().find(|i| i.label == "f").expect("local f");
    assert_eq!(
        f.kind,
        Some(async_lsp::lsp_types::CompletionItemKind::FUNCTION)
    );
    assert_eq!(f.detail.as_deref(), Some("|a|"));
}

#[test]
fn import_module_completion_enters_module_context() {
    // Cursor right after `import ` on a fresh line: the completion should
    // enter import-context mode (only modules offered, no symbols like Circle/PI).
    let src = "import \n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let byte = src.find("import ").unwrap() + "import ".len();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let items = mcld::complete::CompletionContext::new(&mcld::state::State::new(stdlib), &doc, pos)
        .provide();
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    // Import context: no expression symbols at all.
    assert!(
        !labels.iter().any(|l| *l == "Circle"),
        "no Circle in import: {labels:?}"
    );
    assert!(
        !labels.iter().any(|l| *l == "shift"),
        "no shift in import: {labels:?}"
    );
    assert!(
        !labels.iter().any(|l| *l == "PI"),
        "no PI in import: {labels:?}"
    );
    // All items that ARE offered should be MODULE kind.
    for i in &items {
        assert_eq!(
            i.kind,
            Some(CompletionItemKind::MODULE),
            "{:?} was not MODULE",
            i.label
        );
    }
}

#[test]
fn import_module_completion_filters_by_prefix() {
    // Cursor inside `std.ma` (a prefix that matches `std.math` but not `std.mesh`).
    let src = "import std.ma\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let byte = src.find("std.ma").unwrap() + "std.ma".len();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let items = mcld::complete::CompletionContext::new(&mcld::state::State::new(stdlib), &doc, pos)
        .provide();
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    // The prefix "std.ma" should keep std.math but drop std.mesh.
    assert!(
        labels.iter().any(|l| *l == "std.math"),
        "std.math: {labels:?}"
    );
    assert!(
        !labels.iter().any(|l| *l == "std.mesh"),
        "std.mesh must be filtered: {labels:?}"
    );
}
