//! Semantic tokens provider for Monocurl.
//!
//! Two passes emit into one token list, then the list is sorted,
//! de-overlapped and delta-encoded in the negotiated position encoding:
//!
//! 1. **Syntax pass** (`crate::parse::syntax_tokens`): keyword,
//!    punctuation and comment tokens straight from the CST, with real spans
//!    (this is where comments, `else`, `break`/`continue` and every other
//!    keyword get highlighted — no AST keyword spans needed).
//! 2. **AST pass**: identifiers and literals. Identifiers are classified
//!    through `Analysis` (definition kind → parameter/variable/property,
//!    declaration/definition/readonly modifiers) and `StdlibIndex` (symbol
//!    kind → function/operator/constant, defaultLibrary modifier) — never
//!    through hardcoded name lists.

use crate::analysis::{self, Analysis, DefKind};
use crate::ast::{
    Ast, AstItem, CallArg, Expression, IdentifierExpr, IdentifierRef, Literal, Pattern, Span,
    Statement,
};
use crate::parse::{self, SyntaxToken, SyntaxTokenKind};
use crate::semantic_tokens_legend::{self, modifiers};
use crate::stdlib::{AsyncStdlibIndex, SymKind};
use async_lsp::lsp_types::{SemanticToken, SemanticTokenType};

/// A token in absolute (line, encoded character) coordinates, before delta encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RawToken {
    line: u32,
    char: u32,
    length: u32,
    type_idx: u32,
    modifiers: u32,
}

/// Sort tokens into the LSP-required order, drop overlaps (illegal per the
/// protocol), and delta-encode. Positions use the negotiated encoding.
fn encode_tokens(mut raw: Vec<RawToken>) -> Vec<SemanticToken> {
    raw.sort_by_key(|t| (t.line, t.char));
    let mut out: Vec<SemanticToken> = Vec::with_capacity(raw.len());
    // Per the LSP spec, `delta_start` is relative to the previous token's
    // *start* on the same line, and absolute on a different line.
    let mut prev_line = 0u32;
    let mut prev_char = 0u32;
    let mut prev_end = 0u32;
    for t in raw {
        // Drop tokens that start before the end of the previous emitted
        // token (overlapping tokens are illegal; the earlier one wins).
        if t.line == prev_line && t.char < prev_end {
            continue;
        }
        let delta_line = t.line - prev_line;
        let delta_char = if delta_line == 0 {
            t.char - prev_char
        } else {
            t.char
        };
        out.push(SemanticToken {
            delta_line,
            delta_start: delta_char,
            length: t.length,
            token_type: t.type_idx,
            token_modifiers_bitset: t.modifiers,
        });
        prev_line = t.line;
        prev_char = t.char;
        prev_end = t.char + t.length;
    }
    out
}

/// Absolute (line, char) of every token, for range filtering / tests.
pub fn token_positions(tokens: &[SemanticToken]) -> Vec<(u32, u32, u32)> {
    let mut line = 0u32;
    let mut char = 0u32;
    let mut out = Vec::with_capacity(tokens.len());
    for t in tokens {
        line += t.delta_line;
        char = if t.delta_line == 0 {
            char + t.delta_start
        } else {
            t.delta_start
        };
        out.push((line, char, t.length));
    }
    out
}

/// Filter a delta-encoded token stream to `range` (absolute encoded line/char
/// bounds), keeping the delta encoding of the surviving stream.
pub fn filter_range(
    tokens: &[SemanticToken],
    start_line: u32,
    start_char: u32,
    end_line: u32,
    end_char: u32,
) -> Vec<SemanticToken> {
    let mut kept: Vec<(u32, u32, SemanticToken)> = Vec::new();
    let positions = token_positions(tokens);
    for (t, (line, char, length)) in tokens.iter().zip(positions) {
        let end = char + length;
        let overlaps = !(line > end_line
            || (line == end_line && char >= end_char)
            || (line < start_line || (line == start_line && end <= start_char)));
        if overlaps {
            kept.push((line, char, *t));
        }
    }
    let mut out = Vec::with_capacity(kept.len());
    let mut prev_line = 0u32;
    let mut prev_char = 0u32;
    for (line, char, t) in kept {
        out.push(SemanticToken {
            delta_line: line - prev_line,
            delta_start: if line == prev_line {
                char - prev_char
            } else {
                char
            },
            ..t
        });
        prev_line = line;
        prev_char = char;
    }
    out
}

