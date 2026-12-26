//! Scoped semantic analysis over the AST.
//!
//! A single traversal builds a scope tree (file -> slide -> body ->
//! lambda) recording ordered definitions and uses annotated with their
//! enclosing scope. Name resolution walks from a use's scope outward,
//! considering only definitions visible at that point: in the same scope,
//! definitions appearing before the use; in enclosing scopes, any
//! definition in their region. A use may also resolve to a definition in
//! an enclosing scope regardless of relative order (captures).
//!
//! The same traversal emits the frame-aware diagnostics historically
//! produced by a second, duplicate walk: parameter shadowing (both
//! directions), required-before-default lambda arguments, and lambda
//! capture of mutable variables.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::ast::*;
use crate::stdlib::AsyncStdlibIndex;

/// Observability hook: counts `analyze` invocations so tests (and
/// diagnostics) can assert the document analysis cache prevents
/// recomputation.
pub static ANALYZE_CALLS: AtomicUsize = AtomicUsize::new(0);

/// Kind of a binding definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefKind {
    Let,
    Var,
    Mesh,
    Param,
    Arg,
}

/// A compiler-prelude global: always in scope in every section and file.
#[derive(Debug, Clone, Copy)]
pub struct PreludeGlobal {
    pub name: &'static str,
    /// Initializer the reference compiler evaluates for the implicit param.
    pub initializer: &'static str,
    pub description: &'static str,
}

/// Implicit top-level `param` globals defined by the reference compiler's
/// prelude (`compile_prelude`): `camera = initial_camera()` and
/// `background = initial_background()`.
pub const PRELUDE_GLOBALS: &[PreludeGlobal] = &[
    PreludeGlobal {
        name: "camera",
        initializer: "initial_camera()",
        description: "Active scene camera. Defaults to `DEFAULT_CAMERA` (`initial_camera()`); assign `camera = Camera(...)` to change it.",
    },
    PreludeGlobal {
        name: "background",
        initializer: "initial_background()",
        description: "Active scene background. Defaults to `DEFAULT_BACKGROUND` (`initial_background()`, solid white); assign e.g. `background = WHITE` to change it.",
    },
];

/// Metadata for a compiler-prelude global by name.
pub fn prelude_global(name: &str) -> Option<&'static PreludeGlobal> {
    PRELUDE_GLOBALS.iter().find(|g| g.name == name)
}

/// Parameter metadata recorded on function/operator definitions for call-site
/// checks (reference alignment, arity, labels) and inlay hints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamInfo {
    pub name: String,
    pub is_reference: bool,
    pub has_default: bool,
}

/// A definition: a bound name, its span, enclosing scope, and order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Definition {
    pub name: String,
    pub kind: DefKind,
    pub span: Span,
    pub scope_id: usize,
    pub seq: usize,
    /// True for lambda parameters declared as `&ref` arguments.
    pub is_reference: bool,
    /// Lambda signature (`|a, b = 1|`, or operator call syntax
    /// `op{x, y} foo`) when the binding's value is a lambda — i.e. the
    /// binding is a function, not a plain value.
    pub signature: Option<String>,
    /// Lambda parameters when the binding's value is a lambda, for call-site
    /// checks and inlay hints; `None` otherwise.
    pub params: Option<Vec<ParamInfo>>,
    /// True when the binding's lambda is wrapped in `operator |...|`.
    pub is_operator: bool,
    /// Source span of the callable lambda, including lambdas inferred through
    /// aliases and calls. This lets hover render the actual parameter list.
    pub lambda_span: Option<Span>,
    /// If this callable returns another lambda, its source span.
    pub return_lambda_span: Option<Span>,
    /// True for implicit compiler-prelude globals (`camera`, `background`):
    /// not textually declared in the document (their span is empty).
    pub is_builtin: bool,
}

/// An identifier use and its enclosing scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Use {
    pub name: String,
    pub span: Span,
    pub scope_id: usize,
    pub seq: usize,
    /// Index of the definition this use resolves to, if any.
    pub def_idx: Option<usize>,
}

/// Diagnostic produced during analysis (span + message; severity is
/// decided by the lints layer, which owns LSP types).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalysisDiag {
    pub span: Span,
    pub message: String,
    pub code: &'static str,
}

