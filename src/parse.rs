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
    let mut comments = Vec::new();
    collect_comment_spans(tree.root_node(), &mut comments);
    let mut delimiter_tokens = Vec::new();
    collect_delimiter_tokens(tree.root_node(), &mut delimiter_tokens);
    let delimiter_issues = mismatched_delimiters(&delimiter_tokens);
    collect_errors(
        tree.root_node(),
        rope,
        &comments,
        &delimiter_issues,
        &mut diagnostics,
    );
    diagnostics.extend(collect_delimiter_diagnostics(rope, &delimiter_issues));
    diagnostics.sort_by_key(|d| {
        (
            d.range.start.line,
            d.range.start.character,
            d.range.end.line,
            d.range.end.character,
        )
    });
    diagnostics
}

/// Syntax diagnostics with the negotiated LSP position encoding.  The CST
/// error collection is encoding-independent; convert its UTF-16 boundary
/// ranges through byte offsets so all error paths retain identical spans.
pub fn syntax_errors_with_encoding(
    rope: &Rope,
    tree: &Tree,
    encoding: crate::positions::PositionEncoding,
) -> Vec<Diagnostic> {
    let mut diagnostics = syntax_errors(rope, tree);
    if encoding == crate::positions::PositionEncoding::Utf16 {
        return diagnostics;
    }
    for diagnostic in &mut diagnostics {
        let start = crate::positions::position_to_byte_with_encoding(
            rope,
            diagnostic.range.start,
            crate::positions::PositionEncoding::Utf16,
        );
        let end = crate::positions::position_to_byte_with_encoding(
            rope,
            diagnostic.range.end,
            crate::positions::PositionEncoding::Utf16,
        );
        diagnostic.range =
            crate::positions::byte_range_to_lsp_with_encoding(rope, start..end, encoding);
    }
    diagnostics
}

fn syntax_diagnostic(rope: &Rope, range: std::ops::Range<usize>, message: String) -> Diagnostic {
    Diagnostic {
        range: crate::positions::byte_range_to_lsp(rope, range),
        severity: Some(DiagnosticSeverity::ERROR),
        code: None,
        code_description: None,
        source: Some("mcld-syntax".to_string()),
        message,
        related_information: None,
        tags: None,
        data: None,
    }
}

fn collect_comment_spans(node: tree_sitter::Node, out: &mut Vec<Span>) {
    if node.kind() == "comment" {
        let range = node.byte_range();
        out.push(Span::new(range.start, range.end));
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_comment_spans(child, out);
    }
}

// ---------------------------------------------------------------------------
// Mismatched delimiters: parentheses, brackets and braces
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum DelimiterKind {
    Paren,
    Bracket,
    Brace,
}

impl DelimiterKind {
    fn from_open_kind(kind: &str) -> Option<Self> {
        match kind {
            "(" => Some(Self::Paren),
            "[" => Some(Self::Bracket),
            "{" => Some(Self::Brace),
            _ => None,
        }
    }

    fn from_close_kind(kind: &str) -> Option<Self> {
        match kind {
            ")" => Some(Self::Paren),
            "]" => Some(Self::Bracket),
            "}" => Some(Self::Brace),
            _ => None,
        }
    }

    fn open(self) -> char {
        match self {
            Self::Paren => '(',
            Self::Bracket => '[',
            Self::Brace => '{',
        }
    }

    fn close(self) -> char {
        match self {
            Self::Paren => ')',
            Self::Bracket => ']',
            Self::Brace => '}',
        }
    }
}

struct DelimiterToken {
    kind: DelimiterKind,
    is_open: bool,
    span: Span,
}

struct DelimiterIssue {
    span: Span,
    message: String,
}

