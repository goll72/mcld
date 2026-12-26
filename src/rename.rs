//! Rename: `textDocument/rename` + `prepareRename`.
//!
//! Uses `goto::rename_target_in_workspace` for scope-correct single-file and
//! multi-file occurrence sets (exported user-module symbols rename across
//! their defining module and every importing file in the workspace), validates
//! `new_name` against Monocurl's identifier and keyword rules and checks that
//! the rename preserves name resolution, and preserves leading `&` / `$`
//! sigils on reference and stateful uses.

use std::collections::HashMap;
use std::sync::Arc;

use async_lsp::lsp_types::{Position, Range, TextEdit, Url, WorkspaceEdit};

use crate::analysis::{Analysis, Use};
use crate::document::Document;
use crate::goto;
use crate::stdlib::AsyncStdlibIndex;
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

/// Validate that renaming one definition does not change name resolution in a
/// document. The check is deliberately based on resolved uses, not just name
/// collisions: shadowing in an unrelated scope is safe, while capturing an
/// existing use is not.
pub fn validate_rename_resolution(
    analysis: &Analysis,
    def_idx: usize,
    new_name: &str,
) -> Result<(), String> {
    let Some(definition) = analysis.definitions().get(def_idx) else {
        return Err("rename target no longer exists".to_string());
    };
    let old_name = definition.name.clone();
    if old_name == new_name {
        return Ok(());
    }

    for usage in analysis.uses() {
        // Only these names can change resolution when one definition is
        // renamed. Uses of the renamed definition itself have their text
        // changed to `new_name`; all other uses retain their source text.
        if usage.name != old_name && usage.name != new_name {
            continue;
        }
        let after = resolve_after_rename(analysis, def_idx, new_name, usage);
        if after != usage.def_idx {
            return Err(format!(
                "cannot rename '{old_name}' to '{new_name}': it would change the binding used by '{}'",
                usage.name
            ));
        }
    }
    Ok(())
}

/// Resolve a use as if `renamed_idx` had already been given `new_name`.
/// This mirrors `Analysis::resolve_in_idx`, including declaration order and
/// nested-scope visibility, with only the renamed definition's name changed.
fn resolve_after_rename(
    analysis: &Analysis,
    renamed_idx: usize,
    new_name: &str,
    usage: &Use,
) -> Option<usize> {
    let name = if usage.def_idx == Some(renamed_idx) {
        new_name
    } else {
        usage.name.as_str()
    };
    let mut scope_id = Some(usage.scope_id);
    let mut first = true;
    while let Some(id) = scope_id {
        let scope = &analysis.scopes()[id];
        for &def_idx in scope.defs.iter().rev() {
            let definition = &analysis.definitions()[def_idx];
            let definition_name = if def_idx == renamed_idx {
                new_name
            } else {
                definition.name.as_str()
            };
            if definition_name != name || definition.seq > usage.seq {
                continue;
            }
            if first && definition.span.start > usage.span.start {
                continue;
            }
            return Some(def_idx);
        }
        first = false;
        scope_id = scope.parent;
    }
    None
}

/// `prepareRename`: the token range under the cursor, when renameable.
pub fn prepare_rename(
    stdlib: &AsyncStdlibIndex,
    doc: &Document,
    position: Position,
) -> Option<Range> {
    prepare_rename_in_workspace(stdlib, doc, position, None, &[])
}

pub fn prepare_rename_in_workspace(
    stdlib: &AsyncStdlibIndex,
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
    stdlib: &AsyncStdlibIndex,
    doc: &Document,
    position: Position,
    new_name: &str,
) -> Option<WorkspaceEdit> {
    rename_in_workspace(stdlib, doc, position, new_name, None, &[])
}

/// Workspace-aware `rename`: produces edits across the defining module and
/// every importing file in `open_docs` / `workspace`.
pub fn rename_in_workspace(
    stdlib: &AsyncStdlibIndex,
    doc: &Document,
    position: Position,
    new_name: &str,
    workspace: Option<&WorkspaceIndex>,
    open_docs: &[(&Url, &Document)],
) -> Option<WorkspaceEdit> {
    rename_in_workspace_result(stdlib, doc, position, new_name, workspace, open_docs).ok()?
}

