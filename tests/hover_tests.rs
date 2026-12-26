//! Tests for hover provider.

use async_lsp::lsp_types::Url;
use mcld::document::Document;
use mcld::hover;
use mcld::positions::byte_offset_to_position;
use mcld::stdlib::{AsyncStdlibIndex, StdlibIndex};

fn doc_for(src: &str) -> Document {
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let path = std::path::PathBuf::from("/tmp/x.mcl");
    Document::new(url, path, src)
}

#[test]
fn hover_local_definition() {
    let src = "let x = 1\nprint x\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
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
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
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
    // The call hover includes the operator name and the braces.
    let src = "import std.mesh\nlet c = center { x: 1, y: 2 }\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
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
fn hover_operator_call_argument_highlight() {
    // Hovering an argument in an operator call highlights its parameter,
    // starting after the implicit target parameter.
    let src = "import std.mesh\nlet c = center { x: 1, y: 2 }\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    let first = src.find("x: 1").unwrap();
    let second = src.find("y: 2").unwrap();
    for (byte, expected) in [
        (first, "center"),
        (first + "x: ".len(), "center"),
        (second, "filter"),
        (second + "y: ".len(), "filter"),
    ] {
        let pos = byte_offset_to_position(&doc.rope, byte);
        let h = hover::hover(&stdlib, &doc, pos).expect("hover expected");
        let text = match h.contents {
            async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
            _ => panic!("expected markup"),
        };
        assert!(text.contains("center"), "{byte}: {text}");
        assert!(
            text.lines()
                .any(|line| line.contains('▶') && line.contains(expected)),
            "{byte}: expected active {expected}: {text}"
        );
    }
}

#[test]
fn hover_incomplete_operator_call_argument_highlight() {
    // Typing an operator call without its trailing target at top level still
    // parses as an operator call with a missing target.
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    for src in [
        "import std.mesh\nlet c = center { x: 1, y: 2 }\n",
        "import std.mesh\nlet c = center { x: 1, y: 2 }",
    ] {
        let doc = doc_for(src);
        let first = src.find("x: 1").unwrap();
        let second = src.find("y: 2").unwrap();
        for (byte, expected) in [
            (first, "center"),
            (first + "x: ".len(), "center"),
            (second, "filter"),
            (second + "y: ".len(), "filter"),
        ] {
            let pos = byte_offset_to_position(&doc.rope, byte);
            let h = hover::hover(&stdlib, &doc, pos)
                .unwrap_or_else(|| panic!("{src:?} @ {byte}: hover expected"));
            let text = match h.contents {
                async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
                _ => panic!("expected markup"),
            };
            assert!(
                text.lines()
                    .any(|line| line.contains('▶') && line.contains(expected)),
                "{src:?} @ {byte}: expected active {expected}: {text}"
            );
        }
    }
}

#[test]
fn hover_operator_call_target_no_call_fallback() {
    // A target with no hover of its own must not fall back to the enclosing
    // operator call's documentation.
    let src = "import std.mesh\nlet c = center { x: 1 } 5\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    let byte = src.rfind('5').unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    assert!(
        hover::hover(&stdlib, &doc, pos).is_none(),
        "target: no hover expected, got {:?}",
        hover::hover(&stdlib, &doc, pos).map(|h| h.contents)
    );
}

