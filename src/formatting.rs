//! Opinionated, source-preserving Monocurl formatting.
//!
//! The formatter uses the CST to choose layout, but never uses the AST to
//! regenerate source. Atomic source slices (in particular strings and
//! comments) are copied verbatim. Before returning a candidate, the formatter
//! reparses it and compares a lexical manifest with the input; if either check
//! fails, the original source is returned unchanged.

use std::collections::HashSet;
use std::fmt;

use crate::parse::MonocurlParser;
use tree_sitter::Node;

/// The default Monocurl indentation unit.
pub const DEFAULT_INDENT: &str = "    ";
/// The default maximum physical line width, including indentation.
pub const DEFAULT_MAX_LINE_WIDTH: usize = 120;

/// Formatting preferences. The defaults implement Monocurl's style; LSP
/// clients can override indentation and final-newline behavior.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatOptions {
    pub indent: String,
    pub max_line_width: usize,
    pub insert_final_newline: bool,
    pub trim_trailing_whitespace: bool,
}

impl Default for FormatOptions {
    fn default() -> Self {
        Self {
            indent: DEFAULT_INDENT.to_string(),
            max_line_width: DEFAULT_MAX_LINE_WIDTH,
            insert_final_newline: true,
            trim_trailing_whitespace: true,
        }
    }
}

impl FormatOptions {
    /// Convert the options supplied by an LSP client.
    pub fn from_lsp(options: &async_lsp::lsp_types::FormattingOptions) -> Self {
        let mut result = Self::default();
        let width = options.tab_size.max(1) as usize;
        result.indent = if options.insert_spaces {
            " ".repeat(width)
        } else {
            "\t".to_string()
        };
        result.insert_final_newline = options.insert_final_newline.unwrap_or(true);
        result.trim_trailing_whitespace = options.trim_trailing_whitespace.unwrap_or(true);
        result
    }
}

/// An error encountered while parsing or formatting a source document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatError {
    pub message: String,
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FormatError {}

/// Format source with Monocurl's default preferences.
pub fn format(source: &str) -> Result<String, FormatError> {
    format_with_options(source, &FormatOptions::default())
}

/// Format source with explicit preferences.
pub fn format_with_options(source: &str, options: &FormatOptions) -> Result<String, FormatError> {
    if source.trim().is_empty() {
        return Ok(String::new());
    }
    let tree = parse_source(source)?;
    if has_syntax_errors(source, &tree) {
        return Err(FormatError {
            message: "cannot format source with syntax errors".to_string(),
        });
    }

    let tokens = lex_source(source, &tree);
    let parsed_comments = crate::parse::comments(&tree, source);
    // A line comment owns the `\r` in CRLF, just like Monocurl's lexer. If
    // the last item is such a comment, keep that byte when finalizing the
    // candidate instead of mistaking it for a line ending to discard.
    let trailing_comment_cr = parsed_comments.last().is_some_and(|comment| {
        comment.text.ends_with('\r')
            && source
                .get(comment.span.end..)
                .is_some_and(|rest| rest.chars().all(char::is_whitespace))
    });
    let mut comments: Vec<(usize, usize)> = parsed_comments
        .into_iter()
        .map(|comment| (comment.span.start, comment.span.end))
        .collect();
    comments.sort_unstable();
    let mut structural = HashSet::new();
    collect_structural_ranges(tree.root_node(), &mut structural);
    let skip_ranges = crate::directives::collect_source(source, &tree)
        .fmt_skip_ranges()
        .into_iter()
        .map(|span| (span.start, span.end))
        .collect();
    let mut line_starts = vec![0usize];
    for (i, b) in source.bytes().enumerate() {
        if b == b'\n' {
            line_starts.push(i + 1);
        }
    }
    let formatter = Formatter {
        source,
        tokens,
        comments,
        structural,
        skip_ranges,
        line_starts,
    };
    let document = formatter.format_node(tree.root_node());
    let line_ending = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let renderer = Renderer::new(options, line_ending);
    let candidate = renderer.render(&document);
    let candidate = finish_candidate(candidate, options, line_ending, trailing_comment_cr, source);

    // A whitespace edit must not change the lexical content or produce a
    // recovered/invalid tree. Falling back is preferable to a destructive
    // formatting result for unfamiliar grammar constructs. The original
    // manifest reuses the initial parse; the candidate is parsed once
    // for both the syntax check and its manifest.
    if !valid_candidate(source, &candidate, &tree) {
        return Ok(source.to_string());
    }
    Ok(candidate)
}

fn parse_source(source: &str) -> Result<tree_sitter::Tree, FormatError> {
    let mut parser = MonocurlParser::new().map_err(|error| FormatError {
        message: format!("cannot initialize Monocurl parser: {error}"),
    })?;
    Ok(parser.parse(source, None))
}

fn has_syntax_errors(source: &str, tree: &tree_sitter::Tree) -> bool {
    tree.root_node().has_error()
        || crate::parse::syntax_errors(&ropey::Rope::from_str(source), tree)
            .iter()
            .any(|d| d.severity == Some(async_lsp::lsp_types::DiagnosticSeverity::ERROR))
}

fn valid_candidate(original: &str, candidate: &str, original_tree: &tree_sitter::Tree) -> bool {
    if original == candidate {
        return true;
    }
    let Ok(tree) = parse_source(candidate) else {
        return character_manifest(original) == character_manifest(candidate);
    };
    if has_syntax_errors(candidate, &tree) {
        return false;
    }
    lexical_manifest_with_tree(original_tree, original)
        == lexical_manifest_with_tree(&tree, candidate)
        && character_manifest(original) == character_manifest(candidate)
}

/// A byte-range source edit produced by the formatting diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceEdit {
    pub range: std::ops::Range<usize>,
    pub new_text: String,
}

