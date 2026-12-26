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
use crate::state::{Docs, State};
use crate::stdlib::{ModuleIndex, SymKind, Symbol};
use async_lsp::lsp_types::{
    CompletionItem, CompletionItemKind, CompletionTextEdit, Documentation, InsertTextFormat,
    MarkupContent, MarkupKind, Position, TextEdit, Url,
};

pub struct CompletionContext<'a> {
    state: &'a State,
    doc: &'a Document,
    position: Position,
}

/// Opaque data sent back by the client when it asks to resolve a completion
/// item. The initial completion response keeps all editing and sorting fields;
/// only metadata that can be expensive to compute is resolved here.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum CompletionResolveData {
    StdlibSymbol {
        module: String,
        name: String,
    },
    StdlibModule {
        module: String,
    },
    UserSymbol {
        path: String,
        name: String,
    },
    UserModule {
        path: String,
    },
    Local {
        uri: String,
        name: String,
        start: usize,
        end: usize,
    },
    Lint {
        code: String,
    },
}

fn completion_data(data: CompletionResolveData) -> serde_json::Value {
    serde_json::to_value(data).expect("completion resolve data is serializable")
}

/// Fill the lazily computed metadata of an item returned by [`CompletionContext`].
/// Unknown or missing data is returned unchanged, which also makes this safe for
/// clients that send arbitrary completion items back to the server. Local resolve
/// data identifies the originating document in `docs`; stdlib and user-module
/// items do not need a document lookup.
pub fn resolve_completion_item(state: &State, docs: &Docs, item: CompletionItem) -> CompletionItem {
    let local_uri = item
        .data
        .clone()
        .and_then(|value| serde_json::from_value(value).ok())
        .and_then(|data| match data {
            CompletionResolveData::Local { uri, .. } => Some(uri),
            _ => None,
        });
    if let Some(uri) = local_uri {
        let Ok(url) = Url::parse(&uri) else {
            return item;
        };
        let Some(shared) = docs.get(&url) else {
            return item;
        };
        let doc = shared.read();
        return resolve_completion_item_inner(state, item, Some((&url, &doc)));
    }
    resolve_completion_item_inner(state, item, None)
}

/// Resolve an item using a known originating document (useful for embedders
/// that do not use the server's document registry).
pub fn resolve_completion_item_in_document(
    state: &State,
    doc: &Document,
    item: CompletionItem,
) -> CompletionItem {
    resolve_completion_item_inner(state, item, Some((&doc.url, doc)))
}

fn resolve_completion_item_inner(
    state: &State,
    mut item: CompletionItem,
    local_doc: Option<(&Url, &Document)>,
) -> CompletionItem {
    let Some(data) = item
        .data
        .clone()
        .and_then(|value| serde_json::from_value(value).ok())
    else {
        return item;
    };

    match data {
        CompletionResolveData::StdlibSymbol { module, name } => {
            if let Some(symbol) = state.stdlib.lookup_in(&name, &module) {
                item.detail = stdlib_detail(&symbol);
                item.documentation = stdlib_documentation(&symbol);
            }
        }
        CompletionResolveData::StdlibModule { module } => {
            if let Some(module_index) = state.stdlib.module_symbols(&module) {
                item.documentation = crate::imports::module_docs_from_source(module_index.source)
                    .map(markdown_documentation);
            }
        }
        CompletionResolveData::UserSymbol { path, name } => {
            let path = std::path::PathBuf::from(path);
            if let Some(meta) = crate::imports::module_symbol_meta(&path, &name) {
                let (kind, detail) = user_symbol_kind_detail(&meta);
                item.kind = Some(kind);
                item.detail = Some(detail);
                item.documentation = user_symbol_documentation(&meta);
            }
        }
        CompletionResolveData::UserModule { path } => {
            let path = std::path::PathBuf::from(path);
            item.documentation = Some(match crate::imports::module_docs(&path) {
                Some(docs) => markdown_documentation(docs),
                None => Documentation::String(path.display().to_string()),
            });
        }
        CompletionResolveData::Lint { code } => {
            if let Some(documentation) = crate::lint_codes::markdown(&code) {
                item.documentation = Some(markdown_documentation(documentation));
            }
        }
        CompletionResolveData::Local {
            uri,
            name,
            start,
            end,
        } => {
            let Some((expected_uri, doc)) = local_doc else {
                return item;
            };
            if expected_uri.as_str() != uri {
                return item;
            }
            let analysis = doc.analysis(&state.stdlib);
            let Some(definition) = analysis.definitions().iter().find(|definition| {
                definition.name == name
                    && definition.span.start == start
                    && definition.span.end == end
            }) else {
                return item;
            };
            let (kind, detail) = local_kind_detail(definition);
            item.kind = Some(kind);
            item.detail = Some(detail);
            item.documentation = local_documentation(doc, definition);
        }
    }
    item
}

