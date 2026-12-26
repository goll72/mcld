//! Code actions (quick fixes,.
//!
//! With a request context (`context.diagnostics` / `context.only`) the
//! produced fixes are keyed to the diagnostics at the cursor: the fix of
//! the diagnostic under the cursor is `is_preferred`, and each action
//! carries the diagnostic it resolves. Without a context (range-less
//! "source" requests) every candidate action in range is offered.

use std::collections::HashSet;

use crate::ast::*;
use crate::document::Document;
use crate::stdlib::AsyncStdlibIndex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    Quickfix,
    OrganizeImports,
}

impl ActionKind {
    fn lsp_kind(self) -> async_lsp::lsp_types::CodeActionKind {
        match self {
            Self::Quickfix => async_lsp::lsp_types::CodeActionKind::QUICKFIX,
            Self::OrganizeImports => async_lsp::lsp_types::CodeActionKind::SOURCE_ORGANIZE_IMPORTS,
        }
    }
}

pub struct Action {
    pub title: String,
    pub start: usize,
    pub end: usize,
    pub new_text: String,
    /// A complete workspace edit, used when a rename spans multiple files.
    pub workspace_edit: Option<async_lsp::lsp_types::WorkspaceEdit>,
    /// Whether the primary `start`/`end`/`new_text` edit should be emitted.
    /// Command-only actions leave this false.
    pub apply_edit: bool,
    /// A client-side command to run instead of, or after, an edit.
    pub command: Option<async_lsp::lsp_types::Command>,
    /// Definition identity for matching a diagnostic on any reference to the
    /// binding, not only the reference used as the action's anchor.
    pub definition: Option<crate::ast::Span>,
    /// The lint code this action fixes (quickfixes only).
    pub code: Option<&'static str>,
    /// The diagnostic this action resolves, when produced for one.
    pub diagnostic: Option<async_lsp::lsp_types::Diagnostic>,
    /// Set for the fix of the diagnostic under the cursor.
    pub preferred: bool,
    /// What kind of code action this is (quickfix vs. whole-file source).
    pub kind: ActionKind,
    /// Byte span the action should be associated with for diagnostic
    /// matching. Defaults to the edit range when `None`; import insertions
    /// set it to the unknown-name use so the fix is keyed to that diagnostic
    /// even though the edit is at the top of the file.
    pub anchor: Option<crate::ast::Span>,
}

/// Request context for `compute_with`.
pub struct Context<'a> {
    pub diagnostics: &'a [async_lsp::lsp_types::Diagnostic],
    pub only: Option<&'a [async_lsp::lsp_types::CodeActionKind]>,
    /// Request range start (byte), used for `is_preferred`.
    pub cursor_byte: usize,
}

pub fn compute(doc: &Document, stdlib: &AsyncStdlibIndex) -> Vec<Action> {
    compute_with(doc, stdlib, None)
}

pub fn compute_with(
    doc: &Document,
    stdlib: &AsyncStdlibIndex,
    ctx: Option<&Context>,
) -> Vec<Action> {
    compute_with_roots(doc, stdlib, ctx, &[])
}

/// `compute_with` with the workspace file index available for user-module
/// import suggestions. When `workspace_paths` is empty, the document's own
/// directory is scanned as a fallback.
pub fn compute_with_roots(
    doc: &Document,
    stdlib: &AsyncStdlibIndex,
    ctx: Option<&Context>,
    workspace_paths: &[std::path::PathBuf],
) -> Vec<Action> {
    compute_with_roots_and_workspace(doc, stdlib, ctx, workspace_paths, None, &[])
}

