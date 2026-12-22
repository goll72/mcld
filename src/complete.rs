//! Completion provider.
//!
//! Two contexts:
//! - Code: locally-visible definitions + every stdlib symbol (items
//!   are derived from `StdlibIndex`, not hardcoded tables). Completing
//!   an unimported stdlib symbol adds the module's `import` statement via
//!   `additionalTextEdits` (auto-import).
//! - Doc comments (`##` lines, Monocurl stdlib style): section headers,
//!   `important:` option, example fences, per-parameter stubs derived from
//!   the following declaration, and a full skeleton template. Doc items are
//!   snippets (tabstops) with plain-text labels as fallback; if the cursor
//!   is in a doc context only doc items are offered.

use crate::ast::{Expression, Statement};
use crate::document::Document;
use crate::positions::{byte_range_to_lsp, position_to_byte};
use crate::state::State;
use crate::stdlib::{ModuleIndex, SymKind, Symbol};
use async_lsp::lsp_types::{
    CompletionItem, CompletionItemKind, CompletionTextEdit, Documentation, InsertTextFormat,
    MarkupContent, MarkupKind, Position, TextEdit,
};

pub struct CompletionContext<'a> {
    state: &'a State,
    doc: &'a Document,
    position: Position,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DocCtx {
    /// Cursor not in a `##` line.
    None,
    /// On a `##` line, before/without a section (section headers + skeleton).
    Header,
    /// Inside `[parameters]`; `documented` = params already documented above cursor.
    Parameters { documented: Vec<String> },
    /// Inside `[options]`.
    Options,
    /// Inside `[example]`.
    Example,
    /// Inside `[overview]`/`[description]`/other: headers still offered.
    Body,
}

/// Doc context at `byte`: decided by the CST comment spans, not a
/// text scan. The cursor must sit inside a `##` doc comment; the section is
/// the nearest header at/above it inside the same contiguous doc block.
fn doc_context(doc: &Document, byte: usize) -> DocCtx {
    let text = doc.text();
    let idx = match doc
        .comments
        .iter()
        .position(|c| c.is_doc && c.span.start <= byte && byte <= c.span.end)
    {
        Some(i) => i,
        None => return DocCtx::None,
    };
    let comments = &doc.comments;

    // Expand to the full contiguous doc block containing the cursor.
    let mut start = idx;
    while start > 0
        && comments[start - 1].is_doc
        && only_whitespace_between(
            &text,
            comments[start - 1].span.end,
            comments[start].span.start,
        )
    {
        start -= 1;
    }

    // Section = last header in the block up to and including the cursor's
    // own comment; documented = parameter names between it and the cursor.
    let mut section: Option<String> = None;
    let mut documented: Vec<String> = Vec::new();
    for c in &comments[start..=idx] {
        let content = comment_content(&c.text);
        if content.starts_with('[') {
            section = Some(content.to_string());
            if section.as_deref() == Some("[parameters]") {
                documented.clear();
            }
            continue;
        }
        if section.as_deref() == Some("[parameters]") {
            if let Some((name, _)) = content.split_once(':') {
                documented.push(name.trim().to_string());
            }
        }
    }

    match section.as_deref() {
        Some("[parameters]") => DocCtx::Parameters { documented },
        Some("[options]") => DocCtx::Options,
        Some("[example]") => DocCtx::Example,
        Some(_) => DocCtx::Body,
        None => DocCtx::Header,
    }
}

fn comment_content(text: &str) -> &str {
    text.trim_start().trim_start_matches("##").trim_start()
}

fn only_whitespace_between(source: &str, from: usize, to: usize) -> bool {
    match source.get(from..to) {
        Some(s) => s.trim().is_empty(),
        None => false,
    }
}

/// Word chars on the current line before the cursor (the token being typed).
fn typed_word(doc: &Document, byte: usize) -> String {
    let text = doc.text();
    let before = text.get(..byte).unwrap_or("");
    let ws: String = before
        .chars()
        .rev()
        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '[')
        .collect();
    ws.chars().rev().collect()
}

/// Replace range: the typed word at the cursor (what clients would replace).
fn replace_range(doc: &Document, byte: usize) -> std::ops::Range<usize> {
    let w = typed_word(doc, byte);
    (byte - w.len())..byte
}