fn markdown_documentation(value: String) -> Documentation {
    Documentation::MarkupContent(MarkupContent {
        kind: MarkupKind::Markdown,
        value,
    })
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
    let content = text.trim_start().trim_start_matches("##").trim_start();
    // Comment tokens include the CR in CRLF; it is not part of the
    // documentation directive or section name being matched.
    content.strip_suffix('\r').unwrap_or(content)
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
    let range = doc.byte_range_to_lsp(replace_range(doc, byte));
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum DirectiveCompletionContext {
    Invalid,
    Name {
        replace: std::ops::Range<usize>,
        prefix: String,
        full_directive: bool,
    },
    Arguments {
        replace: std::ops::Range<usize>,
        prefix: String,
        quoted: bool,
    },
}

/// Recognize a directive being typed without requiring a valid CST node.
/// This is intentionally lexical: an incomplete `#[` is still useful completion
/// context even though tree-sitter may recover it as an error.
fn directive_completion_context(doc: &Document, byte: usize) -> Option<DirectiveCompletionContext> {
    let text = doc.text();
    let line_start = text[..byte].rfind('\n').map(|index| index + 1).unwrap_or(0);
    let before = text.get(line_start..byte)?;
    let leading = before.len() - before.trim_start().len();
    let start = line_start + leading;
    let rest = text.get(start..byte)?;
    let (opener_len, full_directive) = if rest.starts_with("#![") {
        (3, false)
    } else if rest.starts_with("##[") {
        // Doc-comment-style next-item directive.  Do not intercept a bare
        // `##`, which still belongs to doc-comment completion.
        (3, false)
    } else if rest.starts_with("#[") {
        (2, false)
    } else if rest == "#" {
        (1, true)
    } else if rest == "#!" {
        (2, true)
    } else {
        // Ordinary comments and code are not directive completion contexts.
        return None;
    };
    let open_end = start + opener_len;
    let after_open = text.get(open_end..byte)?;
    if after_open.contains(']') {
        return Some(DirectiveCompletionContext::Invalid);
    }

    if let Some(open_paren) = after_open.find('(') {
        let name = after_open[..open_paren].trim();
        if name != "suppress" || after_open[open_paren + 1..].contains(')') {
            return Some(DirectiveCompletionContext::Invalid);
        }
        let args_start = open_end + open_paren + 1;
        let args = text.get(args_start..byte)?;
        // Find an unclosed string argument.  Monocurl uses `%` for string
        // escapes, so skip the escaped character while scanning.
        let mut quote = None;
        let mut escaped = false;
        for (index, character) in args.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if character == '%' && quote.is_some() {
                escaped = true;
                continue;
            }
            if character == '"' {
                if quote.is_some() {
                    quote = None;
                } else {
                    quote = Some(index);
                }
            }
        }
        if let Some(quote_start) = quote {
            let replace_start = args_start + quote_start + 1;
            return Some(DirectiveCompletionContext::Arguments {
                replace: replace_start..byte,
                prefix: text.get(replace_start..byte)?.to_string(),
                quoted: true,
            });
        }
        let argument_start = args
            .rfind(|character| matches!(character, '(' | ','))
            .map(|index| index + 1)
            .unwrap_or(0);
        let whitespace = args[argument_start..]
            .len()
            .saturating_sub(args[argument_start..].trim_start().len());
        let replace_start = args_start + argument_start + whitespace;
        return Some(DirectiveCompletionContext::Arguments {
            replace: replace_start..byte,
            prefix: text.get(replace_start..byte)?.trim().to_string(),
            quoted: false,
        });
    }

    // We are still in the directive name.  Leading whitespace is allowed,
    // but whitespace in the middle of a name ends this completion context.
    let name_offset = after_open
        .find(|character: char| !character.is_whitespace())
        .unwrap_or(after_open.len());
    let replace_start = open_end + name_offset;
    let prefix = text.get(replace_start..byte)?;
    if prefix.chars().any(char::is_whitespace) {
        return Some(DirectiveCompletionContext::Invalid);
    }
    Some(DirectiveCompletionContext::Name {
        replace: replace_start..byte,
        prefix: prefix.to_string(),
        full_directive,
    })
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
        let byte = self.doc.position_to_byte(self.position);
        if let Some(context) = directive_completion_context(self.doc, byte) {
            return self.directive_items(context);
        }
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

    /// Build items for the directive name or diagnostic-code argument at the
    /// cursor.  Invalid/misplaced directive text returns no items rather than
    /// falling through to unrelated symbol completion.
    fn directive_items(&self, context: DirectiveCompletionContext) -> Vec<CompletionItem> {
        match context {
            DirectiveCompletionContext::Invalid => Vec::new(),
            DirectiveCompletionContext::Name {
                replace,
                prefix,
                full_directive,
            } => {
                let edit = |new_text: String| {
                    CompletionTextEdit::Edit(TextEdit {
                        range: self.doc.byte_range_to_lsp(replace.clone()),
                        new_text,
                    })
                };
                ["fmt::skip", "suppress"]
                    .into_iter()
                    .filter(|name| name.starts_with(&prefix))
                    .map(|name| {
                        // The opener is already present in the source.  In
                        // particular, completing after `#` must not insert a
                        // second hash; the user can add one for `##[...]`.
                        let arguments = if name == "suppress" { "()" } else { "" };
                        let new_text = if full_directive {
                            format!("[{name}{arguments}]")
                        } else {
                            format!("{name}{arguments}")
                        };
                        CompletionItem {
                            label: name.to_string(),
                            kind: Some(CompletionItemKind::KEYWORD),
                            detail: Some("Monocurl directive".to_string()),
                            documentation: crate::directives::markdown(name)
                                .map(markdown_documentation),
                            text_edit: Some(edit(new_text)),
                            ..Default::default()
                        }
                    })
                    .collect()
            }
            DirectiveCompletionContext::Arguments {
                replace,
                prefix,
                quoted,
            } => {
                let edit = |new_text: String| {
                    CompletionTextEdit::Edit(TextEdit {
                        range: self.doc.byte_range_to_lsp(replace.clone()),
                        new_text,
                    })
                };
                crate::directives::DirectiveSet::suppressible_codes()
                    .iter()
                    .filter(|code| code.starts_with(&prefix))
                    .map(|code| {
                        let new_text = if quoted {
                            (*code).to_string()
                        } else {
                            format!("\"{code}\"")
                        };
                        let documentation =
                            crate::lint_codes::markdown(code).map(markdown_documentation);
                        CompletionItem {
                            label: (*code).to_string(),
                            kind: Some(CompletionItemKind::CONSTANT),
                            detail: Some("diagnostic code for suppress".to_string()),
                            documentation,
                            data: Some(completion_data(CompletionResolveData::Lint {
                                code: (*code).to_string(),
                            })),
                            text_edit: Some(edit(new_text)),
                            ..Default::default()
                        }
                    })
                    .collect()
            }
        }
    }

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
            .get(replace.start..self.doc.position_to_byte(self.position))
            .unwrap_or("")
            .trim_start()
            .to_string();
        let edit = |new_text: String| TextEdit {
            range: self.doc.byte_range_to_lsp(replace.clone()),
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
                sort_text: Some(format!("1{}", mi.name)),
                text_edit: Some(CompletionTextEdit::Edit(edit(mi.name.to_string()))),
                data: Some(completion_data(CompletionResolveData::StdlibModule {
                    module: mi.name.to_string(),
                })),
                ..Default::default()
            });
        }

        // 2. User modules: files under the roots, named relative to the
        //    document's directory (the way an import spells a sibling module).
        for (name, path) in self.user_modules() {
            out.push(CompletionItem {
                label: name.clone(),
                kind: Some(CompletionItemKind::MODULE),
                detail: Some("module".to_string()),
                sort_text: Some(format!("2{name}")),
                text_edit: Some(CompletionTextEdit::Edit(edit(name))),
                data: Some(completion_data(CompletionResolveData::UserModule {
                    path: path.to_string_lossy().into_owned(),
                })),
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

    /// Symbols exported by imported user modules. Export names are already
    /// available from the lightweight import scanner; signatures, kinds and
    /// documentation are parsed only if the client resolves the selected item.
    fn user_module_items(&self, prefix: &str) -> Vec<CompletionItem> {
        let mut out = Vec::new();
        let analysis = self.doc.analysis(&self.state.stdlib);
        let imported_modules = analysis.imported_modules();
        for import in self.doc.imports(&self.state.stdlib).iter() {
            let crate::imports::ImportInfo { symbols, path, .. } = import;
            let Some(path) = path else {
                continue;
            };
            let path_data = path.to_string_lossy().into_owned();
            for name in symbols {
                if !name.starts_with(prefix) {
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
                out.push(CompletionItem {
                    label: name.clone(),
                    // The exact kind is refined by resolve, when the module's
                    // declaration metadata is available.
                    kind: Some(CompletionItemKind::VARIABLE),
                    sort_text: Some(format!("1{name}")),
                    filter_text: Some(name.clone()),
                    data: Some(completion_data(CompletionResolveData::UserSymbol {
                        path: path_data.clone(),
                        name: name.clone(),
                    })),
                    ..Default::default()
                });
            }
        }
        out
    }

    fn local_items(&self) -> Vec<CompletionItem> {
        // Only definitions visible at the cursor (scope + order). The
        // definition's identity is enough to recompute its detail and docs on
        // resolve without retaining a borrow of the analysis in `data`.
        let analysis = self.doc.analysis(&self.state.stdlib);
        let byte = self.doc.position_to_byte(self.position);
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for d in analysis.definitions_visible_at(byte) {
            if seen.insert(d.name.clone()) {
                // Builtins have no source declaration to resolve again; their
                // cheap detail stays eager, as it was before lazy resolve.
                let (kind, detail, data) = if d.is_builtin {
                    let (kind, detail) = local_kind_detail(d);
                    (kind, Some(detail), None)
                } else {
                    (
                        local_kind(d),
                        None,
                        Some(completion_data(CompletionResolveData::Local {
                            uri: self.doc.url.to_string(),
                            name: d.name.clone(),
                            start: d.span.start,
                            end: d.span.end,
                        })),
                    )
                };
                out.push(CompletionItem {
                    label: d.name.clone(),
                    kind: Some(kind),
                    detail,
                    sort_text: Some(format!("0{:0>4}", out.len())),
                    filter_text: Some(d.name.clone()),
                    data,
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
                let item = stdlib_item(s, &mi, already, self.import_edit(&mi));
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
        let range = self.doc.byte_range_to_lsp(insert_byte..insert_byte);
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
        let byte = self.doc.position_to_byte(self.position);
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
        let byte = self.doc.position_to_byte(self.position);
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

fn local_kind(definition: &crate::analysis::Definition) -> CompletionItemKind {
    if definition.signature.is_some() {
        if definition.is_operator {
            CompletionItemKind::OPERATOR
        } else {
            CompletionItemKind::FUNCTION
        }
    } else {
        match definition.kind {
            crate::analysis::DefKind::Let => CompletionItemKind::VARIABLE,
            crate::analysis::DefKind::Var => CompletionItemKind::VARIABLE,
            crate::analysis::DefKind::Mesh => CompletionItemKind::CLASS,
            crate::analysis::DefKind::Param => CompletionItemKind::PROPERTY,
            crate::analysis::DefKind::Arg => CompletionItemKind::VARIABLE,
        }
    }
}

fn local_kind_detail(definition: &crate::analysis::Definition) -> (CompletionItemKind, String) {
    let detail = match &definition.signature {
        Some(signature) => signature.clone(),
        None => format!("{:?}", definition.kind),
    };
    (local_kind(definition), detail)
}

fn local_documentation(
    doc: &Document,
    definition: &crate::analysis::Definition,
) -> Option<Documentation> {
    if definition.is_builtin {
        return None;
    }
    let text = doc.text();
    crate::stdlib::docs::decl_stmt_start(&doc.ast, definition.span)
        .and_then(|start| crate::stdlib::docs::extract_preceding(&text, &doc.comments, start))
        .and_then(|docs| docs.to_markdown())
        .map(markdown_documentation)
}

/// Build one completion item for a stdlib symbol.
fn stdlib_item(
    sym: &Symbol,
    mi: &ModuleIndex,
    already_imported: bool,
    import_edit: Option<TextEdit>,
) -> CompletionItem {
    let kind = completion_kind(sym);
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
        sort_text: Some(format!("{rank}{}", sym.name)),
        filter_text: Some(sym.name.clone()),
        additional_text_edits: if already_imported {
            None
        } else {
            import_edit.map(|e| vec![e])
        },
        data: Some(completion_data(CompletionResolveData::StdlibSymbol {
            module: mi.name.to_string(),
            name: sym.name.clone(),
        })),
        ..Default::default()
    }
}

fn stdlib_detail(sym: &Symbol) -> Option<String> {
    if sym.signature.is_empty() {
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
    }
}

fn stdlib_documentation(sym: &Symbol) -> Option<Documentation> {
    stdlib_docs(sym).map(markdown_documentation)
}

fn user_symbol_kind_detail(meta: &crate::imports::UserSymbolMeta) -> (CompletionItemKind, String) {
    if let Some(signature) = &meta.signature {
        (
            if meta.is_operator {
                CompletionItemKind::OPERATOR
            } else {
                CompletionItemKind::FUNCTION
            },
            signature.clone(),
        )
    } else {
        let kind = match meta.kind_label {
            "mesh binding" => CompletionItemKind::CLASS,
            "param binding" => CompletionItemKind::PROPERTY,
            _ => CompletionItemKind::VARIABLE,
        };
        (kind, meta.kind_label.to_string())
    }
}

fn user_symbol_documentation(meta: &crate::imports::UserSymbolMeta) -> Option<Documentation> {
    meta.docs
        .as_ref()
        .and_then(|docs| docs.to_markdown())
        .map(markdown_documentation)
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