/// Workspace-aware variant used by the LSP server. Open buffers are supplied
/// alongside the index so automatic renames use the same snapshots as manual
/// renames and can produce cross-file edits.
pub fn compute_with_roots_and_workspace(
    doc: &Document,
    stdlib: &AsyncStdlibIndex,
    ctx: Option<&Context>,
    workspace_paths: &[std::path::PathBuf],
    workspace: Option<&crate::workspace::WorkspaceIndex>,
    open_docs: &[(&async_lsp::lsp_types::Url, &Document)],
) -> Vec<Action> {
    // Preserve cross-file rename behavior for callers that provide only a
    // file list rather than a fully initialized WorkspaceIndex.
    let temporary_workspace = if workspace.is_none() && !workspace_paths.is_empty() {
        Some(crate::workspace::WorkspaceIndex::from_paths(
            workspace_paths.to_vec(),
        ))
    } else {
        None
    };
    let workspace = workspace.or(temporary_workspace.as_ref());
    let imports = doc.imports(stdlib);
    let analysis = doc.analysis_with_modules(stdlib, &imports);
    let used_definitions = analysis.used_def_indices();
    let mutated = mutated_names(&doc.ast);

    let mut out = Vec::new();

    // Remove unused explicit imports.
    let import_items: Vec<&Import> = doc
        .ast
        .items
        .iter()
        .filter_map(|item| match item {
            AstItem::Import(imp) => Some(imp),
            _ => None,
        })
        .collect();
    for imp in &import_items {
        let Some(info) = imports.iter().find(|info| info.module == imp.module) else {
            continue;
        };
        if crate::lints::explicit_import_used(info, &analysis) {
            continue;
        }
        let (start, end) = import_removal_range(doc, imp.span);
        out.push(Action {
            title: format!("remove unused import '{}'", imp.module),
            start,
            end,
            new_text: String::new(),
            code: Some("mcld/unused-import"),
            diagnostic: None,
            preferred: false,
            kind: ActionKind::Quickfix,
            anchor: Some(imp.span),
            apply_edit: true,
            workspace_edit: None,
            command: None,
            definition: None,
        });
    }

    // Unknown name that a stdlib symbol or a user-module export can satisfy:
    // insert the missing import at the top of the file.
    for u in analysis.uses() {
        if analysis.use_is_known(u) {
            continue;
        }
        let module = stdlib
            .symbol_module(&u.name)
            .map(str::to_string)
            .or_else(|| crate::imports::find_module_exporting(&doc.path, &u.name, workspace_paths));
        let Some(module) = module else {
            continue;
        };
        if import_items.iter().any(|imp| imp.module == module) {
            continue;
        }
        let insert = crate::imports::import_insert_byte(&doc.ast, &doc.text());
        out.push(Action {
            title: format!("add import '{module}'"),
            start: insert,
            end: insert,
            new_text: format!("import {module}\n"),
            code: Some("mcld/unknown-name"),
            diagnostic: None,
            preferred: false,
            kind: ActionKind::Quickfix,
            anchor: Some(u.span),
            apply_edit: true,
            workspace_edit: None,
            command: None,
            definition: None,
        });
    }

    // Sort and de-duplicate each blank-line-delimited import group while
    // preserving comments and group separators.
    if let Some(action) = organize_imports_action(doc, &import_items) {
        out.push(action);
    }

    // var binding that is never mutated -> let.
    collect_top_statements(&doc.ast.items, &mut |st| {
        if let Statement::Var(v) = st {
            let name = match &v.name {
                Pattern::Identifier { name, .. } => name.clone(),
                _ => return,
            };
            if !mutated.contains(&name) {
                out.push(Action {
                    title: "convert var to let".to_string(),
                    start: v.span.start,
                    end: v.span.start + 3,
                    new_text: "let".to_string(),
                    code: None,
                    diagnostic: None,
                    preferred: false,
                    kind: ActionKind::Quickfix,
                    anchor: None,
                    apply_edit: true,
                    workspace_edit: None,
                    command: None,
                    definition: None,
                });
            }
        }
    });

    // Unused binding (including a lambda argument) -> prefix with '_'. Use
    // definition identity rather than a document-wide name set: a same-named
    // binding in another scope does not make this definition used.
    for (def_idx, d) in analysis.definitions().iter().enumerate() {
        if d.is_builtin || d.name.starts_with('_') || used_definitions.contains(&def_idx) {
            continue;
        }
        out.push(Action {
            title: format!("prefix unused binding '{name}' with '_'", name = d.name),
            start: d.span.start,
            end: d.span.end,
            new_text: format!("_{}", d.name),
            code: Some("mcld/unused"),
            diagnostic: None,
            preferred: false,
            kind: ActionKind::Quickfix,
            anchor: None,
            apply_edit: true,
            workspace_edit: None,
            command: None,
            definition: None,
        });
    }

    // Used underscore bindings need a rename rather than an unused-prefix
    // fix. Exact `_` has no prefix to strip, so offer a command carrying the
    // rename target for clients that implement that workflow. Other names
    // go through the same workspace-aware rename path as manual renames: the
    // quickfix drops the prefix directly, and unsafe capture is rejected
    // instead of falling back to a prompt.
    for (def_idx, def) in analysis.definitions().iter().enumerate() {
        if def.is_builtin || !def.name.starts_with('_') || !used_definitions.contains(&def_idx) {
            continue;
        }
        let uses = analysis.uses_of_def(def_idx);
        let Some(usage) = uses.first().copied() else {
            continue;
        };
        if def.name == "_" {
            out.push(rename_command_action(
                doc,
                &def.name,
                usage,
                "mcld/underscore-used",
                def.span,
            ));
            continue;
        }

        let replacement = def.name.trim_start_matches('_');
        if replacement.is_empty() || crate::rename::validate_new_name(replacement).is_err() {
            continue;
        }
        let position = doc.byte_offset_to_position(usage.span.start);
        let Some(workspace_edit) = crate::rename::rename_in_workspace(
            stdlib,
            doc,
            position,
            replacement,
            workspace,
            open_docs,
        ) else {
            // In particular, do not turn an unsafe rename into a command
            // prompt for this lint.
            continue;
        };
        out.push(Action {
            title: format!("rename '{}' to '{}'", def.name, replacement),
            start: def.span.start,
            end: def.span.end,
            new_text: replacement.to_string(),
            code: Some("mcld/underscore-prefix-used"),
            diagnostic: None,
            preferred: false,
            kind: ActionKind::Quickfix,
            anchor: Some(usage.span),
            apply_edit: false,
            workspace_edit: Some(workspace_edit),
            command: None,
            definition: Some(def.span),
        });
    }

    // lambda with a single return statement -> lambda + expression.
    crate::ast::for_each_expr(&doc.ast, &mut |e| {
        if let Expression::Lambda(l) = e {
            if let LambdaBody::Block(stmts) = &l.body {
                if stmts.len() == 1 {
                    if let Statement::Return(r) = &stmts[0] {
                        if let Some(text) = expr_source_text(&r.value, &doc.text()) {
                            let src = doc.text();
                            let start = l.span.start;
                            let brace = src[start..]
                                .find('{')
                                .map(|i| start + i)
                                .unwrap_or(l.span.end);
                            let args = src[l.span.start..brace].trim_end().to_string();
                            let new_text = format!("{args} {text}");
                            out.push(Action {
                                title: "convert to expression lambda".to_string(),
                                start: l.span.start,
                                end: l.span.end,
                                new_text,
                                code: None,
                                diagnostic: None,
                                preferred: false,
                                kind: ActionKind::Quickfix,
                                anchor: None,
                                apply_edit: true,
                                workspace_edit: None,
                                command: None,
                                definition: None,
                            });
                        }
                    }
                }
            }
        }
    });

    // block expression that only has dot statements -> list literal.
    crate::ast::for_each_expr(&doc.ast, &mut |e| {
        if let Expression::Block(b) = e {
            if b.body.iter().all(|st| matches!(st, Statement::Dot(_))) {
                let mut texts = Vec::new();
                let mut ok = true;
                for st in &b.body {
                    if let Statement::Dot(d) = st {
                        match expr_source_text(&d.value, &doc.text()) {
                            Some(t) => texts.push(t),
                            None => {
                                ok = false;
                                break;
                            }
                        }
                    }
                }
                if ok {
                    let new_text = format!("[{}]", texts.join(", "));
                    out.push(Action {
                        title: "convert to list literal".to_string(),
                        start: b.span.start,
                        end: b.span.end,
                        new_text,
                        code: None,
                        diagnostic: None,
                        preferred: false,
                        kind: ActionKind::Quickfix,
                        anchor: None,
                        apply_edit: true,
                        workspace_edit: None,
                        command: None,
                        definition: None,
                    });
                }
            }
        }
    });

    // redundant parentheses -> strip one layer.
    let paren_source = doc.text();
    for p in crate::parens::redundant_parens_with_source(&doc.ast, &paren_source) {
        let src = &paren_source;
        if let Some(inner) = src.get(p.span.start + 1..p.span.end.saturating_sub(1)) {
            out.push(Action {
                title: "remove redundant parentheses".to_string(),
                start: p.span.start,
                end: p.span.end,
                new_text: inner.trim().to_string(),
                code: Some("mcld/redundant-parens"),
                diagnostic: None,
                preferred: false,
                kind: ActionKind::Quickfix,
                anchor: None,
                apply_edit: true,
                workspace_edit: None,
                command: None,
                definition: None,
            });
        }
    }

    // Effect-less expression statement -> `let _ = <expr>` quickfix.
    crate::ast::walk_events(&doc.ast, &mut |ev| {
        if let WalkEvent::Stmt(st @ Statement::Expression(e)) = ev {
            if crate::semantic_lints::expression_has_no_effect(e) {
                out.push(Action {
                    title: "prefix unused expression with 'let _ ='".to_string(),
                    start: st.span().start,
                    end: st.span().start,
                    new_text: "let _ = ".to_string(),
                    code: Some("mcld/expression-unused"),
                    diagnostic: None,
                    preferred: false,
                    kind: ActionKind::Quickfix,
                    anchor: None,
                    apply_edit: true,
                    workspace_edit: None,
                    command: None,
                    definition: None,
                });
            }
        }
    });

    // Context-driven selection: key fixes to the diagnostics in the
    // request; `is_preferred` marks the fix of the diagnostic under the
    // cursor; `only` filters by action kind.
    let Some(ctx) = ctx else {
        return out;
    };

    let mut selected: Vec<Action> = Vec::new();
    for mut a in out {
        if !kind_allowed(a.kind, ctx.only) {
            continue;
        }
        if a.kind == ActionKind::OrganizeImports {
            // Unlike a range-less source request, an editor code-action
            // request is offered only while the cursor is on an import
            // statement. In particular, do not use the edit's whole-region
            // span here: comments and blank lines between imports do not
            // count as import-statement context.
            if ctx.cursor_byte != usize::MAX
                && !import_items.iter().any(|import| {
                    import.span.start <= ctx.cursor_byte && ctx.cursor_byte <= import.span.end
                })
            {
                continue;
            }
            selected.push(a);
            continue;
        }
        // Quickfix: prefer the diagnostic under the cursor. For a binding
        // rename, `definition` lets a diagnostic on any resolved reference
        // select the single action for that definition.
        let matching = ctx
            .diagnostics
            .iter()
            .find(|d| {
                range_contains(d.range, ctx.cursor_byte, doc)
                    && action_matches_diagnostic(&a, d, doc, &analysis)
            })
            .or_else(|| {
                ctx.diagnostics
                    .iter()
                    .find(|d| action_matches_diagnostic(&a, d, doc, &analysis))
            })
            .cloned();
        if let Some(d) = matching {
            a.diagnostic = Some(d);
            selected.push(a);
            continue;
        }
        // Source action: keep the whole-document actions that overlap the
        // request range (no diagnostic attached).
        if !overlaps_range(a.start, a.end, ctx.cursor_byte) && ctx.cursor_byte != usize::MAX {
            continue;
        }
        selected.push(a);
    }
    // is_preferred: the first action whose diagnostic covers the cursor.
    for a in selected.iter_mut() {
        if let Some(d) = &a.diagnostic {
            if range_contains(d.range, ctx.cursor_byte, doc) {
                a.preferred = true;
                break;
            }
        }
    }
    selected
}