/// Parameter names of the declaration following the doc block containing
/// `byte`: read from the AST — the next `let`/`var`/`mesh`/`param`
/// binding whose value is a lambda — instead of string surgery.
fn following_decl_params(doc: &Document, byte: usize) -> Vec<String> {
    let mut best: Option<(usize, &crate::ast::Lambda)> = None;
    for item in &doc.ast.items {
        match item {
            crate::ast::AstItem::Statement(st) => collect_following(st, byte, &mut best),
            crate::ast::AstItem::Slide(s) => {
                for st in &s.statements {
                    collect_following(st, byte, &mut best);
                }
            }
            crate::ast::AstItem::Import(_) => {}
        }
    }
    best.map(|(_, l)| l.args.iter().map(|a| a.name.clone()).collect())
        .unwrap_or_default()
}

/// Visitor for `following_decl_params`: the earliest binding whose value is
/// a lambda, starting at/after `after`.
fn collect_following<'a>(
    st: &'a Statement,
    after: usize,
    best: &mut Option<(usize, &'a crate::ast::Lambda)>,
) {
    let consider = |span: crate::ast::Span,
                    value: &'a Expression,
                    best: &mut Option<(usize, &'a crate::ast::Lambda)>| {
        if span.start >= after {
            if let Expression::Lambda(l) = value {
                if best.map(|(s, _)| span.start < s).unwrap_or(true) {
                    *best = Some((span.start, l));
                }
            }
        }
    };
    match st {
        Statement::Let(l) => consider(l.span, &l.value, best),
        Statement::Var(v) => consider(v.span, &v.value, best),
        Statement::Mesh(m) => consider(m.span, &m.value, best),
        Statement::Param(p) => consider(p.span, &p.value, best),
        Statement::Print(p) => walk_following_expr(&p.value, after, best),
        Statement::Play(p) => walk_following_expr(&p.value, after, best),
        Statement::Return(r) => walk_following_expr(&r.value, after, best),
        Statement::Dot(d) => walk_following_expr(&d.value, after, best),
        Statement::Expression(e) => walk_following_expr(e, after, best),
        Statement::If(i) => {
            walk_following_expr(&i.condition, after, best);
            for s in &i.then {
                collect_following(s, after, best);
            }
            if let Some(es) = &i.else_branch {
                for s in es {
                    collect_following(s, after, best);
                }
            }
        }
        Statement::For(f) => {
            walk_following_expr(&f.iterable, after, best);
            for s in &f.body {
                collect_following(s, after, best);
            }
        }
        Statement::While(w) => {
            walk_following_expr(&w.condition, after, best);
            for s in &w.body {
                collect_following(s, after, best);
            }
        }
        Statement::Import(_) | Statement::Break(_) | Statement::Continue(_) => {}
    }
}

fn walk_following_expr<'a>(
    e: &'a Expression,
    after: usize,
    best: &mut Option<(usize, &'a crate::ast::Lambda)>,
) {
    match e {
        Expression::Lambda(l) => {
            if l.span.start >= after && best.map(|(s, _)| l.span.start < s).unwrap_or(true) {
                *best = Some((l.span.start, l));
            }
            match &l.body {
                crate::ast::LambdaBody::Inline(inner) => walk_following_expr(inner, after, best),
                crate::ast::LambdaBody::Block(stmts) => {
                    for s in stmts {
                        collect_following(s, after, best);
                    }
                }
            }
        }
        Expression::Block(b) => {
            for s in &b.body {
                collect_following(s, after, best);
            }
        }
        Expression::Anim(a) => {
            for s in &a.body {
                collect_following(s, after, best);
            }
        }
        Expression::Binary { lhs, rhs, .. } | Expression::Assignment { lhs, rhs, .. } => {
            walk_following_expr(lhs, after, best);
            walk_following_expr(rhs, after, best);
        }
        Expression::Unary { operand, .. } => walk_following_expr(operand, after, best),
        Expression::Call {
            function,
            arguments,
            ..
        } => {
            walk_following_expr(function, after, best);
            for a in arguments {
                walk_following_expr(&a.value, after, best);
            }
        }
        Expression::OperatorCall {
            operator,
            arguments,
            target,
            ..
        } => {
            walk_following_expr(operator, after, best);
            for a in arguments {
                walk_following_expr(&a.value, after, best);
            }
            walk_following_expr(target, after, best);
        }
        Expression::Subscript { base, index, .. } => {
            walk_following_expr(base, after, best);
            walk_following_expr(index, after, best);
        }
        Expression::Access { base, .. } => walk_following_expr(base, after, best),
        Expression::Parenthesized { inner, .. } => walk_following_expr(inner, after, best),
        Expression::Operator(inner) => walk_following_expr(inner, after, best),
        _ => {}
    }
}