/// Build the full semantic-token stream for a document using the protocol
/// default UTF-16 encoding.
pub fn build_semantic_tokens(
    ast: &Ast,
    source: &str,
    stdlib: &AsyncStdlibIndex,
    analysis: &Analysis,
    syntax: &[SyntaxToken],
) -> Vec<SemanticToken> {
    build_semantic_tokens_with_encoding(
        ast,
        source,
        stdlib,
        analysis,
        syntax,
        crate::positions::PositionEncoding::Utf16,
    )
}

/// Build semantic tokens using the negotiated LSP position encoding.
pub fn build_semantic_tokens_with_encoding(
    ast: &Ast,
    source: &str,
    stdlib: &AsyncStdlibIndex,
    analysis: &Analysis,
    syntax: &[SyntaxToken],
    encoding: crate::positions::PositionEncoding,
) -> Vec<SemanticToken> {
    let index = SourceIndex::new(source);
    let mut builder = SemanticTokenBuilder {
        source,
        index: &index,
        stdlib,
        analysis,
        encoding,
        span_map: None,
        raw: Vec::new(),
        doc_section: None,
        doc_fence: None,
    };
    builder.visit_syntax(syntax);
    builder.visit_ast(ast);
    encode_tokens(builder.raw)
}

/// Convenience wrapper: build tokens straight from a parsed `Tree` (UTF-16).
pub fn build_semantic_tokens_for_tree(
    ast: &Ast,
    tree: &tree_sitter::Tree,
    source: &str,
    stdlib: &AsyncStdlibIndex,
    analysis: &Analysis,
) -> Vec<SemanticToken> {
    build_semantic_tokens_for_tree_with_encoding(
        ast,
        tree,
        source,
        stdlib,
        analysis,
        crate::positions::PositionEncoding::Utf16,
    )
}

/// Encoding-aware variant of [`build_semantic_tokens_for_tree`].
pub fn build_semantic_tokens_for_tree_with_encoding(
    ast: &Ast,
    tree: &tree_sitter::Tree,
    source: &str,
    stdlib: &AsyncStdlibIndex,
    analysis: &Analysis,
    encoding: crate::positions::PositionEncoding,
) -> Vec<SemanticToken> {
    let syntax = parse::syntax_tokens(tree, source);
    build_semantic_tokens_with_encoding(ast, source, stdlib, analysis, &syntax, encoding)
}

/// A fenced Monocurl code block inside a doc comment: the code text plus the
/// mapping from code-text offsets to document offsets.
///
/// The stdlib writes examples as
/// ```text
/// ## [example]
/// ## ```
/// ## let wave = |x| sin(x * TAU)
/// ## ```
/// ```
/// so the token spans live in the enclosing comment's text.
#[derive(Default)]
struct DocCode {
    /// Concatenated code lines, newline-joined (line *content*, without the
    /// `##` prefix).
    text: String,
    /// (code offset, document offset, byte length) per line.
    lines: Vec<(usize, usize, usize)>,
}

impl DocCode {
    /// One code line: its text plus the ranges that map code offsets back
    /// to document offsets (the code text is the line's own content, which
    /// the caller has already isolated from the `##` prefix).
    fn push_line(&mut self, doc_start: usize, doc_end: usize, text: &str) {
        if doc_end <= doc_start {
            return;
        }
        let code_start = self.text.len();
        self.lines
            .push((code_start, doc_start, doc_end - doc_start));
        self.text.push_str(text);
        self.text.push('\n');
    }

    /// Document offset of a code-text offset.
    fn map(&self, off: usize) -> Option<usize> {
        for (code_start, doc_start, len) in &self.lines {
            if *code_start <= off && off < code_start + len {
                return Some(doc_start + (off - code_start));
            }
        }
        None
    }

    /// Map a token span, clamped to the first line it touches: a token that
    /// spans lines (a multi-line string) must still produce a single-line
    /// LSP token.
    fn map_span(&self, span: Span) -> Option<Span> {
        let start = self.map(span.start)?;
        let line = self.lines.iter().find(|(code_start, _, len)| {
            *code_start <= span.start && span.start < code_start + len
        })?;
        let end = (start + (span.end - span.start).min(line.2)).min(line.1 + line.2);
        Some(Span::new(start, end))
    }
}

/// `[overview]` / `[description]` / any `[...]` line: the section name it
/// declares, matching the reference doc format's section lines.
fn section_title(content: &str) -> Option<String> {
    let inner = content.strip_prefix('[')?.strip_suffix(']')?;
    if inner.contains('[') || inner.contains(']') {
        return None;
    }
    Some(inner.to_string())
}