fn action_matches_diagnostic(
    action: &Action,
    diagnostic: &async_lsp::lsp_types::Diagnostic,
    doc: &Document,
    analysis: &crate::analysis::Analysis,
) -> bool {
    if action.code.is_none() || code_of(diagnostic) != action.code {
        return false;
    }
    let anchor = action
        .anchor
        .unwrap_or(crate::ast::Span::new(action.start, action.end));
    if ranges_overlap(diagnostic.range, anchor.start, anchor.end, doc) {
        return true;
    }
    let Some(def_span) = action.definition else {
        return false;
    };
    if ranges_overlap(diagnostic.range, def_span.start, def_span.end, doc) {
        return true;
    }
    let byte = doc.position_to_byte(diagnostic.range.start);
    analysis
        .use_at(byte)
        .and_then(|usage| usage.def_idx)
        .and_then(|idx| analysis.definitions().get(idx))
        .is_some_and(|definition| definition.span == def_span)
}

fn code_of(d: &async_lsp::lsp_types::Diagnostic) -> Option<&'static str> {
    match &d.code {
        Some(async_lsp::lsp_types::NumberOrString::String(s)) => match s.as_str() {
            "mcld/unknown-name" => Some("mcld/unknown-name"),
            "mcld/unused" => Some("mcld/unused"),
            "mcld/underscore-used" => Some("mcld/underscore-used"),
            "mcld/underscore-prefix-used" => Some("mcld/underscore-prefix-used"),
            "mcld/unused-import" => Some("mcld/unused-import"),
            "mcld/redundant-parens" => Some("mcld/redundant-parens"),
            "mcld/expression-unused" => Some("mcld/expression-unused"),
            _ => None,
        },
        _ => None,
    }
}