const SECTIONS: &[&str] = &[
    "[overview]",
    "[description]",
    "[parameters]",
    "[example]",
    "[options]",
];

fn doc_items(doc: &Document, byte: usize, ctx: &DocCtx) -> Vec<CompletionItem> {
    let mut items = Vec::new();
    let range = byte_range_to_lsp(&doc.rope, replace_range(doc, byte));
    let edit = |new_text: String| CompletionTextEdit::Edit(TextEdit { range, new_text });

    match ctx {
        DocCtx::Parameters { documented } => {
            for name in following_decl_params(doc, byte) {
                if documented.contains(&name) {
                    continue;
                }
                items.push(CompletionItem {
                    label: format!("{name}:"),
                    kind: Some(CompletionItemKind::FIELD),
                    detail: Some("parameter documentation".to_string()),
                    insert_text: Some(format!("{name}: $0")),
                    insert_text_format: Some(InsertTextFormat::SNIPPET),
                    text_edit: Some(edit(format!("{name}: $0"))),
                    ..Default::default()
                });
            }
        }
        DocCtx::Options => {
            items.push(CompletionItem {
                label: "important:".to_string(),
                kind: Some(CompletionItemKind::PROPERTY),
                detail: Some("mark as important".to_string()),
                insert_text: Some("important: ${1:true}".to_string()),
                insert_text_format: Some(InsertTextFormat::SNIPPET),
                text_edit: Some(edit("important: ${1:true}".to_string())),
                ..Default::default()
            });
        }
        DocCtx::Example => {
            for fence in ["```", "```mcl", "```mcl image", "```mcl video"] {
                items.push(CompletionItem {
                    label: fence.to_string(),
                    kind: Some(CompletionItemKind::SNIPPET),
                    detail: Some("example fence".to_string()),
                    insert_text: Some(format!("{fence}\n## $0\n## ```")),
                    insert_text_format: Some(InsertTextFormat::SNIPPET),
                    text_edit: Some(edit(format!("{fence}\n## $0\n## ```"))),
                    ..Default::default()
                });
            }
        }
        _ => {}
    }

    // Section headers + skeleton (everywhere in doc context).
    for sec in SECTIONS {
        let body = match *sec {
            "[overview]" => "## $0",
            "[description]" => "## $0",
            "[parameters]" => "## $0: $1",
            "[example]" => "## ```\n## $0\n## ```",
            "[options]" => "## important: ${1:true}",
            _ => "$0",
        };
        items.push(CompletionItem {
            label: sec.to_string(),
            kind: Some(CompletionItemKind::SNIPPET),
            detail: Some(section_detail(sec)),
            insert_text: Some(format!("{sec}\n{body}")),
            insert_text_format: Some(InsertTextFormat::SNIPPET),
            text_edit: Some(edit(format!("{sec}\n{body}"))),
            ..Default::default()
        });
    }
    items.push(CompletionItem {
        label: "## skeleton".to_string(),
        kind: Some(CompletionItemKind::SNIPPET),
        detail: Some("full doc block (stdlib style)".to_string()),
        insert_text: Some(
            "## [options]\n## important: ${6:true}\n## [overview]\n## ${1:One-line summary.}\n## [description]\n## ${2:Longer explanation.}\n## [parameters]\n## ${3:param}: ${4:description}\n## [example]\n## ```\n## ${5:example code}\n## ```"
                .to_string(),
        ),
        insert_text_format: Some(InsertTextFormat::SNIPPET),
        text_edit: Some(edit(
            "## [options]\n## important: ${6:true}\n## [overview]\n## ${1:One-line summary.}\n## [description]\n## ${2:Longer explanation.}\n## [parameters]\n## ${3:param}: ${4:description}\n## [example]\n## ```\n## ${5:example code}\n## ```"
                .to_string(),
        )),
        ..Default::default()
    });
    items
}