/// Byte-offset → LSP (line, encoded column) index for one source string.
///
/// Built once per semantic-token pass: scanning the whole prefix of the
/// source for every emitted token is quadratic on large documents (a 2 MB
/// generated file emits hundreds of thousands of tokens). The index keeps
/// line starts and, for non-ASCII UTF-16 sources, sparse UTF-16 prefix
/// checkpoints so each lookup is O(log lines + checkpoint stride) instead of
/// O(n). UTF-8 columns are byte offsets and need no prefix scan.
struct SourceIndex {
    line_starts: Vec<usize>,
    ascii: bool,
    /// Sorted `(byte offset, UTF-16 prefix width)` checkpoints, only built
    /// for non-ASCII sources. Offsets are always char boundaries.
    checkpoints: Vec<(usize, u32)>,
}

impl SourceIndex {
    const CHECKPOINT_STRIDE: usize = 32;

    fn new(source: &str) -> Self {
        let mut line_starts = vec![0usize];
        for (i, b) in source.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i + 1);
            }
        }
        let ascii = source.is_ascii();
        let mut checkpoints = Vec::new();
        if !ascii {
            let mut utf16 = 0u32;
            let mut next = 0usize;
            for (i, c) in source.char_indices() {
                if i >= next {
                    checkpoints.push((i, utf16));
                    next = i + Self::CHECKPOINT_STRIDE;
                }
                utf16 += c.len_utf16() as u32;
            }
        }
        Self {
            line_starts,
            ascii,
            checkpoints,
        }
    }

    fn line_char(
        &self,
        source: &str,
        byte_offset: usize,
        encoding: crate::positions::PositionEncoding,
    ) -> Option<(u32, u32)> {
        if byte_offset > source.len() {
            return None;
        }
        let line_idx = self.line_starts.partition_point(|&s| s <= byte_offset);
        let line = line_idx.saturating_sub(1);
        let line_start = self.line_starts[line];
        let char_col = match encoding {
            crate::positions::PositionEncoding::Utf8 => byte_offset - line_start,
            crate::positions::PositionEncoding::Utf32 => {
                source[line_start..byte_offset].chars().count()
            }
            crate::positions::PositionEncoding::Utf16 => {
                if self.ascii {
                    byte_offset - line_start
                } else {
                    (self
                        .utf16_prefix(source, byte_offset)
                        .saturating_sub(self.utf16_prefix(source, line_start)))
                        as usize
                }
            }
        };
        Some((line as u32, char_col as u32))
    }

    fn utf16_prefix(&self, source: &str, byte_offset: usize) -> u32 {
        let idx = self
            .checkpoints
            .partition_point(|&(off, _)| off <= byte_offset);
        let (start, mut units) = if idx == 0 {
            (0, 0)
        } else {
            self.checkpoints[idx - 1]
        };
        for c in source[start..byte_offset].chars() {
            units += c.len_utf16() as u32;
        }
        units
    }
}

struct SemanticTokenBuilder<'a> {
    source: &'a str,
    index: &'a SourceIndex,
    stdlib: &'a AsyncStdlibIndex,
    analysis: &'a Analysis,
    encoding: crate::positions::PositionEncoding,
    /// Where a span in a *sub*-source (a fenced example block) lands in
    /// `source`; `None` for the document itself.
    span_map: Option<&'a dyn Fn(Span) -> Option<Span>>,
    raw: Vec<RawToken>,
    /// Doc-comment state, carried across the token stream: the section a
    /// `##` line belongs to, and the fenced example block being collected.
    doc_section: Option<String>,
    doc_fence: Option<DocCode>,
}

/// Token categories (Monocurl-specific), mapped to the shared legend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tok {
    Keyword,
    Punct,
    Comment,
    /// A doc-comment section title (`[overview]`, `[example]`, …), the way
    /// `@param`-style tags are highlighted in other languages.
    Decorator,
    Number,
    String,
    Direction,
    Property,
    Parameter,
    Label,
    Variable,
    Function,
    Operator,
    Constant,
}

impl Tok {
    fn lsp_type(self) -> SemanticTokenType {
        match self {
            Tok::Keyword => SemanticTokenType::KEYWORD,
            Tok::Punct => SemanticTokenType::OPERATOR,
            Tok::Comment => SemanticTokenType::COMMENT,
            Tok::Decorator => SemanticTokenType::DECORATOR,
            Tok::Number => SemanticTokenType::NUMBER,
            Tok::String => SemanticTokenType::STRING,
            Tok::Direction => SemanticTokenType::NUMBER,
            Tok::Property => SemanticTokenType::PROPERTY,
            Tok::Parameter => SemanticTokenType::PARAMETER,
            Tok::Label => SemanticTokenType::PARAMETER,
            Tok::Variable => SemanticTokenType::VARIABLE,
            Tok::Function => SemanticTokenType::FUNCTION,
            Tok::Operator => SemanticTokenType::OPERATOR,
            Tok::Constant => SemanticTokenType::VARIABLE,
        }
    }
}

