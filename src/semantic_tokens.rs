//! Semantic tokens provider for Monocurl.
//!
//! Two passes emit into one token list, then the list is sorted,
//! de-overlapped and delta-encoded (UTF-16 columns):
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
    Ast, AstItem, CallArg, Expression, IdentifierExpr, IdentifierRef, Lambda, LambdaBody, Literal,
    Pattern, Span, Statement,
};
use crate::parse::{self, SyntaxToken, SyntaxTokenKind};
use crate::semantic_tokens_legend::{self, modifiers};
use crate::stdlib::{StdlibIndex, SymKind};
use async_lsp::lsp_types::{SemanticToken, SemanticTokenType};

/// A token in absolute (line, utf-16 char) coordinates, before delta encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RawToken {
    line: u32,
    char: u32,
    length: u32,
    type_idx: u32,
    modifiers: u32,
}

/// Sort tokens into the LSP-required order, drop overlaps (illegal per the
/// protocol), and delta-encode. Positions are UTF-16 code units.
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

/// Filter a delta-encoded token stream to `range` (absolute UTF-16 line/char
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

/// Build the full semantic-token stream for a document.
pub fn build_semantic_tokens(
    ast: &Ast,
    source: &str,
    stdlib: &StdlibIndex,
    analysis: &Analysis,
    syntax: &[SyntaxToken],
) -> Vec<SemanticToken> {
    let mut builder = SemanticTokenBuilder {
        source,
        stdlib,
        analysis,
        raw: Vec::new(),
    };
    builder.visit_syntax(syntax);
    builder.visit_ast(ast);
    encode_tokens(builder.raw)
}

/// Convenience wrapper: build tokens straight from a parsed `Tree`.
pub fn build_semantic_tokens_for_tree(
    ast: &Ast,
    tree: &tree_sitter::Tree,
    source: &str,
    stdlib: &StdlibIndex,
    analysis: &Analysis,
) -> Vec<SemanticToken> {
    let syntax = parse::syntax_tokens(tree, source);
    build_semantic_tokens(ast, source, stdlib, analysis, &syntax)
}

struct SemanticTokenBuilder<'a> {
    source: &'a str,
    stdlib: &'a StdlibIndex,
    analysis: &'a Analysis,
    raw: Vec<RawToken>,
}

