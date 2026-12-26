//! Monocurl comment directives.
//!
//! The tree-sitter grammar intentionally treats `#[...]` and `#![...]` as
//! comments.  This module gives those comments a small, well-defined meaning
//! without requiring a grammar change:
//!
//! * directives are single-line comments and must occupy a whole line;
//! * `#[name]` and `##[name]` apply to the next item, provided no blank line
//!   separates the directive from that item;
//! * `#![name]` applies to the enclosing item (or the file at top level) and
//!   must be the first statement/directive in that scope;
//! * malformed and misplaced directives are diagnosed and have no effect.
//!
//! Keeping this layer above the CST also lets formatting, lint suppression,
//! semantic tokens and completion share exactly the same target calculation.

use std::collections::HashSet;

use tree_sitter::Node;

use crate::ast::Span;
use crate::document::Document;
use crate::lint_codes;

/// A short explanation of a builtin directive.
pub fn explanation(name: &str) -> Option<&'static str> {
    Some(match name {
        "suppress" => {
            "Suppresses the specified diagnostic codes in the directive's target item or scope."
        }
        "fmt::skip" => "Leaves the targeted item unchanged by the formatter.",
        _ => return None,
    })
}

/// Markdown documentation shared by directive hover and completion items.
pub fn markdown(name: &str) -> Option<String> {
    explanation(name).map(|explanation| format!("**{name}**\n\n{explanation}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectiveArgument {
    /// The decoded string value.  Non-string arguments have no value; they
    /// are still retained so diagnostics can point at the complete argument.
    pub value: Option<String>,
    pub span: Span,
    pub is_string: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectiveError {
    pub code: &'static str,
    pub message: String,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directive {
    pub name: String,
    pub name_span: Span,
    pub args: Vec<DirectiveArgument>,
    /// The complete comment, including `#[`/`#![` and the closing bracket.
    pub span: Span,
    /// The item/file to which this directive applies, when it is well placed.
    pub target: Option<Span>,
    pub is_parent: bool,
    pub errors: Vec<DirectiveError>,
}

impl Directive {
    pub fn is_actionable(&self) -> bool {
        self.target.is_some() && self.errors.is_empty()
    }

    fn contains(&self, span: Span) -> bool {
        let Some(target) = self.target else {
            return false;
        };
        // Diagnostics for an item can point at a nested name or expression,
        // rather than at the item's outer span.
        span.start >= target.start && span.start < target.end
    }
}

#[derive(Debug, Default)]
pub struct DirectiveSet {
    pub directives: Vec<Directive>,
}

impl DirectiveSet {
    pub fn diagnostics(&self) -> Vec<DirectiveError> {
        self.directives
            .iter()
            .flat_map(|directive| directive.errors.iter().cloned())
            .collect()
    }

    /// Source ranges which the formatter must leave byte-for-byte unchanged.
    /// Include the directive itself so it cannot be moved away from its target.
    pub fn fmt_skip_ranges(&self) -> Vec<Span> {
        self.directives
            .iter()
            .filter(|directive| directive.name == "fmt::skip" && directive.is_actionable())
            .filter_map(|directive| {
                let target = directive.target?;
                let start = if directive.span.end <= target.start {
                    directive.span.start
                } else {
                    target.start
                };
                Some(Span::new(start, target.end))
            })
            .collect()
    }

    /// Return whether a diagnostic is suppressed by a `suppress(...)`
    /// directive.  A directive suppresses diagnostics in its target item, not
    /// diagnostics in unrelated sibling items.
    pub fn is_suppressed(&self, code: &str, span: Span) -> bool {
        self.directives.iter().any(|directive| {
            if directive.name != "suppress" || !directive.is_actionable() {
                return false;
            }
            if !directive.contains(span) {
                return false;
            }
            directive
                .args
                .iter()
                .any(|argument| argument.value.as_deref().is_some_and(|value| value == code))
        })
    }

    /// Codes which can be offered by completion.  This is deliberately based
    /// on the shared catalog rather than on the directives currently present.
    pub fn suppressible_codes() -> &'static [&'static str] {
        lint_codes::LINT_CODES
    }

    pub fn suppressible_code_set() -> HashSet<&'static str> {
        lint_codes::LINT_CODES.iter().copied().collect()
    }
}

/// Parse all directive-shaped comments in a document.
pub fn collect(doc: &Document) -> DirectiveSet {
    collect_source(&doc.text(), &doc.tree)
}

/// Parse directives from an already parsed source tree.  The formatter uses
/// this entry point because it deliberately works from source and CST rather
/// than constructing a `Document`.
pub fn collect_source(source: &str, tree: &tree_sitter::Tree) -> DirectiveSet {
    let mut set = DirectiveSet::default();
    collect_node(tree.root_node(), source, &mut set);
    set
}

fn collect_node(node: Node, source: &str, set: &mut DirectiveSet) {
    if node.kind() == "comment" {
        if let Some(directive) = parse_comment(node, source) {
            set.directives.push(directive);
        }
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_node(child, source, set);
    }
}

fn parse_comment(node: Node, source: &str) -> Option<Directive> {
    let text = node.utf8_text(source.as_bytes()).ok()?;
    let is_parent = text.starts_with("#![");
    let is_doc_outer = text.starts_with("##[");
    if !is_parent && !is_doc_outer && !text.starts_with("#[") {
        return None;
    }

    let open_len = if is_parent || is_doc_outer { 3 } else { 2 };
    let mut errors = Vec::new();
    let full_span = Span::new(node.start_byte(), node.end_byte());
    let trimmed_len = text.trim_end_matches(char::is_whitespace).len();
    let has_close = trimmed_len > open_len && text.as_bytes()[trimmed_len - 1] == b']';
    let content_end = if has_close {
        trimmed_len - 1
    } else {
        trimmed_len
    };
    if !has_close {
        errors.push(error(
            "mcld/directive-args",
            "directive must end with ']'",
            full_span,
        ));
    }

    let mut cursor = open_len;
    skip_space(text, &mut cursor, content_end);
    let name_start = cursor;
    while cursor < content_end && is_name_char(text.as_bytes()[cursor]) {
        cursor += 1;
    }
    let name_end = cursor;
    let name = text[name_start..name_end].to_string();
    if name.is_empty() {
        errors.push(error(
            "mcld/directive-args",
            "directive name is missing",
            full_span,
        ));
    }
    let name_span = Span::new(node.start_byte() + name_start, node.start_byte() + name_end);

    skip_space(text, &mut cursor, content_end);
    let mut args = Vec::new();
    if cursor < content_end {
        if text.as_bytes()[cursor] != b'(' {
            errors.push(error(
                "mcld/directive-args",
                "expected arguments in parentheses",
                Span::new(node.start_byte() + cursor, node.start_byte() + content_end),
            ));
        } else {
            parse_arguments(
                text,
                node.start_byte(),
                &mut cursor,
                content_end,
                &mut args,
                &mut errors,
            );
        }
    }

    // Validate the name and its arguments even when the target is unknown, so
    // a typo never becomes silently ignored.
    if !name.is_empty() {
        match name.as_str() {
            "fmt::skip" => {
                if !args.is_empty() {
                    errors.push(error(
                        "mcld/directive-args",
                        "fmt::skip does not take arguments",
                        args[0].span,
                    ));
                }
            }
            "suppress" => {
                if args.is_empty() {
                    errors.push(error(
                        "mcld/directive-args",
                        "suppress requires at least one diagnostic code",
                        name_span,
                    ));
                }
                for argument in &args {
                    if !argument.is_string {
                        errors.push(error(
                            "mcld/directive-args",
                            "suppress arguments must be strings",
                            argument.span,
                        ));
                        continue;
                    }
                    let Some(value) = argument.value.as_deref() else {
                        continue;
                    };
                    if !lint_codes::is_known(value) {
                        errors.push(error(
                            "mcld/directive-args",
                            format!("unknown diagnostic code '{value}'"),
                            argument.span,
                        ));
                    }
                }
            }
            _ => errors.push(error(
                "mcld/directive-unknown",
                format!("unknown directive '{name}'"),
                name_span,
            )),
        }
    }

    if !is_full_line(source, node) {
        errors.push(error(
            "mcld/directive-placement",
            "directives must occupy a whole line",
            full_span,
        ));
    }

    let target = if is_parent {
        parent_target(node)
    } else {
        next_item_target(node, source)
    };
    if target.is_none() {
        errors.push(error(
            if is_parent {
                "mcld/directive-placement"
            } else {
                "mcld/directive-unattached"
            },
            if is_parent {
                "inner directive has no enclosing item"
            } else {
                "directive is not attached to an item"
            },
            full_span,
        ));
    } else if is_parent && !is_leading_inner_directive(node) {
        errors.push(error(
            "mcld/directive-placement",
            "inner directives must be leading in their scope",
            full_span,
        ));
    }

    Some(Directive {
        name,
        name_span,
        args,
        span: full_span,
        target,
        is_parent,
        errors,
    })
}

fn error(code: &'static str, message: impl Into<String>, span: Span) -> DirectiveError {
    DirectiveError {
        code,
        message: message.into(),
        span,
    }
}

fn is_name_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b':' | b'-')
}