fn section_detail(sec: &str) -> String {
    match sec {
        "[overview]" => "one-line summary".to_string(),
        "[description]" => "longer explanation".to_string(),
        "[parameters]" => "name: description per parameter".to_string(),
        "[example]" => "fenced code example".to_string(),
        "[options]" => "important: true, …".to_string(),
        _ => String::new(),
    }
}

impl<'a> CompletionContext<'a> {
    pub fn new(state: &'a State, doc: &'a Document, position: Position) -> Self {
        Self {
            state,
            doc,
            position,
        }
    }

    pub fn provide(&self) -> Vec<CompletionItem> {
        let byte = position_to_byte(&self.doc.rope, self.position);
        let ctx = doc_context(self.doc, byte);
        if ctx != DocCtx::None {
            let mut items = doc_items(self.doc, byte, &ctx);
            let word = typed_word(self.doc, byte);
            items.retain(|i| i.label.starts_with(&word) || word.is_empty());
            items.sort_by(|a, b| a.label.cmp(&b.label));
            return items;
        }
        // Inside an import statement's module path: module names, not
        // expressions. `import std.` completes stdlib modules and the
        // `.mcl`/`.mcs` files under the workspace roots.
        if let Some(range) = self.import_module_range(byte) {
            return self.import_module_items(range);
        }
        let prefix = prefix_before(self.doc, byte);
        let mut items = self.member_items();
        items.extend(self.local_items());
        items.extend(self.user_module_items(&prefix));
        items.extend(self.stdlib_items());
        // Deterministic client-side ordering: sortText drives it; dedup by
        // label keeps a symbol listed once.
        items.sort_by(|a, b| {
            let ka = (
                a.sort_text.clone().unwrap_or_else(|| a.label.clone()),
                a.label.clone(),
            );
            let kb = (
                b.sort_text.clone().unwrap_or_else(|| b.label.clone()),
                b.label.clone(),
            );
            ka.cmp(&kb)
        });
        let mut seen = std::collections::HashSet::new();
        items.retain(|item| seen.insert(item.label.clone()));
        items
            .into_iter()
            .filter(|i| i.label.starts_with(&prefix))
            .collect()
    }

    /// The byte range of the module path being typed, when the cursor sits in
    /// one — right after the `import` keyword of an import statement, on its
    /// dotted path. `None` anywhere else.
    /// The byte range of the module path being typed, when the cursor sits in
    /// one — right after the `import` keyword of an import statement, on its
    /// dotted path. `None` anywhere else.
    pub fn import_module_range(&self, byte: usize) -> Option<std::ops::Range<usize>> {
        // A parsed import statement the cursor is inside.
        for item in &self.doc.ast.items {
            let import = match item {
                crate::ast::AstItem::Import(i) => Some(i),
                crate::ast::AstItem::Statement(crate::ast::Statement::Import(i)) => Some(i),
                _ => None,
            };
            if let Some(i) = import {
                if i.span.start <= byte && byte <= i.span.end {
                    let span = crate::cursor::import_module_span(i);
                    if byte >= span.start {
                        return Some(span.start..span.end);
                    }
                    return None;
                }
            }
        }
        // A half-written `import` the parser has not accepted yet: fall back to
        // the text of the cursor's own line.
        let (start, end) = self.import_line_range(byte)?;
        Some(start..end)
    }