/// Whether an action of `kind` survives the request's `only` kind filter.
/// LSP kind filtering is hierarchical: `source` includes
/// `source.organizeImports`, while unrelated kinds (e.g. `refactor`) exclude
/// it.
fn kind_allowed(kind: ActionKind, only: Option<&[async_lsp::lsp_types::CodeActionKind]>) -> bool {
    let Some(only) = only else { return true };
    if only.is_empty() {
        return true;
    }
    let action = kind.lsp_kind();
    let action_str = action.as_str();
    only.iter().any(|requested| {
        let requested = requested.as_str();
        requested.is_empty()
            || action_str == requested
            || action_str
                .strip_prefix(requested)
                .is_some_and(|rest| rest.starts_with('.'))
    })
}

fn organize_imports_action(doc: &Document, imports: &[&Import]) -> Option<Action> {
    if imports.is_empty() {
        return None;
    }
    let source = doc.text();
    let first = imports.iter().min_by_key(|import| import.span.start)?;
    let last = imports.iter().max_by_key(|import| import.span.end)?;
    let start = line_start(&source, first.span.start);
    let end = line_content_end(&source, last.span.end);
    let lines = import_source_lines(&source, start, end);
    let raw_groups = split_import_groups(lines)?;
    let mut imports = imports.to_vec();
    imports.sort_by_key(|import| import.span.start);

    let mut output = Vec::new();
    for (lines, separator_after) in raw_groups {
        let group = parse_import_group(doc, &source, &imports, lines, separator_after)?;
        let group = organize_import_group(group);
        for entry in group.entries {
            output.extend(entry.lines);
        }
        output.extend(group.trailing_comments);
        if !group.separator_after.is_empty() {
            output.push(group.separator_after);
        }
    }
    let new_text = join_import_lines(
        output,
        source
            .get(end..)
            .is_some_and(|suffix| suffix.starts_with("\r\n")),
    );
    if new_text == source[start..end] {
        return None;
    }
    Some(Action {
        title: "organize imports".to_string(),
        start,
        end,
        new_text,
        code: None,
        diagnostic: None,
        preferred: false,
        kind: ActionKind::OrganizeImports,
        anchor: None,
        apply_edit: true,
        workspace_edit: None,
        command: None,
        definition: None,
    })
}