/// One node of the scope tree.
#[derive(Debug, Clone)]
pub struct Scope {
    pub parent: Option<usize>,
    pub span: Span,
    /// Definition indices into `Analysis::definitions`, in order.
    pub defs: Vec<usize>,
    /// Name -> definition indices in this scope, in definition order.
    /// Maintained incrementally so resolution and shadow checks are
    /// O(defs with that name) instead of O(defs in scope).
    pub by_name: HashMap<String, Vec<usize>>,
}

#[derive(Debug, Clone, Default)]
pub struct Analysis {
    scopes: Vec<Scope>,
    /// Scope indices sorted by span start, for `scope_at` containment
    /// queries (built once per analysis).
    scope_order: Vec<usize>,
    definitions: Vec<Definition>,
    /// All defined names, built once in `finalize_scopes` for O(1)
    /// `is_known` instead of a linear scan per query.
    def_names: HashSet<String>,
    uses: Vec<Use>,
    stdlib_names: HashSet<String>,
    /// Modules the document imports (from the AST's `import` statements).
    imported_modules: Vec<String>,
    /// User-module paths for exported names, used by cross-file features such
    /// as semantic tokens. Stdlib names are resolved through `StdlibIndex`.
    imported_user_symbols: HashMap<String, PathBuf>,
    diags: Vec<AnalysisDiag>,
}

impl Analysis {
    pub fn definitions(&self) -> &[Definition] {
        &self.definitions
    }

    pub fn uses(&self) -> &[Use] {
        &self.uses
    }

    pub fn diagnostics(&self) -> &[AnalysisDiag] {
        &self.diags
    }

    pub fn scopes(&self) -> &[Scope] {
        &self.scopes
    }

    /// Deepest scope whose region contains `byte`.
    pub fn scope_at(&self, byte: usize) -> Option<usize> {
        // Only scopes that begin before the query byte can contain it.
        let prefix = self
            .scope_order
            .partition_point(|&i| self.scopes[i].span.start <= byte);
        let mut best: Option<usize> = None;
        let mut best_len: Option<usize> = None;
        for &i in &self.scope_order[..prefix] {
            let s = &self.scopes[i];
            if s.span.start <= byte && byte <= s.span.end {
                let len = s.span.end.saturating_sub(s.span.start);
                if best_len.is_none_or(|bl| len < bl) {
                    best_len = Some(len);
                    best = Some(i);
                }
            }
        }
        best
    }

    /// Resolve `name` used at byte `byte` (scope by containment).
    pub fn resolve(&self, name: &str, byte: usize) -> Option<&Definition> {
        self.scope_at(byte)
            .and_then(|sid| self.resolve_in(name, sid, byte))
    }

    /// Resolve `name` in scope `sid` at byte `byte`.
    pub fn resolve_in(&self, name: &str, sid: usize, byte: usize) -> Option<&Definition> {
        self.resolve_in_idx(name, sid, byte, None)
            .map(|i| &self.definitions[i])
    }

    /// Index-returning core of `resolve_in`.
    /// If `use_seq` is provided, only consider definitions with `seq <= use_seq`.
    pub fn resolve_in_idx(
        &self,
        name: &str,
        sid: usize,
        byte: usize,
        use_seq: Option<usize>,
    ) -> Option<usize> {
        let mut cur = Some(sid);
        let mut first = true;
        while let Some(id) = cur {
            let scope = &self.scopes[id];
            // Same-name definitions in reverse order (latest first),
            // via the per-scope name index.
            let empty: &[usize] = &[];
            let candidates = scope
                .by_name
                .get(name)
                .map(|v| v.as_slice())
                .unwrap_or(empty);
            for &didx in candidates.iter().rev() {
                let d = &self.definitions[didx];
                // If use_seq is provided, only consider definitions added before the use
                if let Some(use_seq) = use_seq {
                    if d.seq > use_seq {
                        continue;
                    }
                }
                let visible_here = if first { d.span.start <= byte } else { true };
                if visible_here {
                    return Some(didx);
                }
            }
            first = false;
            cur = scope.parent;
        }
        None
    }

    pub fn resolve_use(&self, u: &Use) -> Option<&Definition> {
        u.def_idx.map(|i| &self.definitions[i])
    }

    /// Index-returning resolution for lint bookkeeping.
    pub fn resolve_use_idx(&self, u: &Use) -> Option<usize> {
        u.def_idx
    }

