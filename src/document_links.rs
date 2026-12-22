//! Clickable links for module paths in import statements.

use async_lsp::lsp_types::{DocumentLink, Url};

use crate::ast::{AstItem, Statement};
use crate::document::Document;
use crate::positions::byte_range_to_lsp;
use crate::state::State;

/// Return a link for every import whose module can be resolved to a file.
///
/// Links cover only the dotted module path, not the `import` keyword or its
/// surrounding whitespace. Unresolved imports are omitted; the diagnostics
/// provider remains responsible for explaining those imports.
pub fn document_links(state: &State, doc: &Document) -> Vec<DocumentLink> {
    let mut roots = state.workspace.roots();
    if roots.is_empty() {
        roots.extend(state.root.clone());
    }

    let mut links = Vec::new();
    for item in &doc.ast.items {
        let import = match item {
            AstItem::Import(import) => import,
            AstItem::Statement(Statement::Import(import)) => import,
            _ => continue,
        };
        if import.module.is_empty() {
            continue;
        }
        let Some(path) = resolve_module_path(state, doc, &import.module, &roots) else {
            continue;
        };
        let Ok(target) = Url::from_file_path(path) else {
            continue;
        };
        let span = crate::cursor::import_module_span(import);
        links.push(DocumentLink {
            range: byte_range_to_lsp(&doc.rope, span.start..span.end),
            target: Some(target),
            tooltip: None,
            data: None,
        });
    }
    links
}

fn resolve_module_path(
    state: &State,
    doc: &Document,
    module: &str,
    roots: &[std::path::PathBuf],
) -> Option<std::path::PathBuf> {
    if let Some(module_index) = state.stdlib.module_symbols(module) {
        if !module_index.path.is_empty() {
            return Some(std::path::PathBuf::from(&module_index.path));
        }
        return crate::stdlib::stdlib_file_path(module);
    }
    crate::imports::resolve_user_import_with_roots(&doc.path, module, roots)
}