fn skip_space(text: &str, cursor: &mut usize, end: usize) {
    while *cursor < end && text.as_bytes()[*cursor].is_ascii_whitespace() {
        *cursor += 1;
    }
}

fn parse_arguments(
    text: &str,
    absolute_start: usize,
    cursor: &mut usize,
    end: usize,
    args: &mut Vec<DirectiveArgument>,
    errors: &mut Vec<DirectiveError>,
) {
    // cursor points at '('.
    *cursor += 1;
    loop {
        skip_space(text, cursor, end);
        if *cursor >= end {
            errors.push(error(
                "mcld/directive-args",
                "directive arguments must end with ')'",
                Span::new(absolute_start + *cursor, absolute_start + end),
            ));
            return;
        }
        if text.as_bytes()[*cursor] == b')' {
            *cursor += 1;
            skip_space(text, cursor, end);
            if *cursor != end {
                errors.push(error(
                    "mcld/directive-args",
                    "unexpected text after directive arguments",
                    Span::new(absolute_start + *cursor, absolute_start + end),
                ));
            }
            return;
        }

        let arg_start = *cursor;
        let (argument, closed_string) = if text.as_bytes()[*cursor] == b'"' {
            parse_string_argument(text, absolute_start, cursor, end)
        } else {
            parse_raw_argument(text, absolute_start, cursor, end)
        };
        if let Some(argument) = argument {
            args.push(argument);
        }
        if !closed_string {
            errors.push(error(
                "mcld/directive-args",
                "unterminated string argument",
                Span::new(absolute_start + arg_start, absolute_start + *cursor),
            ));
            return;
        }
        skip_space(text, cursor, end);
        if *cursor >= end {
            errors.push(error(
                "mcld/directive-args",
                "directive arguments must end with ')'",
                Span::new(absolute_start + *cursor, absolute_start + end),
            ));
            return;
        }
        match text.as_bytes()[*cursor] {
            b',' => {
                *cursor += 1;
                // A trailing comma is not silently accepted: the next loop
                // iteration will report a missing argument if it is followed
                // by ')'.
                if text.as_bytes().get(*cursor) == Some(&b')') {
                    errors.push(error(
                        "mcld/directive-args",
                        "trailing comma in directive arguments",
                        Span::new(absolute_start + *cursor, absolute_start + *cursor + 1),
                    ));
                    *cursor += 1;
                    return;
                }
            }
            b')' => {
                *cursor += 1;
                skip_space(text, cursor, end);
                if *cursor != end {
                    errors.push(error(
                        "mcld/directive-args",
                        "unexpected text after directive arguments",
                        Span::new(absolute_start + *cursor, absolute_start + end),
                    ));
                }
                return;
            }
            _ => {
                errors.push(error(
                    "mcld/directive-args",
                    "expected ',' or ')' after argument",
                    Span::new(absolute_start + *cursor, absolute_start + *cursor + 1),
                ));
                return;
            }
        }
    }
}

