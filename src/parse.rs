//! tree-sitter setup: language loading, incremental reparse, syntax-error
//! extraction, comment and syntax-token extraction.

use crate::ast::Span;
use async_lsp::lsp_types::{Diagnostic, DiagnosticSeverity};
use ropey::Rope;
use std::path::PathBuf;
use tree_sitter::{Node, Parser, Tree};

pub struct MonocurlParser {
    parser: Parser,
}

impl MonocurlParser {
    pub fn new() -> Result<Self, tree_sitter::LanguageError> {
        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_monocurl::LANGUAGE.into())?;
        Ok(Self { parser })
    }

    pub fn parse(&mut self, text: &str, old_tree: Option<&Tree>) -> Tree {
        self.parser
            .parse(text, old_tree)
            .expect("failed to parse document")
    }

    /// Parse from a Rope without allocating a full String.
    /// Uses tree-sitter's `parse_with_options` with a callback that reads
    /// directly from the Rope's chunks.
    pub fn parse_rope(&mut self, rope: &Rope, old_tree: Option<&Tree>) -> Tree {
        let len = rope.len_bytes();
        self.parser
            .parse_with_options(
                &mut |byte_offset, _point| {
                    if byte_offset >= len {
                        return &[] as &[u8];
                    }
                    // Get the chunk at this byte offset.
                    // chunk_at_byte returns (chunk, chunk_byte_idx, chunk_char_idx, chunk_line_idx)
                    let (chunk, chunk_byte_idx, _, _) = rope.chunk_at_byte(byte_offset);
                    // Return the slice of the chunk starting from the requested offset within the chunk
                    let chunk_offset = byte_offset - chunk_byte_idx;
                    &chunk.as_bytes()[chunk_offset..]
                },
                old_tree,
                None,
            )
            .expect("failed to parse document")
    }
}

/// Extract syntax diagnostics: every `ERROR` node and every `is_missing()`
/// node. Range = node range; message includes a short text snippet.
pub fn syntax_errors(rope: &Rope, tree: &Tree) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    collect_errors(tree.root_node(), rope, &mut diagnostics);
    diagnostics
}

fn collect_errors(node: tree_sitter::Node, rope: &Rope, out: &mut Vec<Diagnostic>) {
    if node.is_error() || node.is_missing() {
        let byte_range = node.byte_range();
        let adjusted_range = adjust_range_for_newlines(rope, byte_range.clone());
        let range = crate::positions::byte_range_to_lsp(rope, adjusted_range);
        out.push(Diagnostic {
            range,
            severity: Some(DiagnosticSeverity::ERROR),
            code: None,
            code_description: None,
            source: Some("mcld-syntax".to_string()),
            message: "syntax error".to_string(),
            related_information: None,
            tags: None,
            data: None,
        });
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_errors(child, rope, out);
    }
}

/// Adjust a diagnostic's range to skip leading and trailing whitespace.
/// This reduces noise when syntax errors include whitespace that doesn't
/// help identify the actual error location.
fn adjust_range_for_newlines(
    rope: &Rope,
    mut range: std::ops::Range<usize>,
) -> std::ops::Range<usize> {
    // Walk chars from the slice bounds instead of materializing the whole
    // document (`rope.to_string()`) and indexing by `chars().nth(byte)`.
    while range.start < range.end {
        let Ok(char_idx) = rope.try_byte_to_char(range.start) else {
            break;
        };
        let Some(c) = rope.get_char(char_idx) else {
            break;
        };
        if !c.is_whitespace() {
            break;
        }
        range.start += c.len_utf8();
    }
    while range.end > range.start {
        let Ok(char_idx) = rope.try_byte_to_char(range.end) else {
            break;
        };
        if char_idx == 0 {
            break;
        }
        let Some(c) = rope.get_char(char_idx - 1) else {
            break;
        };
        if !c.is_whitespace() {
            break;
        }
        range.end -= c.len_utf8();
    }
    range
}

/// Resolved file path for a document (import resolution base).
pub fn document_path(url: &async_lsp::lsp_types::Url) -> PathBuf {
    url.to_file_path()
        .unwrap_or_else(|_| PathBuf::from(url.path()))
}

// ---------------------------------------------------------------------------
// Comments
// ---------------------------------------------------------------------------

/// A comment (`# …` or `/* … */`) with its byte span. `is_doc` marks the
/// `##` lines the stdlib doc format uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    pub span: Span,
    pub text: String,
    pub is_doc: bool,
}

/// Collect every comment in the tree. Comments are grammar *extras*, so they
/// hang off arbitrary nodes: walk the whole CST and keep `comment` leaves.
pub fn comments(tree: &Tree, source: &str) -> Vec<Comment> {
    let mut out = Vec::new();
    collect_comments(tree.root_node(), source, &mut out);
    out
}

fn collect_comments(node: Node, source: &str, out: &mut Vec<Comment>) {
    if node.kind() == "comment" {
        let text = node.utf8_text(source.as_bytes()).unwrap_or("").to_string();
        let is_doc = text.trim_start().starts_with("##");
        out.push(Comment {
            span: Span::new(node.start_byte(), node.end_byte()),
            text,
            is_doc,
        });
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_comments(child, source, out);
    }
}

// ---------------------------------------------------------------------------
// Syntax tokens: keyword / punctuation / comment tokens straight
// from the CST, with real spans.
// ---------------------------------------------------------------------------

/// A leaf token from the CST that the AST does not model (keywords,
/// punctuation) — or that the AST models without a token position
/// (comments).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxToken {
    pub span: Span,
    pub text: String,
    pub kind: SyntaxTokenKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntaxTokenKind {
    Keyword,
    Punct,
    Comment,
}

/// Monocurl keywords (from the grammar's string literals).
const KEYWORDS: &[&str] = &[
    "let", "var", "mesh", "param", "import", "if", "else", "for", "while", "break", "continue",
    "print", "play", "return", "dot", "slide", "anim", "block", "operator", "in", "and", "or",
    "not", "nil",
];

/// Every keyword / punctuation / comment leaf token, in tree order.
/// Named leaves (identifiers, literals) are deliberately excluded: the AST
/// pass classifies those.
pub fn syntax_tokens(tree: &Tree, source: &str) -> Vec<SyntaxToken> {
    let mut out = Vec::new();
    collect_syntax_tokens(tree.root_node(), source, &mut out);
    out
}

fn collect_syntax_tokens(node: Node, source: &str, out: &mut Vec<SyntaxToken>) {
    // String literals are owned by the AST pass (their quotes are part of
    // the literal token, and the interior is not syntax).
    if matches!(node.kind(), "string_literal" | "multiline_string_literal") {
        return;
    }
    if node.child_count() == 0 {
        let text = node.utf8_text(source.as_bytes()).unwrap_or("").to_string();
        if node.kind() == "comment" {
            out.push(SyntaxToken {
                span: Span::new(node.start_byte(), node.end_byte()),
                text,
                kind: SyntaxTokenKind::Comment,
            });
        } else if !node.is_named() {
            let kind = if KEYWORDS.contains(&node.kind()) {
                SyntaxTokenKind::Keyword
            } else {
                SyntaxTokenKind::Punct
            };
            out.push(SyntaxToken {
                span: Span::new(node.start_byte(), node.end_byte()),
                text,
                kind,
            });
        }
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_syntax_tokens(child, source, out);
    }
}
