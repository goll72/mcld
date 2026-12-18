//! Tests for hover provider.

use async_lsp::lsp_types::Url;
use mcld::document::Document;
use mcld::hover;
use mcld::positions::byte_offset_to_position;
use mcld::stdlib::StdlibIndex;

fn doc_for(src: &str) -> Document {
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let path = std::path::PathBuf::from("/tmp/x.mcl");
    Document::new(url, path, src)
}

#[test]
fn hover_local_definition() {
    let src = "let x = 1\nprint x\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("print x").unwrap() + "print ".len();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h = hover::hover(&stdlib, &doc, pos).expect("hover expected");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    assert!(text.contains("x"), "{text}");
}

#[test]
fn hover_operator_call() {
    // Hover on the operator name in an operator call
    let src = "import std.mesh\nlet c = center { x: 1, y: 2 }\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    // Hover on "center"
    let byte = src.find("center").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h = hover::hover(&stdlib, &doc, pos).expect("hover expected");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    assert!(text.contains("center"), "{text}");
    assert!(text.to_lowercase().contains("operator"), "{text}");
}

#[test]
fn hover_operator_call_argument_highlight() {
    // Hover should highlight the current argument
    let src = "import std.mesh\nlet c = center { x: 1, y: 2 }\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    // Hover inside the "y: 2" argument
    let byte = src.find("y: 2").unwrap() + 1; // on 'y'
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h = hover::hover(&stdlib, &doc, pos).expect("hover expected");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    // Should highlight the second parameter (y)
    assert!(text.contains("▶"), "{text}");
}

#[test]
fn hover_regular_call() {
    // Hover on a regular function call
    let src = "import std.math\nlet x = sqrt(4)\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("sqrt").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h = hover::hover(&stdlib, &doc, pos).expect("hover expected");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    assert!(text.contains("sqrt"), "{text}");
}

#[test]
fn hover_regular_call_argument_highlight() {
    // Hover should highlight the current argument in regular calls
    let src = "import std.math\nlet x = max(1, 2)\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    // Hover inside the second argument
    let byte = src.find("2").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h = hover::hover(&stdlib, &doc, pos).expect("hover expected");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    // Should highlight the second parameter
    assert!(text.contains("▶"), "{text}");
}

#[test]
fn hover_inside_block_expression() {
    // Hover on a mesh constructor inside a block expression
    let src = "import std.mesh\nlet c = block { . center { x: 1, y: 2 } }\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("center").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h = hover::hover(&stdlib, &doc, pos).expect("hover expected");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    assert!(text.contains("center"), "{text}");
    assert!(text.to_lowercase().contains("operator"), "{text}");
}

#[test]
fn hover_inside_nested_block() {
    // Hover on a call inside a nested block
    let src = "import std.math\nlet x = block { let y = 1; block { sqrt(y) } }\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("sqrt").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h = hover::hover(&stdlib, &doc, pos).expect("hover expected");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    assert!(text.contains("sqrt"), "{text}");
}

#[test]
fn hover_inside_anim_block() {
    let src = "import std.anim\nanim { let x = 1 }\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    // Hover on "let" inside the anim block
    let byte = src.find("let").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h = hover::hover(&stdlib, &doc, pos).expect("hover expected");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    // Should at least show something
    assert!(!text.is_empty());
}

/// A `let f = |…|` binding is a function: hover shows the function kind
/// and its signature instead of a plain "let binding".
#[test]
fn hover_lambda_binding_is_a_function() {
    let src = "let f = |a| {\n  return a\n}\nprint f(1)\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    // Hover on the use of `f` …
    let byte = src.find("f(1)").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h = hover::hover(&stdlib, &doc, pos).expect("hover expected");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    assert!(text.contains("kind: function"), "{text}");
    assert!(text.contains("signature: `|a|`"), "{text}");
    // … and on the definition name itself.
    let byte = src.find("let f").unwrap() + "let ".len();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h = hover::hover(&stdlib, &doc, pos).expect("hover expected");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    assert!(text.contains("kind: function"), "{text}");
    assert!(text.contains("**Parameters:**"), "{text}");
}

/// A plain `let` binding keeps the old "let binding" hover.
#[test]
fn hover_plain_let_stays_a_binding() {
    let src = "let x = 1\nprint x\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    let byte = src.find("print x").unwrap() + "print ".len();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h = hover::hover(&stdlib, &doc, pos).expect("hover expected");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    assert!(text.contains("let binding"), "{text}");
}