/// Result-returning variant used by the LSP server so semantic rename
/// failures can be reported to the client instead of silently returning null.
pub fn rename_in_workspace_result(
    stdlib: &AsyncStdlibIndex,
    doc: &Document,
    position: Position,
    new_name: &str,
    workspace: Option<&WorkspaceIndex>,
    open_docs: &[(&Url, &Document)],
) -> Result<Option<WorkspaceEdit>, String> {
    validate_new_name(new_name)?;
    let Some(target) =
        goto::rename_target_in_workspace(stdlib, doc, position, workspace, open_docs)
    else {
        return Ok(None);
    };
    validate_rename_target(stdlib, doc, &target, new_name, workspace, open_docs)?;
    if target.locations.is_empty() {
        return Ok(None);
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
    Ok(Some(WorkspaceEdit {
        changes: Some(changes),
        document_changes: None,
        change_annotations: None,
    }))
}

/// Validate the defining module and every importing document touched by a
/// workspace rename. The defining document needs full resolution simulation;
/// importers need to ensure that edited imported uses do not become captures
/// of a local binding with the proposed name.
fn validate_rename_target(
    stdlib: &AsyncStdlibIndex,
    request_doc: &Document,
    target: &goto::RenameTarget,
    new_name: &str,
    workspace: Option<&WorkspaceIndex>,
    open_docs: &[(&Url, &Document)],
) -> Result<(), String> {
    if target.name == new_name {
        return Ok(());
    }
    validate_defining_document(stdlib, request_doc, target, new_name, workspace, open_docs)?;
    validate_imported_documents(stdlib, request_doc, target, new_name, workspace, open_docs)?;
    Ok(())
}

fn validate_defining_document(
    stdlib: &AsyncStdlibIndex,
    request_doc: &Document,
    target: &goto::RenameTarget,
    new_name: &str,
    workspace: Option<&WorkspaceIndex>,
    open_docs: &[(&Url, &Document)],
) -> Result<(), String> {
    if same_path(&target.definition_path, &request_doc.path) {
        return validate_document_definition(stdlib, request_doc, target, new_name);
    }
    for (_, open) in open_docs {
        if same_path(&target.definition_path, &open.path) {
            return validate_document_definition(stdlib, open, target, new_name);
        }
    }

    // Prefer the workspace-cached parsed module (avoids re-parsing a module
    // already loaded into the index); fall back to the on-disk parse cache.
    let loaded = workspace
        .and_then(|ws| ws.parsed_file(&target.definition_path))
        .map(|file| crate::imports::LoadedModule {
            path: target.definition_path.clone(),
            ast: file.ast.clone(),
            source: file.source.clone(),
            comments: Arc::new(Vec::new()),
        })
        .or_else(|| crate::imports::module_with_source(&target.definition_path))
        .ok_or_else(|| "cannot read the defining module for rename validation".to_string())?;
    let url = Url::from_file_path(&target.definition_path)
        .map_err(|_| "defining module has an invalid file URI".to_string())?;
    let owned = Document::new(url, target.definition_path.clone(), loaded.source.as_ref());
    validate_document_definition(stdlib, &owned, target, new_name)
}

fn validate_document_definition(
    stdlib: &AsyncStdlibIndex,
    doc: &Document,
    target: &goto::RenameTarget,
    new_name: &str,
) -> Result<(), String> {
    let analysis = doc.analysis(stdlib);
    let def_idx = analysis
        .definitions()
        .iter()
        .position(|definition| {
            !definition.is_builtin
                && definition.name == target.name
                && definition.span == target.definition_span
        })
        .ok_or_else(|| "rename target definition could not be resolved".to_string())?;
    validate_rename_resolution(&analysis, def_idx, new_name)
}

fn validate_imported_documents(
    stdlib: &AsyncStdlibIndex,
    request_doc: &Document,
    target: &goto::RenameTarget,
    new_name: &str,
    workspace: Option<&WorkspaceIndex>,
    open_docs: &[(&Url, &Document)],
) -> Result<(), String> {
    let mut by_uri: HashMap<Url, Vec<Range>> = HashMap::new();
    for (uri, range) in &target.locations {
        if uri
            .to_file_path()
            .is_ok_and(|path| same_path(&path, &target.definition_path))
        {
            continue;
        }
        by_uri.entry(uri.clone()).or_default().push(*range);
    }

    for (uri, ranges) in by_uri {
        if uri == request_doc.url {
            validate_imported_document(stdlib, request_doc, target, new_name, &ranges)?;
            continue;
        }
        // Open buffers take precedence over their on-disk counterparts.
        if let Some((_, open)) = open_docs.iter().find(|(candidate, _)| *candidate == &uri) {
            validate_imported_document(stdlib, open, target, new_name, &ranges)?;
            continue;
        }
        let path = uri
            .to_file_path()
            .map_err(|_| "cannot validate rename in a non-file document".to_string())?;
        // Prefer the workspace-cached parsed module; fall back to disk.
        let loaded = workspace
            .and_then(|ws| ws.parsed_file(&path))
            .map(|file| crate::imports::LoadedModule {
                path: path.clone(),
                ast: file.ast.clone(),
                source: file.source.clone(),
                comments: Arc::new(Vec::new()),
            })
            .or_else(|| crate::imports::module_with_source(&path))
            .ok_or_else(|| "cannot read an importing module for rename validation".to_string())?;
        let owned = Document::new(uri.clone(), path, loaded.source.as_ref());
        validate_imported_document(stdlib, &owned, target, new_name, &ranges)?;
    }
    Ok(())
}

fn validate_imported_document(
    stdlib: &AsyncStdlibIndex,
    doc: &Document,
    target: &goto::RenameTarget,
    new_name: &str,
    ranges: &[Range],
) -> Result<(), String> {
    let analysis = doc.analysis(stdlib);
    let edited: std::collections::HashSet<crate::ast::Span> = ranges
        .iter()
        .map(|range| {
            crate::ast::Span::new(
                doc.position_to_byte(range.start),
                doc.position_to_byte(range.end),
            )
        })
        .collect();

    for usage in analysis.uses() {
        // A previously unresolved use of the new name would become an import
        // use after the rename, changing an unknown name into a value.
        if usage.name == new_name && analysis.resolve_use(usage).is_none() {
            return Err(format!(
                "cannot rename '{}' to '{}' in '{}': the new name is already used there",
                target.name,
                new_name,
                doc.path.display()
            ));
        }
        if edited.contains(&usage.span) && analysis.resolve_use(usage).is_none() {
            // The edited use must continue to denote the renamed import, not
            // a local binding that happens to have the proposed name.
            if analysis.resolve(new_name, usage.span.start).is_some() {
                return Err(format!(
                    "cannot rename '{}' to '{}' in '{}': it would capture a local binding",
                    target.name,
                    new_name,
                    doc.path.display()
                ));
            }
        }
    }
    Ok(())
}

fn same_path(left: &std::path::Path, right: &std::path::Path) -> bool {
    let canonical =
        |path: &std::path::Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    canonical(left) == canonical(right)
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
pub fn rename_ranges(stdlib: &AsyncStdlibIndex, doc: &Document, position: Position) -> Vec<Range> {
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