#[derive(Clone)]
struct ImportSourceLine {
    start: usize,
    content_end: usize,
    text: String,
}

struct ImportEntry {
    module: String,
    /// Leading comments and the import line, including their original line
    /// endings. Keeping these together preserves comment attachment when the
    /// entry moves within its blank-line-delimited group.
    lines: Vec<String>,
    /// Line-ending-independent identity used for lossless deduplication.
    key: String,
}

struct ImportGroup {
    entries: Vec<ImportEntry>,
    /// Comments after the last import in this group stay in place.
    trailing_comments: Vec<String>,
    /// Blank lines between this group and the next one, verbatim.
    separator_after: String,
}

fn line_start(source: &str, byte: usize) -> usize {
    source[..byte]
        .rfind('\n')
        .map(|index| index + 1)
        .unwrap_or(0)
}

fn line_content_end(source: &str, byte: usize) -> usize {
    let end = source[byte..]
        .find('\n')
        .map(|index| byte + index)
        .unwrap_or(source.len());
    if end > byte && source.as_bytes()[end - 1] == b'\r' {
        end - 1
    } else {
        end
    }
}

fn import_source_lines(source: &str, start: usize, end: usize) -> Vec<ImportSourceLine> {
    let mut lines = Vec::new();
    let mut offset = start;
    for text in source[start..end].split_inclusive('\n') {
        let content_end = offset + text.trim_end_matches(['\r', '\n']).len();
        lines.push(ImportSourceLine {
            start: offset,
            content_end,
            text: text.to_string(),
        });
        offset += text.len();
    }
    lines
}

/// Split only at blank lines. The blank lines themselves are retained as the
/// previous group's separator, so consecutive blank lines are not collapsed.
fn split_import_groups(
    lines: Vec<ImportSourceLine>,
) -> Option<Vec<(Vec<ImportSourceLine>, String)>> {
    let mut groups: Vec<(Vec<ImportSourceLine>, String)> = Vec::new();
    let mut current = Vec::new();
    for line in lines {
        if line.text.trim().is_empty() {
            if current.is_empty() {
                let Some(last) = groups.last_mut() else {
                    // The edit region starts at an import line, so this can
                    // only happen for malformed input. Avoid dropping it.
                    return None;
                };
                last.1.push_str(&line.text);
            } else {
                groups.push((std::mem::take(&mut current), line.text));
            }
        } else {
            current.push(line);
        }
    }
    if !current.is_empty() {
        groups.push((current, String::new()));
    }
    (!groups.is_empty()).then_some(groups)
}