/// Token categories (Monocurl-specific), mapped to the shared legend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tok {
    Keyword,
    Punct,
    Comment,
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
                    let mods = if t.text.trim_start().starts_with("##") {
                        modifiers::DOCUMENTATION
                    } else {
                        0
                    };
                    (Tok::Comment, mods)
                }
            };
            self.add(t.span, tok, mods);
        }
    }

    // -----------------------------------------------------------------------
    // Pass 2: AST identifiers and literals
    // -----------------------------------------------------------------------

    fn visit_ast(&mut self, ast: &Ast) {
        for item in &ast.items {
            self.visit_ast_item(item);
        }
    }

    fn visit_ast_item(&mut self, item: &AstItem) {
        match item {
            AstItem::Import(import) => {
                // Module path as a string (keyword comes from the CST pass).
                let span = self.after_keyword(import.span, "import");
                self.add(span, Tok::String, 0);
            }
            AstItem::Statement(stmt) => self.visit_statement(stmt),
            AstItem::Slide(slide) => {
                // Slide name as a string literal (keyword comes from the CST pass).
                if let Some(ns) = slide.name_span {
                    self.add(ns, Tok::String, 0);
                }
                for stmt in &slide.statements {
                    self.visit_statement(stmt);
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
            Statement::Let(l) => {
                self.visit_pattern(&l.name);
                self.visit_expression(&l.value);
            }
            Statement::Var(v) => {
                self.visit_pattern(&v.name);
                self.visit_expression(&v.value);
            }
            Statement::Mesh(m) => {
                if let Some(ns) = m.name_span {
                    self.add(ns, Tok::Property, modifiers::DECL);
                } else {
                    let span = self.after_keyword(m.span, "mesh");
                    self.add(span, Tok::Property, modifiers::DECL);
                }
                self.visit_expression(&m.value);
            }
            Statement::Param(p) => {
                if let Some(ns) = p.name_span {
                    self.add(ns, Tok::Property, modifiers::DECL);
                } else {
                    let span = self.after_keyword(p.span, "param");
                    self.add(span, Tok::Property, modifiers::DECL);
                }
                self.visit_expression(&p.value);
            }
            Statement::Print(p) => self.visit_expression(&p.value),
            Statement::Play(p) => self.visit_expression(&p.value),
            Statement::Return(r) => self.visit_expression(&r.value),
            Statement::Dot(d) => self.visit_expression(&d.value),
            Statement::If(i) => {
                self.visit_expression(&i.condition);
                for stmt in &i.then {
                    self.visit_statement(stmt);
                }
                if let Some(es) = &i.else_branch {
                    for stmt in es {
                        self.visit_statement(stmt);
                    }
                }
            }
            Statement::For(f) => {
                self.visit_pattern(&f.pattern);
                self.visit_expression(&f.iterable);
                for stmt in &f.body {
                    self.visit_statement(stmt);
                }
            }
            Statement::While(w) => {
                self.visit_expression(&w.condition);
                for stmt in &w.body {
                    self.visit_statement(stmt);
                }
            }
            // `break` / `continue` keywords come from the CST pass.
            Statement::Break(_) | Statement::Continue(_) => {}
            Statement::Expression(e) => self.visit_expression(e),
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
            Pattern::List { items, .. } => {
                for item in items {
                    self.visit_pattern(item);
                }
            }
        }
    }

    fn visit_expression(&mut self, expr: &Expression) {
        match expr {
            Expression::Literal(lit) => self.visit_literal(lit),
            Expression::Identifier(id) => self.visit_identifier(id),
            Expression::Lambda(l) => self.visit_lambda(l),
            Expression::Operator(op) => self.visit_expression(op),
            Expression::Block(b) => {
                for stmt in &b.body {
                    self.visit_statement(stmt);
                }
            }
            Expression::Anim(a) => {
                for stmt in &a.body {
                    self.visit_statement(stmt);
                }
            }
            Expression::Binary { lhs, rhs, .. } | Expression::Assignment { lhs, rhs, .. } => {
                self.visit_expression(lhs);
                self.visit_expression(rhs);
            }
            Expression::Unary { operand, .. } => self.visit_expression(operand),
            Expression::Call {
                function,
                arguments,
                ..
            } => {
                self.visit_expression(function);
                for arg in arguments {
                    self.visit_call_arg(arg);
                }
            }
            Expression::OperatorCall {
                operator,
                arguments,
                target,
            } => {
                self.visit_expression(operator);
                for arg in arguments {
                    self.visit_call_arg(arg);
                }
                self.visit_expression(target);
            }
            Expression::Subscript { base, index, .. } => {
                self.visit_expression(base);
                self.visit_expression(index);
            }
            Expression::Access {
                base,
                attribute,
                attribute_span,
            } => {
                self.visit_expression(base);
                if let Some(span) = attribute_span {
                    let _ = attribute;
                    self.add(*span, Tok::Property, 0);
                }
            }
            Expression::Parenthesized { inner, .. } => self.visit_expression(inner),
        }
    }

    fn visit_literal(&mut self, lit: &Literal) {
        match lit {
            Literal::Int { .. } | Literal::Float { .. } => self.add(lit.span(), Tok::Number, 0),
            Literal::String { .. } | Literal::MultilineString { .. } => {
                self.add(lit.span(), Tok::String, 0)
            }
            Literal::Direction { .. } => self.add(lit.span(), Tok::Direction, 0),
            Literal::Nil { .. } => self.add(lit.span(), Tok::Keyword, 0),
            Literal::List { items, .. } => {
                for item in items {
                    self.visit_expression(item);
                }
            }
            Literal::Map { entries, .. } => {
                for (k, v) in entries {
                    self.visit_expression(k);
                    self.visit_expression(v);
                }
            }
        }
    }

    /// Classify an identifier through `Analysis` (definitions and uses)
    /// first, then `StdlibIndex` — never a hardcoded name list.
    fn visit_identifier(&mut self, id: &IdentifierExpr) {
        let name = match &id.name {
            IdentifierRef::Value(n) | IdentifierRef::Reference(n) | IdentifierRef::Stateful(n) => n,
        };
        let (tok, mods) = if let Some(d) = self.analysis.definition_at(id.span) {
            // The name in a binding definition.
            let (base, readonly) = local_token(d);
            (
                base,
                modifiers::DECL | if readonly { modifiers::READONLY } else { 0 },
            )
        } else if let Some(d) = self.analysis.resolve(name, id.span.start) {
            // A use that resolves to a local binding.
            let (base, readonly) = local_token(d);
            let mutated = if matches!(d.kind, DefKind::Var) {
                modifiers::MODIFICATION
            } else {
                0
            };
            (
                base,
                mutated | if readonly { modifiers::READONLY } else { 0 },
            )
        } else if let Some(sym) = self.stdlib.lookup(name) {
            // A stdlib symbol (kind → token type; defaultLibrary modifier).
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
        } else {
            (Tok::Variable, 0)
        };
        self.add(id.span, tok, mods);
    }

    fn visit_lambda(&mut self, l: &Lambda) {
        for arg in &l.args {
            let span = arg.name_span.unwrap_or(arg.span);
            let mods = if arg.is_reference {
                modifiers::READONLY
            } else {
                0
            };
            self.add(span, Tok::Parameter, mods);
            if let Some(d) = &arg.default {
                self.visit_expression(d);
            }
        }
        match &l.body {
            LambdaBody::Inline(e) => self.visit_expression(e),
            LambdaBody::Block(stmts) => {
                for stmt in stmts {
                    self.visit_statement(stmt);
                }
            }
        }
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
        self.visit_expression(&arg.value);
    }

    // -----------------------------------------------------------------------
    // Emission
    // -----------------------------------------------------------------------

    /// The span of the identifier-shaped token starting at/after `keyword`
    /// inside `stmt` (import module names, mesh/param names when the AST
    /// has no name span).
    fn after_keyword(&self, stmt: Span, keyword: &str) -> Span {
        let bytes = self.source.as_bytes();
        let mut i = stmt.start + keyword.len();
        while i < stmt.end && (bytes[i] as char).is_whitespace() {
            i += 1;
        }
        let start = i;
        while i < stmt.end
            && ((bytes[i] as char).is_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
        {
            i += 1;
        }
        Span::new(start, i)
    }

    fn add(&mut self, span: Span, tok: Tok, modifiers: u32) {
        if span.end <= span.start || span.start > self.source.len() {
            return;
        }
        if let Some((line, char)) = self.line_char(span.start) {
            // LSP token lengths are UTF-16 code units, not bytes.
            let length = self.source[span.start..span.end]
                .chars()
                .map(|c| c.len_utf16() as u32)
                .sum();
            self.raw.push(RawToken {
                line,
                char,
                length,
                type_idx: semantic_tokens_legend::token_type_index(&tok.lsp_type()),
                modifiers,
            });
        }
    }

    /// (line, UTF-16 character) of a byte offset. LSP wants UTF-16 code
    /// units, so a `é` counts as one unit, not its two bytes.
    fn line_char(&self, byte_offset: usize) -> Option<(u32, u32)> {
        if byte_offset > self.source.len() {
            return None;
        }
        let before = &self.source[..byte_offset];
        let line = before.matches('\n').count() as u32;
        let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
        let char = before[line_start..]
            .chars()
            .map(|c| c.len_utf16() as u32)
            .sum();
        Some((line, char))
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
