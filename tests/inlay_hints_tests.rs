//! Tests for `textDocument/inlayHint`.

use async_lsp::lsp_types::{InlayHintKind, InlayHintLabel, Position, Range, Url};
use mcld::document::Document;
use mcld::inlay_hints;
use mcld::stdlib::{AsyncStdlibIndex, StdlibIndex};

fn doc_for(src: &str) -> Document {
    let path = std::path::PathBuf::from("/tmp/inlay_test.mcl");
    let url = Url::from_file_path(&path).unwrap();
    Document::new(url, path, src)
}

fn full_range(doc: &Document) -> Range {
    Range {
        start: Position {
            line: 0,
            character: 0,
        },
        end: Position {
            line: doc.rope.len_lines() as u32 + 1,
            character: 0,
        },
    }
}

fn hint_labels(hints: &[async_lsp::lsp_types::InlayHint]) -> Vec<(u32, u32, String)> {
    hints
        .iter()
        .map(|h| {
            let label = match &h.label {
                InlayHintLabel::String(s) => s.clone(),
                InlayHintLabel::LabelParts(parts) => {
                    parts.iter().map(|p| p.value.as_str()).collect()
                }
            };
            (h.position.line, h.position.character, label)
        })
        .collect()
}

#[test]
fn inlay_hints_for_stdlib_function_and_operator() {
    let src = "import std.mesh\nmesh c = shift{1r} Circle(1.5, 32)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let hints = inlay_hints::inlay_hints(&stdlib, &doc, full_range(&doc));
    assert!(
        hints
            .iter()
            .all(|h| h.kind == Some(InlayHintKind::PARAMETER)),
        "{hints:?}"
    );
    let labels: Vec<String> = hint_labels(&hints).into_iter().map(|(_, _, l)| l).collect();
    assert_eq!(labels, vec!["delta:", "radius:", "samples:"]);
}

#[test]
fn inlay_hints_skip_labeled_and_matching_ident_args() {
    let src = "import std.mesh\nlet radius = 1\nmesh a = Circle(radius)\nmesh b = Circle(rad: 0.5)\nmesh c = Circle(radius: 0.5, 16)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let hints = inlay_hints::inlay_hints(&stdlib, &doc, full_range(&doc));
    let labels = hint_labels(&hints);
    // Only the unlabeled `16` on line 4 gets a hint.
    assert_eq!(labels.len(), 1, "{labels:?}");
    assert_eq!(labels[0].0, 4);
    assert_eq!(labels[0].2, "samples:");
}

#[test]
fn inlay_hints_for_local_lambda_with_reordered_labels_and_refs() {
    let src = "param ball = 1\nlet f = |a, &target, c = 2| a\nprint f(c: 3, 10, &ball)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let hints = inlay_hints::inlay_hints(&stdlib, &doc, full_range(&doc));
    let labels: Vec<String> = hint_labels(&hints).into_iter().map(|(_, _, l)| l).collect();
    assert_eq!(labels, vec!["a:", "&target:"]);
}

#[test]
fn inlay_hints_respect_range() {
    let src = "import std.mesh\nmesh a = Circle(1)\nmesh b = Circle(2)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let range = Range {
        start: Position {
            line: 2,
            character: 0,
        },
        end: Position {
            line: 2,
            character: 100,
        },
    };
    let hints = inlay_hints::inlay_hints(&stdlib, &doc, range);
    let labels = hint_labels(&hints);
    assert_eq!(labels.len(), 1, "{labels:?}");
    assert_eq!(labels[0].0, 2);
    assert_eq!(labels[0].2, "radius:");
}