    /// Indices of definitions that at least one use resolves to.
    pub fn used_def_indices(&self) -> std::collections::HashSet<usize> {
        self.uses
            .iter()
            .filter_map(|u| self.resolve_use_idx(u))
            .collect()
    }

    /// Scope-aware `&ref` check: the name resolved at `byte` must be a

    /// Scope-aware `&ref` check: the name resolved at `byte` must be a
    /// reference argument of the lambda that binds it.
    pub fn is_ref_arg_at(&self, name: &str, byte: usize) -> bool {
        self.resolve(name, byte).is_some_and(|d| d.is_reference)
    }

    /// Modules the document explicitly imports (strict resolution basis for
    /// hover/goto/completion; diagnostics may auto-import more).
    pub fn imported_modules(&self) -> &[String] {
        &self.imported_modules
    }

    /// Path of the user module exporting `name`, when it is an explicit import.
    pub fn imported_user_symbol_path(&self, name: &str) -> Option<&PathBuf> {
        self.imported_user_symbols.get(name)
    }

    pub fn is_known(&self, name: &str) -> bool {
        // `def_names` is built by `finalize_scopes`; fall back to a scan
        // for hand-built analyses that never finalized.
        let known = if self.def_names.is_empty() {
            self.definitions.iter().any(|d| d.name == name)
        } else {
            self.def_names.contains(name)
        };
        known || self.stdlib_names.contains(name)
    }

    /// Is `name` resolvable at this specific use (scope + order)?
    /// Stricter than `is_known`: a later definition does not count.
    pub fn use_is_known(&self, u: &Use) -> bool {
        self.resolve_use(u).is_some() || self.stdlib_names.contains(&u.name)
    }

    pub fn use_at(&self, byte: usize) -> Option<&Use> {
        self.uses
            .iter()
            .find(|u| u.span.start <= byte && byte < u.span.end)
    }

    /// The definition whose name token is exactly `span` (for goto/hover on
    /// a binding name located by the cursor pass).
    pub fn definition_at(&self, span: Span) -> Option<&Definition> {
        self.definitions
            .iter()
            .find(|d| !d.is_builtin && d.span == span)
    }

    /// The definition whose name token contains `byte` (innermost).
    pub fn definition_at_byte(&self, byte: usize) -> Option<&Definition> {
        self.definitions
            .iter()
            .filter(|d| !d.is_builtin && d.span.start <= byte && byte < d.span.end)
            .min_by_key(|d| d.span.end - d.span.start)
    }

    /// Definitions visible at `byte`: enclosing scopes plus earlier
    /// definitions in the current scope — the same visibility rule as
    /// `resolve_in_idx`. Innermost bindings shadow outer ones.
    pub fn definitions_visible_at(&self, byte: usize) -> Vec<&Definition> {
        let Some(sid) = self.scope_at(byte) else {
            return Vec::new();
        };
        let mut out: Vec<&Definition> = Vec::new();
        let mut cur = Some(sid);
        let mut first = true;
        while let Some(id) = cur {
            let scope = &self.scopes[id];
            for &didx in &scope.defs {
                let d = &self.definitions[didx];
                if !first || d.span.start <= byte {
                    out.push(d);
                }
            }
            first = false;
            cur = scope.parent;
        }
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        out.retain(|d| seen.insert(d.name.as_str()));
        out
    }

    /// Uses that resolve to definition `def_idx` (scope-correct and shadow-aware, unlike name-only matching).
    pub fn uses_of_def(&self, def_idx: usize) -> Vec<&Use> {
        self.uses
            .iter()
            .filter(|u| u.def_idx == Some(def_idx))
            .collect()
    }
    /// Index of `def` in `definitions()` (value equality; callers may hold
    /// either a borrow or an owned clone of the definition).
    pub fn def_index_of(&self, def: &Definition) -> Option<usize> {
        self.definitions.iter().position(|d| *d == *def)
    }
}

// ---------------------------------------------------------------------------
// Traversal
// ---------------------------------------------------------------------------