fn collect_delimiter_tokens(node: Node, out: &mut Vec<DelimiterToken>) {
    if node.is_missing() {
        return;
    }
    let kind_text = node.kind();
    // Delimiters inside strings and comments are not syntax delimiters.
    if matches!(
        kind_text,
        "comment" | "string_literal" | "multiline_string_literal"
    ) {
        return;
    }
    if let Some(kind) = DelimiterKind::from_open_kind(kind_text) {
        let range = node.byte_range();
        out.push(DelimiterToken {
            kind,
            is_open: true,
            span: Span::new(range.start, range.end),
        });
        return;
    }
    if let Some(kind) = DelimiterKind::from_close_kind(kind_text) {
        let range = node.byte_range();
        out.push(DelimiterToken {
            kind,
            is_open: false,
            span: Span::new(range.start, range.end),
        });
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_delimiter_tokens(child, out);
    }
}

fn mismatched_delimiters(tokens: &[DelimiterToken]) -> Vec<DelimiterIssue> {
    let mut issues = Vec::new();
    let mut stack: Vec<(DelimiterKind, Span)> = Vec::new();

    for token in tokens {
        if token.is_open {
            stack.push((token.kind, token.span));
            continue;
        }
        let close = token.kind.close();
        match stack.last() {
            None => issues.push(DelimiterIssue {
                span: token.span,
                message: format!("unmatched closing '{close}'"),
            }),
            Some((top_kind, _)) if *top_kind == token.kind => {
                stack.pop();
            }
            Some((top_kind, _)) => {
                issues.push(DelimiterIssue {
                    span: token.span,
                    message: format!(
                        "mismatched '{close}' (expected '{}' to close '{}')",
                        top_kind.close(),
                        top_kind.open()
                    ),
                });
                // Recover by closing the matching opener if this closer
                // matches an outer one, otherwise consume the innermost open
                // delimiter as an incorrectly typed closer.
                if let Some(pos) = stack.iter().rposition(|(kind, _)| *kind == token.kind) {
                    stack.truncate(pos);
                } else {
                    stack.pop();
                }
            }
        }
    }

    for (kind, span) in stack {
        issues.push(DelimiterIssue {
            span,
            message: format!("unclosed '{}' (expected '{}')", kind.open(), kind.close()),
        });
    }

    issues
}

