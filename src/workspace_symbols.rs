//! Workspace symbols provider for Monocurl.
//!
//! Searches symbols across all documents in the workspace (open buffers,
//! the workspace index and the stdlib).
//!
//! `SymbolInformation::deprecated` is a required field in this lsp-types
//! version; we never set it (tags instead) — hence the module allow.
#![allow(deprecated)]

use crate::document::Document;
use crate::positions::{byte_offset_to_position_with_encoding, PositionEncoding};
use crate::stdlib::AsyncStdlibIndex;
use async_lsp::lsp_types::{Location, Range, SymbolInformation, SymbolKind, Url};

/// Convert a byte span to an LSP Location.
fn span_to_location(
    rope: &ropey::Rope,
    uri: &Url,
    start: usize,
    end: usize,
    encoding: PositionEncoding,
) -> Location {
    let start_pos = byte_offset_to_position_with_encoding(rope, start, encoding);
    let end_pos = byte_offset_to_position_with_encoding(rope, end, encoding);
    Location {
        uri: uri.clone(),
        range: Range {
            start: start_pos,
            end: end_pos,
        },
    }
}

/// Build workspace symbols for a query: open documents + the workspace index + stdlib.
///
/// `docs` are the open buffers (URI + locked document); open buffers win over
/// the workspace index because they hold the newest edits.  This compatibility
/// wrapper uses the protocol default UTF-16 encoding.
pub fn build_workspace_symbols(
    query: &str,
    docs: &[(&Url, &Document)],
    stdlib: &AsyncStdlibIndex,
    workspace: &crate::workspace::WorkspaceIndex,
) -> Vec<SymbolInformation> {
    build_workspace_symbols_with_encoding(query, docs, stdlib, workspace, PositionEncoding::Utf16)
}

/// Encoding-aware workspace symbol builder.
pub fn build_workspace_symbols_with_encoding(
    query: &str,
    docs: &[(&Url, &Document)],
    stdlib: &AsyncStdlibIndex,
    workspace: &crate::workspace::WorkspaceIndex,
    encoding: PositionEncoding,
) -> Vec<SymbolInformation> {
    let mut symbols = Vec::new();
    let query_lower = query.to_lowercase();

    // Search user documents (open buffers win: they have the newest edits).
    for (_, doc) in docs {
        let ast = &doc.ast;

        for item in &ast.items {
            collect_symbols_from_item(
                item,
                &doc.rope,
                &doc.url,
                &query_lower,
                &mut symbols,
                encoding,
            );
        }
    }

    // Search the workspace index (files that are not open).
    for (path, file) in workspace.entries() {
        let url = match Url::from_file_path(&path) {
            Ok(u) => u,
            Err(_) => continue,
        };
        if docs.iter().any(|(uri, _)| **uri == url) {
            continue; // already covered by the open buffer
        }
        for item in &file.ast.items {
            collect_indexed_symbols(
                item,
                &url,
                &file.source,
                &query_lower,
                &mut symbols,
                encoding,
            );
        }
    }

    // Search stdlib symbols
    for sym in stdlib.all_symbols() {
        if sym.name.to_lowercase().contains(&query_lower) {
            let location = stdlib_location(&sym, stdlib, encoding);
            if let Some(loc) = location {
                symbols.push(SymbolInformation {
                    name: sym.name.clone(),
                    kind: symkind_to_lsp(&sym.kind),
                    tags: None,
                    deprecated: None,
                    location: loc,
                    container_name: Some(sym.module.to_string()),
                });
            }
        }
    }

    // Deterministic ordering (the document map iterates randomly).
    symbols.sort_by(|a, b| {
        (
            a.name.as_str(),
            a.container_name.as_deref().unwrap_or(""),
            a.location.uri.as_str(),
        )
            .cmp(&(
                b.name.as_str(),
                b.container_name.as_deref().unwrap_or(""),
                b.location.uri.as_str(),
            ))
    });
    symbols.dedup_by(|a, b| a.name == b.name && a.location == b.location);

    symbols
}

