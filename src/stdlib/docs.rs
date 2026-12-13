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
            "overview" => self.overview = Some(joined),
            "description" => self.description = Some(joined),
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
    if let Some(section) = SECTIONS.iter().find(|s| content.starts_with(**s)) {
        // Flush the current section's buffer before switching sections.
        let sec = std::mem::take(&mut p.section).unwrap_or_default();
        let buf = std::mem::take(&mut p.buf);
        p.docs.put_section(&sec, buf);
        p.section = Some(
            section
                .trim_start_matches('[')
                .trim_end_matches(']')
                .to_string(),
        );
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
        if block.iter().all(|c| c.is_doc) {
            let block_end = block.last().map(|c| c.span.end).unwrap_or(0);
            // First declaration starting after the block, with only
            // whitespace between it and the block.
            if let Some((name, _start)) = decls.iter().find(|(_, start)| {
                *start >= block_end && only_whitespace_between(source, block_end, *start)
            }) {
                let mut pending = Pending::default();
                for c in block {
                    let rest = c.text.trim_start().trim_start_matches("##");
                    feed_line(&mut pending, rest.trim_start());
                }
                let sec = std::mem::take(&mut pending.section).unwrap_or_default();
                let buf = std::mem::take(&mut pending.buf);
                pending.docs.put_section(&sec, buf);
                out.entry(name.to_string()).or_default().merge(pending.docs);
            }
        }
        i = j + 1;
    }

    out
}

const SECTIONS: &[&str] = &[
    "[overview]",
    "[description]",
    "[parameters]",
    "[example]",
    "[options]",
];

impl Docs {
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