impl SemanticTokenBuilder<'_> {
    // -----------------------------------------------------------------------
    // Pass 1: CST syntax tokens
    // -----------------------------------------------------------------------

    fn visit_syntax(&mut self, tokens: &[SyntaxToken]) {
        for t in tokens {
            let (tok, mods) = match t.kind {
                SyntaxTokenKind::Keyword => (Tok::Keyword, 0),
                SyntaxTokenKind::Punct => (Tok::Punct, 0),
                SyntaxTokenKind::Comment => {
                    if crate::directives::is_directive_comment(&t.text) {
                        self.add_directive_comment(t.span, &t.text);
                    } else if t.text.trim_start().starts_with("##") {
                        // A doc comment: highlight its structure (section
                        // titles, fenced example code) on top of the
                        // plain comment token.
                        self.add_doc_comment(t.span, &t.text);
                    } else {
                        self.add(t.span, Tok::Comment, 0);
                    }
                    continue;
                }
            };
            self.add(t.span, tok, mods);
        }
    }

    /// Directives are comments lexically, but their punctuation, name and
    /// string arguments have their own semantic meaning.  Emit the comment
    /// for the gaps and decorated/string tokens for those ranges; this avoids
    /// illegal LSP token overlaps and also works for malformed directives being
    /// edited.
    fn add_directive_comment(&mut self, span: Span, text: &str) {
        let Some(hash) = text.find('#') else {
            return self.add(span, Tok::Comment, 0);
        };
        let open_len = if text[hash..].starts_with("#![") || text[hash..].starts_with("##[") {
            3
        } else {
            2
        };
        let mut name_start = hash + open_len;
        while name_start < text.len() && text.as_bytes()[name_start].is_ascii_whitespace() {
            name_start += 1;
        }
        let mut name_end = name_start;
        while name_end < text.len()
            && (text.as_bytes()[name_end].is_ascii_alphanumeric()
                || matches!(text.as_bytes()[name_end], b'_' | b':' | b'-'))
        {
            name_end += 1;
        }
        let mut covered = Vec::new();
        if name_start < name_end {
            covered.push((span.start + name_start, span.start + name_end));
        }
        let mut strings = Vec::new();
        let mut cursor = name_end;
        while cursor < text.len() {
            let character = text[cursor..].chars().next().unwrap();
            if character != '"' {
                cursor += character.len_utf8();
                continue;
            }
            let string_start = cursor;
            cursor += 1;
            let mut escaped = false;
            let mut closed = false;
            while cursor < text.len() {
                let character = text[cursor..].chars().next().unwrap();
                cursor += character.len_utf8();
                if escaped {
                    escaped = false;
                    continue;
                }
                if character == '%' {
                    escaped = true;
                    continue;
                }
                if character == '"' {
                    closed = true;
                    break;
                }
            }
            if closed {
                strings.push((span.start + string_start, span.start + cursor));
                covered.push((span.start + string_start, span.start + cursor));
            } else {
                break;
            }
        }

        // The opener and closing bracket are directive syntax, not ordinary
        // comment text.  Emit each opener character separately so `#`, `[`,
        // and `]` all receive the decorator treatment (including both hashes
        // in the doc-comment-style form).  Do not mistake a bracket inside a
        // malformed string for the directive's closing bracket.
        let mut punctuation = Vec::new();
        for index in hash..hash + open_len {
            punctuation.push((span.start + index, span.start + index + 1));
        }
        let trimmed_len = text.trim_end().len();
        if trimmed_len > hash + open_len && text.as_bytes()[trimmed_len - 1] == b']' {
            let close = span.start + trimmed_len - 1;
            let inside_string = strings
                .iter()
                .any(|(start, end)| *start <= close && close < *end);
            if !inside_string {
                punctuation.push((close, close + 1));
            }
        }
        covered.extend(punctuation.iter().copied());
        covered.sort_unstable();
        self.add_comment_gaps(span, &covered);
        for (start, end) in punctuation {
            self.add(Span::new(start, end), Tok::Decorator, 0);
        }
        if name_start < name_end {
            self.add(
                Span::new(span.start + name_start, span.start + name_end),
                Tok::Decorator,
                0,
            );
        }
        for (start, end) in strings {
            self.add(Span::new(start, end), Tok::String, 0);
        }
    }

    /// Doc-comment lines (`## …`) carry structure the plain comment token
    /// hides: `[section]` titles, and Monocurl code fenced with ``` inside
    /// `[example]`. Emits the comment token for the parts that are *not*
    /// structure (overlapping tokens are illegal, so a covered range is
    /// emitted once, with its own type).
    fn add_doc_comment(&mut self, span: Span, text: &str) {
        // Body = everything after the leading run of `#`.
        let hashes = text.len() - text.trim_start_matches('#').len();
        let body_start = span.start + hashes;
        let body = match text.get(hashes..) {
            Some(b) => b,
            None => return self.add(span, Tok::Comment, modifiers::DOCUMENTATION),
        };
        let ws = body.len() - body.trim_start().len();
        let content_start = body_start + ws;
        let content = body.trim_start();
        let content = content.trim_end();
        let content_end = content_start + content.len();

        // Inside a fenced block: accumulate the code, emit nothing per line
        // (the block's tokens come out when the fence closes).
        if self.doc_fence.is_some() {
            if let Some(rest) = content.strip_prefix("```") {
                // The fence may carry a language hint (` ```monocurl `).
                let _ = rest;
                let block = self.doc_fence.take().expect("checked above");
                self.add_comment_gaps(span, &[]);
                self.add_doc_code_tokens(&block);
            } else if let Some(code) = &mut self.doc_fence {
                let line = self
                    .source
                    .get(content_start..content_end)
                    .unwrap_or("")
                    .to_string();
                code.push_line(content_start, content_end, &line);
            }
            return;
        }

        // A section title: `[overview]`, `[example]`, any `[...]`.
        if let Some(name) = section_title(content) {
            self.doc_section = Some(name);
            self.add_comment_gaps(span, &[(content_start, content_end)]);
            self.add(
                Span::new(content_start, content_end),
                Tok::Decorator,
                modifiers::DOCUMENTATION,
            );
            return;
        }

        // Opening a fenced code block (only inside `[example]`, mirroring
        // the doc format where examples hold Monocurl snippets).
        if self.doc_section.as_deref() == Some("example") && content.starts_with("```") {
            self.doc_fence = Some(DocCode::default());
            self.add_comment_gaps(span, &[]);
            return;
        }

        self.add_comment_gaps(span, &[]);
    }

    /// The comment token for the parts of `span` not covered by
    /// `covered` (sorted, clipped): overlapping tokens would be illegal.
    fn add_comment_gaps(&mut self, span: Span, covered: &[(usize, usize)]) {
        let mut cursor = span.start;
        for &(start, end) in covered {
            if end <= cursor || start >= span.end {
                continue;
            }
            let start = start.max(cursor);
            if start > cursor {
                self.add(
                    Span::new(cursor, start),
                    Tok::Comment,
                    modifiers::DOCUMENTATION,
                );
            }
            cursor = cursor.max(end);
        }
        if cursor < span.end {
            self.add(
                Span::new(cursor, span.end),
                Tok::Comment,
                modifiers::DOCUMENTATION,
            );
        }
    }

    /// Highlight a fenced example block by parsing its contents as
    /// Monocurl: the same syntax + AST passes the document itself gets,
    /// with spans mapped back into the document.
    ///
    /// Heuristic: example code in doc comments is often a snippet (not a full
    /// program). First try parsing directly; if that yields syntax errors,
    /// wrap the code in a minimal slide section and try again — many
    /// examples are slide bodies.
    fn add_doc_code_tokens(&mut self, code: &DocCode) {
        if code.text.trim().is_empty() {
            return;
        }
        let Ok(mut parser) = crate::parse::MonocurlParser::new() else {
            return;
        };

        // Try 1: parse the code directly.
        let tree = parser.parse(&code.text, None);
        let has_errors = crate::parse::syntax_errors(&ropey::Rope::from_str(&code.text), &tree)
            .iter()
            .any(|d| d.severity == Some(async_lsp::lsp_types::DiagnosticSeverity::ERROR));

        // Try 2: if direct parse has errors, wrap in a slide section.
        // Grammar: slide "name"\n statements (no braces at all)
        let (final_tree, final_text, wrapped_prefix_len) = if has_errors {
            let prefix = "slide \"example\"\n";
            let wrapped = format!("{}{}", prefix, code.text);
            let wrapped_tree = parser.parse(&wrapped, None);
            let wrapped_errors =
                crate::parse::syntax_errors(&ropey::Rope::from_str(&wrapped), &wrapped_tree)
                    .iter()
                    .any(|d| d.severity == Some(async_lsp::lsp_types::DiagnosticSeverity::ERROR));
            if !wrapped_errors {
                (wrapped_tree, wrapped, prefix.len())
            } else {
                (tree, code.text.clone(), 0)
            }
        } else {
            (tree, code.text.clone(), 0)
        };

        let ast = crate::ast_build::build(&final_tree, &final_text);
        let imports: Vec<crate::imports::ImportInfo> = Vec::new();
        let analysis = crate::analysis::analyze(&ast, self.stdlib, &imports);
        let syntax = crate::parse::syntax_tokens(&final_tree, &final_text);
        // Borrow the shared parts out first (they are plain references), so
        // the nested visitor can use the *document's* source for line/char
        // while reading spans from the block.
        // If the text was wrapped, we need to adjust the span map to account
        // for the prefix added to the code.
        let span_map: Option<&dyn Fn(crate::ast::Span) -> Option<crate::ast::Span>> =
            if wrapped_prefix_len > 0 {
                Some(&|s: crate::ast::Span| {
                    // Map from wrapped coordinates to original code coordinates first
                    if s.start >= wrapped_prefix_len && s.end >= wrapped_prefix_len {
                        let adjusted = crate::ast::Span::new(
                            s.start - wrapped_prefix_len,
                            s.end - wrapped_prefix_len,
                        );
                        code.map_span(adjusted)
                    } else {
                        // Token is in the prefix - map to start of code
                        code.map_span(crate::ast::Span::new(0, 0))
                    }
                })
            } else {
                Some(&|s| code.map_span(s))
            };
        let mut nested = SemanticTokenBuilder {
            source: self.source,
            index: self.index,
            stdlib: self.stdlib,
            analysis: &analysis,
            encoding: self.encoding,
            span_map,
            raw: Vec::new(),
            doc_section: None,
            doc_fence: None,
        };
        nested.visit_syntax(&syntax);
        nested.visit_ast(&ast);
        self.raw.extend(nested.raw);
    }

    // -----------------------------------------------------------------------
    // Pass 2: AST identifiers and literals
    // -----------------------------------------------------------------------

    fn visit_ast(&mut self, ast: &Ast) {
        crate::ast::walk_events(ast, &mut |ev| self.visit_event(ev));
    }

    fn visit_event(&mut self, ev: crate::ast::WalkEvent) {
        match ev {
            crate::ast::WalkEvent::Item(item) => self.visit_ast_item(item),
            crate::ast::WalkEvent::Stmt(stmt) => self.visit_statement(stmt),
            crate::ast::WalkEvent::Expr(expr) => self.visit_expression(expr),
            crate::ast::WalkEvent::Pattern(pattern) => self.visit_pattern(pattern),
            crate::ast::WalkEvent::LambdaArg(arg) => {
                let span = arg.name_span.unwrap_or(arg.span);
                let mods = if arg.is_reference {
                    modifiers::READONLY
                } else {
                    0
                };
                self.add(span, Tok::Parameter, mods);
            }
            crate::ast::WalkEvent::CallArg(arg) => self.visit_call_arg(arg),
            crate::ast::WalkEvent::OperatorName(id) => self.visit_identifier(id),
        }
    }

    fn visit_ast_item(&mut self, item: &AstItem) {
        match item {
            AstItem::Import(import) => {
                // Module path as a string (keyword comes from the CST pass).
                let span = self.after_keyword(import.span, "import");
                self.add(span, Tok::String, 0);
            }
            AstItem::Statement(_) => {}
            AstItem::Slide(slide) => {
                // Slide name as a string literal (keyword comes from the CST pass).
                if let Some(ns) = slide.name_span {
                    self.add(ns, Tok::String, 0);
                }
            }
        }
    }

    fn visit_statement(&mut self, stmt: &Statement) {
        match stmt {
            Statement::Import(i) => {
                let span = self.after_keyword(i.span, "import");
                self.add(span, Tok::String, 0);
            }
            Statement::Let(_) => {}
            Statement::Var(_) => {}
            Statement::Mesh(m) => {
                if let Some(ns) = m.name_span {
                    self.add(ns, Tok::Property, modifiers::DECL);
                } else {
                    let span = self.after_keyword(m.span, "mesh");
                    self.add(span, Tok::Property, modifiers::DECL);
                }
            }
            Statement::Param(p) => {
                if let Some(ns) = p.name_span {
                    self.add(ns, Tok::Property, modifiers::DECL);
                } else {
                    let span = self.after_keyword(p.span, "param");
                    self.add(span, Tok::Property, modifiers::DECL);
                }
            }
            Statement::Print(_) | Statement::Play(_) | Statement::Return(_) | Statement::Dot(_) => {
            }
            Statement::If(_) => {}
            Statement::For(_) => {}
            Statement::While(_) => {}
            // `break` / `continue` keywords come from the CST pass.
            Statement::Break(_) | Statement::Continue(_) => {}
            Statement::Expression(_) => {}
        }
    }

    fn visit_pattern(&mut self, pattern: &Pattern) {
        match pattern {
            Pattern::Identifier { span, .. } => {
                // A lambda-bound name is a function, not a plain variable.
                let is_fn = self
                    .analysis
                    .definition_at(*span)
                    .is_some_and(|d| d.signature.is_some());
                if is_fn {
                    self.add(*span, Tok::Function, modifiers::DECL);
                } else {
                    self.add(*span, Tok::Variable, modifiers::DECL | modifiers::READONLY);
                }
            }
            Pattern::List { .. } => {}
        }
    }

    fn visit_expression(&mut self, expr: &Expression) {
        match expr {
            Expression::Literal(lit) => self.visit_literal(lit),
            Expression::Identifier(id) => self.visit_identifier(id),
            Expression::Lambda(_) => {}
            Expression::Operator(_) => {}
            Expression::Block(_) => {}
            Expression::Anim(_) => {}
            Expression::Binary { .. } | Expression::Assignment { .. } => {}
            Expression::Unary { .. } => {}
            Expression::Call { .. } => {}
            Expression::OperatorCall { .. } => {}
            Expression::Subscript { .. } => {}
            Expression::Access { attribute_span, .. } => {
                if let Some(span) = attribute_span {
                    self.add(*span, Tok::Property, 0);
                }
            }
            Expression::Parenthesized { .. } => {}
        }
    }

    fn visit_literal(&mut self, lit: &Literal) {
        match lit {
            Literal::Int { .. } | Literal::Float { .. } | Literal::Imaginary { .. } => {
                self.add(lit.span(), Tok::Number, 0)
            }
            Literal::String { .. } | Literal::MultilineString { .. } => {
                self.add(lit.span(), Tok::String, 0)
            }
            Literal::Direction { .. } => self.add(lit.span(), Tok::Direction, 0),
            Literal::Nil { .. } => self.add(lit.span(), Tok::Keyword, 0),
            Literal::List { .. } => {}
            Literal::Map { .. } => {}
        }
    }

    /// Classify an identifier through `Analysis` (definitions and uses)
    /// first, then `StdlibIndex` — never a hardcoded name list.
    fn visit_identifier(&mut self, id: &IdentifierExpr) {
        let name = match &id.name {
            IdentifierRef::Value(n) | IdentifierRef::Reference(n) | IdentifierRef::Stateful(n) => n,
        };
        let imported_user = self.analysis.imported_user_symbol_path(name);
        let (tok, mods) = if let Some(d) = self.analysis.definition_at(id.span) {
            // The name in a binding definition.
            let (base, readonly) = local_token(d);
            (
                base,
                modifiers::DECL | if readonly { modifiers::READONLY } else { 0 },
            )
        } else if let Some(d) = self.analysis.resolve(name, id.span.start) {
            // A use that resolves to a local binding (or prelude builtin).
            let (base, readonly) = local_token(d);
            let mutated = if matches!(d.kind, DefKind::Var) {
                modifiers::MODIFICATION
            } else {
                0
            };
            let library = if d.is_builtin {
                modifiers::DEFAULT_LIBRARY
            } else {
                0
            };
            (
                base,
                mutated | library | if readonly { modifiers::READONLY } else { 0 },
            )
        } else if let Some(sym) = self.stdlib.lookup(name) {
            // An imported user export wins when its stdlib namesake's module
            // is not imported; otherwise stdlib resolution keeps precedence.
            if imported_user.is_some()
                && !self
                    .analysis
                    .imported_modules()
                    .iter()
                    .any(|module| module == sym.module)
            {
                imported_user_token(imported_user.expect("checked above"), name)
            } else {
                stdlib_token(&sym)
            }
        } else if let Some(info) = imported_user {
            imported_user_token(info, name)
        } else {
            (Tok::Variable, 0)
        };
        self.add(id.span, tok, mods);
    }

    fn visit_call_arg(&mut self, arg: &CallArg) {
        if let Some(label) = &arg.label {
            // Label (e.g. `radius:` in `Circle(radius: 0.5)`).
            let label_span = Span {
                start: arg.span.start,
                end: arg.span.start + label.len() + 1, // +1 for colon
            };
            self.add(label_span, Tok::Label, 0);
        }
    }

    // -----------------------------------------------------------------------
    // Emission
    // -----------------------------------------------------------------------

    /// The span of the identifier-shaped token starting at/after `keyword`
    /// inside `stmt` (import module names, mesh/param names when the AST
    /// has no name span).
    fn after_keyword(&self, stmt: Span, keyword: &str) -> Span {
        let mut i = stmt.start + keyword.len();
        while i < stmt.end {
            let Some(character) = self.source[i..].chars().next() else {
                break;
            };
            if !character.is_whitespace() {
                break;
            }
            i += character.len_utf8();
        }
        let start = i;
        while i < stmt.end {
            let Some(character) = self.source[i..].chars().next() else {
                break;
            };
            if !(character.is_alphanumeric() || character == '_' || character == '.') {
                break;
            }
            i += character.len_utf8();
        }
        Span::new(start, i)
    }

    fn add(&mut self, span: Span, tok: Tok, modifiers: u32) {
        // A sub-source span (fenced example code) first lands in the
        // document's own coordinates.
        let span = match self.span_map {
            Some(map) => match map(span) {
                Some(mapped) => mapped,
                None => return,
            },
            None => span,
        };
        if span.end <= span.start
            || span.end > self.source.len()
            || !self.source.is_char_boundary(span.start)
            || !self.source.is_char_boundary(span.end)
        {
            return;
        }
        if let Some((line, char)) = self.line_char(span.start) {
            let length = match self.encoding {
                crate::positions::PositionEncoding::Utf8 => (span.end - span.start) as u32,
                crate::positions::PositionEncoding::Utf32 => {
                    self.source[span.start..span.end].chars().count() as u32
                }
                crate::positions::PositionEncoding::Utf16 => self.source[span.start..span.end]
                    .chars()
                    .map(|c| c.len_utf16() as u32)
                    .sum(),
            };
            self.raw.push(RawToken {
                line,
                char,
                length,
                type_idx: semantic_tokens_legend::token_type_index(&tok.lsp_type()),
                modifiers,
            });
        }
    }

    /// (line, character) of a byte offset in the negotiated encoding.
    fn line_char(&self, byte_offset: usize) -> Option<(u32, u32)> {
        self.index
            .line_char(self.source, byte_offset, self.encoding)
    }
}

