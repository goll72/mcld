//! Rename: `textDocument/rename` + `prepareRename`.
//!
//! Uses `goto::rename_target_in_workspace` for scope-correct single-file and
//! multi-file occurrence sets (exported user-module symbols rename across
//! their defining module and every importing file in the workspace), validates
//! `new_name` against Monocurl's identifier and keyword rules, and preserves
//! leading `&` / `$` sigils on reference and stateful uses.

use std::collections::HashMap;

use async_lsp::lsp_types::{Position, Range, TextEdit, Url, WorkspaceEdit};

use crate::document::Document;
use crate::goto;
use crate::stdlib::StdlibIndex;
use crate::workspace::WorkspaceIndex;

/// Monocurl reserved keywords (mirrors `crates/lexer/src/lexer.rs`).
const KEYWORDS: &[&str] = &[
    "import",
    "break",
    "block",
    "continue",
    "return",
    "if",
    "else",
    "for",
    "while",
    "operator",
    "let",
    "var",
    "mesh",
    "param",
    "anim",
    "play",
    "print",
    "slide",
    "nil",
    "__monocurl__native__",
    "and",
    "or",
    "not",
    "in",
];

/// Validate a proposed identifier for rename.
pub fn validate_new_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("identifier cannot be empty".to_string());
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    if !(first == '_' || first.is_alphabetic()) {
        return Err(format!(
            "invalid identifier '{name}': must start with a letter or '_'"
        ));
    }
    if !chars.all(|c| c == '_' || c.is_alphanumeric()) {
        return Err(format!(
            "invalid identifier '{name}': must contain only letters, digits, or '_'"
        ));
    }
    if KEYWORDS.contains(&name) {
        return Err(format!("'{name}' is a reserved keyword"));
    }
    Ok(())
}

/// `prepareRename`: the token range under the cursor, when renameable.
pub fn prepare_rename(stdlib: &StdlibIndex, doc: &Document, position: Position) -> Option<Range> {
    prepare_rename_in_workspace(stdlib, doc, position, None, &[])
}

pub fn prepare_rename_in_workspace(
    stdlib: &StdlibIndex,
    doc: &Document,
    position: Position,
    workspace: Option<&WorkspaceIndex>,
    open_docs: &[(&Url, &Document)],
) -> Option<Range> {
    let target = goto::rename_target_in_workspace(stdlib, doc, position, workspace, open_docs)?;
    if target.name.is_empty() {
        return None;
    }
    Some(strip_sigil_range(
        &source_text_for(doc, open_docs, &doc.url),
        target.token,
        doc.position_encoding(),
    ))
}

/// `rename`: a `WorkspaceEdit` replacing every occurrence of the binding
/// with `new_name` (single-file convenience wrapper).
pub fn rename(
    stdlib: &StdlibIndex,
    doc: &Document,
    position: Position,
    new_name: &str,
) -> Option<WorkspaceEdit> {
    rename_in_workspace(stdlib, doc, position, new_name, None, &[])
}

/// Workspace-aware `rename`: produces edits across the defining module and
/// every importing file in `open_docs` / `workspace`.
pub fn rename_in_workspace(
    stdlib: &StdlibIndex,
    doc: &Document,
    position: Position,
    new_name: &str,
    workspace: Option<&WorkspaceIndex>,
    open_docs: &[(&Url, &Document)],
) -> Option<WorkspaceEdit> {
    validate_new_name(new_name).ok()?;
    let target = goto::rename_target_in_workspace(stdlib, doc, position, workspace, open_docs)?;
    if target.locations.is_empty() {
        return None;
    }
    let mut changes: HashMap<Url, Vec<TextEdit>> = HashMap::new();
    for (uri, range) in target.locations {
        let range = strip_sigil_range(
            &source_text_for(doc, open_docs, &uri),
            range,
            doc.position_encoding(),
        );
        changes.entry(uri).or_default().push(TextEdit {
            range,
            new_text: new_name.to_string(),
        });
    }
    for edits in changes.values_mut() {
        edits.sort_by_key(|e| {
            (
                e.range.start.line,
                e.range.start.character,
                e.range.end.line,
                e.range.end.character,
            )
        });
        edits.dedup_by(|a, b| a.range == b.range);
    }
    Some(WorkspaceEdit {
        changes: Some(changes),
        document_changes: None,
        change_annotations: None,
    })
}

/// Read text for `uri` (preferring `doc` / `open_docs`, falling back to disk)
/// so leading `&`/`$` sigils can be stripped when building rename edits.
fn source_text_for(doc: &Document, open_docs: &[(&Url, &Document)], uri: &Url) -> String {
    if *uri == doc.url {
        return doc.text();
    }
    if let Some((_, open)) = open_docs.iter().find(|(u, _)| *u == uri) {
        return open.text();
    }
    if let Ok(path) = uri.to_file_path() {
        if let Some(src) = crate::imports::module_source(&path) {
            return src.to_string();
        }
    }
    String::new()
}

/// If `range` begins with `&` or `$`, shift `range.start.character` forward by
/// one encoded unit so renaming `&x` or `$x` preserves the sigil.  The sigil
/// itself is ASCII, so the increment is one in UTF-8, UTF-16, and UTF-32.
fn strip_sigil_range(
    text: &str,
    mut range: Range,
    encoding: crate::positions::PositionEncoding,
) -> Range {
    if let Some(line) = text.lines().nth(range.start.line as usize) {
        let col = range.start.character as usize;
        let mut units = 0usize;
        for ch in line.chars() {
            if units == col {
                if ch == '&' || ch == '$' {
                    range.start.character += 1;
                }
                break;
            }
            units += match encoding {
                crate::positions::PositionEncoding::Utf8 => ch.len_utf8(),
                crate::positions::PositionEncoding::Utf16 => ch.len_utf16(),
                crate::positions::PositionEncoding::Utf32 => 1,
            };
            if units > col {
                break;
            }
        }
    }
    range
}

/// Occurrence ranges of the binding under `position` (for tests).
pub fn rename_ranges(stdlib: &StdlibIndex, doc: &Document, position: Position) -> Vec<Range> {
    goto::occurrences(stdlib, doc, position)
        .map(|o| {
            o.spans
                .iter()
                .map(|s| doc.byte_range_to_lsp(s.start..s.end))
                .collect()
        })
        .unwrap_or_default()
}

/// Byte of a position (helper for callers/tests).
pub fn byte_of(doc: &Document, position: Position) -> usize {
    doc.position_to_byte(position)
}
