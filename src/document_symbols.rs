//! Document symbols provider for Monocurl.
//!
//! Symbols are the *bindings*: slides, `let`/`var`/`mesh`/`param` bindings,
//! lambda parameters (hierarchical) and imports. `selection_range` is the
//! binding's name span, not the whole statement.
//!
//! `DocumentSymbol::deprecated` is a required field in this lsp-types
//! version; we never set it (tags instead) — hence the module allow.
#![allow(deprecated)]

use crate::ast::{Ast, AstItem, Expression, LambdaBody, Pattern, Span, Statement};
use crate::positions::PositionEncoding;
use async_lsp::lsp_types::{DocumentSymbol, Range, SymbolKind};
use ropey::Rope;

/// Build document symbols for a document using the protocol default (UTF-16).
pub fn build_document_symbols(ast: &Ast, rope: &Rope) -> Vec<DocumentSymbol> {
    build_document_symbols_with_encoding(ast, rope, PositionEncoding::Utf16)
}

/// Build document symbols using an explicit negotiated position encoding.
pub fn build_document_symbols_with_encoding(
    ast: &Ast,
    rope: &Rope,
    encoding: PositionEncoding,
) -> Vec<DocumentSymbol> {
    build_document_symbols_with_comments_and_encoding(ast, rope, &[], encoding)
}

/// Build document symbols, enriching bindings with preceding `##` doc
/// summaries when `comments` are provided (UTF-16 default).
pub fn build_document_symbols_with_comments(
    ast: &Ast,
    rope: &Rope,
    comments: &[crate::parse::Comment],
) -> Vec<DocumentSymbol> {
    build_document_symbols_with_comments_and_encoding(ast, rope, comments, PositionEncoding::Utf16)
}

/// Encoding-aware variant of [`build_document_symbols_with_comments`].
pub fn build_document_symbols_with_comments_and_encoding(
    ast: &Ast,
    rope: &Rope,
    comments: &[crate::parse::Comment],
    encoding: PositionEncoding,
) -> Vec<DocumentSymbol> {
    let source = if comments.is_empty() {
        String::new()
    } else {
        rope.to_string()
    };
    let mut builder = DocumentSymbolBuilder::new(rope, &source, comments, encoding);
    builder.visit_ast(ast);
    builder.symbols
}

struct DocumentSymbolBuilder<'a> {
    rope: &'a Rope,
    source: &'a str,
    comments: &'a [crate::parse::Comment],
    encoding: PositionEncoding,
    symbols: Vec<DocumentSymbol>,
}

impl<'a> DocumentSymbolBuilder<'a> {
    fn new(
        rope: &'a Rope,
        source: &'a str,
        comments: &'a [crate::parse::Comment],
        encoding: PositionEncoding,
    ) -> Self {
        Self {
            rope,
            source,
            comments,
            encoding,
            symbols: Vec::new(),
        }
    }

    fn detail_with_doc(&self, base: &str, stmt_start: usize) -> String {
        if self.comments.is_empty() {
            return base.to_string();
        }
        if let Some(docs) =
            crate::stdlib::docs::extract_preceding(self.source, self.comments, stmt_start)
        {
            if let Some(summary) = docs.summary() {
                return format!("{base} — {summary}");
            }
        }
        base.to_string()
    }

    fn visit_ast(&mut self, ast: &Ast) {
        for item in &ast.items {
            if let Some(sym) = self.visit_ast_item(item) {
                self.symbols.push(sym);
            }
        }
    }

    fn visit_ast_item(&mut self, item: &AstItem) -> Option<DocumentSymbol> {
        match item {
            AstItem::Import(import) => Some(DocumentSymbol {
                name: format!("import {}", import.module),
                kind: SymbolKind::MODULE,
                deprecated: None,
                tags: None,
                range: self.span_to_range(import.span),
                selection_range: self.span_to_range(import.span),
                children: None,
                detail: Some(format!("import {}", import.module)),
            }),
            AstItem::Statement(stmt) => self.visit_statement(stmt),
            AstItem::Slide(slide) => {
                let mut children = Vec::new();
                for stmt in &slide.statements {
                    if let Some(child) = self.visit_statement(stmt) {
                        children.push(child);
                    }
                }
                Some(DocumentSymbol {
                    name: format!("slide \"{}\"", slide.name.trim_matches('"')),
                    kind: SymbolKind::NAMESPACE,
                    deprecated: None,
                    tags: None,
                    range: self.span_to_range(slide.span),
                    selection_range: self.span_to_range(slide.span),
                    children: Some(children),
                    detail: Some(format!("slide \"{}\"", slide.name.trim_matches('"'))),
                })
            }
        }
    }

