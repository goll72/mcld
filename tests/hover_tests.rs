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
fn hover_operator_call_braces_show_help() {
    // The call hover belongs to the operator name and the braces only.
    let src = "import std.mesh\nlet c = center { x: 1, y: 2 }\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    for needle in ["{", "}"] {
        let byte = src.find(needle).unwrap();
        let pos = byte_offset_to_position(&doc.rope, byte);
        let h = hover::hover(&stdlib, &doc, pos).expect("hover expected");
        let text = match h.contents {
            async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
            _ => panic!("expected markup"),
        };
        assert!(text.contains("center"), "{needle}: {text}");
        assert!(text.to_lowercase().contains("operator"), "{needle}: {text}");
    }
}

#[test]
fn hover_operator_call_args_and_target_no_call_fallback() {
    // Cursor on an argument or the target with no hover of its own must NOT
    // fall back to the enclosing operator call's documentation.
    let src = "import std.mesh\nlet c = center { x: 1 } 5\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();
    for needle in ["1", "5"] {
        let byte = src.rfind(needle).unwrap();
        let pos = byte_offset_to_position(&doc.rope, byte);
        assert!(
            hover::hover(&stdlib, &doc, pos).is_none(),
            "{needle}: no hover expected, got {:?}",
            hover::hover(&stdlib, &doc, pos).map(|h| h.contents)
        );
    }
}

#[test]
fn hover_slide_header_including_anonymous() {
    let src = "import std.mesh\nslide \"First\"\n  let a = 1\nslide\n  let b = 2\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let src = doc.text();

    let hover_text = |needle: &str| -> (String, async_lsp::lsp_types::Range) {
        let byte = src.find(needle).unwrap();
        let pos = byte_offset_to_position(&doc.rope, byte);
        let h = hover::hover(&stdlib, &doc, pos).expect("slide hover expected");
        let text = match h.contents {
            async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
            _ => panic!("expected markup"),
        };
        (text, h.range.expect("range"))
    };

    let (text, range) = hover_text("slide \"First\"");
    assert!(text.contains("First"), "{text}");
    assert!(text.contains("1/2"), "{text}");
    assert_eq!(range.start.line, 1);
    assert_eq!(range.start.character, 0);
    assert_eq!(range.end.character, "slide \"First\"".len() as u32);

    // Hovering the keyword of an anonymous slide works too, and covers the
    // `slide` keyword as the whole header.
    let anon_byte = src.find("\nslide\n").unwrap() + 1;
    let pos = byte_offset_to_position(&doc.rope, anon_byte);
    let h = hover::hover(&stdlib, &doc, pos).expect("anonymous slide hover expected");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    assert!(text.contains("anonymous"), "{text}");
    assert!(text.contains("2/2"), "{text}");
    let range = h.range.expect("range");
    assert_eq!(range.start.line, 3);
    assert_eq!(range.start.character, 0);
    assert_eq!(range.end.character, "slide".len() as u32);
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
