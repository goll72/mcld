//! Tests for signature help provider.

use async_lsp::lsp_types::Url;
use mcld::document::Document;
use mcld::positions::byte_offset_to_position;
use mcld::stdlib::{AsyncStdlibIndex, StdlibIndex};

fn doc_for(src: &str) -> Document {
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let path = std::path::PathBuf::from("/tmp/x.mcl");
    Document::new(url, path, src)
}

#[test]
fn signature_help_operator_call() {
    let src = "import std.mesh\nlet c = center { x: 1, y: 2 }\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    // Position inside the center call, after "y: "
    let byte = src.find("y: ").unwrap() + 3;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h =
        mcld::signature_help::signature_help(&stdlib, &doc, pos).expect("signature help expected");
    assert_eq!(h.signatures.len(), 1);
    let sig = &h.signatures[0];
    assert!(sig.label.contains("center"));
    assert!(sig.parameters.is_some());
    let params = sig.parameters.as_ref().unwrap();
    assert!(params.len() >= 3); // target, center, filter
                                // Second braced argument maps to the third parameter (filter)
                                // because the first parameter is the trailing target expression.
    assert_eq!(h.active_parameter, Some(2));
}

#[test]
fn signature_help_lambda() {
    let src = "let f = |x, y| x + y\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    // Position inside the lambda parameter 'y' (not at the end)
    let byte = src.find("|x, y|").unwrap() + 4; // on 'y' (position 12)
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h =
        mcld::signature_help::signature_help(&stdlib, &doc, pos).expect("signature help expected");
    assert_eq!(h.signatures.len(), 1);
    let sig = &h.signatures[0];
    assert!(sig.label.starts_with("|"));
    assert!(sig.parameters.is_some());
    let params = sig.parameters.as_ref().unwrap();
    assert_eq!(params.len(), 2);
    assert_eq!(h.active_parameter, Some(1));
}

#[test]
fn signature_help_regular_call() {
    let src = "import std.math\nlet x = max(1, 2)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    let byte = src.find("max").unwrap() + 1; // on 'a' in max
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h =
        mcld::signature_help::signature_help(&stdlib, &doc, pos).expect("signature help expected");
    assert_eq!(h.signatures.len(), 1);
    let sig = &h.signatures[0];
    assert!(sig.label.contains("max"), "label was: {}", sig.label);
}

// ---------------------------------------------------------------------------
// W1.3: label offsets, innermost call, zero-arg calls
// ---------------------------------------------------------------------------

/// Each parameter's `LabelOffsets` must slice the parameter's own text out
/// of the label (`clamp(low, x, high)` → [0,3],[10,11],[13,18]), not
/// [label.len(), …] garbage.
#[test]
fn signature_help_label_offsets_match_param_text() {
    let src = "import std.math\nlet x = clamp(1, 2, 3)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    let byte = src.find("clamp(").unwrap() + 6;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h =
        mcld::signature_help::signature_help(&stdlib, &doc, pos).expect("signature help expected");
    let sig = &h.signatures[0];
    let params = sig.parameters.as_ref().unwrap();
    assert!(
        params.len() >= 3,
        "clamp has 3 params, got {}",
        params.len()
    );
    let mut offsets = Vec::new();
    for p in params.iter().take(3) {
        match p.label {
            async_lsp::lsp_types::ParameterLabel::LabelOffsets([s, e]) => {
                let text = &sig.label[s as usize..e as usize];
                offsets.push(text.to_string());
            }
            async_lsp::lsp_types::ParameterLabel::Simple(ref s) => offsets.push(s.clone()),
        }
    }
    assert_eq!(offsets[0], "low", "first param text");
    assert_eq!(offsets[1], "x", "second param text");
    assert_eq!(offsets[2], "high", "third param text");
}

/// Hovering/signature inside `Circle(Sphere(1))` must show `Sphere`, the
/// innermost call — not `Circle`.
#[test]
fn signature_help_innermost_call() {
    let src = "import std.mesh\nlet c = Circle(Sphere(1))\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    // Cursor inside Sphere(...)'s argument list.
    let byte = src.find("Sphere(1)").unwrap() + "Sphere(".len();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h =
        mcld::signature_help::signature_help(&stdlib, &doc, pos).expect("signature help expected");
    assert_eq!(h.signatures.len(), 1);
    assert!(
        h.signatures[0].label.contains("Sphere"),
        "label was: {}",
        h.signatures[0].label
    );
}

/// Zero-argument operator call: `uprank{} Circle(1)` must produce help.
#[test]
fn signature_help_zero_arg_operator_call() {
    let src = "import std.mesh\nlet c = uprank{} Circle(1)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    // Cursor between the braces and the target.
    let byte = src.find("uprank{}").unwrap() + "uprank{".len();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h =
        mcld::signature_help::signature_help(&stdlib, &doc, pos).expect("signature help expected");
    assert_eq!(h.signatures.len(), 1);
    assert!(
        h.signatures[0].label.contains("uprank"),
        "label was: {}",
        h.signatures[0].label
    );
    assert!(
        h.signatures[0].parameters.is_some(),
        "uprank signature carries its parameters (target, filter = nil)"
    );
    // No argument is under the cursor → no active parameter.
    assert_eq!(h.active_parameter, None);
}

/// Cursor on the operator-call *target* shows the operator call's help.
#[test]
fn signature_help_operator_call_target() {
    let src = "import std.mesh\nlet c = shift { delta: 1r } Circle(1)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    // Cursor on the whitespace just before the target.
    let byte = src.find("} Circle").unwrap() + 1;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h =
        mcld::signature_help::signature_help(&stdlib, &doc, pos).expect("signature help expected");
    assert!(
        h.signatures[0].label.contains("shift"),
        "label was: {}",
        h.signatures[0].label
    );
}

/// Labeled arguments select the parameter with the matching label.
#[test]
fn signature_help_labeled_argument_active_param() {
    let src = "import std.mesh\nlet c = Circle(radius: 1)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    let byte = src.find("radius: 1").unwrap() + 1;
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h =
        mcld::signature_help::signature_help(&stdlib, &doc, pos).expect("signature help expected");
    let sig = &h.signatures[0];
    let params = sig.parameters.as_ref().unwrap();
    // `radius` is the first parameter of Circle.
    let radius_idx = params.iter().position(|p| match &p.label {
        async_lsp::lsp_types::ParameterLabel::LabelOffsets([s, e]) => {
            sig.label[*s as usize..*e as usize] == *"radius"
        }
        async_lsp::lsp_types::ParameterLabel::Simple(s) => s == "radius",
    });
    assert_eq!(h.active_parameter, radius_idx.map(|i| i as u32));
}