/// Compute a line-oriented diff while retaining byte ranges into `original`.
/// This is used to restrict range-formatting edits to the requested lines.
pub fn diff_source(original: &str, formatted: &str) -> Vec<SourceEdit> {
    if original == formatted {
        return Vec::new();
    }
    const MAX_DIFF_CELLS: usize = 4_000_000;
    let original_lines: Vec<&str> = original.split_inclusive('\n').collect();
    let formatted_lines: Vec<&str> = formatted.split_inclusive('\n').collect();

    // Trim the common affix: formatting typically touches few lines, so
    // the LCS only needs to run over the changed middle. The Equals for
    // the affix are emitted directly, keeping reconstruction unchanged.
    let mut prefix = 0usize;
    while prefix < original_lines.len()
        && prefix < formatted_lines.len()
        && original_lines[prefix] == formatted_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < original_lines.len() - prefix
        && suffix < formatted_lines.len() - prefix
        && original_lines[original_lines.len() - 1 - suffix]
            == formatted_lines[formatted_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let orig_mid = &original_lines[prefix..original_lines.len() - suffix];
    let fmt_mid = &formatted_lines[prefix..formatted_lines.len() - suffix];
    let rows = orig_mid.len() + 1;
    let columns = fmt_mid.len() + 1;
    if rows.saturating_mul(columns) > MAX_DIFF_CELLS {
        return vec![SourceEdit {
            range: 0..original.len(),
            new_text: formatted.to_string(),
        }];
    }

    // Flat LCS matrix (one allocation) over the trimmed middle.
    let mut lcs = vec![0u32; rows * columns];
    let at = |lcs: &[u32], i: usize, j: usize| lcs[i * columns + j];
    for i in (0..orig_mid.len()).rev() {
        for j in (0..fmt_mid.len()).rev() {
            let v = if orig_mid[i] == fmt_mid[j] {
                at(&lcs, i + 1, j + 1) + 1
            } else {
                at(&lcs, i + 1, j).max(at(&lcs, i, j + 1))
            };
            lcs[i * columns + j] = v;
        }
    }

    #[derive(Clone, Copy)]
    enum Operation {
        Equal,
        Delete,
        Insert,
    }
    let mut operations = Vec::with_capacity(prefix + orig_mid.len() + fmt_mid.len() + suffix);
    operations.extend(std::iter::repeat_n(Operation::Equal, prefix));
    let (mut i, mut j) = (0usize, 0usize);
    while i < orig_mid.len() || j < fmt_mid.len() {
        if i < orig_mid.len() && j < fmt_mid.len() && orig_mid[i] == fmt_mid[j] {
            operations.push(Operation::Equal);
            i += 1;
            j += 1;
        } else if j < fmt_mid.len()
            && (i == orig_mid.len() || at(&lcs, i, j + 1) > at(&lcs, i + 1, j))
        {
            operations.push(Operation::Insert);
            j += 1;
        } else {
            operations.push(Operation::Delete);
            i += 1;
        }
    }
    operations.extend(std::iter::repeat_n(Operation::Equal, suffix));

    let mut edits = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    let mut original_offset = 0usize;
    let mut change_start: Option<usize> = None;
    let mut new_text = String::new();
    let flush = |edits: &mut Vec<SourceEdit>,
                 change_start: &mut Option<usize>,
                 new_text: &mut String,
                 original_offset: usize| {
        if let Some(start) = change_start.take() {
            edits.push(SourceEdit {
                range: start..original_offset,
                new_text: std::mem::take(new_text),
            });
        }
    };
    for operation in operations {
        match operation {
            Operation::Equal => {
                flush(
                    &mut edits,
                    &mut change_start,
                    &mut new_text,
                    original_offset,
                );
                original_offset += original_lines[i].len();
                i += 1;
                j += 1;
            }
            Operation::Delete => {
                change_start.get_or_insert(original_offset);
                original_offset += original_lines[i].len();
                i += 1;
            }
            Operation::Insert => {
                change_start.get_or_insert(original_offset);
                new_text.push_str(formatted_lines[j]);
                j += 1;
            }
        }
    }
    flush(
        &mut edits,
        &mut change_start,
        &mut new_text,
        original_offset,
    );

    // LCS represents a run of replacements as one delete/insert block. Split
    // such blocks into corresponding line replacements so a range request can
    // retain just the lines it asked for without changing the final text.
    let mut expanded = Vec::new();
    for edit in edits {
        let old_lines: Vec<&str> = original[edit.range.clone()].split_inclusive('\n').collect();
        let new_lines: Vec<&str> = edit.new_text.split_inclusive('\n').collect();
        if old_lines.len() > 1 && new_lines.len() > 1 {
            let paired = old_lines.len().min(new_lines.len());
            let mut old_offset = edit.range.start;
            for index in 0..paired {
                let old_end = old_offset + old_lines[index].len();
                expanded.push(SourceEdit {
                    range: old_offset..old_end,
                    new_text: new_lines[index].to_string(),
                });
                old_offset = old_end;
            }
            if paired < old_lines.len() {
                expanded.push(SourceEdit {
                    range: old_offset..edit.range.end,
                    new_text: String::new(),
                });
            }
            if paired < new_lines.len() {
                expanded.push(SourceEdit {
                    range: edit.range.end..edit.range.end,
                    new_text: new_lines[paired..].concat(),
                });
            }
        } else {
            expanded.push(edit);
        }
    }
    expanded
}

fn trim_trailing_whitespace_preserving_atoms(candidate: String, original: &str) -> String {
    // Already-formatted input needs no candidate parse for trimming.
    if candidate == original {
        return candidate;
    }
    let Ok(tree) = parse_source(&candidate) else {
        return candidate;
    };
    let mut protected = Vec::new();
    collect_protected_ranges(tree.root_node(), &mut protected);
    let mut result = String::with_capacity(candidate.len());
    let mut offset = 0usize;
    // Protected ranges are disjoint and in source order (DFS), so a
    // single advancing pointer replaces a full scan per line.
    let mut protected_idx = 0usize;
    for line in candidate.split_inclusive('\n') {
        let line_start = offset;
        offset += line.len();
        let content_end = line
            .strip_suffix("\r\n")
            .map(|content| line_start + content.len())
            .or_else(|| {
                line.strip_suffix('\n')
                    .map(|content| line_start + content.len())
            })
            .unwrap_or(offset);
        while protected_idx < protected.len() && protected[protected_idx].1 <= line_start {
            protected_idx += 1;
        }
        let is_protected = protected_idx < protected.len()
            && protected[protected_idx].0 < content_end
            && protected[protected_idx].1 > line_start;
        if is_protected {
            result.push_str(line);
            continue;
        }
        let ending_start = content_end - line_start;
        let (content, ending) = line.split_at(ending_start);
        result.push_str(content.trim_end_matches([' ', '\t']));
        result.push_str(ending);
    }
    result
}

fn collect_protected_ranges(node: Node, out: &mut Vec<(usize, usize)>) {
    if matches!(node.kind(), "comment" | "multiline_string_literal") {
        out.push((node.start_byte(), node.end_byte()));
        return;
    }
    for index in 0..node.child_count() {
        if let Some(child) = node.child(index as u32) {
            collect_protected_ranges(child, out);
        }
    }
}

fn finish_candidate(
    candidate: String,
    options: &FormatOptions,
    line_ending: &str,
    trailing_comment_cr: bool,
    original: &str,
) -> String {
    let candidate = if options.trim_trailing_whitespace {
        trim_trailing_whitespace_preserving_atoms(candidate, original)
    } else {
        candidate
    };
    let trimmed = if trailing_comment_cr {
        // Do not trim the `\r` owned by a trailing comment. Renderer-added
        // line feeds may follow it, but they are not part of the comment.
        let mut trimmed = candidate.trim_start_matches(['\n', '\r']).to_string();
        while trimmed.ends_with('\n') {
            trimmed.pop();
        }
        trimmed
    } else {
        candidate.trim_matches(['\n', '\r']).to_string()
    };
    if trimmed.is_empty() {
        return trimmed;
    }
    if options.insert_final_newline {
        if trailing_comment_cr && trimmed.ends_with('\r') && line_ending == "\r\n" {
            // The comment already supplies the CR half of CRLF.
            format!("{trimmed}\n")
        } else {
            format!("{trimmed}{line_ending}")
        }
    } else {
        trimmed
    }
}

// ---------------------------------------------------------------------------
// A small pretty-printing document algebra
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Doc {
    Nil,
    Text(String),
    /// Exact source text. Unlike Text, this may contain newlines and is never
    /// split or reflowed by the renderer.
    Raw(String),
    /// A space in flat mode, a newline in break mode.
    Line,
    /// Nothing in flat mode, a newline in break mode.
    SoftLine,
    HardLine,
    Concat(Vec<Doc>),
    Nest(usize, Box<Doc>),
    Group(Box<Doc>),
    /// A group whose width probe is limited to its own contents. Unlike a
    /// regular group, following commands cannot force it to break.
    /// `trailing_width` is mandatory following text on the same line that
    /// must still fit (e.g. the ` {` after block-lambda arguments).
    IndependentGroup(Box<Doc>, usize),
    /// Force the contained document into break mode, independently of the
    /// surrounding group's flat/break choice.
    Break(Box<Doc>),
}

fn text(value: impl Into<String>) -> Doc {
    Doc::Text(value.into())
}

fn raw(value: impl Into<String>) -> Doc {
    Doc::Raw(value.into())
}

fn concat(values: impl IntoIterator<Item = Doc>) -> Doc {
    Doc::Concat(values.into_iter().collect())
}

fn nest(count: usize, document: Doc) -> Doc {
    Doc::Nest(count, Box::new(document))
}

fn group(document: Doc) -> Doc {
    Doc::Group(Box::new(document))
}

fn independent_group(document: Doc, trailing_width: usize) -> Doc {
    Doc::IndependentGroup(Box::new(document), trailing_width)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Flat,
    Break,
}

#[derive(Debug, Clone, Copy)]
struct Command<'a> {
    indent: usize,
    mode: Mode,
    document: &'a Doc,
}

struct Renderer<'a> {
    options: &'a FormatOptions,
    line_ending: String,
    output: String,
    column: usize,
    pending_indent: Option<usize>,
}

impl<'a> Renderer<'a> {
    fn new(options: &'a FormatOptions, line_ending: &str) -> Self {
        Self {
            options,
            line_ending: line_ending.to_string(),
            output: String::new(),
            column: 0,
            pending_indent: None,
        }
    }

    fn write_prefix(&mut self, value: &str) {
        if value.is_empty() {
            return;
        }
        let Some(indent) = self.pending_indent.take() else {
            return;
        };
        if value.starts_with('\n') || value.starts_with("\r\n") {
            self.column = 0;
            return;
        }
        let indentation = self.options.indent.repeat(indent);
        self.output.push_str(&indentation);
        self.column = indentation.chars().count();
    }

    fn render(mut self, document: &Doc) -> String {
        let mut commands = vec![Command {
            indent: 0,
            mode: Mode::Flat,
            document,
        }];
        while let Some(command) = commands.pop() {
            match command.document {
                Doc::Nil => {}
                Doc::Text(value) | Doc::Raw(value) => {
                    self.write_prefix(&value);
                    self.output.push_str(&value);
                    if let Some(last_newline) = value.rfind('\n') {
                        self.column = value[last_newline + 1..].chars().count();
                    } else {
                        self.column += value.chars().count();
                    }
                }
                Doc::Line => match command.mode {
                    Mode::Flat => {
                        self.write_prefix(" ");
                        self.output.push(' ');
                        self.column += 1;
                    }
                    Mode::Break => self.newline(command.indent),
                },
                Doc::SoftLine => match command.mode {
                    Mode::Flat => {}
                    Mode::Break => self.newline(command.indent),
                },
                Doc::HardLine => self.newline(command.indent),
                Doc::Concat(values) => {
                    for value in values.into_iter().rev() {
                        commands.push(Command {
                            indent: command.indent,
                            mode: command.mode,
                            document: value,
                        });
                    }
                }
                Doc::Nest(amount, document) => commands.push(Command {
                    indent: command.indent + amount,
                    mode: command.mode,
                    document: document.as_ref(),
                }),
                Doc::Group(document) => {
                    // Probe = this group on top of the pending commands;
                    // `fits` materializes that stack once instead of
                    // cloning the command vec here and again inside.
                    let mode = if self.fits_with(
                        self.options.max_line_width,
                        Command {
                            indent: command.indent,
                            mode: Mode::Flat,
                            document: document.as_ref(),
                        },
                        &commands,
                    ) {
                        Mode::Flat
                    } else {
                        Mode::Break
                    };
                    commands.push(Command {
                        indent: command.indent,
                        mode,
                        document: document.as_ref(),
                    });
                }
                Doc::IndependentGroup(document, trailing) => {
                    // Do not include the commands following this group in the
                    // probe. A multiline body has its own group and must not
                    // make a short lambda argument list break as a side effect.
                    // Mandatory following text (`trailing`, e.g. ` {`) is
                    // still charged against the width.
                    let probe = vec![Command {
                        indent: command.indent,
                        mode: Mode::Flat,
                        document: document.as_ref(),
                    }];
                    let width = self.options.max_line_width.saturating_sub(*trailing);
                    let mode = if self.fits_stack(width, probe) {
                        Mode::Flat
                    } else {
                        Mode::Break
                    };
                    commands.push(Command {
                        indent: command.indent,
                        mode,
                        document: document.as_ref(),
                    });
                }
                Doc::Break(document) => commands.push(Command {
                    indent: command.indent,
                    mode: Mode::Break,
                    document: document.as_ref(),
                }),
            }
        }
        self.output
    }