fn parse_string_argument(
    text: &str,
    absolute_start: usize,
    cursor: &mut usize,
    end: usize,
) -> (Option<DirectiveArgument>, bool) {
    let start = *cursor;
    *cursor += 1; // opening quote
    let mut value = String::new();
    let mut closed = false;
    while *cursor < end {
        let ch = text[*cursor..].chars().next().unwrap();
        if ch == '"' {
            *cursor += 1;
            closed = true;
            break;
        }
        if ch == '%' {
            *cursor += ch.len_utf8();
            if *cursor >= end {
                break;
            }
            let escaped = text[*cursor..].chars().next().unwrap();
            *cursor += escaped.len_utf8();
            value.push(match escaped {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                other => other,
            });
            continue;
        }
        value.push(ch);
        *cursor += ch.len_utf8();
    }
    let argument = DirectiveArgument {
        value: Some(value),
        span: Span::new(absolute_start + start, absolute_start + *cursor),
        is_string: true,
    };
    (Some(argument), closed)
}

fn parse_raw_argument(
    text: &str,
    absolute_start: usize,
    cursor: &mut usize,
    end: usize,
) -> (Option<DirectiveArgument>, bool) {
    let start = *cursor;
    while *cursor < end && !matches!(text.as_bytes()[*cursor], b',' | b')') {
        let ch = text[*cursor..].chars().next().unwrap();
        *cursor += ch.len_utf8();
    }
    let finish = *cursor;
    let trimmed_start = text[start..finish]
        .find(|c: char| !c.is_whitespace())
        .map(|offset| start + offset)
        .unwrap_or(finish);
    let trimmed_end = text[start..finish]
        .trim_end()
        .len()
        .checked_add(start)
        .unwrap_or(finish);
    let argument = if trimmed_start < trimmed_end {
        Some(DirectiveArgument {
            value: None,
            span: Span::new(absolute_start + trimmed_start, absolute_start + trimmed_end),
            is_string: false,
        })
    } else {
        None
    };
    (argument, true)
}