    fn visit_statement(&mut self, stmt: &Statement) -> Option<DocumentSymbol> {
        match stmt {
            Statement::Import(i) => Some(DocumentSymbol {
                name: format!("import {}", i.module),
                kind: SymbolKind::MODULE,
                deprecated: None,
                tags: None,
                range: self.span_to_range(i.span),
                selection_range: self.span_to_range(i.span),
                children: None,
                detail: Some(format!("import {}", i.module)),
            }),
            Statement::Let(l) => {
                let name = l.name.label()?;
                Some(DocumentSymbol {
                    name: name.clone(),
                    kind: SymbolKind::VARIABLE,
                    deprecated: None,
                    // `let` bindings are read-only.
                    tags: None,
                    range: self.span_to_range(l.span),
                    selection_range: self.pattern_selection(&l.name),
                    children: self.expr_children(&l.value),
                    detail: Some(self.detail_with_doc("let", l.span.start)),
                })
            }
            Statement::Var(v) => {
                let name = v.name.label()?;
                Some(DocumentSymbol {
                    name: name.clone(),
                    kind: SymbolKind::VARIABLE,
                    deprecated: None,
                    tags: None,
                    range: self.span_to_range(v.span),
                    selection_range: self.pattern_selection(&v.name),
                    children: self.expr_children(&v.value),
                    detail: Some(self.detail_with_doc("var", v.span.start)),
                })
            }
            Statement::Mesh(m) => {
                let selection = m.name_span.unwrap_or(m.span);
                Some(DocumentSymbol {
                    name: m.name.clone(),
                    kind: SymbolKind::CLASS,
                    deprecated: None,
                    tags: None,
                    range: self.span_to_range(m.span),
                    selection_range: self.span_to_range(selection),
                    children: self.expr_children(&m.value),
                    detail: Some(self.detail_with_doc("mesh", m.span.start)),
                })
            }
            Statement::Param(p) => {
                let selection = p.name_span.unwrap_or(p.span);
                Some(DocumentSymbol {
                    name: p.name.clone(),
                    kind: SymbolKind::PROPERTY,
                    deprecated: None,
                    tags: None,
                    range: self.span_to_range(p.span),
                    selection_range: self.span_to_range(selection),
                    children: self.expr_children(&p.value),
                    detail: Some(self.detail_with_doc("param", p.span.start)),
                })
            }
            // Control flow only shows up when it contains nested bindings.
            Statement::If(i) => {
                let mut children = Vec::new();
                for s in &i.then {
                    if let Some(c) = self.visit_statement(s) {
                        children.push(c);
                    }
                }
                if let Some(es) = &i.else_branch {
                    for s in es {
                        if let Some(c) = self.visit_statement(s) {
                            children.push(c);
                        }
                    }
                }
                if children.is_empty() {
                    return None;
                }
                Some(DocumentSymbol {
                    name: "if".to_string(),
                    kind: SymbolKind::NAMESPACE,
                    deprecated: None,
                    tags: None,
                    range: self.span_to_range(i.span),
                    selection_range: self.span_to_range(i.span),
                    children: Some(children),
                    detail: Some("if".to_string()),
                })
            }
            Statement::For(f) => {
                let mut children = Vec::new();
                if let Some(name) = f.pattern.label() {
                    children.push(DocumentSymbol {
                        name,
                        kind: SymbolKind::VARIABLE,
                        tags: None,
                        deprecated: None,
                        range: self.pattern_selection(&f.pattern),
                        selection_range: self.pattern_selection(&f.pattern),
                        children: None,
                        detail: Some("loop variable".to_string()),
                    });
                }
                for s in &f.body {
                    if let Some(c) = self.visit_statement(s) {
                        children.push(c);
                    }
                }
                if children.is_empty() {
                    return None;
                }
                Some(DocumentSymbol {
                    name: "for".to_string(),
                    kind: SymbolKind::NAMESPACE,
                    deprecated: None,
                    tags: None,
                    range: self.span_to_range(f.span),
                    selection_range: self.span_to_range(f.span),
                    children: Some(children),
                    detail: Some("for".to_string()),
                })
            }
            Statement::While(w) => {
                let mut children = Vec::new();
                for s in &w.body {
                    if let Some(c) = self.visit_statement(s) {
                        children.push(c);
                    }
                }
                if children.is_empty() {
                    return None;
                }
                Some(DocumentSymbol {
                    name: "while".to_string(),
                    kind: SymbolKind::NAMESPACE,
                    deprecated: None,
                    tags: None,
                    range: self.span_to_range(w.span),
                    selection_range: self.span_to_range(w.span),
                    children: Some(children),
                    detail: Some("while".to_string()),
                })
            }
            // `print`, `play`, `return`, `dot`, `break`, `continue` and bare
            // expression statements are not outline symbols.
            Statement::Print(_)
            | Statement::Play(_)
            | Statement::Return(_)
            | Statement::Dot(_)
            | Statement::Break(_)
            | Statement::Continue(_)
            | Statement::Expression(_) => None,
        }
    }