struct Builder<'a> {
    analysis: Analysis,
    /// Use span -> index into `analysis.uses`, for O(1) lookup during
    /// lambda inference instead of a linear scan per inferred binding.
    use_by_span: HashMap<Span, usize>,
    scope_stack: Vec<usize>,
    seq: usize,
    /// One frame per lambda currently being walked, innermost last. Each
    /// use is recorded on the innermost frame only, so capture
    /// diagnostics fire exactly once.
    lambda_stack: Vec<LambdaFrame>,
    ast: &'a Ast,
}

/// Uses recorded inside one lambda body, as indices into
/// `Analysis::uses` (recorded uses are never reordered or removed).
struct LambdaFrame {
    span: Span,
    uses: Vec<usize>,
}

/// The callable shape inferred for an expression. Spans, rather than AST
/// node IDs, remain stable across incremental AST rebuilds. Carries the
/// lambda's rendered signature pieces and parameters so callers don't
/// need a second whole-AST lookup for the same lambda.
#[derive(Debug, Clone)]
struct InferredFunction {
    lambda_span: Span,
    return_lambda_span: Option<Span>,
    params: Vec<ParamInfo>,
    /// `lambda_signature` rendering of the lambda.
    signature: String,
    /// Braces part of `operator_call_signature` rendering (args after
    /// the implicit target), without the binding name.
    operator_parts: String,
}

pub fn analyze(
    ast: &Ast,
    _stdlib: &AsyncStdlibIndex,
    imported: &[crate::imports::ImportInfo],
) -> Analysis {
    ANALYZE_CALLS.fetch_add(1, Ordering::SeqCst);
    let mut names = HashSet::new();
    let mut imported_user_symbols = HashMap::new();
    for m in imported {
        for s in &m.symbols {
            names.insert(s.clone());
            if let Some(path) = &m.path {
                imported_user_symbols
                    .entry(s.clone())
                    .or_insert_with(|| path.clone());
            }
        }
    }
    let module_names: Vec<String> = imported.iter().map(|i| i.module.clone()).collect();
    let mut b = Builder {
        analysis: Analysis {
            stdlib_names: names,
            imported_modules: module_names,
            imported_user_symbols,
            ..Analysis::default()
        },
        use_by_span: HashMap::new(),
        scope_stack: Vec::new(),
        seq: 0,
        lambda_stack: Vec::new(),
        ast,
    };
    // Whole-document extent: not all statements carry spans (e.g.
    // expression statements), so derive from zero to infinity; inner
    // scopes still win by containment size in `scope_at`.
    let file_span = Span::new(0, usize::MAX);
    let root_scope = b.push_scope(file_span);
    // Prelude globals are in scope in every file (they are implicit top-level
    // `param` variables in the reference compiler). They share seq 0 so they
    // do not shift user definition sequence numbers.
    for global in PRELUDE_GLOBALS {
        let idx = b.analysis.definitions.len();
        b.analysis.definitions.push(Definition {
            name: global.name.to_string(),
            kind: DefKind::Param,
            span: Span::new(0, 0),
            scope_id: root_scope,
            seq: 0,
            is_reference: false,
            signature: None,
            params: None,
            is_operator: false,
            lambda_span: None,
            return_lambda_span: None,
            is_builtin: true,
        });
        b.analysis.scopes[root_scope].defs.push(idx);
        b.analysis.scopes[root_scope]
            .by_name
            .entry(global.name.to_string())
            .or_default()
            .push(idx);
    }
    b.walk_items(&ast.items);
    b.pop_scope();
    b.analysis.finalize_scopes();
    b.analysis
}