fn collect_errors(
    node: tree_sitter::Node,
    rope: &Rope,
    comments: &[Span],
    delimiter_issues: &[DelimiterIssue],
    out: &mut Vec<Diagnostic>,
) {
    if node.is_error() || node.is_missing() {
        let byte_range = node.byte_range();
        let covered_by_delimiter_issue = delimiter_issues.iter().any(|issue| {
            if node.is_missing() {
                DelimiterKind::from_close_kind(node.kind()).is_some()
                    && issue.span.start <= byte_range.start
            } else {
                byte_range.start <= issue.span.start && issue.span.end <= byte_range.end
            }
        });
        if !covered_by_delimiter_issue {
            let explanation = explain_syntax_error(node, rope);
            let adjusted_range = match explanation.as_ref().and_then(|e| e.span.clone()) {
                Some(span) => adjust_range_for_newlines(rope, span, comments),
                None => adjust_range_for_newlines(rope, byte_range, comments),
            };
            let message = match explanation {
                Some(explanation) => format!("syntax error: {}", explanation.message),
                None => "syntax error".to_string(),
            };
            out.push(syntax_diagnostic(rope, adjusted_range, message));
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_errors(child, rope, comments, delimiter_issues, out);
    }
}

fn collect_delimiter_diagnostics(rope: &Rope, issues: &[DelimiterIssue]) -> Vec<Diagnostic> {
    issues
        .iter()
        .map(|issue| {
            syntax_diagnostic(
                rope,
                issue.span.start..issue.span.end,
                format!("syntax error: {}", issue.message),
            )
        })
        .collect()
}

/// Adjust a diagnostic's range to skip leading and trailing whitespace and
/// valid comments. Tree-sitter treats comments as extras, so recovered error
/// nodes can include them at their boundaries; trimming them (like
/// whitespace) keeps the highlighted range on the offending syntax.
///
/// Comments are checked before each whitespace step. In particular, a CRLF
/// comment owns its `\r`; trimming all whitespace first would remove that byte
/// and make the comment span impossible to recognize.
fn adjust_range_for_newlines(
    rope: &Rope,
    range: std::ops::Range<usize>,
    comments: &[Span],
) -> std::ops::Range<usize> {
    let mut range = range;
    loop {
        if range.start >= range.end {
            break;
        }
        if let Some(comment) = comments
            .iter()
            .find(|c| c.start == range.start && c.end <= range.end)
        {
            range.start = comment.end;
            continue;
        }
        if let Some(comment) = comments
            .iter()
            .find(|c| c.end == range.end && c.start >= range.start)
        {
            range.end = comment.start;
            continue;
        }
        // Trim one character at a time, returning to the comment checks after
        // every step. This lets a trailing `\n` be removed before a comment's
        // terminating `\r` is considered.
        if trim_whitespace_start(rope, &mut range) || trim_whitespace_end(rope, &mut range) {
            continue;
        }
        break;
    }
    range
}

fn trim_whitespace_start(rope: &Rope, range: &mut std::ops::Range<usize>) -> bool {
    if range.start >= range.end {
        return false;
    }
    let Ok(char_idx) = rope.try_byte_to_char(range.start) else {
        return false;
    };
    let Some(c) = rope.get_char(char_idx) else {
        return false;
    };
    if !c.is_whitespace() {
        return false;
    }
    range.start += c.len_utf8();
    true
}

fn trim_whitespace_end(rope: &Rope, range: &mut std::ops::Range<usize>) -> bool {
    if range.end <= range.start {
        return false;
    }
    let Ok(char_idx) = rope.try_byte_to_char(range.end) else {
        return false;
    };
    if char_idx == 0 {
        return false;
    }
    let Some(c) = rope.get_char(char_idx - 1) else {
        return false;
    };
    if !c.is_whitespace() {
        return false;
    }
    range.end -= c.len_utf8();
    true
}

// ---------------------------------------------------------------------------
// Syntax-error explanations for grammar-restricted statements
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum RestrictedKeyword {
    Param,
    Mesh,
    Return,
    Play,
    Break,
    Continue,
}

impl RestrictedKeyword {
    fn from_node_kind(kind: &str) -> Option<Self> {
        match kind {
            "param" => Some(Self::Param),
            "mesh" => Some(Self::Mesh),
            "return" => Some(Self::Return),
            "play" => Some(Self::Play),
            "break_statement" | "break" => Some(Self::Break),
            "continue_statement" | "continue" => Some(Self::Continue),
            _ => None,
        }
    }
}

const MISPLACED_IMPORT_MESSAGE: &str =
    "import statements must appear at the top of the file, before all other statements";

struct SyntaxExplanation {
    message: &'static str,
    /// Optional replacement range (e.g. point a misplaced-import diagnostic
    /// at the import itself rather than the statements recovered into ERROR).
    span: Option<std::ops::Range<usize>>,
}

impl SyntaxExplanation {
    fn plain(message: &'static str) -> Self {
        Self {
            message,
            span: None,
        }
    }
}

fn explain_syntax_error(node: tree_sitter::Node, rope: &Rope) -> Option<SyntaxExplanation> {
    // Comments are leaves/children of recovered errors but never the syntax
    // error itself.
    if node.kind() == "comment" {
        return None;
    }
    // Whether a recovered `import_statement` is misplaced depends on the
    // order of its siblings, which the containing ERROR node resolves below.
    if node.kind() == "import_statement" {
        return None;
    }
    // A bare `import` keyword token means the parser could not accept an
    // import statement in this context. When it sits at the top of the file
    // with no preceding statement (e.g. `import` with no module path), it is
    // a malformed import rather than a misplaced one, so leave it to the
    // generic syntax-error message.
    if node.kind() == "import" {
        if !bare_import_is_misplaced(node) {
            return None;
        }
        let start = node.start_byte();
        let end = import_span_end(rope, node.end_byte());
        return Some(SyntaxExplanation {
            message: MISPLACED_IMPORT_MESSAGE,
            span: Some(start..end),
        });
    }
    if let Some(keyword) = RestrictedKeyword::from_node_kind(node.kind()) {
        if let Some(explanation) = keyword_explanation(keyword, node, rope) {
            return Some(SyntaxExplanation::plain(explanation));
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if let Some(explanation) = explain_syntax_error(child, rope) {
            return Some(explanation);
        }
    }
    // Tree-sitter recovers `statement\u{2026}\nimport\u{2026}` by wrapping the
    // preceding statements in an ERROR node and leaving the misplaced
    // `import_statement` either inside that node or as its next root sibling.
    if node.is_error() {
        if let Some(span) = misplaced_top_level_import_around(node) {
            return Some(SyntaxExplanation {
                message: MISPLACED_IMPORT_MESSAGE,
                span: Some(span),
            });
        }
    }
    None
}

/// Extent of an import statement token sequence when recovery leaves the
/// `import` keyword as an ERROR child (e.g. inside a block or slide body).
fn import_span_end(rope: &Rope, mut end: usize) -> usize {
    let len = rope.len_bytes();
    while end < len {
        let Ok(char_idx) = rope.try_byte_to_char(end) else {
            break;
        };
        let Some(c) = rope.get_char(char_idx) else {
            break;
        };
        if matches!(c, '\n' | ';' | '{' | '}') {
            break;
        }
        end += c.len_utf8();
    }
    let mut range = end..end;
    // Trim trailing horizontal whitespace without importing text.
    while range.start > 0 {
        let Ok(char_idx) = rope.try_byte_to_char(range.start - 1) else {
            break;
        };
        let Some(c) = rope.get_char(char_idx) else {
            break;
        };
        if !matches!(c, ' ' | '\t' | '\r') {
            break;
        }
        range.start -= c.len_utf8();
    }
    range.start
}

/// Whether a recovered bare `import` token is misplaced (nested in a block or
/// after a preceding statement) rather than a malformed top-level import.
fn bare_import_is_misplaced(node: tree_sitter::Node) -> bool {
    let Some(container) = node.parent() else {
        return false;
    };
    if container.kind() != "ERROR" || container.parent().is_none() {
        return false;
    }
    if container.parent().map(|p| p.kind()) != Some("source_file") {
        // Inside a block, slide body, or some other nested context.
        return true;
    }
    // A preceding runtime sibling at the root means the import came after
    // other content. Leading imports or comments are still top-of-file.
    let mut prev = container.prev_named_sibling();
    while let Some(sibling) = prev {
        if !matches!(sibling.kind(), "comment" | "import_statement") {
            return true;
        }
        prev = sibling.prev_named_sibling();
    }
    // A preceding named item parsed inside the same ERROR wrapper.
    let mut cursor = container.walk();
    for child in container.named_children(&mut cursor) {
        if child.start_byte() >= node.start_byte() {
            break;
        }
        if !matches!(child.kind(), "comment" | "import_statement") {
            return true;
        }
    }
    false
}

/// A misplaced top-level import recovered into or right after a source-file
/// ERROR node: leading imports inside the ERROR can still be valid, so only
/// imports that follow some non-import content (or the next sibling import
/// after an ERROR that contained statements) are reported.
fn misplaced_top_level_import_around(node: tree_sitter::Node) -> Option<std::ops::Range<usize>> {
    if node.parent()?.kind() != "source_file" {
        return None;
    }
    let mut seen_non_import = false;
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "comment" {
            continue;
        }
        if child.kind() == "import_statement" {
            if seen_non_import {
                return Some(child.byte_range());
            }
        } else {
            seen_non_import = true;
        }
    }
    if !seen_non_import {
        return None;
    }
    following_top_level_import(node).map(|import| import.byte_range())
}

/// The next meaningful root sibling when it is an `import_statement`; used
/// to explain top-level imports placed after statements.
fn following_top_level_import(node: tree_sitter::Node) -> Option<tree_sitter::Node> {
    if node.parent()?.kind() != "source_file" {
        return None;
    }
    let mut sibling = node.next_named_sibling();
    while let Some(s) = sibling {
        if s.kind() == "comment" {
            sibling = s.next_named_sibling();
            continue;
        }
        return (s.kind() == "import_statement").then_some(s);
    }
    None
}

fn keyword_explanation(
    keyword: RestrictedKeyword,
    node: tree_sitter::Node,
    rope: &Rope,
) -> Option<&'static str> {
    match keyword {
        RestrictedKeyword::Param => {
            if next_non_whitespace_char(rope, node.end_byte()) == Some('[') {
                Some("cannot destructure initialize a mesh or parameter")
            } else if !in_top_level_section(node) {
                Some("param can only be used in a top-level context")
            } else {
                None
            }
        }
        RestrictedKeyword::Mesh => {
            if next_non_whitespace_char(rope, node.end_byte()) == Some('[') {
                Some("cannot destructure initialize a mesh or parameter")
            } else {
                None
            }
        }
        RestrictedKeyword::Return => {
            if matches!(
                nearest_frame(node),
                Some(FrameKind::Lambda | FrameKind::Block)
            ) {
                None
            } else {
                Some("return can only be used inside a lambda or block")
            }
        }
        RestrictedKeyword::Play => {
            if matches!(
                nearest_frame(node),
                Some(FrameKind::Slide | FrameKind::Anim)
            ) {
                None
            } else {
                Some("play can only be used inside a slide or anim block")
            }
        }
        RestrictedKeyword::Break => {
            if in_loop_context(node) {
                None
            } else {
                Some("break can only be used inside a loop")
            }
        }
        RestrictedKeyword::Continue => {
            if in_loop_context(node) {
                None
            } else {
                Some("continue can only be used inside a loop")
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameKind {
    RootFile,
    Slide,
    Lambda,
    Block,
    Anim,
}

/// The innermost compiler frame governing `node`: lambda, block, anim, slide
/// root, or file root.
fn nearest_frame(node: tree_sitter::Node) -> Option<FrameKind> {
    let mut current = node.parent();
    while let Some(parent) = current {
        let frame = match parent.kind() {
            "source_file" => Some(FrameKind::RootFile),
            "slide_section" => Some(FrameKind::Slide),
            "lambda" => Some(FrameKind::Lambda),
            "block" => Some(FrameKind::Block),
            "anim" => Some(FrameKind::Anim),
            _ => None,
        };
        if frame.is_some() {
            return frame;
        }
        current = parent.parent();
    }
    None
}

/// `param` declarations are only valid directly at a section root (file root
/// or slide body), not inside control flow or another expression frame.
fn in_top_level_section(node: tree_sitter::Node) -> bool {
    let mut current = node.parent();
    while let Some(parent) = current {
        match parent.kind() {
            "if_statement" | "for_statement" | "while_statement" | "lambda" | "block" | "anim" => {
                return false
            }
            "source_file" | "slide_section" => return true,
            _ => {}
        }
        current = parent.parent();
    }
    false
}

/// Loop context is per compiler frame: an enclosing loop only counts if no
/// lambda/block/anim frame boundary intervenes.
fn in_loop_context(node: tree_sitter::Node) -> bool {
    let mut current = node.parent();
    while let Some(parent) = current {
        match parent.kind() {
            "for_statement" | "while_statement" => return true,
            "lambda" | "block" | "anim" | "source_file" | "slide_section" => return false,
            _ => {}
        }
        current = parent.parent();
    }
    false
}

fn next_non_whitespace_char(rope: &Rope, mut byte: usize) -> Option<char> {
    let char_idx = rope.try_byte_to_char(byte).ok()?;
    let mut idx = char_idx;
    loop {
        let c = rope.get_char(idx)?;
        if !c.is_whitespace() {
            return Some(c);
        }
        byte += c.len_utf8();
        idx = rope.try_byte_to_char(byte).ok()?;
    }
}

/// Resolved file path for a document (import resolution base).
pub fn document_path(url: &async_lsp::lsp_types::Url) -> PathBuf {
    url.to_file_path()
        .unwrap_or_else(|_| PathBuf::from(url.path()))
}

// ---------------------------------------------------------------------------
// Comments
// ---------------------------------------------------------------------------

/// A line comment (`# …` or `## …`) with its byte span. `is_doc` marks the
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