    /// Children of a binding's value: lambda parameters (hierarchical) and
    /// nested bindings inside lambda/block/anim bodies.
    fn expr_children(&mut self, e: &Expression) -> Option<Vec<DocumentSymbol>> {
        match e {
            Expression::Lambda(l) => {
                let mut children: Vec<DocumentSymbol> = l
                    .args
                    .iter()
                    .map(|a| DocumentSymbol {
                        name: a.name.clone(),
                        kind: SymbolKind::VARIABLE,
                        deprecated: None,
                        tags: None,
                        range: self.span_to_range(a.span),
                        selection_range: self.span_to_range(a.name_span.unwrap_or(a.span)),
                        children: None,
                        detail: Some(
                            if a.is_reference {
                                "&ref parameter"
                            } else {
                                "parameter"
                            }
                            .to_string(),
                        ),
                    })
                    .collect();
                match &l.body {
                    LambdaBody::Inline(inner) => {
                        children.extend(self.expr_children(inner).unwrap_or_default())
                    }
                    LambdaBody::Block(stmts) => {
                        for s in stmts {
                            if let Some(c) = self.visit_statement(s) {
                                children.push(c);
                            }
                        }
                    }
                }
                if children.is_empty() {
                    None
                } else {
                    Some(children)
                }
            }
            Expression::Block(b) => {
                let mut children = Vec::new();
                for s in &b.body {
                    if let Some(c) = self.visit_statement(s) {
                        children.push(c);
                    }
                }
                if children.is_empty() {
                    None
                } else {
                    Some(children)
                }
            }
            Expression::Anim(a) => {
                let mut children = Vec::new();
                for s in &a.body {
                    if let Some(c) = self.visit_statement(s) {
                        children.push(c);
                    }
                }
                if children.is_empty() {
                    None
                } else {
                    Some(children)
                }
            }
            Expression::Call {
                function,
                arguments,
                ..
            } => {
                let mut children = self.expr_children(function).unwrap_or_default();
                for a in arguments {
                    children.extend(self.expr_children(&a.value).unwrap_or_default());
                }
                if children.is_empty() {
                    None
                } else {
                    Some(children)
                }
            }
            Expression::OperatorCall {
                operator,
                arguments,
                target,
                ..
            } => {
                let mut children = self.expr_children(operator).unwrap_or_default();
                for a in arguments {
                    children.extend(self.expr_children(&a.value).unwrap_or_default());
                }
                children.extend(self.expr_children(target).unwrap_or_default());
                if children.is_empty() {
                    None
                } else {
                    Some(children)
                }
            }
            Expression::Binary { lhs, rhs, .. } | Expression::Assignment { lhs, rhs, .. } => {
                let mut children = self.expr_children(lhs).unwrap_or_default();
                children.extend(self.expr_children(rhs).unwrap_or_default());
                if children.is_empty() {
                    None
                } else {
                    Some(children)
                }
            }
            Expression::Unary { operand, .. } => self.expr_children(operand),
            Expression::Parenthesized { inner, .. } => self.expr_children(inner),
            Expression::Operator(inner) => self.expr_children(inner),
            Expression::Subscript { base, index, .. } => {
                let mut children = self.expr_children(base).unwrap_or_default();
                children.extend(self.expr_children(index).unwrap_or_default());
                if children.is_empty() {
                    None
                } else {
                    Some(children)
                }
            }
            Expression::Access { base, .. } => self.expr_children(base),
            _ => None,
        }
    }

    fn span_to_range(&self, span: Span) -> Range {
        crate::positions::byte_range_to_lsp_with_encoding(
            self.rope,
            span.start..span.end,
            self.encoding,
        )
    }

    fn pattern_selection(&self, p: &Pattern) -> Range {
        match p {
            Pattern::Identifier { span, .. } => self.span_to_range(*span),
            Pattern::List { span, .. } => self.span_to_range(*span),
        }
    }
}