    fn newline(&mut self, indent: usize) {
        // A line comment owns the CR in CRLF. If a raw comment (or another
        // opaque atom) already ends in CR, reuse it instead of emitting a
        // second CR before the line feed.
        if self.output.ends_with('\r') && self.line_ending == "\r\n" {
            self.output.push('\n');
        } else {
            self.output.push_str(&self.line_ending);
        }
        self.pending_indent = Some(indent);
        self.column = 0;
    }

    /// Whether the next flat commands fit on the current physical line.
    /// A hard/breaking line ends the probe successfully. For a multiline raw
    /// literal, only its first line participates in the current width decision.
    fn fits_with(&self, width: usize, extra: Command, rest: &[Command]) -> bool {
        let mut probe = rest.to_vec();
        probe.push(extra);
        self.fits_stack(width, probe)
    }

    fn fits_stack(&self, width: usize, mut stack: Vec<Command>) -> bool {
        let pending_width = self
            .pending_indent
            .map(|indent| self.options.indent.repeat(indent).chars().count())
            .unwrap_or(0);
        let mut remaining = width as isize - self.column as isize - pending_width as isize;
        while let Some(command) = stack.pop() {
            match command.document {
                Doc::Nil => {}
                Doc::Text(value) => {
                    remaining -= value.chars().count() as isize;
                    if remaining < 0 {
                        return false;
                    }
                }
                Doc::Raw(value) => {
                    if let Some(newline) = value.find('\n') {
                        // A multiline literal ends the current physical line
                        // inside the atom. Only its first line participates in
                        // the current width decision; later lines are opaque.
                        remaining -= value[..newline].chars().count() as isize;
                        return remaining >= 0;
                    }
                    remaining -= value.chars().count() as isize;
                    if remaining < 0 {
                        return false;
                    }
                }
                Doc::Line => match command.mode {
                    Mode::Flat => {
                        remaining -= 1;
                        if remaining < 0 {
                            return false;
                        }
                    }
                    Mode::Break => return true,
                },
                Doc::SoftLine => match command.mode {
                    Mode::Flat => {}
                    Mode::Break => return true,
                },
                Doc::HardLine => return true,
                Doc::Concat(values) => {
                    for value in values.into_iter().rev() {
                        stack.push(Command {
                            indent: command.indent,
                            mode: command.mode,
                            document: value,
                        });
                    }
                }
                Doc::Nest(amount, document) => stack.push(Command {
                    indent: command.indent + amount,
                    mode: command.mode,
                    document: document.as_ref(),
                }),
                Doc::Group(document) | Doc::IndependentGroup(document, _) => stack.push(Command {
                    indent: command.indent,
                    mode: Mode::Flat,
                    document: document.as_ref(),
                }),
                Doc::Break(document) => stack.push(Command {
                    indent: command.indent,
                    mode: Mode::Break,
                    document: document.as_ref(),
                }),
            }
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Lossless source tokens
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Word,
    Literal,
    Comment,
    Punctuation,
    Semicolon,
}

#[derive(Debug, Clone)]
struct SourceToken {
    text: String,
    kind: TokenKind,
    start: usize,
    end: usize,
}

#[derive(Debug, Clone)]
struct Atom {
    start: usize,
    end: usize,
    kind: TokenKind,
    multiline_string: bool,
}

fn is_atomic(node: Node) -> bool {
    if node.child_count() == 0 {
        return true;
    }
    matches!(
        node.kind(),
        "comment"
            | "identifier"
            | "reference"
            | "stateful_reference"
            | "int_literal"
            | "float_literal"
            | "imaginary_literal"
            | "direction_literal"
            | "string_literal"
            | "multiline_string_literal"
            | "nil_literal"
    )
}

fn atom_kind(node: Node) -> TokenKind {
    match node.kind() {
        ";" => TokenKind::Semicolon,
        "comment" => TokenKind::Comment,
        "string_literal"
        | "multiline_string_literal"
        | "int_literal"
        | "float_literal"
        | "imaginary_literal"
        | "direction_literal"
        | "nil_literal" => TokenKind::Literal,
        "identifier" | "reference" | "stateful_reference" => TokenKind::Word,
        _ if node.child_count() == 0 && !node.is_named() => TokenKind::Punctuation,
        _ => TokenKind::Word,
    }
}

fn collect_atoms(node: Node, out: &mut Vec<Atom>) {
    if node.is_missing()
        || node.start_byte() == node.end_byte()
        || matches!(node.kind(), "\n" | "\r")
    {
        return;
    }
    if is_atomic(node) {
        out.push(Atom {
            start: node.start_byte(),
            end: node.end_byte(),
            kind: atom_kind(node),
            multiline_string: node.kind() == "multiline_string_literal",
        });
        return;
    }
    for index in 0..node.child_count() {
        if let Some(child) = node.child(index as u32) {
            collect_atoms(child, out);
        }
    }
}

/// Lex source while using CST atomic nodes as opaque slices. Hidden grammar
/// delimiters (notably statement newlines and semicolons) are picked up from
/// source gaps rather than relying on their presence in the CST.
fn lex_source(source: &str, tree: &tree_sitter::Tree) -> Vec<SourceToken> {
    let mut atoms = Vec::new();
    collect_atoms(tree.root_node(), &mut atoms);
    // The external multiline-string scanner may include horizontal whitespace
    // before the opening `[=[` in the node range. That whitespace is layout,
    // not literal content, so keep it out of the opaque atom.
    for atom in &mut atoms {
        if atom.multiline_string {
            while atom.start < atom.end
                && matches!(source.as_bytes()[atom.start], b' ' | b'\t' | b'\r')
            {
                atom.start += 1;
            }
        }
    }
    atoms.sort_by_key(|atom| atom.start);
    let mut tokens = Vec::new();
    let mut offset = 0usize;
    let mut atom_index = 0usize;
    while offset < source.len() {
        if atom_index < atoms.len() && atoms[atom_index].start == offset {
            let atom = &atoms[atom_index];
            if atom.end > offset && atom.end <= source.len() {
                tokens.push(SourceToken {
                    text: source[offset..atom.end].to_string(),
                    kind: atom.kind,
                    start: offset,
                    end: atom.end,
                });
                offset = atom.end;
                atom_index += 1;
                continue;
            }
        }
        let ch = source[offset..].chars().next().unwrap();
        if ch.is_whitespace() {
            offset += ch.len_utf8();
            continue;
        }
        if ch == '#' {
            let end = source[offset..]
                .find('\n')
                .map(|index| offset + index)
                .unwrap_or(source.len());
            tokens.push(SourceToken {
                text: source[offset..end].to_string(),
                kind: TokenKind::Comment,
                start: offset,
                end,
            });
            offset = end;
            continue;
        }
        if ch == '"' {
            let end = scan_quoted_string(source, offset);
            tokens.push(SourceToken {
                text: source[offset..end].to_string(),
                kind: TokenKind::Literal,
                start: offset,
                end,
            });
            offset = end;
            continue;
        }
        if ch.is_alphabetic() || ch == '_' {
            let end = scan_word(source, offset);
            tokens.push(SourceToken {
                text: source[offset..end].to_string(),
                kind: TokenKind::Word,
                start: offset,
                end,
            });
            offset = end;
            continue;
        }
        if ch.is_ascii_digit() {
            let end = scan_number(source, offset);
            tokens.push(SourceToken {
                text: source[offset..end].to_string(),
                kind: TokenKind::Literal,
                start: offset,
                end,
            });
            offset = end;
            continue;
        }
        let end = scan_operator(source, offset);
        let text = &source[offset..end];
        tokens.push(SourceToken {
            text: text.to_string(),
            kind: if text == ";" {
                TokenKind::Semicolon
            } else {
                TokenKind::Punctuation
            },
            start: offset,
            end,
        });
        offset = end;
    }
    tokens
}

fn scan_word(source: &str, start: usize) -> usize {
    let mut end = start;
    for (index, ch) in source[start..].char_indices() {
        if ch.is_alphanumeric() || ch == '_' || !ch.is_ascii() {
            end = start + index + ch.len_utf8();
        } else {
            break;
        }
    }
    end.max(
        start
            + source[start..]
                .chars()
                .next()
                .map(char::len_utf8)
                .unwrap_or(0),
    )
}

fn scan_number(source: &str, start: usize) -> usize {
    let bytes = source.as_bytes();
    let mut end = start;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end + 1 < bytes.len() && bytes[end] == b'.' && bytes[end + 1].is_ascii_digit() {
        end += 1;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
    }
    while end < bytes.len() && (bytes[end].is_ascii_alphabetic() || bytes[end] == b'_') {
        end += 1;
    }
    end
}

fn scan_operator(source: &str, start: usize) -> usize {
    const OPERATORS: &[&str] = &[
        "...", "==", "!=", "<=", ">=", "..", "//", "->", ".=", "&&", "||",
    ];
    for operator in OPERATORS {
        if source[start..].starts_with(operator) {
            return start + operator.len();
        }
    }
    start
        + source[start..]
            .chars()
            .next()
            .map(char::len_utf8)
            .unwrap_or(0)
}

fn scan_quoted_string(source: &str, start: usize) -> usize {
    let mut offset = start + 1;
    while offset < source.len() {
        let ch = source[offset..].chars().next().unwrap();
        if ch == '%' {
            offset += ch.len_utf8();
            if offset < source.len() {
                offset += source[offset..].chars().next().unwrap().len_utf8();
            }
            continue;
        }
        offset += ch.len_utf8();
        if ch == '"' {
            break;
        }
    }
    offset
}

/// CST shape manifest used by the candidate gate. Strings and comments are
/// opaque atomic slices; other composite nodes retain their kind and nesting
/// so whitespace edits cannot silently change the parsed structure.
fn lexical_manifest_with_tree(tree: &tree_sitter::Tree, source: &str) -> Vec<String> {
    let mut result = Vec::new();
    collect_cst_manifest(tree.root_node(), source, &mut result);
    result
}

fn collect_cst_manifest(node: Node, source: &str, out: &mut Vec<String>) {
    if matches!(
        node.kind(),
        "comment" | "string_literal" | "multiline_string_literal"
    ) {
        if let Ok(text) = node.utf8_text(source.as_bytes()) {
            let text = if node.kind() == "multiline_string_literal" {
                // The external scanner can include layout whitespace before
                // the opener in this node's range.
                text.find('[').map(|start| &text[start..]).unwrap_or(text)
            } else {
                text
            };
            out.push(format!("atomic:{}:{text}", node.kind()));
        }
        return;
    }
    if node.child_count() == 0 {
        if let Ok(text) = node.utf8_text(source.as_bytes()) {
            if !text.trim().is_empty() && text != ";" {
                out.push(format!("leaf:{}:{text}", node.kind()));
            }
        }
        return;
    }
    out.push(format!("open:{}", node.kind()));
    for index in 0..node.child_count() {
        if let Some(child) = node.child(index as u32) {
            collect_cst_manifest(child, source, out);
        }
    }
    out.push(format!("close:{}", node.kind()));
}

/// Character-level manifest for tokens which hidden grammar rules do not
/// expose in the CST. Whitespace and statement semicolons are ignored, but
/// strings, multiline strings, and comments remain exact opaque slices.
fn character_manifest(source: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut offset = 0usize;
    while offset < source.len() {
        let ch = source[offset..].chars().next().unwrap();
        if ch.is_whitespace() {
            offset += ch.len_utf8();
            continue;
        }
        if ch == '#' {
            let end = source[offset..]
                .find('\n')
                .map(|index| offset + index)
                .unwrap_or(source.len());
            result.push(source[offset..end].to_string());
            offset = end;
            continue;
        }
        // Semicolons and newlines are interchangeable statement delimiters
        // in Monocurl. The formatter canonicalizes them to newlines.
        if ch == ';' {
            offset += 1;
            continue;
        }
        if ch == '"' {
            let end = scan_quoted_string(source, offset);
            result.push(source[offset..end].to_string());
            offset = end;
            continue;
        }
        if ch == '[' {
            if let Some(end) = scan_multiline_string(source, offset) {
                result.push(source[offset..end].to_string());
                offset = end;
                continue;
            }
        }
        if ch.is_alphabetic() || ch == '_' || !ch.is_ascii() {
            let end = scan_word(source, offset);
            result.push(source[offset..end].to_string());
            offset = end;
            continue;
        }
        if ch.is_ascii_digit() {
            let end = scan_number(source, offset);
            result.push(source[offset..end].to_string());
            offset = end;
            continue;
        }
        if is_operator_char(ch) {
            result.push(ch.to_string());
            offset += ch.len_utf8();
            continue;
        }
        result.push(ch.to_string());
        offset += ch.len_utf8();
    }
    result
}

fn is_operator_char(ch: char) -> bool {
    matches!(
        ch,
        '+' | '-' | '*' | '/' | '^' | '=' | '<' | '>' | '!' | '&' | '|' | '.' | ':'
    )
}

fn scan_multiline_string(source: &str, start: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    if bytes.get(start) != Some(&b'[') {
        return None;
    }
    let mut cursor = start + 1;
    let mut level = 0usize;
    while bytes.get(cursor) == Some(&b'=') {
        level += 1;
        cursor += 1;
    }
    if level == 0 || bytes.get(cursor) != Some(&b'[') {
        return None;
    }
    cursor += 1;
    while cursor + level + 1 < source.len() {
        if bytes[cursor] == b']' {
            let mut close = cursor + 1;
            let mut close_level = 0usize;
            while bytes.get(close) == Some(&b'=') {
                close_level += 1;
                close += 1;
            }
            if close_level == level && bytes.get(close) == Some(&b']') {
                return Some(close + 1);
            }
        }
        cursor += source[cursor..]
            .chars()
            .next()
            .map(char::len_utf8)
            .unwrap_or(1);
    }
    None
}

// ---------------------------------------------------------------------------
// CST-directed formatter
// ---------------------------------------------------------------------------

fn collect_structural_ranges(node: Node, out: &mut HashSet<(usize, usize)>) -> bool {
    let mut contains = matches!(node.kind(), "block" | "anim")
        || (node.kind() == "lambda"
            && Formatter::field(node, "body").is_some_and(|body| body.kind() == "statement_group"));
    for index in 0..node.child_count() {
        if let Some(child) = node.child(index as u32) {
            contains |= collect_structural_ranges(child, out);
        }
    }
    if contains {
        out.insert((node.start_byte(), node.end_byte()));
    }
    contains
}

struct Formatter<'a> {
    source: &'a str,
    tokens: Vec<SourceToken>,
    comments: Vec<(usize, usize)>,
    structural: HashSet<(usize, usize)>,
    /// Byte ranges whose original source must be emitted verbatim.  These
    /// come from actionable `fmt::skip` directives and include the directive
    /// comment itself.
    skip_ranges: Vec<(usize, usize)>,
    /// Byte offset of each line start, precomputed once so `line_at`
    /// is a binary search instead of rescanning the source prefix.
    line_starts: Vec<usize>,
}

impl<'a> Formatter<'a> {
    fn format_node_ctx(&self, node: Node, nest_amount: usize) -> Doc {
        let document = self.format_node_inner(node);
        // Lambdas and parenthesized expressions own their multiline
        // indentation. Wrapping them again would indent their bodies and
        // closing delimiters one level too far.
        if nest_amount == 0
            || matches!(
                node.kind(),
                "lambda" | "operator" | "parenthesized" | "block" | "anim" | "statement_group"
            )
            || (matches!(node.kind(), "call" | "list" | "map")
                && self.contains_structural_expression(node))
        {
            document
        } else {
            nest(nest_amount, document)
        }
    }