fn parse_import_group(
    doc: &Document,
    source: &str,
    imports: &[&Import],
    lines: Vec<ImportSourceLine>,
    separator_after: String,
) -> Option<ImportGroup> {
    let mut entries = Vec::new();
    let mut pending_comments = Vec::new();
    for line in lines {
        if let Some(import) = imports
            .iter()
            .find(|import| import.span.start >= line.start && import.span.start < line.content_end)
        {
            if !valid_import_line(source, &line, import) {
                return None;
            }
            let mut entry_lines = std::mem::take(&mut pending_comments);
            entry_lines.push(line.text);
            let key = import_entry_key(&entry_lines);
            entries.push(ImportEntry {
                module: import.module.clone(),
                lines: entry_lines,
                key,
            });
        } else if is_comment_only_line(doc, source, &line) {
            pending_comments.push(line.text);
        } else {
            // Do not discard unexpected code while rewriting imports.
            return None;
        }
    }
    Some(ImportGroup {
        entries,
        trailing_comments: pending_comments,
        separator_after,
    })
}

fn valid_import_line(source: &str, line: &ImportSourceLine, import: &Import) -> bool {
    if !source
        .get(line.start..import.span.start)
        .is_some_and(|prefix| prefix.trim().is_empty())
    {
        return false;
    }
    let Some(trailing) = source.get(import.span.end..line.content_end) else {
        return false;
    };
    let mut rest = trailing.trim_start();
    if rest.is_empty() {
        return true;
    }
    if let Some(after_semicolon) = rest.strip_prefix(';') {
        rest = after_semicolon.trim_start();
        if rest.is_empty() {
            return true;
        }
    }
    rest.starts_with('#')
}

fn is_comment_only_line(doc: &Document, source: &str, line: &ImportSourceLine) -> bool {
    let Some(comment) = doc
        .comments
        .iter()
        .find(|comment| comment.span.start >= line.start && comment.span.start < line.content_end)
    else {
        return false;
    };
    let suffix = if comment.span.end <= line.content_end {
        source.get(comment.span.end..line.content_end)
    } else if comment.span.end == line.content_end + 1
        && source.as_bytes().get(line.content_end) == Some(&b'\r')
    {
        // A CRLF comment owns the CR, while `content_end` points before it.
        // There is no additional suffix after the comment's logical text.
        Some("")
    } else {
        None
    };
    source
        .get(line.start..comment.span.start)
        .is_some_and(|prefix| prefix.trim().is_empty())
        && suffix.is_some_and(|suffix| suffix.trim().is_empty())
}

fn import_entry_key(lines: &[String]) -> String {
    lines
        .iter()
        .map(|line| line.trim_end_matches(['\r', '\n']))
        .collect::<Vec<_>>()
        .join("\n")
}

fn organize_import_group(mut group: ImportGroup) -> ImportGroup {
    group
        .entries
        .sort_by(|left, right| left.module.cmp(&right.module));
    // Only identical entries are redundant. If two imports have the same
    // module but different comments, retaining both is safer than dropping a
    // comment while organizing.
    let mut seen = HashSet::new();
    group
        .entries
        .retain(|entry| seen.insert((entry.module.clone(), entry.key.clone())));
    group
}

/// Join source lines without changing the region's final newline convention.
/// The edit region ends before the last import line's newline; if sorting
/// moves a line that lacked one, add a separator only between output lines.
/// `suffix_supplies_cr` records whether the untouched suffix starts with CRLF
/// and can therefore supply the CR for a final commented line.
fn join_import_lines(lines: Vec<String>, suffix_supplies_cr: bool) -> String {
    let len = lines.len();
    // Import lines cannot contain a string literal, so a `#` on the final
    // line unambiguously introduces its trailing comment. If that line used
    // CRLF, its CR belongs to the comment and must survive removal of the
    // final line feed.
    let preserve_final_comment_cr = !suffix_supplies_cr
        && lines
            .last()
            .is_some_and(|line| line.ends_with("\r\n") && line[..line.len() - 2].contains('#'));
    let mut out = String::new();
    for index in 0..len {
        let line = &lines[index];
        out.push_str(line);
        if index + 1 < len && !line.ends_with('\n') {
            let next = &lines[index + 1];
            if next.ends_with("\r\n") || next.starts_with("\r\n") {
                out.push_str("\r\n");
            } else {
                out.push('\n');
            }
        }
    }
    if out.ends_with('\n') {
        out.pop();
        if out.ends_with('\r') && !preserve_final_comment_cr {
            out.pop();
        }
    }
    out
}

