//! Code lens actions for Monocurl slides.
//!
//! The live protocol numbers the preamble as slide 0 and user-defined slides
//! starting at 1.  A lens therefore seeks to the end of the corresponding
//! user slide, giving the app a direct preview of that point in the scene.

use async_lsp::lsp_types::{CodeLens, Command};
use serde_json::json;

use crate::ast::AstItem;
use crate::document::Document;

pub const PREVIEW_SLIDE_COMMAND: &str = "mcld.live.seek";

/// Return one preview action for each user-defined slide in source order.
pub fn slide_previews(doc: &Document) -> Vec<CodeLens> {
    let mut slide_index = 0usize;
    let mut lenses = Vec::new();
    for item in &doc.ast.items {
        let AstItem::Slide(slide) = item else {
            continue;
        };
        slide_index += 1;
        let span = slide.header_span;
        lenses.push(CodeLens {
            range: doc.byte_range_to_lsp(span.start..span.end),
            command: Some(Command {
                title: format!("Preview slide {slide_index}"),
                command: PREVIEW_SLIDE_COMMAND.to_string(),
                arguments: Some(vec![json!({
                    "uri": doc.url.to_string(),
                    "slide": slide_index,
                })]),
            }),
            data: None,
        });
    }
    lenses
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_lsp::lsp_types::Url;

    fn document(source: &str) -> Document {
        Document::new(
            Url::from_file_path(std::path::Path::new("/tmp/code-lens.mcs")).unwrap(),
            std::path::PathBuf::from("/tmp/code-lens.mcs"),
            source,
        )
    }

    #[test]
    fn previews_are_numbered_from_one_and_skip_the_preamble() {
        let doc = document("print 1\nslide \"one\"\nprint 2\nslide\nprint 3\n");
        let lenses = slide_previews(&doc);
        assert_eq!(lenses.len(), 2);
        for (index, lens) in lenses.iter().enumerate() {
            let command = lens.command.as_ref().unwrap();
            assert_eq!(command.command, PREVIEW_SLIDE_COMMAND);
            assert_eq!(command.title, format!("Preview slide {}", index + 1));
            let arguments = command.arguments.as_ref().unwrap();
            assert_eq!(arguments[0]["slide"], index + 1);
            assert!(arguments[0]["uri"].as_str().unwrap().starts_with("file://"));
        }
        assert_eq!(lenses[0].range.start.line, 1);
        assert_eq!(lenses[1].range.start.line, 3);
    }

    #[test]
    fn documents_without_slides_have_no_lenses() {
        let doc = document("let x = 1\nprint x\n");
        assert!(slide_previews(&doc).is_empty());
    }
}