impl Analysis {
    /// Sort scope indices by span start once; `scope_at` then only scans the
    /// scopes that begin before the query byte instead of all scopes.
    fn finalize_scopes(&mut self) {
        let mut order: Vec<usize> = (0..self.scopes.len()).collect();
        order.sort_by_key(|&i| self.scopes[i].span.start);
        self.scope_order = order;
        self.def_names = self.definitions.iter().map(|d| d.name.clone()).collect();
    }
}
impl Builder<'_> {
    fn next_seq(&mut self) -> usize {
        let s = self.seq;
        self.seq += 1;
        s
    }

    fn push_scope(&mut self, span: Span) -> usize {
        let parent = self.scope_stack.last().copied();
        let id = self.analysis.scopes.len();
        self.analysis.scopes.push(Scope {
            parent,
            span,
            defs: Vec::new(),
            by_name: HashMap::new(),
        });
        self.scope_stack.push(id);
        id
    }

    fn pop_scope(&mut self) {
        self.scope_stack.pop();
    }

    fn cur_scope(&self) -> usize {
        *self.scope_stack.last().expect("scope stack non-empty")
    }

    fn define(&mut self, name: &str, kind: DefKind, span: Span) {
        self.define_ref(name, kind, span, false);
    }

    fn define_ref(&mut self, name: &str, kind: DefKind, span: Span, is_reference: bool) {
        self.push_definition(name, kind, span, is_reference, None, None, false);
    }

    /// Define a function binding: a `let`/`var` whose value is a lambda.
    /// The signature is recorded so hover/completion can present it like a
    /// stdlib function.
    fn define_fn(
        &mut self,
        name: &str,
        kind: DefKind,
        span: Span,
        signature: String,
        params: Vec<ParamInfo>,
        is_operator: bool,
        lambda_span: Span,
        return_lambda_span: Option<Span>,
    ) {
        self.push_definition(
            name,
            kind,
            span,
            false,
            Some(signature),
            Some(params),
            is_operator,
        );
        let definition = self
            .analysis
            .definitions
            .last_mut()
            .expect("definition just pushed");
        definition.lambda_span = Some(lambda_span);
        definition.return_lambda_span = return_lambda_span;
    }

    fn push_definition(
        &mut self,
        name: &str,
        kind: DefKind,
        span: Span,
        is_reference: bool,
        signature: Option<String>,
        params: Option<Vec<ParamInfo>>,
        is_operator: bool,
    ) {
        let sid = self.cur_scope();
        let seq = self.next_seq();
        let idx = self.analysis.definitions.len();
        self.analysis.definitions.push(Definition {
            name: name.to_string(),
            kind,
            span,
            scope_id: sid,
            seq,
            is_reference,
            signature,
            params,
            is_operator,
            lambda_span: None,
            return_lambda_span: None,
            is_builtin: false,
        });
        self.analysis.scopes[sid].defs.push(idx);
        match self.analysis.scopes[sid].by_name.get_mut(name) {
            Some(v) => v.push(idx),
            None => {
                self.analysis.scopes[sid]
                    .by_name
                    .insert(name.to_string(), vec![idx]);
            }
        }
    }

    fn record_use(&mut self, name: &str, span: Span) {
        let sid = self.cur_scope();
        let seq = self.next_seq();
        // Resolve the use at this point to capture the correct binding.
        // Pass the use's seq so we only consider definitions added before this use.
        let def_idx = self
            .analysis
            .resolve_in_idx(name, sid, span.start, Some(seq));
        let u = Use {
            name: name.to_string(),
            span,
            scope_id: sid,
            seq,
            def_idx,
        };
        let idx = self.analysis.uses.len();
        self.use_by_span.entry(span).or_insert(idx);
        self.analysis.uses.push(u);
        if let Some(frame) = self.lambda_stack.last_mut() {
            frame.uses.push(idx);
        }
    }

    fn diag_code(&mut self, span: Span, message: String, code: &'static str) {
        self.analysis.diags.push(AnalysisDiag {
            span,
            message,
            code,
        });
    }

    fn check_shadow(&mut self, name: &str, kind: DefKind, span: Span) {
        let mut cur = Some(self.cur_scope());
        let mut has_param = false;
        let mut has_any = false;
        while let Some(id) = cur {
            let scope = &self.analysis.scopes[id];
            if let Some(idxs) = scope.by_name.get(name) {
                for &didx in idxs {
                    let d = &self.analysis.definitions[didx];
                    // Lambda arguments in the reference compiler are not
                    // checked against the prelude globals (e.g. the stdlib's
                    // `|&camera|` parameter), so ignore prelude builtins here.
                    if kind == DefKind::Arg && d.is_builtin {
                        continue;
                    }
                    has_any = true;
                    if d.kind == DefKind::Param {
                        has_param = true;
                    }
                }
            }
            cur = scope.parent;
        }
        if has_param && kind != DefKind::Param {
            self.diag_code(
                span,
                format!("cannot shadow 'param' variable '{name}'"),
                "mcld/shadow-param",
            );
        } else if kind == DefKind::Param && has_any {
            self.diag_code(
                span,
                format!("'param' variable '{name}' cannot shadow an existing variable"),
                "mcld/shadow-param",
            );
        }
    }

    fn define_pattern(&mut self, pattern: &Pattern, kind: DefKind) {
        match pattern {
            Pattern::Identifier { span, name } => {
                self.check_shadow(name, kind, *span);
                self.define(name, kind, *span);
            }
            Pattern::List { items, .. } => {
                for item in items {
                    self.define_pattern(item, kind);
                }
            }
        }
    }

    /// Infer the callable shape of a lambda we already hold (no AST
    /// search). Block bodies and other control flow remain unknown in
    /// this first inference pass; inline lambda returns are the useful
    /// curried case.
    fn inferred_from_lambda(&self, lambda: &Lambda, depth: usize) -> Option<InferredFunction> {
        if depth > 16 {
            return None;
        }
        let return_lambda_span = match &lambda.body {
            LambdaBody::Inline(inner) => self
                .infer_expression(inner, depth + 1)
                .map(|function| function.lambda_span),
            LambdaBody::Block(_) => None,
        };
        let params: Vec<ParamInfo> = lambda
            .args
            .iter()
            .map(|a| ParamInfo {
                name: a.name.clone(),
                is_reference: a.is_reference,
                has_default: a.default.is_some(),
            })
            .collect();
        // Operator rendering skips the implicit trailing target (the
        // first parameter), mirroring `operator_call_signature`.
        let operator_parts = lambda
            .args
            .iter()
            .skip(1)
            .map(|a| {
                let mut s = if a.is_reference {
                    format!("&{}", a.name)
                } else {
                    a.name.clone()
                };
                if let Some(d) = &a.default {
                    s.push_str(" = ");
                    s.push_str(&crate::ast::literal_default_text(d));
                }
                s
            })
            .collect::<Vec<_>>()
            .join(", ");
        Some(InferredFunction {
            lambda_span: lambda.span,
            return_lambda_span,
            params,
            signature: crate::ast::lambda_signature(lambda),
            operator_parts,
        })
    }

    /// Look up a lambda by its stable source span and infer what it returns.
    fn function_at_span(&self, span: Span, depth: usize) -> Option<InferredFunction> {
        if depth > 16 {
            return None;
        }
        let lambda = crate::cursor::lambda_with_span(self.ast, span)?;
        self.inferred_from_lambda(lambda, depth)
    }

    /// Infer only callable shapes: direct lambdas, aliases, and ordinary
    /// calls whose callee returns a lambda. No argument substitution or
    /// numeric/type unification is attempted.
    fn infer_expression(&self, expr: &Expression, depth: usize) -> Option<InferredFunction> {
        if depth > 16 {
            return None;
        }
        if let Some(lambda) = crate::ast::value_lambda(expr) {
            return self.inferred_from_lambda(lambda, depth);
        }
        match crate::ast::unparen(expr) {
            Expression::Identifier(id) => {
                let idx = self.use_by_span.get(&id.span)?;
                let definition = self.analysis.resolve_use(&self.analysis.uses[*idx])?;
                let span = definition.lambda_span?;
                self.function_at_span(span, depth + 1)
            }
            Expression::Call {
                function,
                native: false,
                ..
            } => {
                let callee = self.infer_expression(function, depth + 1)?;
                let span = callee.return_lambda_span?;
                self.function_at_span(span, depth + 1)
            }
            _ => None,
        }
    }

    /// Define a `let`/`var` binding, recording function-ness when the value
    /// is a lambda or an expression inferred to return one. The resulting
    /// metadata is shared by hover, completion, semantic tokens, and call
    /// validation.
    fn define_binding(&mut self, pattern: &Pattern, value: &Expression, kind: DefKind) {
        if let Pattern::Identifier { span, name } = pattern {
            if let Some(inferred) = self.infer_expression(value, 0) {
                self.check_shadow(name, kind, *span);
                let is_operator = crate::ast::value_is_operator(value);
                let signature = if is_operator {
                    format!("{name}{{{}}} foo", inferred.operator_parts)
                } else {
                    inferred.signature.clone()
                };
                self.define_fn(
                    name,
                    kind,
                    *span,
                    signature,
                    inferred.params.clone(),
                    is_operator,
                    inferred.lambda_span,
                    inferred.return_lambda_span,
                );
                return;
            }
        }
        self.define_pattern(pattern, kind);
    }

    fn walk_items(&mut self, items: &[AstItem]) {
        for item in items {
            match item {
                AstItem::Import(_) => {}
                AstItem::Statement(st) => self.walk_stmt(st),
                AstItem::Slide(s) => {
                    self.push_scope(s.span);
                    self.walk_stmts(&s.statements);
                    self.pop_scope();
                }
            }
        }
    }

    fn walk_stmts(&mut self, stmts: &[Statement]) {
        for st in stmts {
            self.walk_stmt(st);
        }
    }

    fn walk_stmt(&mut self, st: &Statement) {
        match st {
            Statement::Import(_) => {}
            Statement::Let(l) => {
                self.walk_expr(&l.value);
                self.define_binding(&l.name, &l.value, DefKind::Let);
            }
            Statement::Var(v) => {
                self.walk_expr(&v.value);
                self.define_binding(&v.name, &v.value, DefKind::Var);
            }
            Statement::Mesh(m) => {
                let def_span = m.name_span.unwrap_or(m.span);
                self.check_shadow(&m.name, DefKind::Mesh, def_span);
                self.walk_expr(&m.value);
                self.define(&m.name, DefKind::Mesh, def_span);
            }
            Statement::Param(p) => {
                let def_span = p.name_span.unwrap_or(p.span);
                self.check_shadow(&p.name, DefKind::Param, def_span);
                self.walk_expr(&p.value);
                self.define(&p.name, DefKind::Param, def_span);
            }
            Statement::Print(p) => self.walk_expr(&p.value),
            Statement::Play(p) => self.walk_expr(&p.value),
            Statement::Return(r) => self.walk_expr(&r.value),
            Statement::Dot(d) => self.walk_expr(&d.value),
            Statement::Expression(e) => self.walk_expr(e),
            Statement::If(i) => {
                self.walk_expr(&i.condition);
                self.push_scope(span_or_stmt_span(&i.then, i.span));
                self.walk_stmts(&i.then);
                self.pop_scope();
                if let Some(es) = &i.else_branch {
                    self.push_scope(span_or_stmt_span(es, i.span));
                    self.walk_stmts(es);
                    self.pop_scope();
                }
            }
            Statement::For(f) => {
                // The iterable is evaluated in the *enclosing* scope:
                // `for (q in q)` must not resolve the iterable to the loop
                // variable itself.
                self.walk_expr(&f.iterable);
                self.push_scope(f.span);
                self.define_pattern(&f.pattern, DefKind::Let);
                self.walk_stmts(&f.body);
                self.pop_scope();
            }
            Statement::While(w) => {
                self.walk_expr(&w.condition);
                self.push_scope(w.span);
                self.walk_stmts(&w.body);
                self.pop_scope();
            }
            Statement::Break(_) | Statement::Continue(_) => {}
        }
    }

    fn walk_expr(&mut self, e: &Expression) {
        match e {
            Expression::Literal(l) => self.walk_literal(l),
            Expression::Identifier(id) => {
                let name = match &id.name {
                    IdentifierRef::Value(n)
                    | IdentifierRef::Reference(n)
                    | IdentifierRef::Stateful(n) => n,
                };
                self.record_use(name, id.span);
            }
            Expression::Lambda(l) => self.walk_lambda(l),
            Expression::Operator(inner) => self.walk_expr(inner),
            Expression::Block(b) => {
                self.push_scope(b.span);
                self.walk_stmts(&b.body);
                self.pop_scope();
            }
            Expression::Anim(a) => {
                self.push_scope(a.span);
                self.walk_stmts(&a.body);
                self.pop_scope();
            }
            Expression::Binary { lhs, rhs, .. } => {
                self.walk_expr(lhs);
                self.walk_expr(rhs);
            }
            Expression::Assignment { lhs, rhs, .. } => {
                self.walk_expr(lhs);
                self.walk_expr(rhs);
            }
            Expression::Unary { operand, .. } => self.walk_expr(operand),
            Expression::Call {
                function,
                arguments,
                native,
                ..
            } => {
                // `__monocurl__native__ f(…)`: the callee is a runtime
                // binding — record its arguments but never the name.
                if !native {
                    self.walk_expr(function);
                }
                for a in arguments {
                    self.walk_expr(&a.value);
                }
            }
            Expression::OperatorCall {
                operator,
                arguments,
                target,
                ..
            } => {
                self.walk_expr(operator);
                for a in arguments {
                    self.walk_expr(&a.value);
                }
                self.walk_expr(target);
            }
            Expression::Subscript { base, index, .. } => {
                self.walk_expr(base);
                self.walk_expr(index);
            }
            Expression::Access { base, .. } => self.walk_expr(base),
            Expression::Parenthesized { inner, .. } => self.walk_expr(inner),
        }
    }

    fn walk_literal(&mut self, l: &Literal) {
        match l {
            Literal::List { items, .. } => {
                for i in items {
                    self.walk_expr(i);
                }
            }
            Literal::Map { entries, .. } => {
                for (k, v) in entries {
                    self.walk_expr(k);
                    self.walk_expr(v);
                }
            }
            _ => {}
        }
    }

    fn walk_lambda(&mut self, l: &Lambda) {
        // Definitions created from here on belong to this lambda (args
        // and body, including nested lambdas); `check_captures` only
        // needs to scan this slice for bound-inside names.
        let defs_before = self.analysis.definitions.len();
        let mut saw_default = false;
        for arg in &l.args {
            if arg.default.is_some() {
                saw_default = true;
            } else if saw_default {
                self.diag_code(
                    arg.span,
                    "required arguments must come before default arguments".to_string(),
                    "mcld/arg-order",
                );
                break;
            }
        }
        self.push_scope(l.span);
        for arg in &l.args {
            let arg_span = arg.name_span.unwrap_or(arg.span);
            self.check_shadow(&arg.name, DefKind::Arg, arg_span);
            self.define_ref(&arg.name, DefKind::Arg, arg_span, arg.is_reference);
            if let Some(d) = &arg.default {
                self.walk_expr(d);
            }
        }
        // Record uses per lambda: each use belongs to exactly one
        // (innermost) lambda frame, so nested captures are reported once
        // and the whole-file scan disappears.
        self.lambda_stack.push(LambdaFrame {
            span: l.span,
            uses: Vec::new(),
        });
        match &l.body {
            LambdaBody::Inline(inner) => self.walk_expr(inner),
            LambdaBody::Block(stmts) => self.walk_stmts(stmts),
        }
        let frame = self.lambda_stack.pop().expect("lambda frame pushed above");
        self.check_captures(&frame, defs_before);
        self.pop_scope();
    }

    /// Capture check for one lambda frame: every recorded use that resolves
    /// to a mutable binding outside the lambda is an error.
    /// `defs_before` is the definition count when the lambda walk began,
    /// so bound-inside names only need scanning definitions created
    /// during this lambda (any definition textually inside the lambda
    /// span was created then).
    fn check_captures(&mut self, frame: &LambdaFrame, defs_before: usize) {
        let lambda_span = frame.span;
        let bound_names: HashSet<String> = self.analysis.definitions[defs_before..]
            .iter()
            .filter(|d| {
                !d.is_builtin && d.span.start >= lambda_span.start && d.span.end <= lambda_span.end
            })
            .map(|d| d.name.clone())
            .collect();
        for &uidx in &frame.uses {
            let (name, span, scope_id) = {
                let u = &self.analysis.uses[uidx];
                (u.name.as_str(), u.span, u.scope_id)
            };
            if bound_names.contains(name) {
                continue;
            }
            let Some(didx) = self
                .analysis
                .resolve_in_idx(name, scope_id, span.start, None)
            else {
                continue;
            };
            let d = &self.analysis.definitions[didx];
            let mutable = matches!(d.kind, DefKind::Var | DefKind::Param | DefKind::Mesh)
                || (d.kind == DefKind::Arg && d.is_reference);
            if mutable {
                self.diag_code(
                    span,
                    format!(
                        "cannot capture variable '{}' as it is mutable but lambdas must be pure functions. Please change the variable type to 'let'",
                        name
                    ),
                    "mcld/lambda-capture",
                );
            }
        }
    }
}

fn span_or_stmt_span(stmts: &[Statement], fallback: Span) -> Span {
    stmts
        .iter()
        .map(|s| s.span())
        .filter(|s| s.end > s.start)
        .reduce(|a, b| Span::new(a.start.min(b.start), a.end.max(b.end)))
        .unwrap_or(fallback)
}
