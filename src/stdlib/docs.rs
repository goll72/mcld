//! `##` doc-comment extraction, mirroring monocurl's
//! `crates/parser/src/documentation.rs::extract`.

use crate::parse::Comment;
use std::collections::HashMap;

/// Extracted documentation for a single symbol.
#[derive(Debug, Clone, Default)]
pub struct Docs {
    pub overview: Option<String>,
    pub description: Option<String>,
    pub parameters: Vec<(String, String)>,
    pub examples: Vec<String>,
    pub options: HashMap<String, String>,
}

impl Docs {
    fn put_section(&mut self, section: &str, lines: Vec<String>) {
        // Drop empty leading/trailing lines.
        let mut lines = lines;
        while let Some(l) = lines.first() {
            if l.trim().is_empty() {
                lines.remove(0);
            } else {
                break;
            }
        }
        while let Some(l) = lines.last() {
            if l.trim().is_empty() {
                lines.pop();
            } else {
                break;
            }
        }
        if lines.is_empty() {
            return;
        }
        let joined = lines.join("\n");
        match section {
            "" | "overview" => append_doc_text(&mut self.overview, joined),
            "description" => append_doc_text(&mut self.description, joined),
            "parameters" => {
                for line in &lines {
                    if let Some((name, desc)) = split_once(line, ':') {
                        self.parameters
                            .push((name.trim().to_string(), desc.trim().to_string()));
                    }
                }
            }
            "example" => self.examples.push(joined),
            "options" => {
                for line in &lines {
                    if let Some((k, v)) = split_once(line, ':') {
                        self.options
                            .insert(k.trim().to_string(), v.trim().to_string());
                    }
                }
            }
            _ => {}
        }
    }
}

fn split_once(s: &str, sep: char) -> Option<(&str, &str)> {
    let idx = s.find(sep)?;
    Some((&s[..idx], &s[idx + 1..]))
}

fn append_doc_text(slot: &mut Option<String>, text: String) {
    match slot {
        Some(existing) => {
            existing.push('\n');
            existing.push_str(&text);
        }
        None => *slot = Some(text),
    }
}

/// Pending doc block being collected for one declaration.
#[derive(Debug, Default, Clone)]
struct Pending {
    docs: Docs,
    section: Option<String>,
    buf: Vec<String>,
}

/// Feed one doc-comment line (`## …`) into the pending block, mirroring the
/// old text scanner's section handling.
fn feed_line(p: &mut Pending, content: &str) {
    let trimmed = content.trim();
    if let Some(section) = trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        // Flush the current section's buffer before switching sections. The
        // compiler ignores unknown bracketed sections; put_section's fallback
        // deliberately does the same for their contents.
        let sec = std::mem::take(&mut p.section).unwrap_or_default();
        let buf = std::mem::take(&mut p.buf);
        p.docs.put_section(&sec, buf);
        p.section = Some(section.to_string());
        return;
    }
    p.buf.push(content.to_string());
}

/// Only whitespace between two byte offsets?
fn only_whitespace_between(source: &str, from: usize, to: usize) -> bool {
    match source.get(from..to) {
        Some(s) => s.trim().is_empty(),
        None => false,
    }
}

/// Doc comments attach only when they start a line (apart from indentation).
/// A trailing `##` comment after code belongs to that line, not to the next
/// declaration.
fn comment_starts_line(source: &str, comment: &Comment) -> bool {
    let line_start = source[..comment.span.start]
        .rfind('\n')
        .map(|index| index + 1)
        .unwrap_or(0);
    source
        .get(line_start..comment.span.start)
        .is_some_and(|prefix| prefix.trim().is_empty())
}