fn stdlib_token(sym: &crate::stdlib::Symbol) -> (Tok, u32) {
    let tok = if sym.is_operator {
        Tok::Operator
    } else {
        match sym.kind {
            SymKind::Function => Tok::Function,
            SymKind::Operator => Tok::Operator,
            SymKind::Constructor => Tok::Function,
            SymKind::Constant => Tok::Constant,
            SymKind::Variable => Tok::Variable,
        }
    };
    let mods = modifiers::DEFAULT_LIBRARY
        | if matches!(sym.kind, SymKind::Constant) {
            modifiers::STATIC | modifiers::READONLY
        } else {
            0
        };
    (tok, mods)
}

fn imported_user_token(path: &std::path::Path, name: &str) -> (Tok, u32) {
    let Some(meta) = crate::imports::module_symbol_meta(path, name) else {
        return (Tok::Variable, 0);
    };
    user_symbol_token(&meta)
}

fn user_symbol_token(meta: &crate::imports::UserSymbolMeta) -> (Tok, u32) {
    if meta.signature.is_some() {
        return (
            if meta.is_operator {
                Tok::Operator
            } else {
                Tok::Function
            },
            0,
        );
    }
    match meta.kind_label {
        "let binding" => (Tok::Variable, modifiers::READONLY),
        "var binding" => (Tok::Variable, 0),
        "mesh binding" | "param binding" => (Tok::Property, modifiers::READONLY),
        "operator" => (Tok::Operator, 0),
        _ => (Tok::Variable, 0),
    }
}

/// (token, readonly) for a local definition: lambda-bound names are
/// functions, everything else follows the binding kind.
fn local_token(d: &analysis::Definition) -> (Tok, bool) {
    if d.signature.is_some() {
        (Tok::Function, false)
    } else {
        def_kind_token(d.kind, d.is_reference)
    }
}

/// (token, readonly) for a definition kind.
fn def_kind_token(kind: DefKind, is_reference: bool) -> (Tok, bool) {
    match kind {
        DefKind::Let => (Tok::Variable, true),
        DefKind::Var => (Tok::Variable, false),
        DefKind::Mesh => (Tok::Property, true),
        DefKind::Param => (Tok::Property, true),
        DefKind::Arg => (Tok::Parameter, !is_reference),
    }
}