    fn raw_node(&self, node: Node) -> Doc {
        let text = node.utf8_text(self.source.as_bytes()).unwrap_or("");
        if node.kind() == "multiline_string_literal" {
            if let Some(start) = text.find('[') {
                return raw(&text[start..]);
            }
        }
        raw(text)
    }

    fn has_comment_in_range(&self, start: usize, end: usize) -> bool {
        let index = self
            .comments
            .partition_point(|(_, comment_end)| *comment_end <= start);
        self.comments
            .get(index)
            .is_some_and(|(comment_start, _)| *comment_start < end)
    }

    fn has_comment(&self, node: Node) -> bool {
        self.has_comment_in_range(node.start_byte(), node.end_byte())
    }

    fn has_direct_comment(&self, node: Node) -> bool {
        Self::children(node)
            .into_iter()
            .any(|child| child.kind() == "comment")
    }

    fn contains_structural_expression(&self, node: Node) -> bool {
        self.structural
            .contains(&(node.start_byte(), node.end_byte()))
    }

    fn format_node_inner(&self, node: Node) -> Doc {
        if self
            .skip_ranges
            .iter()
            .any(|(start, end)| node.start_byte() >= *start && node.end_byte() <= *end)
        {
            return raw(&self.source[node.start_byte()..node.end_byte()]);
        }
        if is_atomic(node) {
            return self.raw_node(node);
        }
        match node.kind() {
            "source_file" => self.format_items(node, false),
            "statement_group" => self.format_statement_group(node),
            "slide_section" => self.format_slide(node),
            "if_statement" => self.format_if(node),
            "for_statement" => self.format_for(node),
            "while_statement" => self.format_while(node),
            "let_binding" | "var_binding" | "mesh_binding" | "param_binding" => {
                self.format_binding(node)
            }
            "print_statement" | "play_statement" => self.format_print_like(node),
            "return_statement" => self.format_return(node),
            "dot_statement" => self.format_dot(node),
            "assignment" => self.format_assignment(node, 0),
            "binary" => self.format_binary(node, 0),
            "unary" => self.format_unary(node),
            "operator_call" => self.format_operator_chain(node, 0),
            "call" => self.format_call(node, 0),
            "lambda" => self.format_lambda(node),
            "operator" => self.format_operator(node),
            "list" | "map" => self.format_delimited_node(node, 0),
            "map_entry" => self.format_map_entry(node),
            "parenthesized" => self.format_parenthesized(node),
            "argument_list" => self.format_argument_list(node, 0),
            "argument" => self.format_argument(node),
            "subscript" => self.format_subscript(node, 0),
            "access" => self.format_access(node, 0),
            "block" | "anim" => self.format_block_like(node),
            "list_pattern" => self.format_delimited_node(node, 0),
            _ => self.format_generic(node.start_byte(), node.end_byte(), 0),
        }
    }