/// Parse a `##`-style doc block into a map of declaration name -> `Docs`.
///
/// `comments` are the CST comment nodes (in source order); `decls` are the
/// module's declarations as (name, name-span-start). A block attaches to
/// the declaration that directly follows it (only whitespace in between),
/// exactly like the old scanner's "next line is a declaration" rule.
pub fn extract(
    source: &str,
    comments: &[Comment],
    decls: &[(String, usize)],
) -> HashMap<String, Docs> {
    let mut out: HashMap<String, Docs> = HashMap::new();

    let mut i = 0;
    while i < comments.len() {
        let block_start = i;
        let mut j = i;
        while j + 1 < comments.len()
            && comments[j].is_doc
            && comments[j + 1].is_doc
            && only_whitespace_between(source, comments[j].span.end, comments[j + 1].span.start)
        {
            j += 1;
        }
        let block = &comments[block_start..=j];
        // A non-doc comment ends a block and never joins one.
        if block
            .iter()
            .all(|c| c.is_doc && comment_starts_line(source, c))
        {
            let block_end = block.last().map(|c| c.span.end).unwrap_or(0);
            // First declaration starting after the block, with only
            // whitespace between it and the block.
            if let Some((name, _start)) = decls.iter().find(|(_, start)| {
                *start >= block_end && only_whitespace_between(source, block_end, *start)
            }) {
                out.entry(name.to_string())
                    .or_default()
                    .merge(parse_block(block));
            }
        }
        i = j + 1;
    }

    out
}

impl Docs {
    /// True when no doc section carries content.
    pub fn is_empty(&self) -> bool {
        self.overview.is_none()
            && self.description.is_none()
            && self.parameters.is_empty()
            && self.examples.is_empty()
            && self.options.is_empty()
    }

    /// One-line summary (first line of `overview`, else first line of
    /// `description`), suitable for completion details or document symbols.
    pub fn summary(&self) -> Option<&str> {
        self.overview
            .as_deref()
            .or(self.description.as_deref())
            .and_then(|s| s.lines().find(|l| !l.trim().is_empty()))
            .map(str::trim)
    }

    /// Render extracted docs as Markdown for hover/completion popups.
    pub fn to_markdown(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(o) = &self.overview {
            parts.push(o.clone());
        }
        if let Some(d) = &self.description {
            parts.push(d.clone());
        }
        if !self.parameters.is_empty() {
            let mut block = String::from("**Parameters:**\n");
            for (name, desc) in &self.parameters {
                block.push_str(&format!("- `{name}`: {desc}\n"));
            }
            parts.push(block.trim_end().to_string());
        }
        if let Some(options) = self.options_markdown() {
            parts.push(options);
        }
        for example in &self.examples {
            let example = example.trim();
            if example.starts_with("```") {
                parts.push(example.to_string());
            } else {
                parts.push(format!("```monocurl\n{example}\n```"));
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("\n\n"))
        }
    }

    /// Render the optional options section in a deterministic order.
    pub(crate) fn options_markdown(&self) -> Option<String> {
        if self.options.is_empty() {
            return None;
        }
        let mut options: Vec<_> = self.options.iter().collect();
        options.sort_by(|a, b| a.0.cmp(b.0));
        let mut block = String::from("**Options:**\n");
        for (name, value) in options {
            block.push_str(&format!("- `{name}`: {value}\n"));
        }
        Some(block.trim_end().to_string())
    }

    fn merge(&mut self, other: Docs) {
        if self.overview.is_none() {
            self.overview = other.overview;
        }
        if self.description.is_none() {
            self.description = other.description;
        }
        self.parameters.extend(other.parameters);
        self.examples.extend(other.examples);
        for (k, v) in other.options {
            self.options.entry(k).or_insert(v);
        }
    }
}