/// Range to delete for removing an unused import: the whole line including
/// its terminating newline (and a trailing comment on that line), so the
/// quickfix does not leave behind an empty line or comment fragment.
fn import_removal_range(doc: &Document, span: crate::ast::Span) -> (usize, usize) {
    let text = doc.text();
    let bytes = text.as_bytes();
    let mut end = span.end;
    while end < bytes.len() && matches!(bytes[end], b' ' | b'\t' | b'\r') {
        end += 1;
    }
    if end < bytes.len() && bytes[end] == b'#' {
        while end < bytes.len() && bytes[end] != b'\n' {
            end += 1;
        }
    }
    if end < bytes.len() && bytes[end] == b'\n' {
        end += 1;
    }
    (span.start, end)
}

fn ranges_overlap(
    range: async_lsp::lsp_types::Range,
    start: usize,
    end: usize,
    doc: &Document,
) -> bool {
    let rs = doc.position_to_byte(range.start);
    let re = doc.position_to_byte(range.end);
    if start == end {
        // Insertion point overlaps a diagnostic that covers it.
        return rs <= start && start <= re;
    }
    start < re && rs < end
}

fn range_contains(range: async_lsp::lsp_types::Range, byte: usize, doc: &Document) -> bool {
    let rs = doc.position_to_byte(range.start);
    let re = doc.position_to_byte(range.end);
    rs <= byte && byte <= re
}

/// A source action overlaps the request when the request (a single byte at
/// the cursor, or anything when the range is unknown) intersects its span.
fn overlaps_range(start: usize, end: usize, cursor_byte: usize) -> bool {
    cursor_byte == usize::MAX || (start <= cursor_byte && cursor_byte <= end)
}

/// Build a command-only rename action for a binding whose name cannot be
/// mechanically unwrapped (notably exact `_`). The position is a use of the
/// resolved definition, so a client rename workflow targets the same binding
/// even when several `_` parameters are present.
fn rename_command_action(
    doc: &Document,
    name: &str,
    usage: &crate::analysis::Use,
    code: &'static str,
    definition: crate::ast::Span,
) -> Action {
    let title = format!("rename '{name}'");
    let arguments = vec![serde_json::json!({
        "textDocument": { "uri": doc.url.as_str() },
        "position": doc.byte_offset_to_position(usage.span.start),
    })];
    Action {
        title: title.clone(),
        start: usage.span.start,
        end: usage.span.end,
        new_text: String::new(),
        code: Some(code),
        diagnostic: None,
        preferred: false,
        kind: ActionKind::Quickfix,
        anchor: Some(usage.span),
        apply_edit: false,
        workspace_edit: None,
        command: Some(async_lsp::lsp_types::Command {
            title,
            command: "mcld/rename".to_string(),
            arguments: Some(arguments),
        }),
        definition: Some(definition),
    }
}

fn expr_source_text(e: &Expression, src: &str) -> Option<String> {
    // `Expression::span()` is total: one slice serves every kind, so
    // the "lambda with single return" and "block of dots → list" actions
    // now work on every expression kind.
    let span = e.span();
    src.get(span.start..span.end).map(|s| s.trim().to_string())
}

/// Get the set of mutated variable names in the AST.
pub fn mutated_names(ast: &Ast) -> HashSet<String> {
    let mut out = HashSet::new();
    collect_mutated(ast, &mut out);
    out
}

fn collect_top_statements(items: &[AstItem], f: &mut dyn FnMut(&Statement)) {
    for item in items {
        match item {
            AstItem::Statement(st) => f(st),
            AstItem::Slide(s) => {
                for st in &s.statements {
                    f(st);
                }
            }
            _ => {}
        }
    }
}

fn collect_mutated(ast: &Ast, out: &mut HashSet<String>) {
    for item in &ast.items {
        match item {
            AstItem::Statement(st) => collect_mutated_stmt(st, out),
            AstItem::Slide(s) => {
                for st in &s.statements {
                    collect_mutated_stmt(st, out);
                }
            }
            _ => {}
        }
    }
}