    fn format_node(&self, node: Node) -> Doc {
        self.format_node_inner(node)
    }

    fn format_statement(&self, node: Node) -> Doc {
        if matches!(
            node.kind(),
            "let_binding"
                | "var_binding"
                | "mesh_binding"
                | "param_binding"
                | "print_statement"
                | "play_statement"
                | "return_statement"
                | "dot_statement"
                | "if_statement"
                | "for_statement"
                | "while_statement"
                | "statement_group"
                | "slide_section"
                | "import_statement"
                | "block"
                | "anim"
                | "lambda"
                | "break_statement"
                | "continue_statement"
                | "comment"
        ) {
            self.format_node(node)
        } else {
            // Expression statements own one continuation indentation level.
            // Nested expressions receive zero from their parent constructs.
            self.format_node_ctx(node, 1)
        }
    }

    fn children(node: Node) -> Vec<Node> {
        (0..node.child_count())
            .filter_map(|index| node.child(index as u32))
            .collect()
    }

    fn field<'tree>(node: Node<'tree>, name: &str) -> Option<Node<'tree>> {
        (0..node.child_count()).find_map(|index| {
            let child = node.child(index as u32)?;
            (node.field_name_for_child(index as u32) == Some(name)).then_some(child)
        })
    }

    fn child_kind<'tree>(node: Node<'tree>, kind: &str) -> Option<Node<'tree>> {
        Self::children(node)
            .into_iter()
            .find(|child| child.kind() == kind)
    }

    fn format_items(&self, node: Node, _braced: bool) -> Doc {
        let items: Vec<Node> = Self::children(node)
            .into_iter()
            .filter(|child| !matches!(child.kind(), "{" | "}" | ";" | "\n" | "(" | ")" | "[" | "]"))
            .collect();
        self.format_item_sequence(&items)
    }

    fn format_item_sequence(&self, items: &[Node]) -> Doc {
        if items.is_empty() {
            return Doc::Nil;
        }
        let mut docs = Vec::new();
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                docs.push(self.item_separator(items[index - 1], *item));
            }
            docs.push(if item.kind() == "comment" {
                raw(item.utf8_text(self.source.as_bytes()).unwrap_or(""))
            } else {
                self.format_statement(*item)
            });
        }
        concat(docs)
    }

    fn item_separator(&self, previous: Node, next: Node) -> Doc {
        let previous_end = previous.end_byte();
        let next_start = next.start_byte();
        let gap = self.source.get(previous_end..next_start).unwrap_or("");
        let previous_line = self.line_at(previous_end);
        let next_line = self.line_at(next_start);
        if next.kind() == "comment" && previous_line == next_line {
            return text(" ");
        }
        let newlines = gap.matches('\n').count();
        if newlines >= 2 {
            return concat([Doc::HardLine, Doc::HardLine]);
        }
        if previous.kind() == "comment" {
            return Doc::HardLine;
        }
        if newlines == 1 || gap.contains(';') {
            Doc::HardLine
        } else {
            text(" ")
        }
    }

    fn line_at(&self, offset: usize) -> usize {
        // Number of '\n' before `offset` == (line starts <= offset) - 1.
        self.line_starts
            .partition_point(|&s| s <= offset)
            .saturating_sub(1)
    }

    fn format_statement_group(&self, node: Node) -> Doc {
        let braced = Self::child_kind(node, "{").is_some();
        if !braced {
            return self.format_items(node, false);
        }
        let items: Vec<Node> = Self::children(node)
            .into_iter()
            .filter(|child| !matches!(child.kind(), "{" | "}" | ";" | "\n"))
            .collect();
        let body = self.format_item_sequence(&items);
        if items.is_empty() {
            return concat([text("{"), Doc::HardLine, text("}")]);
        }
        concat([
            text("{"),
            nest(1, concat([Doc::HardLine, body])),
            Doc::HardLine,
            text("}"),
        ])
    }

    fn format_slide(&self, node: Node) -> Doc {
        let body = Self::field(node, "body");
        let direct_comments: Vec<Node> = Self::children(node)
            .into_iter()
            .filter(|child| child.kind() == "comment")
            .collect();
        if direct_comments
            .iter()
            .any(|comment| body.is_some_and(|body| comment.start_byte() > body.start_byte()))
        {
            return self.raw_node(node);
        }

        let mut docs = vec![text("slide")];
        let mut previous_end = Self::child_kind(node, "slide")
            .map(|keyword| keyword.end_byte())
            .unwrap_or(node.start_byte());
        if let Some(name) = Self::field(node, "name") {
            docs.push(text(" "));
            docs.push(self.raw_node(name));
            previous_end = name.end_byte();
        }
        for comment in direct_comments {
            if comment.end_byte() < previous_end {
                return self.raw_node(node);
            }
            let same_line = self.line_at(previous_end) == self.line_at(comment.start_byte());
            let gap = self
                .source
                .get(previous_end..comment.start_byte())
                .unwrap_or("");
            let newlines = gap.matches('\n').count();
            let separator = if same_line {
                text(" ")
            } else if newlines >= 2 {
                concat([Doc::HardLine, Doc::HardLine])
            } else {
                Doc::HardLine
            };
            docs.push(nest(1, concat([separator, self.raw_node(comment)])));
            previous_end = comment.end_byte();
        }
        if let Some(body) = body {
            let items: Vec<Node> = Self::children(body)
                .into_iter()
                .filter(|child| !matches!(child.kind(), "{" | "}" | ";" | "\n"))
                .collect();
            if !items.is_empty() {
                let body_gap = self
                    .source
                    .get(previous_end..items[0].start_byte())
                    .unwrap_or("");
                let body_separator = if body_gap.matches('\n').count() >= 2 {
                    concat([Doc::HardLine, Doc::HardLine])
                } else {
                    Doc::HardLine
                };
                docs.push(nest(
                    1,
                    concat([body_separator, self.format_item_sequence(&items)]),
                ));
            }
        }
        concat(docs)
    }

    fn format_binding(&self, node: Node) -> Doc {
        let keyword = Self::children(node)
            .into_iter()
            .find(|child| matches!(child.kind(), "let" | "var" | "mesh" | "param"))
            .and_then(|child| child.utf8_text(self.source.as_bytes()).ok())
            .unwrap_or("let");
        let name = Self::field(node, "name");
        let value = Self::field(node, "value");
        let mut docs = vec![text(keyword), text(" ")];
        if let Some(name) = name {
            docs.push(self.format_node(name));
        }
        docs.push(text(" ="));
        if let Some(value) = value {
            let value_doc = self.format_node_ctx(value, 1);
            if node.kind() == "param_binding" {
                docs.push(text(" "));
                docs.push(value_doc);
            } else {
                docs.push(group(concat([nest(1, Doc::Line), value_doc])));
            }
        }
        concat(docs)
    }

    fn format_print_like(&self, node: Node) -> Doc {
        let keyword = Self::children(node)
            .into_iter()
            .find(|child| matches!(child.kind(), "print" | "play"))
            .and_then(|child| child.utf8_text(self.source.as_bytes()).ok())
            .unwrap_or("print");
        let mut docs = vec![text(keyword), text(" ")];
        if let Some(value) = Self::field(node, "value") {
            docs.push(self.format_node_ctx(value, 1));
        }
        concat(docs)
    }

    fn format_return(&self, node: Node) -> Doc {
        let mut docs = vec![text("return")];
        if let Some(value) = Self::field(node, "value") {
            docs.push(group(concat([
                nest(1, Doc::Line),
                self.format_node_ctx(value, 1),
            ])));
        }
        concat(docs)
    }

    fn format_dot(&self, node: Node) -> Doc {
        let mut docs = vec![text(".")];
        if let Some(value) = Self::field(node, "value") {
            docs.push(group(concat([
                nest(1, Doc::Line),
                self.format_node_ctx(value, 1),
            ])));
        }
        concat(docs)
    }

    fn format_if(&self, node: Node) -> Doc {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum PartKind {
            If,
            Condition,
            Consequence,
            Else,
            Alternative,
            Comment,
        }
        let mut parts = Vec::new();
        for index in 0..node.child_count() {
            let Some(child) = node.child(index as u32) else {
                continue;
            };
            let field = node.field_name_for_child(index as u32);
            let kind = match child.kind() {
                "if" => PartKind::If,
                "else" => PartKind::Else,
                "comment" => PartKind::Comment,
                _ if field == Some("condition") => PartKind::Condition,
                _ if field == Some("consequence") => PartKind::Consequence,
                _ if field == Some("alternative") => PartKind::Alternative,
                _ => continue,
            };
            parts.push((child, kind));
        }
        if parts.is_empty() {
            return self.format_generic(node.start_byte(), node.end_byte(), 0);
        }
        let mut docs = Vec::new();
        for (index, (part, kind)) in parts.iter().enumerate() {
            if index > 0 {
                let (previous, previous_kind) = parts[index - 1];
                let gap = self
                    .source
                    .get(previous.end_byte()..part.start_byte())
                    .unwrap_or("");
                let same_line =
                    self.line_at(previous.end_byte()) == self.line_at(part.start_byte());
                let newlines = gap.matches('\n').count();
                if newlines >= 2
                    && (*kind == PartKind::Comment || previous_kind == PartKind::Comment)
                {
                    docs.push(concat([Doc::HardLine, Doc::HardLine]));
                } else if *kind == PartKind::Comment {
                    docs.push(if same_line { text(" ") } else { Doc::HardLine });
                } else if previous_kind == PartKind::Comment {
                    docs.push(Doc::HardLine);
                } else if *kind == PartKind::Else
                    || matches!(
                        previous_kind,
                        PartKind::If | PartKind::Condition | PartKind::Else
                    )
                {
                    docs.push(text(" "));
                } else if gap.contains('\n') {
                    docs.push(Doc::HardLine);
                } else {
                    docs.push(text(" "));
                }
            }
            match kind {
                PartKind::If | PartKind::Else | PartKind::Comment => {
                    docs.push(self.raw_node(*part))
                }
                PartKind::Condition => {
                    docs.push(self.delimited("(", self.format_node_ctx(*part, 0), ")", false))
                }
                PartKind::Consequence | PartKind::Alternative => {
                    docs.push(self.format_node(*part));
                }
            }
        }
        concat(docs)
    }

    fn format_for(&self, node: Node) -> Doc {
        self.format_loop_header(node, "for")
    }

    fn format_while(&self, node: Node) -> Doc {
        self.format_loop_header(node, "while")
    }

    fn format_loop_header(&self, node: Node, keyword: &str) -> Doc {
        if self.has_direct_comment(node) {
            return self.raw_node(node);
        }
        let mut docs = vec![text(keyword), text(" (")];
        if node.kind() == "for_statement" {
            if let Some(pattern) = Self::field(node, "pattern") {
                docs.push(self.format_node_ctx(pattern, 0));
            }
            docs.push(text(" in "));
            if let Some(iterable) = Self::field(node, "iterable") {
                docs.push(self.format_node_ctx(iterable, 0));
            }
        } else if let Some(condition) = Self::field(node, "condition") {
            docs.push(self.format_node_ctx(condition, 0));
        }
        docs.push(text(")"));
        if let Some(body) = Self::field(node, "body") {
            docs.push(text(" "));
            docs.push(self.format_node(body));
        }
        concat(docs)
    }

    fn format_assignment(&self, node: Node, _chain_indent: usize) -> Doc {
        if self.has_comment(node) {
            return self.raw_node(node);
        }
        let left = Self::field(node, "left");
        let operator = Self::field(node, "operator");
        let right = Self::field(node, "right");
        let mut docs = Vec::new();
        if let Some(left) = left {
            docs.push(self.format_node_ctx(left, 0));
        }
        if let Some(operator) = operator {
            docs.push(text(" "));
            docs.push(raw(operator
                .utf8_text(self.source.as_bytes())
                .unwrap_or("")));
        }
        if let Some(right) = right {
            docs.push(group(concat([
                nest(1, Doc::Line),
                self.format_node_ctx(right, 1),
            ])));
        }
        concat(docs)
    }

    fn format_unary(&self, node: Node) -> Doc {
        if self.has_comment(node) {
            return self.raw_node(node);
        }
        let (Some(operator), Some(argument)) =
            (Self::field(node, "operator"), Self::field(node, "argument"))
        else {
            return self.format_generic(node.start_byte(), node.end_byte(), 0);
        };
        let operator_text = operator.utf8_text(self.source.as_bytes()).unwrap_or("");
        // `not` needs a space in flat mode. Unary minus must remain attached
        // to its operand, but the revised grammar permits a soft line break.
        let separator = if operator_text == "not" {
            Doc::Line
        } else {
            Doc::SoftLine
        };
        group(concat([
            raw(operator_text),
            separator,
            self.format_node_ctx(argument, 0),
        ]))
    }

    fn format_binary(&self, node: Node, _chain_indent: usize) -> Doc {
        if self.has_comment(node) {
            return self.raw_node(node);
        }
        enum Part<'tree> {
            Operand(Node<'tree>),
            Operator(Node<'tree>, bool),
        }
        fn flatten_with_source<'tree>(
            formatter: &Formatter<'_>,
            node: Node<'tree>,
            parts: &mut Vec<Part<'tree>>,
        ) {
            let left = Formatter::field(node, "left");
            let operator = Formatter::field(node, "operator");
            let right = Formatter::field(node, "right");
            if let (Some(left), Some(operator), Some(right)) = (left, operator, right) {
                flatten_with_source(formatter, left, parts);
                let op_text = formatter
                    .source
                    .get(operator.start_byte()..operator.end_byte())
                    .unwrap_or("");
                parts.push(Part::Operator(operator, break_after_operator(op_text)));
                flatten_with_source(formatter, right, parts);
            } else {
                parts.push(Part::Operand(node));
            }
        }
        let mut parts = Vec::new();
        flatten_with_source(self, node, &mut parts);
        let mut docs = Vec::new();
        for part in parts {
            match part {
                Part::Operand(operand) => docs.push(self.format_node_ctx(operand, 0)),
                Part::Operator(operator, can_break) => {
                    docs.push(text(" "));
                    docs.push(raw(operator
                        .utf8_text(self.source.as_bytes())
                        .unwrap_or("")));
                    if can_break {
                        docs.push(Doc::Line);
                    } else {
                        docs.push(text(" "));
                    }
                }
            }
        }
        group(concat(docs))
    }

    fn format_operator_chain(&self, node: Node, _chain_indent: usize) -> Doc {
        let mut frames = Vec::new();
        let mut current = Some(node);
        while let Some(frame) = current {
            if frame.kind() != "operator_call" {
                frames.push(Frame::Target(frame));
                break;
            }
            frames.push(Frame::Operator(frame));
            current = Self::field(frame, "target");
        }
        // The CST is right-nested; source order is outer-to-inner, which is
        // also the order in which the frames were collected.
        let mut docs = Vec::new();
        for (index, frame) in frames.iter().enumerate() {
            if index > 0 {
                docs.push(Doc::Line);
            }
            match frame {
                Frame::Operator(operator) => docs.push(self.format_operator_call(*operator)),
                Frame::Target(target) => docs.push(self.format_node_ctx(*target, 0)),
            }
        }
        group(concat(docs))
    }

    fn format_operator_call(&self, node: Node) -> Doc {
        if self.has_direct_comment(node)
            || Self::field(node, "arguments")
                .is_some_and(|arguments| self.has_direct_comment(arguments))
        {
            return self.raw_node(node);
        }
        let operator = Self::field(node, "operator");
        let arguments = Self::field(node, "arguments");
        let mut docs = Vec::new();
        if let Some(operator) = operator {
            docs.push(self.format_node_ctx(operator, 0));
        }
        docs.push(text("{"));
        if let Some(arguments) = arguments {
            let args = self.format_argument_list_ctx(arguments, 0, true);
            if !matches!(args, Doc::Nil) {
                docs.push(nest(1, concat([Doc::SoftLine, args])));
            }
        }
        docs.push(text("}"));
        group(concat(docs))
    }

    fn format_call(&self, node: Node, _chain_indent: usize) -> Doc {
        if self.has_direct_comment(node)
            || Self::field(node, "arguments")
                .is_some_and(|arguments| self.has_direct_comment(arguments))
        {
            return self.raw_node(node);
        }
        let function = Self::field(node, "function");
        let arguments = Self::field(node, "arguments");
        let mut docs = Vec::new();
        if Self::children(node)
            .into_iter()
            .any(|child| matches!(child.kind(), "native_marker" | "__monocurl__native__"))
        {
            docs.push(text("__monocurl__native__"));
            docs.push(text(" "));
        }
        if let Some(function) = function {
            docs.push(self.format_node_ctx(function, 0));
        }
        if let Some(arguments) = arguments {
            let args = self.format_argument_list_ctx(arguments, 0, false);
            let multiline = self.contains_structural_expression(node);
            docs.push(self.delimited("(", args, ")", multiline));
        } else {
            docs.push(text("()"));
        }
        concat(docs)
    }

    fn format_lambda(&self, node: Node) -> Doc {
        if self.has_direct_comment(node)
            || Self::field(node, "arguments")
                .is_some_and(|arguments| self.has_direct_comment(arguments))
        {
            return self.raw_node(node);
        }
        let arguments = Self::field(node, "arguments");
        let body = Self::field(node, "body");
        // A block body appends a mandatory ` {` after the arguments; the
        // independent arguments probe must charge for it or the first
        // line can exceed the width by exactly those two columns.
        let trailing_width = if body.is_some_and(|b| b.kind() == "statement_group") {
            2
        } else {
            0
        };
        let mut docs = Vec::new();
        if let Some(arguments) = arguments {
            docs.push(self.format_lambda_arguments(arguments, trailing_width));
        }
        if let Some(body) = body {
            if body.kind() == "statement_group" {
                docs.push(text(" "));
                docs.push(self.format_node(body));
            } else {
                docs.push(group(concat([
                    nest(1, Doc::Line),
                    self.format_node_ctx(body, 1),
                ])));
            }
        }
        concat(docs)
    }

    fn format_lambda_arguments(&self, node: Node, trailing_width: usize) -> Doc {
        let children = Self::children(node);
        let bars: Vec<Node> = children
            .iter()
            .copied()
            .filter(|child| child.kind() == "|")
            .collect();
        let Some(open) = bars.first().copied() else {
            return self.format_generic(node.start_byte(), node.end_byte(), 0);
        };
        let close = bars.last().copied().unwrap_or(open);
        let args: Vec<Node> = children
            .into_iter()
            .filter(|child| child.kind() == "argument")
            .collect();
        let inner = self.format_argument_sequence(&args);
        self.delimited_raw_independent(open, inner, close, trailing_width)
    }

    fn format_operator(&self, node: Node) -> Doc {
        let lambda = Self::children(node)
            .into_iter()
            .find(|child| child.kind() == "lambda");
        let mut docs = vec![text("operator")];
        if let Some(lambda) = lambda {
            docs.push(text(" "));
            docs.push(self.format_node(lambda));
        }
        concat(docs)
    }

    fn format_delimited_node(&self, node: Node, _chain_indent: usize) -> Doc {
        if self.has_direct_comment(node)
            || (node.kind() == "map"
                && Self::children(node)
                    .into_iter()
                    .any(|child| child.kind() == "->"))
        {
            return self.raw_node(node);
        }
        let children = Self::children(node);
        let open = children
            .iter()
            .copied()
            .find(|child| matches!(child.kind(), "[" | "{"));
        let close = children
            .iter()
            .copied()
            .find(|child| matches!(child.kind(), "]" | "}"));
        let (Some(open), Some(close)) = (open, close) else {
            return self.format_generic(node.start_byte(), node.end_byte(), 0);
        };
        let values: Vec<Node> = children
            .into_iter()
            .filter(|child| {
                !matches!(
                    child.kind(),
                    "[" | "]" | "{" | "}" | "," | ";" | "\n" | "->"
                )
            })
            .collect();
        let inner = self.format_argument_sequence(&values);
        let multiline = self.contains_structural_expression(node);
        self.delimited_raw(open, inner, close, multiline)
    }

    fn format_map_entry(&self, node: Node) -> Doc {
        let key = Self::field(node, "key");
        let value = Self::field(node, "value");
        let mut docs = Vec::new();
        if let Some(key) = key {
            docs.push(self.format_node_ctx(key, 0));
        }
        docs.push(text(" ->"));
        if let Some(value) = value {
            docs.push(group(concat([
                nest(1, Doc::Line),
                self.format_node_ctx(value, 1),
            ])));
        }
        concat(docs)
    }

    fn format_parenthesized(&self, node: Node) -> Doc {
        if self.has_direct_comment(node) {
            return self.raw_node(node);
        }
        let children = Self::children(node);
        let open = Self::child_kind(node, "(");
        let close = Self::child_kind(node, ")");
        let inner = children
            .into_iter()
            .find(|child| !matches!(child.kind(), "(" | ")" | "," | ";" | "\n" | "comment"));
        let (Some(open), Some(close), Some(inner)) = (open, close, inner) else {
            return self.format_generic(node.start_byte(), node.end_byte(), 0);
        };
        let multiline = self.source[open.start_byte()..close.end_byte()].contains('\n')
            || self.contains_structural_expression(node);
        self.delimited_raw(open, self.format_node_ctx(inner, 0), close, multiline)
    }

    fn format_argument_list(&self, node: Node, chain_indent: usize) -> Doc {
        self.format_argument_list_ctx(node, chain_indent, false)
    }

    fn format_argument_list_ctx(
        &self,
        node: Node,
        chain_indent: usize,
        operator_braces: bool,
    ) -> Doc {
        let _ = operator_braces;
        let args: Vec<Node> = Self::children(node)
            .into_iter()
            .filter(|child| child.kind() == "argument")
            .collect();
        if args.is_empty() {
            return self.format_generic(node.start_byte(), node.end_byte(), chain_indent);
        }
        self.format_argument_sequence(&args)
    }

    fn format_argument_sequence(&self, args: &[Node]) -> Doc {
        if args.is_empty() {
            return Doc::Nil;
        }
        let mut docs = Vec::new();
        for (index, arg) in args.iter().enumerate() {
            if index > 0 {
                docs.push(text(","));
                docs.push(Doc::Line);
            }
            docs.push(self.format_node_ctx(*arg, 0));
        }
        concat(docs)
    }

    fn format_argument(&self, node: Node) -> Doc {
        if self.has_direct_comment(node) {
            return self.raw_node(node);
        }
        // Declaration arguments use `name`/`default`; call arguments use
        // `label`/`value` (or just `value` for a positional argument).
        if let Some(name) = Self::field(node, "name") {
            let mut docs = Vec::new();
            if Self::field(node, "ref").is_some() {
                docs.push(text("&"));
            }
            docs.push(self.format_node_ctx(name, 0));
            if let Some(default) = Self::field(node, "default") {
                docs.push(text(" ="));
                docs.push(group(concat([
                    nest(1, Doc::Line),
                    self.format_node_ctx(default, 1),
                ])));
            }
            return concat(docs);
        }
        let label = Self::field(node, "label");
        let value = Self::field(node, "value");
        let mut docs = Vec::new();
        if let Some(label) = label {
            docs.push(self.format_node_ctx(label, 0));
            docs.push(text(":"));
            if let Some(value) = value {
                docs.push(group(concat([
                    nest(1, Doc::Line),
                    self.format_node_ctx(value, 1),
                ])));
            }
        } else if let Some(value) = value {
            docs.push(self.format_node_ctx(value, 0));
        }
        concat(docs)
    }

    fn format_subscript(&self, node: Node, _chain_indent: usize) -> Doc {
        if self.has_direct_comment(node) {
            return self.raw_node(node);
        }
        let value = Self::field(node, "value");
        let index = Self::field(node, "index");
        let mut docs = Vec::new();
        if let Some(value) = value {
            docs.push(self.format_node_ctx(value, 0));
        }
        if let Some(index) = index {
            docs.push(self.delimited("[", self.format_node_ctx(index, 0), "]", false));
        } else {
            docs.push(text("[]"));
        }
        concat(docs)
    }

    fn format_access(&self, node: Node, _chain_indent: usize) -> Doc {
        if self.has_direct_comment(node) {
            return self.raw_node(node);
        }
        let value = Self::field(node, "value");
        let attribute = Self::field(node, "attribute");
        let mut docs = Vec::new();
        if let Some(value) = value {
            docs.push(self.format_node_ctx(value, 0));
        }
        docs.push(text("."));
        if let Some(attribute) = attribute {
            docs.push(self.format_node_ctx(attribute, 0));
        }
        concat(docs)
    }

    fn format_block_like(&self, node: Node) -> Doc {
        if self.has_direct_comment(node) {
            return self.raw_node(node);
        }
        let keyword = Self::children(node)
            .into_iter()
            .find(|child| matches!(child.kind(), "block" | "anim"))
            .and_then(|child| child.utf8_text(self.source.as_bytes()).ok())
            .unwrap_or("block");
        let mut docs = vec![text(keyword)];
        if let Some(body) = Self::field(node, "body") {
            docs.push(text(" "));
            docs.push(self.format_node(body));
        }
        concat(docs)
    }

    fn delimited(&self, open: &str, inner: Doc, close: &str, force_multiline: bool) -> Doc {
        self.delimited_raw_tokens(open, inner, close, force_multiline)
    }

    fn delimited_raw(&self, open: Node, inner: Doc, close: Node, force_multiline: bool) -> Doc {
        self.delimited_raw_impl(open, inner, close, force_multiline, usize::MAX)
    }

    fn delimited_raw_independent(
        &self,
        open: Node,
        inner: Doc,
        close: Node,
        trailing_width: usize,
    ) -> Doc {
        self.delimited_raw_impl(open, inner, close, false, trailing_width)
    }

    fn delimited_raw_impl(
        &self,
        open: Node,
        inner: Doc,
        close: Node,
        force_multiline: bool,
        trailing_width: usize,
    ) -> Doc {
        let open_text = open.utf8_text(self.source.as_bytes()).unwrap_or("(");
        let close_text = close.utf8_text(self.source.as_bytes()).unwrap_or(")");
        let make_group = |document: Doc| {
            // Regular groups pass trailing_width = usize::MAX sentinel
            // via delimited_raw; independent groups carry theirs here.
            if trailing_width == usize::MAX {
                group(document)
            } else {
                independent_group(document, trailing_width)
            }
        };
        if matches!(open_text, "{") && matches!(close_text, "}") {
            // Operator-call braces do not permit a newline immediately before
            // `}`. Statement groups are handled separately above.
            if matches!(inner, Doc::Nil) {
                return concat([text(open_text), text(close_text)]);
            }
            return make_group(concat([
                text(open_text),
                nest(1, concat([Doc::SoftLine, inner])),
                text(close_text),
            ]));
        }
        let line = if force_multiline {
            Doc::HardLine
        } else {
            Doc::SoftLine
        };
        if matches!(inner, Doc::Nil) {
            return concat([text(open_text), text(close_text)]);
        }
        let document = concat([
            text(open_text),
            nest(1, concat([line.clone(), inner])),
            line,
            text(close_text),
        ]);
        if force_multiline {
            Doc::Break(Box::new(document))
        } else {
            make_group(document)
        }
    }

    /// Generic fallback for valid wrapper nodes whose concrete layout is not
    /// special-cased. It still uses opaque source atoms and only emits breaks
    /// at delimiters, commas, and grammar-legal operators.
    fn format_generic(&self, start: usize, end: usize, chain_indent: usize) -> Doc {
        if self.has_comment_in_range(start, end) {
            return raw(&self.source[start..end]);
        }
        // Tokens are in source order; slice the overlapping range by
        // binary search and borrow the tokens instead of cloning
        // their text out of a whole-document scan.
        let lo = self.tokens.partition_point(|t| t.end <= start);
        let hi = self.tokens.partition_point(|t| t.start < end);
        let tokens: Vec<&SourceToken> = self.tokens[lo..hi]
            .iter()
            .filter(|token| {
                token.start >= start && token.end <= end && token.kind != TokenKind::Semicolon
            })
            .collect();
        if tokens.is_empty() {
            return Doc::Nil;
        }
        group(self.format_token_sequence(&tokens, chain_indent))
    }

    fn format_token_sequence(&self, tokens: &[&SourceToken], _chain_indent: usize) -> Doc {
        let mut docs = Vec::new();
        let mut index = 0usize;
        let mut previous: Option<&SourceToken> = None;
        while index < tokens.len() {
            let token: &SourceToken = tokens[index];
            if token.kind == TokenKind::Comment {
                if previous.is_some() {
                    docs.push(text(" "));
                }
                docs.push(raw(&token.text));
                docs.push(Doc::HardLine);
                previous = None;
                index += 1;
                continue;
            }
            if let Some(close) = matching_delimiter(tokens, index) {
                let open = token;
                let inner = self.format_token_sequence(&tokens[index + 1..close], 0);
                let document = match open.text.as_str() {
                    "(" => self.delimited_raw_tokens("(", inner, ")", false),
                    "[" => self.delimited_raw_tokens("[", inner, "]", false),
                    "{" => self.delimited_raw_tokens("{", inner, "}", false),
                    _ => unreachable!(),
                };
                if previous.is_some_and(|prev| needs_space(prev, open)) {
                    docs.push(text(" "));
                }
                docs.push(document);
                previous = tokens.get(close).copied();
                index = close + 1;
                continue;
            }
            if token.text == "," {
                docs.push(text(","));
                docs.push(Doc::Line);
                previous = Some(token);
                index += 1;
                continue;
            }
            if token.text == ";" {
                docs.push(Doc::HardLine);
                previous = None;
                index += 1;
                continue;
            }
            if previous.is_some_and(|prev| needs_space(prev, token)) {
                docs.push(text(" "));
            }
            let is_binary = previous.is_some_and(|prev| can_end_expression(prev))
                && is_operator_text(&token.text)
                && !matches!(token.text.as_str(), "." | "&" | "$" | ":");
            docs.push(raw(&token.text));
            if is_binary && break_after_operator(&token.text) {
                docs.push(Doc::Line);
            } else if is_binary {
                docs.push(text(" "));
            } else if token.text == "-" {
                // Unary minus binds directly to its operand.
            } else if is_operator_text(&token.text) || matches!(token.text.as_str(), "->" | ":") {
                docs.push(text(" "));
            }
            previous = Some(token);
            index += 1;
        }
        concat(docs)
    }

    fn delimited_raw_tokens(&self, open: &str, inner: Doc, close: &str, force: bool) -> Doc {
        let line = if force { Doc::HardLine } else { Doc::SoftLine };
        if matches!(inner, Doc::Nil) {
            return concat([text(open), text(close)]);
        }
        if open == "{" {
            return group(concat([
                text(open),
                nest(1, concat([Doc::SoftLine, inner])),
                text(close),
            ]));
        }
        let document = concat([
            text(open),
            nest(1, concat([line.clone(), inner])),
            line,
            text(close),
        ]);
        if force {
            Doc::Break(Box::new(document))
        } else {
            group(document)
        }
    }
}