    /// `import` at the start of the cursor's line (text fallback for an
    /// incomplete statement).
    fn import_line_range(&self, byte: usize) -> Option<(usize, usize)> {
        let text = self.doc.text();
        let line_start = text
            .get(..byte)
            .and_then(|s| s.rfind('\n'))
            .map(|i| i + 1)
            .unwrap_or(0);
        let line_end = text[byte..]
            .find('\n')
            .map(|i| byte + i)
            .unwrap_or(text.len());
        let line = text.get(line_start..line_end)?;
        let indent = line.len() - line.trim_start().len();
        let body = line[indent..].trim_end();
        let rest = body.strip_prefix("import")?;
        // Accept empty rest (cursor right after "import") or rest starting with whitespace.
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            return None;
        }
        Some((
            line_start + indent + "import".len(),
            line_start + indent + body.len(),
        ))
    }

    /// Module-name completion items: the stdlib modules plus every `.mcl`/`.mcs`
    /// file under the workspace roots (or the document's directory when there is
    /// no workspace), named the way a Monocurl import spells it.
    pub fn import_module_items(&self, replace: std::ops::Range<usize>) -> Vec<CompletionItem> {
        let prefix: String = self
            .doc
            .text()
            .get(replace.start..position_to_byte(&self.doc.rope, self.position))
            .unwrap_or("")
            .trim_start()
            .to_string();
        let edit = |new_text: String| TextEdit {
            range: byte_range_to_lsp(&self.doc.rope, replace.clone()),
            new_text,
        };
        let stdlib = &self.state.stdlib;
        let mut out: Vec<CompletionItem> = Vec::new();

        // 1. Stdlib modules: `std.math`, `std.mesh`, …
        for mi in stdlib.modules_sorted() {
            out.push(CompletionItem {
                label: mi.name.to_string(),
                kind: Some(CompletionItemKind::MODULE),
                detail: Some("stdlib module".to_string()),
                documentation: crate::imports::module_docs_from_source(mi.source).map(|d| {
                    Documentation::MarkupContent(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value: d,
                    })
                }),
                sort_text: Some(format!("1{}", mi.name)),
                text_edit: Some(CompletionTextEdit::Edit(edit(mi.name.to_string()))),
                ..Default::default()
            });
        }

        // 2. User modules: files under the roots, named relative to the
        //    document's directory (the way an import spells a sibling module).
        for (name, path) in self.user_modules() {
            let docs = crate::imports::module_docs(&path);
            let documentation = Some(match docs {
                Some(md) => Documentation::MarkupContent(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value: md,
                }),
                None => Documentation::String(path.display().to_string()),
            });
            out.push(CompletionItem {
                label: name.clone(),
                kind: Some(CompletionItemKind::MODULE),
                detail: Some("module".to_string()),
                documentation,
                sort_text: Some(format!("2{name}")),
                text_edit: Some(CompletionTextEdit::Edit(edit(name))),
                ..Default::default()
            });
        }

        out.sort_by(|a, b| a.label.cmp(&b.label));
        out.dedup_by(|a, b| a.label == b.label);
        // Filter by the typed prefix: exact or path-continuing only (`std.ma`
        // keeps `std.math`, not `std.mesh`).
        let matches: Vec<CompletionItem> = out
            .iter()
            .filter(|i| i.label == prefix || i.label.starts_with(&prefix))
            .cloned()
            .collect();
        if matches.is_empty() {
            out
        } else {
            matches
        }
    }

    /// Every `.mcl`/`.mcs` module reachable from this document as
    /// (module name, path): the workspace index when the workspace was scanned,
    /// otherwise a bounded walk of the document's own directory.
    fn user_modules(&self) -> Vec<(String, std::path::PathBuf)> {
        let doc_dir = self.doc.path.parent().map(|p| p.to_path_buf());
        let mut roots: Vec<std::path::PathBuf> = self.state.workspace.roots();
        if roots.is_empty() {
            roots.extend(doc_dir.clone());
        }
        let mut seen = std::collections::HashSet::new();
        let mut out: Vec<(String, std::path::PathBuf)> = Vec::new();
        let mut candidates: Vec<std::path::PathBuf> = self.state.workspace.paths();
        if candidates.is_empty() {
            for root in &roots {
                candidates.extend(crate::imports::walk_modules(root));
            }
        }
        for path in candidates {
            if !seen.insert(path.clone()) {
                continue;
            }
            if let Some(name) = crate::imports::module_name_for_path(&self.doc.path, &path) {
                out.push((name, path));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out.dedup_by(|a, b| a.0 == b.0);
        out
    }

    /// Symbols exported by imported user modules. Metadata is collected in
    /// one pass per module, including signatures and preceding doc comments.
    fn user_module_items(&self, prefix: &str) -> Vec<CompletionItem> {
        let mut out = Vec::new();
        let analysis = self.doc.analysis(&self.state.stdlib);
        let imported_modules = analysis.imported_modules();
        for import in self.doc.imports(&self.state.stdlib) {
            let crate::imports::ImportInfo { symbols, path, .. } = import;
            let Some(path) = path else {
                continue;
            };
            let exported: std::collections::HashSet<&str> =
                symbols.iter().map(String::as_str).collect();
            for (name, meta) in crate::imports::module_symbols_meta(&path) {
                if !name.starts_with(prefix) || !exported.contains(name.as_str()) {
                    continue;
                }
                // Match hover/goto resolution: an imported stdlib symbol
                // wins over a user export with the same name. If the stdlib
                // module is not imported, the user item remains ahead of the
                // stdlib auto-import candidate during deduplication.
                if self.state.stdlib.lookup(&name).is_some_and(|sym| {
                    imported_modules
                        .iter()
                        .any(|module| module.as_str() == sym.module)
                }) {
                    continue;
                }
                let crate::imports::UserSymbolMeta {
                    signature,
                    is_operator,
                    docs,
                    kind_label,
                    ..
                } = meta;
                let (kind, detail) = if let Some(signature) = signature {
                    (
                        if is_operator {
                            CompletionItemKind::OPERATOR
                        } else {
                            CompletionItemKind::FUNCTION
                        },
                        signature,
                    )
                } else {
                    let kind = match kind_label {
                        "mesh binding" => CompletionItemKind::CLASS,
                        "param binding" => CompletionItemKind::PROPERTY,
                        _ => CompletionItemKind::VARIABLE,
                    };
                    (kind, kind_label.to_string())
                };
                let documentation = docs.as_ref().and_then(|docs| docs.to_markdown()).map(|md| {
                    Documentation::MarkupContent(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value: md,
                    })
                });
                out.push(CompletionItem {
                    label: name.clone(),
                    kind: Some(kind),
                    detail: Some(detail),
                    documentation,
                    sort_text: Some(format!("1{name}")),
                    filter_text: Some(name),
                    ..Default::default()
                });
            }
        }
        out
    }

    fn local_items(&self) -> Vec<CompletionItem> {
        // only definitions visible at the cursor (scope + order).
        let analysis = self.doc.analysis(&self.state.stdlib);
        let byte = position_to_byte(&self.doc.rope, self.position);
        let text = self.doc.text();
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for d in analysis.definitions_visible_at(byte) {
            if seen.insert(d.name.clone()) {
                // Lambda-bound names are functions: offer them as such with
                // their signature as detail, like stdlib functions.
                let (kind, detail) = match &d.signature {
                    Some(sig) => (
                        if d.is_operator {
                            CompletionItemKind::OPERATOR
                        } else {
                            CompletionItemKind::FUNCTION
                        },
                        sig.clone(),
                    ),
                    None => (
                        match d.kind {
                            crate::analysis::DefKind::Let => CompletionItemKind::VARIABLE,
                            crate::analysis::DefKind::Var => CompletionItemKind::VARIABLE,
                            crate::analysis::DefKind::Mesh => CompletionItemKind::CLASS,
                            crate::analysis::DefKind::Param => CompletionItemKind::PROPERTY,
                            crate::analysis::DefKind::Arg => CompletionItemKind::VARIABLE,
                        },
                        format!("{:?}", d.kind),
                    ),
                };
                let documentation = if !d.is_builtin {
                    crate::stdlib::docs::decl_stmt_start(&self.doc.ast, d.span)
                        .and_then(|start| {
                            crate::stdlib::docs::extract_preceding(&text, &self.doc.comments, start)
                        })
                        .and_then(|docs| docs.to_markdown())
                        .map(|md| {
                            Documentation::MarkupContent(MarkupContent {
                                kind: MarkupKind::Markdown,
                                value: md,
                            })
                        })
                } else {
                    None
                };
                out.push(CompletionItem {
                    label: d.name.clone(),
                    kind: Some(kind),
                    detail: Some(detail),
                    documentation,
                    sort_text: Some(format!("0{:0>4}", out.len())),
                    filter_text: Some(d.name.clone()),
                    ..Default::default()
                });
            }
        }
        out
    }

    /// Every stdlib symbol (derived from `StdlibIndex`).
    /// Symbols from modules the document does not import yet carry
    /// an `additionalTextEdits` that inserts the import (auto-import).
    fn stdlib_items(&self) -> Vec<CompletionItem> {
        let imported = self.doc.imports(&self.state.stdlib);
        let stdlib = &self.state.stdlib;
        let mut out = Vec::new();
        for mi in stdlib.modules_sorted() {
            let already = imported.iter().any(|m| m.module == mi.name);
            for s in &mi.symbols {
                let item = stdlib_item(s, mi, already, self.import_edit(mi));
                out.push(item);
            }
        }
        // Direction *suffixes* are syntax (`1r`), not symbols: keep the tiny
        // suffix list, gated on the typed word ending in a digit.
        out.extend(self.direction_suffix_items());
        out.extend(keyword_items());
        out
    }

    /// Text edit that inserts `import <module>` at the top of the document
    /// (before the first non-import statement), for auto-import.
    fn import_edit(&self, mi: &ModuleIndex) -> Option<TextEdit> {
        let insert_byte = self.import_insert_byte();
        let range = byte_range_to_lsp(&self.doc.rope, insert_byte..insert_byte);
        Some(TextEdit {
            range,
            new_text: format!("import {}\n", mi.name),
        })
    }

    /// Byte offset where a new import line goes: the end of the leading
    /// import block (or the start of the first other statement).
    fn import_insert_byte(&self) -> usize {
        crate::imports::import_insert_byte(&self.doc.ast, &self.doc.text())
    }

    fn direction_suffix_items(&self) -> Vec<CompletionItem> {
        // Only after a digit (e.g. `1r`, `2.5u`).
        let byte = position_to_byte(&self.doc.rope, self.position);
        let word = typed_word(self.doc, byte);
        if !word.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            return Vec::new();
        }
        [
            ("1r", "[1, 0, 0]"),
            ("1l", "[-1, 0, 0]"),
            ("1u", "[0, 1, 0]"),
            ("1d", "[0, -1, 0]"),
            ("1b", "[0, 0, 1]"),
            ("1f", "[0, 0, -1]"),
        ]
        .iter()
        .map(|(name, val)| CompletionItem {
            label: name.to_string(),
            kind: Some(CompletionItemKind::CONSTANT),
            detail: Some(format!("Direction: {}", val)),
            documentation: Some(Documentation::String(format!("Direction literal: {}", val))),
            sort_text: Some("3".to_string()),
            filter_text: Some(name.to_string()),
            ..Default::default()
        })
        .collect()
    }

    /// Member completion after `.`: attribute names used elsewhere on a base
    /// with the same name (heuristic — MCL is dynamic).
    fn member_items(&self) -> Vec<CompletionItem> {
        let byte = position_to_byte(&self.doc.rope, self.position);
        let text = self.doc.text();
        let Some(before) = text.get(..byte) else {
            return Vec::new();
        };
        // Base identifier directly before the `.`.
        let before_dot = match before.strip_suffix('.') {
            Some(b) => b,
            None => return Vec::new(),
        };
        let base: String = before_dot
            .chars()
            .rev()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if base.is_empty() {
            return Vec::new();
        }
        let mut names: Vec<String> = Vec::new();
        crate::ast::for_each_expr(&self.doc.ast, &mut |e| {
            if let Expression::Access {
                base: b, attribute, ..
            } = e
            {
                if attribute.is_empty() {
                    return; // error-recovered `c.` — no attribute yet
                }
                let is_base = match b.as_ref() {
                    Expression::Identifier(id) => ident_name(&id) == base,
                    _ => false,
                };
                if is_base && !names.contains(attribute) {
                    names.push(attribute.clone());
                }
            }
        });
        names
            .into_iter()
            .map(|n| CompletionItem {
                label: n.clone(),
                kind: Some(CompletionItemKind::PROPERTY),
                detail: Some(format!("property used on {base}")),
                sort_text: Some("0".to_string()),
                filter_text: Some(n.clone()),
                ..Default::default()
            })
            .collect()
    }
}