fn is_full_line(source: &str, node: Node) -> bool {
    let start = node.start_byte();
    let end = node.end_byte();
    let line_start = source[..start]
        .rfind('\n')
        .map(|index| index + 1)
        .unwrap_or(0);
    let line_end = source[end..]
        .find('\n')
        .map(|index| end + index)
        .unwrap_or(source.len());
    source[line_start..start].trim().is_empty() && source[end..line_end].trim().is_empty()
}

fn next_item_target(node: Node, source: &str) -> Option<Span> {
    let mut sibling = node.next_sibling();
    while let Some(next) = sibling {
        // Check from the directive itself, rather than from the last skipped
        // newline token. Otherwise two adjacent newline tokens can hide a
        // blank line between the directive and its target.
        if has_blank_line_between(source, node.end_byte(), next.start_byte()) {
            return None;
        }
        if next.kind() == "comment" {
            sibling = next.next_sibling();
            continue;
        }
        if is_item_node(next) || is_sequence_item_node(next) {
            return Some(Span::new(next.start_byte(), next.end_byte()));
        }
        if next.is_named() {
            return None;
        }
        let text = next.utf8_text(source.as_bytes()).ok()?;
        if text
            .chars()
            .all(|character| character.is_whitespace() || character == ';')
        {
            sibling = next.next_sibling();
            continue;
        }
        return None;
    }
    None
}

/// A directive can also target an element of a delimited sequence. In
/// particular, tree-sitter exposes a list identifier as a direct child of
/// `list`, not as a statement, so the statement-oriented `is_item_node` check
/// above does not recognize it.
fn is_sequence_item_node(node: Node) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    match parent.kind() {
        "list" | "list_pattern" => node.is_named() && node.kind() != "comment",
        "argument_list" => node.kind() == "argument",
        "map" => node.kind() == "map_entry",
        _ => false,
    }
}

/// Return whether the source between two CST nodes contains an empty or
/// whitespace-only line.  The first and last fragments are partial lines;
/// only fragments terminated by another newline are complete lines.
fn has_blank_line_between(source: &str, from: usize, to: usize) -> bool {
    let Some(gap) = source.get(from..to) else {
        return false;
    };
    let mut newlines = gap.match_indices('\n');
    let mut previous_newline = None;
    while let Some((index, _)) = newlines.next() {
        if let Some(previous) = previous_newline {
            if gap[previous + 1..index].trim().is_empty() {
                return true;
            }
        }
        previous_newline = Some(index);
    }
    false
}

fn parent_target(node: Node) -> Option<Span> {
    let mut current = node.parent();
    while let Some(parent) = current {
        if parent.kind() == "source_file" {
            return Some(Span::new(parent.start_byte(), parent.end_byte()));
        }
        if is_item_node(parent) {
            return Some(Span::new(parent.start_byte(), parent.end_byte()));
        }
        current = parent.parent();
    }
    None
}

fn is_leading_inner_directive(node: Node) -> bool {
    if node.parent().is_none() {
        return false;
    }
    let mut previous = node.prev_sibling();
    while let Some(sibling) = previous {
        if sibling.kind() == "comment" || !sibling.is_named() {
            previous = sibling.prev_sibling();
            continue;
        }
        if is_item_node(sibling) {
            return false;
        }
        previous = sibling.prev_sibling();
    }
    true
}

fn is_item_node(node: Node) -> bool {
    if matches!(
        node.kind(),
        "let_binding"
            | "var_binding"
            | "mesh_binding"
            | "param_binding"
            | "print_statement"
            | "play_statement"
            | "return_statement"
            | "break_statement"
            | "continue_statement"
            | "dot_statement"
            | "if_statement"
            | "for_statement"
            | "while_statement"
            | "import_statement"
            | "slide_section"
    ) {
        return true;
    }
    // Expression statements are items too (`x`, `foo()`, `a + b`, ...).
    // Restrict the fallback to nodes which can directly contain a statement
    // list; this avoids mistaking a slide header or a nested expression for
    // the item following a directive.
    let Some(parent) = node.parent() else {
        return false;
    };
    matches!(
        parent.kind(),
        "source_file"
            | "statement_group"
            | "consequence"
            | "alternative"
            | "body"
            | "slide_section"
    ) && crate::ast_build::is_concrete_expr_kind(node)
}

/// Whether a comment has the lexical shape of a directive.  Semantic tokens
/// use this for highlighting even when the directive itself has an error.
pub fn is_directive_comment(text: &str) -> bool {
    let text = text.trim_end();
    text.starts_with("#[") || text.starts_with("#![") || text.starts_with("##[")
}