// A frame in a display-only operator-call chain. The CST remains right-nested;
// this enum only makes the source-order rendering explicit.
enum Frame<'tree> {
    Operator(Node<'tree>),
    Target(Node<'tree>),
}

fn can_end_expression(token: &SourceToken) -> bool {
    matches!(token.kind, TokenKind::Word | TokenKind::Literal)
        || matches!(token.text.as_str(), ")" | "]" | "}")
}

fn break_after_operator(operator: &str) -> bool {
    matches!(
        operator,
        "=" | ".="
            | "+"
            | "-"
            | "*"
            | "/"
            | "//"
            | "^"
            | ".."
            | "=="
            | "!="
            | "<"
            | "<="
            | ">"
            | ">="
            | "in"
            | "and"
            | "or"
            | "->"
            | ":"
    )
}

fn is_operator_text(text: &str) -> bool {
    matches!(
        text,
        "=" | ".="
            | "+"
            | "-"
            | "*"
            | "/"
            | "//"
            | "^"
            | ".."
            | "=="
            | "!="
            | "<"
            | "<="
            | ">"
            | ">="
            | "in"
            | "and"
            | "or"
            | "->"
            | "not"
    )
}

fn needs_space(previous: &SourceToken, current: &SourceToken) -> bool {
    let prev = previous.text.as_str();
    let curr = current.text.as_str();
    if matches!(curr, "," | ";" | ")" | "]" | "}" | "." | ":") {
        return false;
    }
    if matches!(prev, "(" | "[" | "{" | "." | "&" | "$") {
        return false;
    }
    if curr == "(" {
        return matches!(
            prev,
            "if" | "for" | "while" | "print" | "play" | "return" | "not"
        );
    }
    if curr == "[" {
        return !can_end_expression(previous);
    }
    if curr == "{" {
        return false;
    }
    // Commas and semicolons already emit their own line/space separator in
    // the generic sequence renderer.
    if prev == "," || prev == ";" {
        return false;
    }
    if current.kind == TokenKind::Comment || previous.kind == TokenKind::Comment {
        return true;
    }
    if is_operator_text(curr) || curr == "->" {
        return true;
    }
    // The generic sequence renderer emits the separator after an operator,
    // arrow, or label colon itself.
    if is_operator_text(prev) || prev == "->" || prev == ":" {
        return false;
    }
    if curr == "&" || curr == "$" {
        return !matches!(prev, "(" | "[" | "{" | "&" | "$");
    }
    if prev == "&" || prev == "$" {
        return false;
    }
    if previous.kind == TokenKind::Word && current.kind == TokenKind::Word {
        return true;
    }
    if previous.kind == TokenKind::Literal && current.kind == TokenKind::Literal {
        return true;
    }
    if matches!(prev, ")" | "]" | "}") && can_end_expression(current) {
        return true;
    }
    if can_end_expression(previous) && current.kind == TokenKind::Word {
        return true;
    }
    true
}

fn matching_delimiter(tokens: &[&SourceToken], open_index: usize) -> Option<usize> {
    let open = tokens.get(open_index)?;
    let expected = match open.text.as_str() {
        "(" => ")",
        "[" => "]",
        "{" => "}",
        _ => return None,
    };
    let mut stack = vec![expected];
    for index in open_index + 1..tokens.len() {
        let text = tokens[index].text.as_str();
        match text {
            "(" => stack.push(")"),
            "[" => stack.push("]"),
            "{" => stack.push("}"),
            ")" | "]" | "}" => {
                if stack.last().copied() != Some(text) {
                    return None;
                }
                stack.pop();
                if stack.is_empty() {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}
