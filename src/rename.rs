//! Rename: `textDocument/rename` + `prepareRename`.
//!
//! The occurrence set comes from `goto::occurrences` (scope-correct,
//!: renaming a shadowed local never touches the other binding, and
//! mesh/param leaders rename the name occurrence only.

use crate::document::Document;
use crate::goto;
use crate::positions::{byte_range_to_lsp, position_to_byte};
use crate::stdlib::StdlibIndex;
use async_lsp::lsp_types::{Position, Range, TextEdit, WorkspaceEdit};

/// `prepareRename`: the token range under the cursor, when renameable.
pub fn prepare_rename(stdlib: &StdlibIndex, doc: &Document, position: Position) -> Option<Range> {
    let occ = goto::occurrences(stdlib, doc, position)?;
    if !occ.renameable || occ.name.is_empty() {
        return None;
    }
    Some(byte_range_to_lsp(&doc.rope, occ.token.start..occ.token.end))
}

/// `rename`: a `WorkspaceEdit` replacing every occurrence of the binding
/// with `new_name`.
pub fn rename(
    stdlib: &StdlibIndex,
    doc: &Document,
    position: Position,
    new_name: &str,
) -> Option<WorkspaceEdit> {
    let occ = goto::occurrences(stdlib, doc, position)?;
    if !occ.renameable {
        return None; // stdlib symbols live in another file
    }
    let edits: Vec<TextEdit> = occ
        .spans
        .iter()
        .map(|span| TextEdit {
            range: byte_range_to_lsp(&doc.rope, span.start..span.end),
            new_text: new_name.to_string(),
        })
        .collect();
    if edits.is_empty() {
        return None;
    }
    let mut changes = std::collections::HashMap::new();
    changes.insert(doc.url.clone(), edits);
    Some(WorkspaceEdit {
        changes: Some(changes),
        document_changes: None,
        change_annotations: None,
    })
}

/// Occurrence ranges of the binding under `position` (for tests).
pub fn rename_ranges(stdlib: &StdlibIndex, doc: &Document, position: Position) -> Vec<Range> {
    goto::occurrences(stdlib, doc, position)
        .map(|o| {
            o.spans
                .iter()
                .map(|s| byte_range_to_lsp(&doc.rope, s.start..s.end))
                .collect()
        })
        .unwrap_or_default()
}

/// Byte of a position (helper for callers/tests).
pub fn byte_of(doc: &Document, position: Position) -> usize {
    position_to_byte(&doc.rope, position)
}