/// Parse a contiguous comment block into a `Docs` struct. Declaration docs
/// use only `##` blocks; module docs may also contain ordinary `#` lines.
fn parse_block(block: &[Comment]) -> Docs {
    let mut pending = Pending::default();
    for c in block {
        let text = c.text.trim_start();
        let rest = if c.is_doc {
            text.strip_prefix("##").unwrap_or(text)
        } else {
            text.strip_prefix('#').unwrap_or(text)
        };
        // The comment span owns the CR in CRLF, but it is a line ending,
        // not documentation content. Keep Comment.text/span intact and
        // remove only that one logical line-ending byte here.
        let content = rest.trim_start();
        let content = content.strip_suffix('\r').unwrap_or(content);
        feed_line(&mut pending, content);
    }
    let sec = std::mem::take(&mut pending.section).unwrap_or_default();
    let buf = std::mem::take(&mut pending.buf);
    pending.docs.put_section(&sec, buf);
    pending.docs
}

/// Extract the contiguous `##` doc-comment block immediately preceding
/// `decl_start` (only whitespace allowed between the block and `decl_start`).
pub fn extract_preceding(source: &str, comments: &[Comment], decl_start: usize) -> Option<Docs> {
    let end_idx = comments.iter().rposition(|c| {
        c.span.end <= decl_start && only_whitespace_between(source, c.span.end, decl_start)
    })?;
    if !comments[end_idx].is_doc || !comment_starts_line(source, &comments[end_idx]) {
        return None;
    }
    let mut start_idx = end_idx;
    while start_idx > 0
        && comments[start_idx - 1].is_doc
        && comment_starts_line(source, &comments[start_idx - 1])
        && only_whitespace_between(
            source,
            comments[start_idx - 1].span.end,
            comments[start_idx].span.start,
        )
    {
        start_idx -= 1;
    }
    let docs = parse_block(&comments[start_idx..=end_idx]);
    (!docs.is_empty()).then_some(docs)
}

/// Extract the leading module doc block. Module docs describe the file rather
/// than a declaration, so they are parsed even when imports or code follow the
/// comment block. Both ordinary `#` lines and structured `##` lines are
/// accepted; declaration attachment remains restricted to `##` blocks.
pub(crate) fn extract_module(source: &str, comments: &[Comment]) -> Option<Docs> {
    let first = comments.first()?;
    if !comment_starts_line(source, first) || !only_whitespace_between(source, 0, first.span.start)
    {
        return None;
    }
    let mut end = 0;
    while end + 1 < comments.len()
        && comment_starts_line(source, &comments[end + 1])
        && only_whitespace_between(source, comments[end].span.end, comments[end + 1].span.start)
    {
        end += 1;
    }
    let docs = parse_block(&comments[..=end]);
    (!docs.is_empty()).then_some(docs)
}

/// Find the byte start of the declaration statement (`let`/`var`/`mesh`/`param`)
/// whose binding name token matches `name_span`, for doc-comment lookup.
pub fn decl_stmt_start(ast: &crate::ast::Ast, name_span: crate::ast::Span) -> Option<usize> {
    use crate::ast::{AstItem, Pattern, Statement};
    fn pattern_matches(p: &Pattern, target: crate::ast::Span) -> bool {
        match p {
            Pattern::Identifier { span, .. } => *span == target,
            Pattern::List { items, .. } => items.iter().any(|i| pattern_matches(i, target)),
        }
    }
    let mut found = None;
    crate::ast::walk_events(ast, &mut |ev| {
        if found.is_some() {
            return;
        }
        if let crate::ast::WalkEvent::Stmt(st) = ev {
            let matched = match st {
                Statement::Let(l) => pattern_matches(&l.name, name_span),
                Statement::Var(v) => pattern_matches(&v.name, name_span),
                Statement::Mesh(m) => m.name_span.unwrap_or(m.span) == name_span,
                Statement::Param(p) => p.name_span.unwrap_or(p.span) == name_span,
                _ => false,
            };
            if matched {
                found = Some(st.span().start);
            }
        }
        if let crate::ast::WalkEvent::Item(AstItem::Slide(_)) = ev {
            // Slides are walked via their child statements.
        }
    });
    found
}