fn collect_symbols_from_item(
    item: &crate::ast::AstItem,
    rope: &ropey::Rope,
    url: &Url,
    query: &str,
    symbols: &mut Vec<SymbolInformation>,
    encoding: PositionEncoding,
) {
    match item {
        crate::ast::AstItem::Import(import) => {
            if import.module.to_lowercase().contains(query) {
                let location =
                    span_to_location(rope, url, import.span.start, import.span.end, encoding);
                symbols.push(SymbolInformation {
                    name: format!("import {}", import.module),
                    kind: SymbolKind::MODULE,
                    tags: None,
                    deprecated: None,
                    location,
                    container_name: None,
                });
            }
        }
        crate::ast::AstItem::Statement(stmt) => {
            collect_from_statement(stmt, rope, url, query, symbols, encoding);
        }
        crate::ast::AstItem::Slide(slide) => {
            if slide.name.to_lowercase().contains(query) {
                let location =
                    span_to_location(rope, url, slide.span.start, slide.span.end, encoding);
                symbols.push(SymbolInformation {
                    name: format!("slide \"{}\"", slide.name),
                    kind: SymbolKind::NAMESPACE,
                    tags: None,
                    deprecated: None,
                    location,
                    container_name: None,
                });
            }
            for stmt in &slide.statements {
                collect_from_statement(stmt, rope, url, query, symbols, encoding);
            }
        }
    }
}

fn collect_from_statement(
    stmt: &crate::ast::Statement,
    rope: &ropey::Rope,
    url: &Url,
    query: &str,
    symbols: &mut Vec<SymbolInformation>,
    encoding: PositionEncoding,
) {
    match stmt {
        crate::ast::Statement::Let(l) => {
            if let Some(name) = l.name.label() {
                if name.to_lowercase().contains(query) {
                    let location = span_to_location(rope, url, l.span.start, l.span.end, encoding);
                    symbols.push(SymbolInformation {
                        name: format!("let {}", name),
                        kind: SymbolKind::VARIABLE,
                        tags: None,
                        deprecated: None,
                        location,
                        container_name: None,
                    });
                }
            }
        }
        crate::ast::Statement::Var(v) => {
            if let Some(name) = v.name.label() {
                if name.to_lowercase().contains(query) {
                    let location = span_to_location(rope, url, v.span.start, v.span.end, encoding);
                    symbols.push(SymbolInformation {
                        name: format!("var {}", name),
                        kind: SymbolKind::VARIABLE,
                        tags: None,
                        deprecated: None,
                        location,
                        container_name: None,
                    });
                }
            }
        }
        crate::ast::Statement::Mesh(m) => {
            if m.name.to_lowercase().contains(query) {
                let location = span_to_location(rope, url, m.span.start, m.span.end, encoding);
                symbols.push(SymbolInformation {
                    name: format!("mesh {}", m.name),
                    kind: SymbolKind::VARIABLE,
                    tags: None,
                    deprecated: None,
                    location,
                    container_name: None,
                });
            }
        }
        crate::ast::Statement::Param(p) => {
            if p.name.to_lowercase().contains(query) {
                let location = span_to_location(rope, url, p.span.start, p.span.end, encoding);
                symbols.push(SymbolInformation {
                    name: format!("param {}", p.name),
                    kind: SymbolKind::VARIABLE,
                    tags: None,
                    deprecated: None,
                    location,
                    container_name: None,
                });
            }
        }
        crate::ast::Statement::If(i) => {
            for stmt in &i.then {
                collect_from_statement(stmt, rope, url, query, symbols, encoding);
            }
            if let Some(else_branch) = &i.else_branch {
                for stmt in else_branch {
                    collect_from_statement(stmt, rope, url, query, symbols, encoding);
                }
            }
        }
        crate::ast::Statement::For(f) => {
            for stmt in &f.body {
                collect_from_statement(stmt, rope, url, query, symbols, encoding);
            }
        }
        crate::ast::Statement::While(w) => {
            for stmt in &w.body {
                collect_from_statement(stmt, rope, url, query, symbols, encoding);
            }
        }
        crate::ast::Statement::Expression(e) => {
            collect_from_expression(e, rope, url, query, symbols, encoding);
        }
        crate::ast::Statement::Import(i) => {
            if i.module.to_lowercase().contains(query) {
                let location = span_to_location(rope, url, i.span.start, i.span.end, encoding);
                symbols.push(SymbolInformation {
                    name: format!("import {}", i.module),
                    kind: SymbolKind::MODULE,
                    tags: None,
                    deprecated: None,
                    location,
                    container_name: None,
                });
            }
        }
        _ => {}
    }
}