#[test]
fn hover_slide_header_including_anonymous() {
    let src = "import std.mesh\nslide \"First\"\n  let a = 1\nslide\n  let b = 2\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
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
fn hover_directional_literals_show_vector_value() {
    let src = "let a = 1r\nlet b = 2.5l\nlet c = 3u\nlet d = 4d\nlet e = 5f\nlet f = 6b\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    for (needle, value) in [
        ("1r", "[1, 0, 0]"),
        ("2.5l", "[-2.5, 0, 0]"),
        ("3u", "[0, 3, 0]"),
        ("4d", "[0, -4, 0]"),
        ("5f", "[0, 0, -5]"),
        ("6b", "[0, 0, 6]"),
    ] {
        let byte = src.find(needle).unwrap();
        let pos = byte_offset_to_position(&doc.rope, byte);
        let h = hover::hover(&stdlib, &doc, pos).expect("directional hover expected");
        let text = match h.contents {
            async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
            _ => panic!("expected markup"),
        };
        assert!(text.contains("directional literal"), "{needle}: {text}");
        assert!(text.contains(value), "{needle}: {text}");
        let range = h.range.expect("hover range");
        assert_eq!(range.start, pos);
        assert_eq!(
            range.end,
            byte_offset_to_position(&doc.rope, byte + needle.len())
        );
    }
}

#[test]
fn hover_degree_literal_shows_radian_float() {
    let src = "let angle = 90dg\nlet other = 45dg\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    for (needle, expected) in [
        ("90dg", std::f64::consts::FRAC_PI_2),
        ("45dg", std::f64::consts::FRAC_PI_4),
    ] {
        let byte = src.find(needle).unwrap();
        let pos = byte_offset_to_position(&doc.rope, byte);
        let h = hover::hover(&stdlib, &doc, pos).expect("degree hover expected");
        let text = match h.contents {
            async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
            _ => panic!("expected markup"),
        };
        assert!(text.contains("degree literal"), "{needle}: {text}");
        assert!(text.contains(&expected.to_string()), "{needle}: {text}");
        let range = h.range.expect("hover range");
        assert_eq!(range.start, pos);
        assert_eq!(
            range.end,
            byte_offset_to_position(&doc.rope, byte + needle.len())
        );
    }
}