/// Build one completion item for a stdlib symbol.
fn stdlib_item(
    sym: &Symbol,
    _mi: &ModuleIndex,
    already_imported: bool,
    import_edit: Option<TextEdit>,
) -> CompletionItem {
    let kind = completion_kind(sym);
    let detail = if sym.signature.is_empty() {
        None
    } else if sym.is_operator && !sym.params.is_empty() {
        // Operator calls put the target expression after the braces:
        // `op{x, y} foo` for `let op = operator |target, x, y| ...`.
        let rest: Vec<String> = sym
            .params
            .iter()
            .skip(1)
            .map(|p| match &p.default {
                Some(d) => format!("{} = {d}", p.name),
                None => p.name.clone(),
            })
            .collect();
        Some(format!("{}{{{}}} foo", sym.name, rest.join(", ")))
    } else {
        Some(format!("{}{}", sym.name, sym.signature))
    };
    let documentation = stdlib_docs(sym).map(|md| {
        Documentation::MarkupContent(MarkupContent {
            kind: MarkupKind::Markdown,
            value: md,
        })
    });
    // Relevance: operators/constructors/functions first, then constants,
    // then variables; then by name.
    let rank = match sym.kind {
        SymKind::Operator | SymKind::Constructor | SymKind::Function => "1",
        SymKind::Constant => "2",
        SymKind::Variable => "3",
    };
    CompletionItem {
        label: sym.name.clone(),
        kind: Some(kind),
        detail,
        documentation,
        sort_text: Some(format!("{rank}{}", sym.name)),
        filter_text: Some(sym.name.clone()),
        additional_text_edits: if already_imported {
            None
        } else {
            import_edit.map(|e| vec![e])
        },
        ..Default::default()
    }
}