fn collect_from_expression(
    expr: &crate::ast::Expression,
    rope: &ropey::Rope,
    url: &Url,
    query: &str,
    symbols: &mut Vec<SymbolInformation>,
    encoding: PositionEncoding,
) {
    match expr {
        crate::ast::Expression::Lambda(l) => {
            for arg in &l.args {
                if arg.name.to_lowercase().contains(query) {
                    let location =
                        span_to_location(rope, url, arg.span.start, arg.span.end, encoding);
                    symbols.push(SymbolInformation {
                        name: arg.name.clone(),
                        kind: SymbolKind::VARIABLE,
                        tags: None,
                        deprecated: None,
                        location,
                        container_name: Some("lambda parameter".to_string()),
                    });
                }
            }
            match &l.body {
                crate::ast::LambdaBody::Inline(e) => {
                    collect_from_expression(e, rope, url, query, symbols, encoding)
                }
                crate::ast::LambdaBody::Block(stmts) => {
                    for stmt in stmts {
                        collect_from_statement(stmt, rope, url, query, symbols, encoding);
                    }
                }
            }
        }
        crate::ast::Expression::Block(b) => {
            for stmt in &b.body {
                collect_from_statement(stmt, rope, url, query, symbols, encoding);
            }
        }
        crate::ast::Expression::Call {
            function,
            arguments,
            ..
        } => {
            collect_from_expression(function, rope, url, query, symbols, encoding);
            for arg in arguments {
                collect_from_expression(&arg.value, rope, url, query, symbols, encoding);
            }
        }
        crate::ast::Expression::OperatorCall {
            operator,
            arguments,
            target,
            ..
        } => {
            collect_from_expression(operator, rope, url, query, symbols, encoding);
            collect_from_expression(target, rope, url, query, symbols, encoding);
            for arg in arguments {
                collect_from_expression(&arg.value, rope, url, query, symbols, encoding);
            }
        }
        crate::ast::Expression::Binary { lhs, rhs, .. } => {
            collect_from_expression(lhs, rope, url, query, symbols, encoding);
            collect_from_expression(rhs, rope, url, query, symbols, encoding);
        }
        crate::ast::Expression::Assignment { lhs, rhs, .. } => {
            collect_from_expression(lhs, rope, url, query, symbols, encoding);
            collect_from_expression(rhs, rope, url, query, symbols, encoding);
        }
        crate::ast::Expression::Unary { operand, .. } => {
            collect_from_expression(operand, rope, url, query, symbols, encoding);
        }
        crate::ast::Expression::Subscript { base, index, .. } => {
            collect_from_expression(base, rope, url, query, symbols, encoding);
            collect_from_expression(index, rope, url, query, symbols, encoding);
        }
        crate::ast::Expression::Access { base, .. } => {
            collect_from_expression(base, rope, url, query, symbols, encoding);
        }
        crate::ast::Expression::Parenthesized { inner, .. } => {
            collect_from_expression(inner, rope, url, query, symbols, encoding);
        }
        crate::ast::Expression::Identifier(id) => {
            let name = match &id.name {
                crate::ast::IdentifierRef::Value(n)
                | crate::ast::IdentifierRef::Reference(n)
                | crate::ast::IdentifierRef::Stateful(n) => n,
            };
            if name.to_lowercase().contains(query) {
                let location = span_to_location(rope, url, id.span.start, id.span.end, encoding);
                symbols.push(SymbolInformation {
                    name: name.clone(),
                    kind: SymbolKind::VARIABLE,
                    tags: None,
                    deprecated: None,
                    location,
                    container_name: None,
                });
            }
        }
        _ => {}
    }
}
fn symkind_to_lsp(kind: &crate::stdlib::SymKind) -> SymbolKind {
    match kind {
        crate::stdlib::SymKind::Function => SymbolKind::FUNCTION,
        crate::stdlib::SymKind::Operator => SymbolKind::OPERATOR,
        crate::stdlib::SymKind::Constructor => SymbolKind::CONSTRUCTOR,
        crate::stdlib::SymKind::Constant => SymbolKind::CONSTANT,
        crate::stdlib::SymKind::Variable => SymbolKind::VARIABLE,
    }
}

fn stdlib_location(
    sym: &crate::stdlib::Symbol,
    stdlib: &AsyncStdlibIndex,
    encoding: PositionEncoding,
) -> Option<async_lsp::lsp_types::Location> {
    // Shared helper: the module file path plus the symbol's real
    // declaration range — the old code appended the module filename to an
    // already-complete path and reported a (0,0)-(0,0) range.
    stdlib.symbol_location_with_encoding(sym, encoding)
}
/// Collect symbols from an indexed (not-open) file, converting positions
/// from its source text.
fn collect_indexed_symbols(
    item: &crate::ast::AstItem,
    url: &Url,
    source: &str,
    query: &str,
    symbols: &mut Vec<SymbolInformation>,
    encoding: PositionEncoding,
) {
    let rope = ropey::Rope::from_str(source);
    let url = url.clone();
    collect_symbols_from_item(item, &rope, &url, query, symbols, encoding);
}