#[test]
fn hover_regular_call() {
    // Hover on a regular function call
    let src = "import std.math\nlet x = sqrt(4)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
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
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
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
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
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
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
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
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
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
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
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

#[test]
fn hover_inferred_curried_lambda_is_a_function() {
    let src = "let f = |x, y| |z| x - y / z\nlet g = f(1, 2)\nprint g(3)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let text = doc.text();
    for needle in ["let g", "print g"] {
        let byte = text.find(needle).unwrap() + needle.len() - 1;
        let pos = byte_offset_to_position(&doc.rope, byte);
        let h = hover::hover(&stdlib, &doc, pos).expect("hover expected");
        let value = match h.contents {
            async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
            _ => panic!("expected markup"),
        };
        assert!(value.contains("kind: function"), "{needle}: {value}");
        assert!(value.contains("signature: `|z|`"), "{needle}: {value}");
        assert!(value.contains("`z`"), "{needle}: {value}");
    }
}

#[test]
fn hover_non_lambda_call_result_stays_a_binding() {
    let src = "let f = |x| x + 1\nlet g = f(1)\nprint g\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let byte = doc.text().find("print g").unwrap() + "print ".len();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h = hover::hover(&stdlib, &doc, pos).expect("hover expected");
    let value = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    assert!(value.contains("let binding"), "{value}");
}

/// A plain `let` binding keeps the old "let binding" hover.
#[test]
fn hover_plain_let_stays_a_binding() {
    let src = "let x = 1\nprint x\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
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

#[test]
fn hover_user_lambda_and_operator_include_doc_comments() {
    let src = concat!(
        "## [overview]\n",
        "## Doubles the input.\n",
        "## [parameters]\n",
        "## x: value to double\n",
        "let dbl = |x| x * 2\n",
        "print dbl(3)\n",
        "## Shift helper.\n",
        "let nudge = operator |target, d| target\n",
        "print nudge{1} 2\n",
    );
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());

    let byte = src.find("dbl(3)").unwrap();
    let h = hover::hover(&stdlib, &doc, byte_offset_to_position(&doc.rope, byte)).expect("hover");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    assert!(text.contains("Doubles the input."), "{text}");
    assert!(text.contains("value to double"), "{text}");

    let byte = src.find("nudge{1}").unwrap();
    let h = hover::hover(&stdlib, &doc, byte_offset_to_position(&doc.rope, byte)).expect("hover");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    assert!(text.contains("kind: operator"), "{text}");
    assert!(text.contains("Shift helper."), "{text}");
}

#[test]
fn hover_imported_user_module_symbol_includes_signature_and_docs() {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("mcld-hover-user-mod-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let lib = dir.join("utils.mcl");
    let main = dir.join("main.mcl");
    std::fs::write(
        &lib,
        "## [overview]\n## Adds two numbers.\n## [parameters]\n## a: left\nlet add = |a, b| a + b\n",
    )
    .unwrap();
    let main_src = "import utils\nprint add(1, 2)\n";
    std::fs::write(&main, main_src).unwrap();
    let url = Url::from_file_path(&main).unwrap();
    let doc = Document::new(url, main, main_src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let byte = main_src.find("add(1, 2)").unwrap();
    let h = hover::hover(&stdlib, &doc, byte_offset_to_position(&doc.rope, byte)).expect("hover");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    assert!(text.contains("kind: function"), "{text}");
    assert!(text.contains("signature: `|a, b|`"), "{text}");
    assert!(text.contains("Adds two numbers."), "{text}");
    assert!(text.contains("left"), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hover_nested_user_lambda_includes_doc_comments() {
    let src = concat!(
        "if (1) {\n",
        "    ## Nested helper.\n",
        "    let nested = |x| x\n",
        "    print nested(1)\n",
        "}\n",
    );
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let byte = src.find("nested(1)").unwrap();
    let h = hover::hover(&stdlib, &doc, byte_offset_to_position(&doc.rope, byte)).expect("hover");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    assert!(text.contains("kind: function"), "{text}");
    assert!(text.contains("Nested helper."), "{text}");
}

#[test]
fn hover_parenthesized_user_lambda_and_operator_keep_metadata() {
    let src = concat!(
        "## Parenthesized function.\n",
        "let f = (|x| x)\n",
        "print f(1)\n",
        "## Parenthesized operator.\n",
        "let op = (operator |target, x| target)\n",
        "print op{1} 2\n",
    );
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());

    let byte = src.find("f(1)").unwrap();
    let h = hover::hover(&stdlib, &doc, byte_offset_to_position(&doc.rope, byte)).expect("hover");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    assert!(text.contains("kind: function"), "{text}");
    assert!(text.contains("signature: `|x|`"), "{text}");
    assert!(text.contains("Parenthesized function."), "{text}");

    let byte = src.find("op{1}").unwrap();
    let h = hover::hover(&stdlib, &doc, byte_offset_to_position(&doc.rope, byte)).expect("hover");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    assert!(text.contains("kind: operator"), "{text}");
    assert!(text.contains("Parenthesized operator."), "{text}");
}

#[test]
fn hover_imported_destructured_export_has_docs() {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "mcld-hover-destructured-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let lib = dir.join("utils.mcl");
    let main = dir.join("main.mcl");
    std::fs::write(&lib, "## Pair values.\nlet [a, b] = [1, 2]\n").unwrap();
    let main_src = "import utils\nprint a\n";
    std::fs::write(&main, main_src).unwrap();
    let url = Url::from_file_path(&main).unwrap();
    let doc = Document::new(url, main, main_src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let byte = main_src.find("print a").unwrap() + "print ".len();
    let h = hover::hover(&stdlib, &doc, byte_offset_to_position(&doc.rope, byte)).expect("hover");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    assert!(text.contains("kind: let binding"), "{text}");
    assert!(text.contains("Pair values."), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hover_user_module_includes_export_count() {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "mcld-hover-export-count-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let lib = dir.join("utils.mcl");
    let main = dir.join("main.mcl");
    std::fs::write(&lib, "let one = 1\nlet two = 2\n").unwrap();
    let main_src = "import utils\n";
    std::fs::write(&main, main_src).unwrap();
    let doc = Document::new(Url::from_file_path(&main).unwrap(), main, main_src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let byte = main_src.find("utils").unwrap();
    let h = hover::hover(&stdlib, &doc, byte_offset_to_position(&doc.rope, byte)).expect("hover");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    assert!(text.contains("2 symbols exported"), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hover_write_example_uses_standard_monocurl_fence() {
    let src = "import std.anim\nslide \"probe\"\n    play Write(1)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let byte = src.find("Write").unwrap();
    let h = hover::hover(&stdlib, &doc, byte_offset_to_position(&doc.rope, byte)).expect("hover");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };

    // This is a complete document, so Mitos can highlight the slide, mesh,
    // and play keywords through its Monocurl tree-sitter grammar.
    assert!(text.contains("\n```mcl\n"), "{text}");
    assert!(!text.contains("```mcl video"), "{text}");
    assert!(text.contains("slide"), "{text}");
    assert!(text.contains("mesh title"), "{text}");
    assert!(text.contains("play Write"), "{text}");
}

#[test]
fn hover_context_sensitive_example_keeps_fallback_fence() {
    let src = "import std.anim\nslide \"probe\"\n    play Wait(1)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let byte = src.find("Wait").unwrap();
    let h = hover::hover(&stdlib, &doc, byte_offset_to_position(&doc.rope, byte)).expect("hover");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };

    // `play Wait(0.5)` needs the synthetic slide context used by mcld's
    // doc-code semantic-token fallback.
    assert!(text.contains("\n```mcl image\n"), "{text}");
    assert!(!text.contains("\n```mcl\n"), "{text}");
}

#[test]
fn hover_suppress_argument_explains_builtin_lint() {
    for opener in ["#[", "##[", "#!["] {
        let src = format!("{opener}suppress(\"mcld/unused\")]\nlet x = 1\n");
        let doc = doc_for(&src);
        let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
        let byte = src.find("mcld/unused").unwrap() + 2;
        let h = hover::hover(&stdlib, &doc, byte_offset_to_position(&doc.rope, byte))
            .expect("suppress lint hover");
        assert!(h.range.is_some());
        let text = match h.contents {
            async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
            _ => panic!("expected markup"),
        };
        assert!(text.contains("mcld/unused"), "{text}");
        assert!(text.contains("never used"), "{text}");
    }
}

#[test]
fn hover_suppress_argument_uses_the_hovered_lint_code() {
    let src = "#[suppress(\"mcld/unused\", \"mcld/expression-unused\")]\nlet x = 1\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let byte = src.find("mcld/expression-unused").unwrap() + 2;
    let h = hover::hover(&stdlib, &doc, byte_offset_to_position(&doc.rope, byte))
        .expect("second suppress lint hover");
    let text = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("expected markup"),
    };
    assert!(text.contains("mcld/expression-unused"), "{text}");
    assert!(text.contains("expression statements"), "{text}");
    assert!(!text.contains("bindings that are never used"), "{text}");
}

#[test]
fn hover_directive_itself_explains_the_directive() {
    for (src, hovered, expected) in [
        (
            "#[suppress(\"mcld/unused\")]\nlet x = 1\n",
            "suppress",
            "Suppresses",
        ),
        ("##[fmt::skip]\nlet x = 1\n", "fmt::skip", "formatter"),
        (
            "#![suppress(\"mcld/unused\")]\nlet x = 1\n",
            "#",
            "Suppresses",
        ),
    ] {
        let doc = doc_for(src);
        let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
        let byte = if hovered == "#" {
            0
        } else {
            src.find(hovered).unwrap() + 1
        };
        let h = hover::hover(&stdlib, &doc, byte_offset_to_position(&doc.rope, byte))
            .expect("directive hover");
        let text = match h.contents {
            async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
            _ => panic!("expected markup"),
        };
        assert!(text.contains(expected), "{text}");
    }
}