fn completion_kind(sym: &Symbol) -> CompletionItemKind {
    if sym.is_mesh {
        return CompletionItemKind::CLASS;
    }
    match sym.kind {
        SymKind::Function => CompletionItemKind::FUNCTION,
        SymKind::Operator => CompletionItemKind::OPERATOR,
        SymKind::Constructor => CompletionItemKind::CONSTRUCTOR,
        SymKind::Constant => CompletionItemKind::CONSTANT,
        SymKind::Variable => CompletionItemKind::VARIABLE,
    }
}

fn ident_name(id: &crate::ast::IdentifierExpr) -> &str {
    match &id.name {
        crate::ast::IdentifierRef::Value(n)
        | crate::ast::IdentifierRef::Reference(n)
        | crate::ast::IdentifierRef::Stateful(n) => n,
    }
}

/// The real Monocurl keywords (contextual grammar tokens like `dot`/`block`
/// are not identifiers and are not offered).
fn keyword_items() -> Vec<CompletionItem> {
    const KEYWORDS: &[(&str, &str)] = &[
        ("let", "immutable binding"),
        ("var", "mutable binding"),
        ("mesh", "mesh leader/follower"),
        ("param", "scene parameter"),
        ("import", "import module"),
        ("if", "conditional"),
        ("else", "else branch"),
        ("for", "for loop"),
        ("while", "while loop"),
        ("break", "break loop"),
        ("continue", "continue loop"),
        ("return", "return from lambda"),
        ("print", "print value"),
        ("play", "play animation"),
        ("slide", "slide section"),
        ("anim", "animation block"),
        ("block", "block expression"),
        ("operator", "custom operator"),
        ("in", "in operator"),
        ("and", "logical and"),
        ("or", "logical or"),
        ("not", "logical not"),
        ("nil", "null value"),
    ];
    KEYWORDS
        .iter()
        .map(|(name, desc)| CompletionItem {
            label: name.to_string(),
            kind: Some(CompletionItemKind::KEYWORD),
            detail: Some(desc.to_string()),
            documentation: Some(Documentation::String(desc.to_string())),
            sort_text: Some(format!("4{name}")),
            filter_text: Some(name.to_string()),
            ..Default::default()
        })
        .collect()
}
fn stdlib_docs(s: &crate::stdlib::Symbol) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(o) = &s.docs.overview {
        parts.push(o.clone());
    }
    if let Some(d) = &s.docs.description {
        parts.push(d.clone());
    }
    if !s.params.is_empty() {
        let ps: Vec<String> = s
            .params
            .iter()
            .map(|p| {
                if p.is_ref {
                    format!("&{}", p.name)
                } else {
                    p.name.clone()
                }
            })
            .collect();
        parts.push(format!("Parameters: {}", ps.join(", ")));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

fn prefix_before(doc: &Document, byte: usize) -> String {
    let text = doc.text();
    let upto = match text.get(..byte) {
        Some(s) => s,
        None => return String::new(),
    };
    let chars: Vec<char> = upto
        .chars()
        .rev()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    chars.into_iter().rev().collect()
}