fn collect_mutated_stmt(st: &Statement, out: &mut HashSet<String>) {
    match st {
        Statement::Expression(e) => collect_mutated_expr(e, out),
        Statement::Let(l) => collect_mutated_expr(&l.value, out),
        Statement::Var(v) => collect_mutated_expr(&v.value, out),
        Statement::Mesh(m) => collect_mutated_expr(&m.value, out),
        Statement::Param(p) => collect_mutated_expr(&p.value, out),
        Statement::Print(p) => collect_mutated_expr(&p.value, out),
        Statement::Play(p) => collect_mutated_expr(&p.value, out),
        Statement::Return(r) => collect_mutated_expr(&r.value, out),
        Statement::Dot(d) => collect_mutated_expr(&d.value, out),
        Statement::If(If {
            then, else_branch, ..
        }) => {
            for st in then {
                collect_mutated_stmt(st, out);
            }
            if let Some(es) = else_branch {
                for st in es {
                    collect_mutated_stmt(st, out);
                }
            }
        }
        Statement::For(For { iterable, body, .. }) => {
            collect_mutated_expr(iterable, out);
            for st in body {
                collect_mutated_stmt(st, out);
            }
        }
        Statement::While(While { body, .. }) => {
            for st in body {
                collect_mutated_stmt(st, out);
            }
        }
        _ => {}
    }
}

/// Collect mutated variable names from an expression.
pub fn collect_mutated_expr(e: &Expression, out: &mut HashSet<String>) {
    match e {
        Expression::Assignment { lhs, .. } => {
            // Unwrap parentheses to find the actual target identifier
            let unwrapped_lhs = unparen(lhs);
            collect_mutated_ident(&unwrapped_lhs, out);
            // Also handle indirect assignment via subscript/access
            collect_mutated_base_of_access(&unwrapped_lhs, out);
        }
        Expression::Binary { lhs, rhs, .. } => {
            collect_mutated_expr(lhs, out);
            collect_mutated_expr(rhs, out);
        }
        Expression::Unary { operand, .. } => collect_mutated_expr(operand, out),
        Expression::Parenthesized { inner, .. } => collect_mutated_expr(inner, out),
        Expression::Call {
            function,
            arguments,
            ..
        } => {
            collect_mutated_expr(function, out);
            for a in arguments {
                collect_mutated_expr(&a.value, out);
            }
        }
        Expression::OperatorCall {
            operator,
            arguments,
            target,
            ..
        } => {
            collect_mutated_expr(operator, out);
            for a in arguments {
                collect_mutated_expr(&a.value, out);
            }
            collect_mutated_expr(target, out);
        }
        Expression::Subscript { base, index, .. } => {
            collect_mutated_expr(base, out);
            collect_mutated_expr(index, out);
        }
        Expression::Access { base, .. } => collect_mutated_expr(base, out),
        _ => {}
    }
}

/// Extract the base identifier from access/subscript expressions for mutation tracking.
/// e.g., `arr[i] = 5` -> `arr` is mutated; `obj.field = 5` -> `obj` is mutated.
fn collect_mutated_base_of_access(e: &Expression, out: &mut HashSet<String>) {
    match e {
        Expression::Subscript { base, .. } => collect_mutated_ident(base, out),
        Expression::Access { base, .. } => collect_mutated_ident(base, out),
        _ => {}
    }
}

fn collect_mutated_ident(e: &Expression, out: &mut HashSet<String>) {
    // Unwrap parentheses to find the actual identifier
    let e = unparen(e);
    if let Expression::Identifier(id) = e {
        if let crate::ast::IdentifierRef::Value(n) = &id.name {
            out.insert(n.clone());
        }
    }
}

/// Convert computed actions into LSP `CodeAction` objects.
pub fn to_lsp_actions(
    doc: &Document,
    actions: Vec<Action>,
) -> Vec<async_lsp::lsp_types::CodeActionOrCommand> {
    use async_lsp::lsp_types::{CodeAction, TextEdit, WorkspaceEdit};
    actions
        .into_iter()
        .map(|a| {
            let Action {
                title,
                start,
                end,
                new_text,
                workspace_edit,
                apply_edit,
                command,
                diagnostic,
                preferred,
                kind,
                ..
            } = a;
            let edit = if let Some(edit) = workspace_edit {
                Some(edit)
            } else if apply_edit {
                let mut changes = std::collections::HashMap::new();
                changes.insert(
                    doc.url.clone(),
                    vec![TextEdit {
                        range: doc.byte_range_to_lsp(start..end),
                        new_text,
                    }],
                );
                Some(WorkspaceEdit {
                    changes: Some(changes),
                    document_changes: None,
                    change_annotations: None,
                })
            } else {
                None
            };
            let action = CodeAction {
                title,
                edit,
                command,
                is_preferred: if preferred { Some(true) } else { None },
                disabled: None,
                data: None,
                kind: Some(kind.lsp_kind()),
                diagnostics: diagnostic.map(|d| vec![d]),
            };
            async_lsp::lsp_types::CodeActionOrCommand::CodeAction(action)
        })
        .collect()
}
