//! AST builder: refines a tree-sitter CST into the AST defined in `crate::ast`.
//!
//! The builder is a single recursive walk over CST nodes. Abstract CST
//! nodes (`expression`, `argument`, …) are unwrapped; every AST node that can
//! be the subject of a diagnostic carries a `Span`.

use crate::ast::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use tree_sitter::{Node, Tree};

/// Global counter for assigning unique IDs to lambda expressions.
/// Safe because AST building is single-threaded per document.
static LAMBDA_ID_COUNTER: AtomicUsize = AtomicUsize::new(1);

fn next_lambda_id() -> usize {
    LAMBDA_ID_COUNTER.fetch_add(1, Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// CST node access helpers
// ---------------------------------------------------------------------------

fn node_children(node: Node) -> Vec<Node> {
    let mut cursor = node.walk();
    node.children(&mut cursor).collect()
}

fn node_text(node: Node, source: &str) -> String {
    node.utf8_text(source.as_bytes())
        .map(|t| t.to_string())
        .unwrap_or_default()
}

fn node_span(node: Node) -> Span {
    let r = node.byte_range();
    Span::new(r.start, r.end)
}

fn field<'a>(node: Node<'a>, name: &str) -> Option<Node<'a>> {
    node.child_by_field_name(name)
}

fn child_kind<'a>(node: Node<'a>, kind: &str) -> Option<Node<'a>> {
    for i in 0..node.child_count() {
        if let Some(c) = node.child(i as u32) {
            if c.kind() == kind {
                return Some(c);
            }
        }
    }
    None
}

/// The last child of `node` with the given kind (e.g. the closing `)`).
fn last_child_kind<'a>(node: Node<'a>, kind: &str) -> Option<Node<'a>> {
    for i in (0..node.child_count()).rev() {
        if let Some(c) = node.child(i as u32) {
            if c.kind() == kind {
                return Some(c);
            }
        }
    }
    None
}

/// A boxed expression, defaulting to a nil literal.
/// Detects parens owned by `node` around the field child, e.g. the `(`
/// and `)` that are children of `binary` in `(a + b) * c`.
///
/// `statement_parens` marks fields whose surrounding parens belong to the
/// *statement* grammar (`if (cond)`, `while (cond)`), not to the user:
/// those must never become an `Expression::Parenthesized`, or the
/// redundant-parens lint flags required syntax.
fn boxed_expr<'a>(node: Node<'a>, name: &str, source: &str) -> Box<Expression> {
    boxed_expr_inner(node, name, source, false)
}

fn boxed_expr_condition<'a>(node: Node<'a>, name: &str, source: &str) -> Box<Expression> {
    boxed_expr_inner(node, name, source, true)
}

fn boxed_expr_inner<'a>(
    node: Node<'a>,
    name: &str,
    source: &str,
    statement_parens: bool,
) -> Box<Expression> {
    match field_value_and_parens(node, name, statement_parens) {
        Some((v, paren)) => {
            let inner = build_expression(v, source);
            match paren {
                Some(span) => Box::new(Expression::Parenthesized {
                    span,
                    inner: Box::new(inner),
                }),
                None => Box::new(inner),
            }
        }
        None => Box::new(Expression::Literal(Literal::Nil {
            span: Span::new(0, 0),
        })),
    }
}

/// The (single) non-paren child of a field node may itself be wrapped
/// in parens as siblings of the field value. Returns (value_node,
/// Some(paren_span)) when parens surround it.
///
/// With `statement_parens`, the sibling parens around the field are the
/// statement's own delimiters (Case B) and are skipped; only parens *inside*
/// the field node (Case A — `if ((a > b))`) count as user parens.
fn field_value_and_parens<'a>(
    parent: Node<'a>,
    name: &str,
    statement_parens: bool,
) -> Option<(Node<'a>, Option<Span>)> {
    let f = field(parent, name)?;
    if statement_parens {
        // `if (a > b)` / `while (a < b)`: the parens are the statement's,
        // so the condition is a plain expression.
        return Some((f, None));
    }
    // Case B: parens are siblings of a stripped field value inside `parent`
    // (binary/unary/call owned parens). The field node may be `(` itself.
    let kids = node_children(parent);
    let pos = kids.iter().position(|c| c.id() == f.id())?;
    let is_filler = |n: &Node| !n.is_named() && n.kind() != "(" && n.kind() != ")";
    let mut i = pos;
    while i > 0 && is_filler(&kids[i - 1]) {
        i -= 1;
    }
    let mut j = pos;
    while j + 1 < kids.len() && is_filler(&kids[j + 1]) {
        j += 1;
    }
    // Field node may BE the opening paren; expand the window to the
    // surrounding parens and take the named node(s) between them.
    let lo = i;
    let _ = lo;
    if kids[pos].kind() == "(" {
        // find matching close after pos
        let mut depth = 0;
        let mut close = None;
        for (idx, k) in kids.iter().enumerate().skip(pos) {
            if !k.is_named() && k.kind() == "(" {
                depth += 1;
            }
            if !k.is_named() && k.kind() == ")" {
                depth -= 1;
                if depth == 0 {
                    close = Some(idx);
                    break;
                }
            }
        }
        if let Some(c) = close {
            let inner: Vec<Node> = kids[pos + 1..c]
                .iter()
                .copied()
                .filter(|x| x.is_named())
                .collect();
            if inner.len() == 1 {
                let span = Span::new(kids[pos].start_byte(), kids[c].end_byte());
                let _ = lo;
                return Some((inner[0], Some(span)));
            }
        }
    } else if i > 0 && j + 1 < kids.len() && kids[i - 1].kind() == "(" && kids[j + 1].kind() == ")"
    {
        let inner: Vec<Node> = kids[i..=j]
            .iter()
            .copied()
            .filter(|c| c.is_named())
            .collect();
        if inner.len() == 1 {
            let span = Span::new(kids[i - 1].start_byte(), kids[j + 1].end_byte());
            return Some((inner[0], Some(span)));
        }
    }
    Some((f, None))
}

// ---------------------------------------------------------------------------
// Patterns and lambda arguments
// ---------------------------------------------------------------------------

fn pattern_from_node(node: Node, source: &str) -> Pattern {
    if let Some(idp) = child_kind(node, "identifier_pattern") {
        Pattern::Identifier {
            span: node_span(idp),
            name: node_text(idp, source),
        }
    } else if let Some(lp) = child_kind(node, "list_pattern") {
        let mut items = Vec::new();
        for p in node_children(lp) {
            if p.kind() == "pattern" {
                items.push(pattern_from_node(p, source));
            }
        }
        Pattern::List {
            span: node_span(node),
            items,
        }
    } else {
        Pattern::Identifier {
            span: node_span(node),
            name: node_text(node, source),
        }
    }
}

fn lambda_args(lambda: Node, source: &str) -> Vec<LambdaArg> {
    let mut out = Vec::new();
    let args_node = match field(lambda, "arguments") {
        Some(n) => n,
        None => return out,
    };
    for c in node_children(args_node) {
        if c.kind() != "argument" {
            continue;
        }
        let name_node = field(c, "name");
        let name = name_node.map(|n| node_text(n, source)).unwrap_or_default();
        let is_reference = field(c, "ref").is_some();
        let (default, default_span) = match field(c, "default") {
            Some(n) => (
                Some(Box::new(build_expression(n, source))),
                Some(node_span(n)),
            ),
            None => (None, None),
        };
        out.push(LambdaArg {
            span: node_span(c),
            name,
            name_span: name_node.map(node_span),
            default,
            default_span,
            is_reference,
        });
    }
    out
}

// ---------------------------------------------------------------------------
// Operators
// ---------------------------------------------------------------------------

fn binary_op_from_operator(node: Node, source: &str) -> BinaryOp {
    let t = node_text(node, source);
    match node.kind() {
        "append_op" => BinaryOp::Append,
        "logical_op" => match t.as_str() {
            "and" => BinaryOp::And,
            "or" => BinaryOp::Or,
            _ => BinaryOp::In,
        },
        "comparison_op" => match t.as_str() {
            "==" => BinaryOp::Eq,
            "!=" => BinaryOp::Ne,
            "<" => BinaryOp::Lt,
            "<=" => BinaryOp::Le,
            ">" => BinaryOp::Gt,
            ">=" => BinaryOp::Ge,
            _ => BinaryOp::In,
        },
        _ => match t.as_str() {
            "+" => BinaryOp::Add,
            "-" => BinaryOp::Subtract,
            "*" => BinaryOp::Multiply,
            "^" => BinaryOp::Power,
            "/" => BinaryOp::Divide,
            "//" => BinaryOp::IntegerDivide,
            _ => BinaryOp::In,
        },
    }
}

pub(crate) fn is_concrete_expr_kind(node: Node) -> bool {
    matches!(
        node.kind(),
        "identifier"
            | "reference"
            | "stateful_reference"
            | "int_literal"
            | "float_literal"
            | "imaginary_literal"
            | "string_literal"
            | "multiline_string_literal"
            | "nil_literal"
            | "direction_literal"
            | "lambda"
            | "operator"
            | "block"
            | "anim"
            | "call"
            | "operator_call"
            | "subscript"
            | "access"
            | "binary"
            | "unary"
            | "assignment"
            | "list"
            | "map"
            | "parenthesized"
    )
}

// ---------------------------------------------------------------------------
// Expressions
// ---------------------------------------------------------------------------

fn build_expression<'a>(node: Node<'a>, source: &str) -> Expression {
    // `parenthesized` nodes are `(`, inner expression, `)`.
    if node.kind() == "parenthesized" {
        let kids = node_children(node);
        let named: Vec<Node> = kids.iter().copied().filter(|c| c.is_named()).collect();
        if named.len() == 1 {
            let inner = build_expression(named[0], source);
            return Expression::Parenthesized {
                span: node_span(node),
                inner: Box::new(inner),
            };
        }
        return Expression::Literal(Literal::Nil {
            span: node_span(node),
        });
    }
    match node.kind() {
        "identifier" => Expression::Identifier(IdentifierExpr {
            span: node_span(node),
            name: IdentifierRef::Value(node_text(node, source)),
        }),
        "reference" => {
            let name = field(node, "name")
                .map(|n| node_text(n, source))
                .unwrap_or_default();
            Expression::Identifier(IdentifierExpr {
                span: node_span(node),
                name: IdentifierRef::Reference(name),
            })
        }
        "stateful_reference" => {
            let name = field(node, "name")
                .map(|n| node_text(n, source))
                .unwrap_or_default();
            Expression::Identifier(IdentifierExpr {
                span: node_span(node),
                name: IdentifierRef::Stateful(name),
            })
        }
        "int_literal" => {
            let v: i64 = node_text(node, source).parse().unwrap_or(0);
            Expression::Literal(Literal::Int {
                span: node_span(node),
                value: v,
            })
        }
        "float_literal" => {
            let t = node_text(node, source);
            let v: f64 = match t.strip_suffix("dg") {
                // Degree literals evaluate to radians in the compiler.
                Some(degrees) => {
                    degrees.parse::<f64>().unwrap_or(0.0) * std::f64::consts::PI / 180.0
                }
                None => t.parse().unwrap_or(0.0),
            };
            Expression::Literal(Literal::Float {
                span: node_span(node),
                value: v,
            })
        }
        "imaginary_literal" => {
            let t = node_text(node, source);
            let t = t.trim_end_matches('i');
            let v: f64 = t.parse().unwrap_or(0.0);
            Expression::Literal(Literal::Imaginary {
                span: node_span(node),
                value: v,
            })
        }
        "string_literal" => {
            let t = node_text(node, source);
            let v = if t.len() >= 2 {
                t[1..t.len() - 1].to_string()
            } else {
                t
            };
            Expression::Literal(Literal::String {
                span: node_span(node),
                value: v,
            })
        }
        "multiline_string_literal" => {
            let t = node_text(node, source);
            let v = t.trim_matches('"').to_string();
            Expression::Literal(Literal::MultilineString {
                span: node_span(node),
                value: v,
            })
        }
        "nil_literal" => Expression::Literal(Literal::Nil {
            span: node_span(node),
        }),
        "direction_literal" => {
            let t = node_text(node, source);
            let dir = t.chars().last().unwrap_or('l');
            let mag: f64 = t[..t.len() - 1].trim().parse().unwrap_or(0.0);
            Expression::Literal(Literal::Direction {
                span: node_span(node),
                magnitude: mag,
                direction: dir,
            })
        }
        "list" => {
            let mut items = Vec::new();
            for c in node_children(node) {
                if is_concrete_expr_kind(c) {
                    items.push(build_expression(c, source));
                }
            }
            Expression::Literal(Literal::List {
                span: node_span(node),
                items,
            })
        }
        "map" => {
            let mut entries = Vec::new();
            for c in node_children(node) {
                if c.kind() == "map_entry" {
                    let key = field(c, "key").map(|n| build_expression(n, source));
                    let value = field(c, "value").map(|n| build_expression(n, source));
                    entries.push((
                        key.unwrap_or(Expression::Literal(Literal::Nil {
                            span: Span::new(0, 0),
                        })),
                        value.unwrap_or(Expression::Literal(Literal::Nil {
                            span: Span::new(0, 0),
                        })),
                    ));
                }
            }
            Expression::Literal(Literal::Map {
                span: node_span(node),
                entries,
            })
        }
        "lambda" => Expression::Lambda(build_lambda(node, source)),
        "operator" => {
            let lambda = field(node, "lambda").or_else(|| child_kind(node, "lambda"));
            let lambda = match lambda {
                Some(l) => l,
                None => {
                    return Expression::Literal(Literal::Nil {
                        span: Span::new(0, 0),
                    })
                }
            };
            Expression::Operator(Box::new(Expression::Lambda(build_lambda(lambda, source))))
        }
        "block" => {
            let body = field(node, "body")
                .map(|n| statements_from_group(n, source))
                .unwrap_or_default();
            Expression::Block(Box::new(Block {
                span: node_span(node),
                body,
            }))
        }
        "anim" => {
            let body = field(node, "body")
                .map(|n| statements_from_group(n, source))
                .unwrap_or_default();
            Expression::Anim(Box::new(Anim {
                span: node_span(node),
                body,
            }))
        }
        "binary" => {
            let lhs = boxed_expr(node, "left", source);
            let op = field(node, "operator")
                .map(|n| binary_op_from_operator(n, source))
                .unwrap_or(BinaryOp::In);
            let rhs = boxed_expr(node, "right", source);
            Expression::Binary { lhs, op, rhs }
        }
        "assignment" => {
            let lhs = boxed_expr(node, "left", source);
            let op = field(node, "operator")
                .map(|n| match node_text(n, source).as_str() {
                    ".=" => AssignOp::DotAssign,
                    _ => AssignOp::Assign,
                })
                .unwrap_or(AssignOp::Assign);
            let rhs = boxed_expr(node, "right", source);
            Expression::Assignment { lhs, op, rhs }
        }
        "unary" => {
            let op_node = field(node, "operator");
            let op = op_node
                .map(|n| match node_text(n, source).as_str() {
                    "not" => UnaryOp::Not,
                    _ => UnaryOp::Negate,
                })
                .unwrap_or(UnaryOp::Negate);
            let operand = boxed_expr(node, "argument", source);
            Expression::Unary {
                op,
                operand,
                operator_span: op_node.map(node_span),
            }
        }
        "call" => {
            let function = boxed_expr(node, "function", source);
            let args = field(node, "arguments")
                .map(|n| build_call_args(n, source))
                .unwrap_or_default();
            // The closing `)` is the last child of the call node.
            let close_span = last_child_kind(node, ")").map(node_span);
            let native = child_kind(node, "native_marker").is_some();
            Expression::Call {
                function,
                arguments: args,
                close_span,
                native,
            }
        }
        "operator_call" => {
            let operator = boxed_expr(node, "operator", source);
            let args = field(node, "arguments")
                .map(|n| build_call_args(n, source))
                .unwrap_or_default();
            let target = boxed_expr(node, "target", source);
            let open_brace_span = child_kind(node, "{").map(node_span);
            let close_brace_span = child_kind(node, "}").map(node_span);
            Expression::OperatorCall {
                operator,
                arguments: args,
                target,
                open_brace_span,
                close_brace_span,
            }
        }
        "subscript" => {
            let base = boxed_expr(node, "value", source);
            let index = boxed_expr(node, "index", source);
            let close_span = last_child_kind(node, "]").map(node_span);
            Expression::Subscript {
                base,
                index,
                close_span,
            }
        }
        "access" => {
            let base = boxed_expr(node, "value", source);
            let attribute = field(node, "attribute")
                .map(|n| node_text(n, source))
                .unwrap_or_default();
            let attribute_span = field(node, "attribute").map(node_span);
            Expression::Access {
                base,
                attribute,
                attribute_span,
            }
        }
        _ => Expression::Identifier(IdentifierExpr {
            span: node_span(node),
            name: IdentifierRef::Value(node_text(node, source)),
        }),
    }
}

/// Build the arguments of a call / operator_call.
fn build_call_args(args_node: Node, source: &str) -> Vec<CallArg> {
    let mut out = Vec::new();
    for c in node_children(args_node) {
        if c.kind() != "argument" {
            continue;
        }
        let value = match field(c, "value") {
            Some(n) => build_expression(n, source),
            None => continue,
        };
        out.push(CallArg {
            span: node_span(c),
            label: field(c, "label").map(|n| node_text(n, source)),
            value: Box::new(value),
        });
    }
    out
}

// ---------------------------------------------------------------------------
// Lambda, blocks and statements
// ---------------------------------------------------------------------------

fn build_lambda(lambda: Node, source: &str) -> Lambda {
    let span = node_span(lambda);
    let args = lambda_args(lambda, source);
    let body = match field(lambda, "body") {
        Some(n) => {
            if n.kind() == "statement_group" {
                LambdaBody::Block(statements_from_group(n, source))
            } else {
                LambdaBody::Inline(Box::new(build_expression(n, source)))
            }
        }
        None => LambdaBody::Inline(Box::new(Expression::Literal(Literal::Nil {
            span: Span::new(0, 0),
        }))),
    };
    Lambda {
        id: next_lambda_id(),
        span,
        args,
        body,
    }
}

// ---------------------------------------------------------------------------
// Nested statement cache
// ---------------------------------------------------------------------------

/// Cache for statements nested inside slides / blocks / anims / lambdas /
/// if / for / while bodies, installed by `build_with_cache` for the
/// duration of one build on this thread. Same key, hit rules and
/// consume-once semantics as the top-level item cache; keyed by
/// (kind_id, byte_range) which is unique across nesting levels because
/// ranges are disjoint.
struct GroupCache {
    cache: HashMap<(u16, std::ops::Range<usize>), CachedItem>,
    /// Snapshot entries rekeyed once at build start to post-edit
    /// coordinates and indexed by text hash, so a lookup is one hash-map
    /// probe instead of a linear scan mapped through every edit.
    pool: HashMap<(u16, std::ops::Range<usize>, u64), Vec<CachedItem>>,
    /// This build's edits, for rebasing spans on hits (pool keys are
    /// already post-edit, so lookups don't need them).
    edits: Vec<tree_sitter::InputEdit>,
    // Nested-statement hit/miss counters, merged into `BuildStats` when
    // the build finishes.
    hits: usize,
    misses: usize,
}

thread_local! {
    static GROUP_CACHE: std::cell::RefCell<Option<GroupCache>> =
        const { std::cell::RefCell::new(None) };
}

/// A cached AST node: a top-level item or a nested statement.
#[derive(Debug, Clone)]
pub enum CachedNode {
    Item(AstItem),
    Stmt(Statement),
}

/// FNV-1a hash of a node's source text (cache content verification).
fn text_hash(source: &str, node: Node) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let text = node.utf8_text(source.as_bytes()).unwrap_or("");
    for b in text.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Pop the pool entry for `node` (pool keys are post-edit
/// `(kind, range, text_hash)`; see `GroupCache`). The text hash is what
/// makes hits content-correct: tree-sitter reuses nested nodes with an
/// unchanged shape, updating only the leaf text, so range/kind alone
/// cannot see a content change. Callers pass in the node's hash so a
/// miss reuses it instead of re-hashing the same text.
fn take_from_pool(
    pool: &mut HashMap<(u16, std::ops::Range<usize>, u64), Vec<CachedItem>>,
    node: Node,
    hash: u64,
) -> Option<CachedItem> {
    let key = (node.kind_id(), node.byte_range(), hash);
    let bucket = pool.get_mut(&key)?;
    let item = bucket.pop()?;
    if bucket.is_empty() {
        pool.remove(&key);
    }
    Some(item)
}

fn statements_from_group(group: Node, source: &str) -> Vec<Statement> {
    let mut out = Vec::new();
    // Incremental path: only when a cache is installed (build_with_cache).
    // The cache is borrowed only briefly per child — never across the
    // recursive `statement_from_node` call — so nested groups at any
    // depth reuse entries, not just depth-1 groups.
    if GROUP_CACHE.with(|c| c.borrow().is_none()) {
        for c in node_children(group) {
            if let Some(st) = statement_from_node(c, source) {
                out.push(st);
            }
        }
        return out;
    }
    for c in node_children(group) {
        let key = (c.kind_id(), c.byte_range());
        let hash = text_hash(source, c);
        // Pop + rebase + reinsert in one brief borrow (shifting does not
        // recurse into the builder, so holding the borrow is safe here).
        let hit_stmt = GROUP_CACHE.with(|cell| {
            let mut borrow = cell.borrow_mut();
            let gc = borrow.as_mut()?;
            let mut cached = take_from_pool(&mut gc.pool, c, hash)?;
            // Only statement entries can match a nested node's key
            // (byte ranges are disjoint across nesting levels); item
            // entries are pruned.
            if !matches!(cached.node, CachedNode::Stmt(_)) {
                return None;
            }
            shift_cached(&mut cached, &gc.edits);
            debug_assert_eq!(cached.byte_range, key.1);
            let stmt = match &cached.node {
                CachedNode::Stmt(s) => s.clone(),
                CachedNode::Item(_) => unreachable!(),
            };
            gc.cache.insert(key.clone(), cached);
            gc.hits += 1;
            Some(stmt)
        });
        match hit_stmt {
            Some(st) => out.push(st),
            None => {
                if let Some(st) = statement_from_node(c, source) {
                    let entry = CachedItem {
                        kind_id: key.0,
                        byte_range: key.1.clone(),
                        node: CachedNode::Stmt(st.clone()),
                        text_hash: hash,
                    };
                    GROUP_CACHE.with(|c| {
                        let mut borrow = c.borrow_mut();
                        if let Some(gc) = borrow.as_mut() {
                            gc.cache.insert(key, entry);
                            gc.misses += 1;
                        }
                    });
                    out.push(st);
                }
            }
        }
    }
    out
}

fn statement_from_node(node: Node, source: &str) -> Option<Statement> {
    match node.kind() {
        "import_statement" => Some(Statement::Import(build_import(node, source))),
        "let_binding" => Some(Statement::Let(build_let(node, source))),
        "var_binding" => Some(Statement::Var(build_var(node, source))),
        "mesh_binding" => Some(Statement::Mesh(build_mesh(node, source))),
        "param_binding" => Some(Statement::Param(build_param(node, source))),
        "print_statement" => Some(Statement::Print(build_print(node, source))),
        "play_statement" => Some(Statement::Play(build_play(node, source))),
        "if_statement" => Some(Statement::If(build_if(node, source))),
        "for_statement" => Some(Statement::For(build_for(node, source))),
        "while_statement" => Some(Statement::While(build_while(node, source))),
        "return_statement" => Some(Statement::Return(build_return(node, source))),
        "dot_statement" => Some(Statement::Dot(build_dot(node, source))),
        "break_statement" => Some(Statement::Break(node_span(node))),
        "continue_statement" => Some(Statement::Continue(node_span(node))),
        _ if is_concrete_expr_kind(node) => {
            let expr = build_expression(node, source);
            Some(Statement::Expression(Box::new(expr)))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Statement constructors
// ---------------------------------------------------------------------------

fn collect_idents(node: Node, out: &mut Vec<String>, source: &str) {
    for c in node_children(node) {
        if c.kind() == "identifier" {
            out.push(node_text(c, source));
        }
        collect_idents(c, out, source);
    }
}

fn build_import(node: Node, source: &str) -> Import {
    let mut names: Vec<String> = Vec::new();
    collect_idents(node, &mut names, source);
    Import {
        span: node_span(node),
        module: names.join("."),
    }
}

fn build_let(node: Node, source: &str) -> Let {
    let name = field(node, "name")
        .map(|n| pattern_from_node(n, source))
        .unwrap_or(Pattern::Identifier {
            span: Span::new(0, 0),
            name: String::new(),
        });
    let value = boxed_expr(node, "value", source);
    Let {
        span: node_span(node),
        name,
        value,
    }
}

fn build_var(node: Node, source: &str) -> Var {
    let name = field(node, "name")
        .map(|n| pattern_from_node(n, source))
        .unwrap_or(Pattern::Identifier {
            span: Span::new(0, 0),
            name: String::new(),
        });
    let value = boxed_expr(node, "value", source);
    Var {
        span: node_span(node),
        name,
        value,
    }
}

fn build_mesh(node: Node, source: &str) -> Mesh {
    let name_node = field(node, "name");
    let name = name_node.map(|n| node_text(n, source)).unwrap_or_default();
    let value = boxed_expr(node, "value", source);
    Mesh {
        span: node_span(node),
        name,
        name_span: name_node.map(node_span),
        value,
    }
}

fn build_param(node: Node, source: &str) -> Param {
    let name_node = field(node, "name");
    let name = name_node.map(|n| node_text(n, source)).unwrap_or_default();
    let value = boxed_expr(node, "value", source);
    Param {
        span: node_span(node),
        name,
        name_span: name_node.map(node_span),
        value,
    }
}

fn build_print(node: Node, source: &str) -> Print {
    let value = boxed_expr(node, "value", source);
    Print {
        span: node_span(node),
        value,
    }
}

fn build_play(node: Node, source: &str) -> Play {
    let value = boxed_expr(node, "value", source);
    Play {
        span: node_span(node),
        value,
    }
}

fn build_return(node: Node, source: &str) -> Return {
    let value = boxed_expr(node, "value", source);
    Return {
        span: node_span(node),
        value,
    }
}

fn build_dot(node: Node, source: &str) -> Dot {
    let value = boxed_expr(node, "value", source);
    Dot {
        span: node_span(node),
        value,
    }
}

fn build_if(node: Node, source: &str) -> If {
    let condition = boxed_expr_condition(node, "condition", source);
    let then = field(node, "consequence")
        .map(|n| statements_from_group(n, source))
        .unwrap_or_default();
    let else_branch = match field(node, "alternative") {
        Some(n) => match n.kind() {
            "statement_group" => Some(statements_from_group(n, source)),
            _ => None,
        },
        None => None,
    };
    If {
        span: node_span(node),
        condition,
        then,
        else_branch,
    }
}

fn build_for(node: Node, source: &str) -> For {
    let pattern = field(node, "pattern")
        .map(|n| pattern_from_node(n, source))
        .unwrap_or(Pattern::Identifier {
            span: Span::new(0, 0),
            name: String::new(),
        });
    let iterable = boxed_expr(node, "iterable", source);
    let body = field(node, "body")
        .map(|n| statements_from_group(n, source))
        .unwrap_or_default();
    For {
        span: node_span(node),
        pattern,
        iterable,
        body,
    }
}

fn build_while(node: Node, source: &str) -> While {
    let condition = boxed_expr_condition(node, "condition", source);
    let body = field(node, "body")
        .map(|n| statements_from_group(n, source))
        .unwrap_or_default();
    While {
        span: node_span(node),
        condition,
        body,
    }
}

fn build_slide(node: Node, source: &str) -> Slide {
    let name_node = field(node, "name");
    let name = name_node.map(|n| node_text(n, source)).unwrap_or_default();
    let name_span = name_node.map(node_span);
    let span = node_span(node);
    let keyword_end = child_kind(node, "slide")
        .map(|n| n.end_byte())
        .unwrap_or(span.start + "slide".len());
    let header_end = name_span.map(|s| s.end).unwrap_or(keyword_end);
    let header_span = Span::new(span.start, header_end);
    let statements = field(node, "body")
        .map(|n| statements_from_group(n, source))
        .unwrap_or_default();
    Slide {
        span,
        name,
        name_span,
        header_span,
        statements,
    }
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

fn top_level_item(child: Node, source: &str) -> Option<AstItem> {
    match child.kind() {
        "import_statement" => Some(AstItem::Import(build_import(child, source))),
        "let_binding" => Some(AstItem::Statement(Statement::Let(build_let(child, source)))),
        "var_binding" => Some(AstItem::Statement(Statement::Var(build_var(child, source)))),
        "mesh_binding" => Some(AstItem::Statement(Statement::Mesh(build_mesh(
            child, source,
        )))),
        "param_binding" => Some(AstItem::Statement(Statement::Param(build_param(
            child, source,
        )))),
        "print_statement" => Some(AstItem::Statement(Statement::Print(build_print(
            child, source,
        )))),
        "play_statement" => Some(AstItem::Statement(Statement::Play(build_play(
            child, source,
        )))),
        "if_statement" => Some(AstItem::Statement(Statement::If(build_if(child, source)))),
        "for_statement" => Some(AstItem::Statement(Statement::For(build_for(child, source)))),
        "while_statement" => Some(AstItem::Statement(Statement::While(build_while(
            child, source,
        )))),
        "slide_section" => Some(AstItem::Slide(build_slide(child, source))),
        _ => statement_from_node(child, source).map(AstItem::Statement),
    }
}

pub fn build(tree: &Tree, source: &str) -> Ast {
    // Direct non-caching build (disk modules, doc examples, stdlib):
    // no pool, no hashing, no cache bookkeeping for a cache that would
    // be discarded immediately. Nested groups take the fallback path
    // in `statements_from_group` while no cache is installed.
    debug_assert!(
        GROUP_CACHE.with(|c| c.borrow().is_none()),
        "build must not be called re-entrantly from build_with_cache"
    );
    Ast {
        items: node_children(tree.root_node())
            .into_iter()
            .filter_map(|c| top_level_item(c, source))
            .collect(),
    }
}

/// A cached AST node (top-level item or nested statement, plus the
/// node identity it was built from: `(kind_id, byte_range)` in *pre-edit*
/// coordinates, validated against the live tree via `has_changes` and the
/// range mapped through `edits`.
#[derive(Debug, Clone)]
pub struct CachedItem {
    pub kind_id: u16,
    pub byte_range: std::ops::Range<usize>,
    pub node: CachedNode,
    // FNV-1a hash of the node's source text at store time. tree-sitter
    // reuses nested nodes with identical shapes (updating only leaf text),
    // so `has_changes` alone cannot detect a content change — the hash
    // makes every cache hit content-verified.
    pub text_hash: u64,
}

/// Rebase a cached node's spans from pre-edit to post-edit coordinates,
/// including its own `byte_range`, so the entry's key, stored range, and
/// inner spans all stay in the same (post-edit) coordinate generation.
pub fn shift_cached(cached: &mut CachedItem, edits: &[tree_sitter::InputEdit]) {
    cached.byte_range = map_range_through_edits(edits, &cached.byte_range.clone());
    match &mut cached.node {
        CachedNode::Item(it) => shift_item(it, edits),
        CachedNode::Stmt(s) => shift_stmt(s, edits),
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct BuildStats {
    pub hits: usize,
    pub misses: usize,
    pub rejected: usize,
}

/// Map a byte offset in pre-edit coordinates through sequential
/// `InputEdit`s (application order). Offsets inside a replaced region
/// clamp to the region's new start; offsets after shift by the delta.
pub fn map_offset_through_edits(edits: &[tree_sitter::InputEdit], mut off: usize) -> usize {
    for e in edits {
        if off < e.start_byte {
            // Before this edit in evolving coordinates; a later edit in
            // the same sequential batch may still be before/after it.
            continue;
        } else if off <= e.old_end_byte {
            off = e.start_byte;
        } else {
            let delta = e.new_end_byte as isize - e.old_end_byte as isize;
            off = (off as isize + delta) as usize;
        }
    }
    off
}

fn map_range_through_edits(
    edits: &[tree_sitter::InputEdit],
    r: &std::ops::Range<usize>,
) -> std::ops::Range<usize> {
    if edits.is_empty() {
        return r.clone();
    }
    map_offset_through_edits(edits, r.start)..map_offset_through_edits(edits, r.end)
}

fn shift_span(span: &mut Span, edits: &[tree_sitter::InputEdit]) {
    span.start = map_offset_through_edits(edits, span.start);
    span.end = map_offset_through_edits(edits, span.end);
}

/// Rebase every span stored on a literal (its own span first, then the
/// spans of nested list/map expressions).
fn shift_literal(l: &mut Literal, edits: &[tree_sitter::InputEdit]) {
    match l {
        Literal::Nil { span }
        | Literal::Int { span, .. }
        | Literal::Float { span, .. }
        | Literal::Imaginary { span, .. }
        | Literal::String { span, .. }
        | Literal::MultilineString { span, .. }
        | Literal::Direction { span, .. }
        | Literal::List { span, .. }
        | Literal::Map { span, .. } => shift_span(span, edits),
    }
    match l {
        Literal::List { items, .. } => {
            for i in items {
                shift_expr(i, edits);
            }
        }
        Literal::Map { entries, .. } => {
            for (k, v) in entries {
                shift_expr(k, edits);
                shift_expr(v, edits);
            }
        }
        _ => {}
    }
}

fn shift_pattern(p: &mut Pattern, edits: &[tree_sitter::InputEdit]) {
    match p {
        Pattern::Identifier { span, .. } => shift_span(span, edits),
        Pattern::List { span, items } => {
            shift_span(span, edits);
            for i in items {
                shift_pattern(i, edits);
            }
        }
    }
}

fn shift_expr(e: &mut Expression, edits: &[tree_sitter::InputEdit]) {
    match e {
        Expression::Literal(l) => {
            shift_literal(l, edits);
        }
        Expression::Identifier(id) => shift_span(&mut id.span, edits),
        Expression::Lambda(l) => {
            shift_span(&mut l.span, edits);
            for a in &mut l.args {
                shift_span(&mut a.span, edits);
                if let Some(s) = &mut a.name_span {
                    shift_span(s, edits);
                }
                if let Some(d) = &mut a.default {
                    shift_expr(d, edits);
                }
                if let Some(s) = &mut a.default_span {
                    shift_span(s, edits);
                }
            }
            match &mut l.body {
                LambdaBody::Inline(inner) => shift_expr(inner, edits),
                LambdaBody::Block(stmts) => {
                    for s in stmts {
                        shift_stmt(s, edits);
                    }
                }
            }
        }
        Expression::Operator(inner) => shift_expr(inner, edits),
        Expression::Block(b) => {
            shift_span(&mut b.span, edits);
            for s in &mut b.body {
                shift_stmt(s, edits);
            }
        }
        Expression::Anim(a) => {
            shift_span(&mut a.span, edits);
            for s in &mut a.body {
                shift_stmt(s, edits);
            }
        }
        Expression::Binary { lhs, rhs, .. } | Expression::Assignment { lhs, rhs, .. } => {
            shift_expr(lhs, edits);
            shift_expr(rhs, edits);
        }
        Expression::Unary {
            operand,
            operator_span,
            ..
        } => {
            if let Some(s) = operator_span {
                shift_span(s, edits);
            }
            shift_expr(operand, edits);
        }
        Expression::Call {
            function,
            arguments,
            close_span,
            native: _,
        } => {
            if let Some(s) = close_span {
                shift_span(s, edits);
            }
            shift_expr(function, edits);
            for a in arguments {
                shift_span(&mut a.span, edits);
                shift_expr(&mut a.value, edits);
            }
        }
        Expression::OperatorCall {
            operator,
            arguments,
            target,
            open_brace_span,
            close_brace_span,
        } => {
            shift_expr(operator, edits);
            for a in arguments {
                shift_span(&mut a.span, edits);
                shift_expr(&mut a.value, edits);
            }
            shift_expr(target, edits);
            if let Some(s) = open_brace_span {
                shift_span(s, edits);
            }
            if let Some(s) = close_brace_span {
                shift_span(s, edits);
            }
        }
        Expression::Subscript {
            base,
            index,
            close_span,
        } => {
            if let Some(s) = close_span {
                shift_span(s, edits);
            }
            shift_expr(base, edits);
            shift_expr(index, edits);
        }
        Expression::Access {
            base,
            attribute_span,
            ..
        } => {
            if let Some(s) = attribute_span {
                shift_span(s, edits);
            }
            shift_expr(base, edits);
        }
        Expression::Parenthesized { span, inner } => {
            shift_span(span, edits);
            shift_expr(inner, edits);
        }
    }
}

fn shift_stmt(s: &mut Statement, edits: &[tree_sitter::InputEdit]) {
    match s {
        Statement::Import(i) => shift_span(&mut i.span, edits),
        Statement::Let(l) => {
            shift_span(&mut l.span, edits);
            shift_pattern(&mut l.name, edits);
            shift_expr(&mut l.value, edits);
        }
        Statement::Var(v) => {
            shift_span(&mut v.span, edits);
            shift_pattern(&mut v.name, edits);
            shift_expr(&mut v.value, edits);
        }
        Statement::Mesh(m) => {
            shift_span(&mut m.span, edits);
            if let Some(s) = &mut m.name_span {
                shift_span(s, edits);
            }
            shift_expr(&mut m.value, edits);
        }
        Statement::Param(p) => {
            shift_span(&mut p.span, edits);
            if let Some(s) = &mut p.name_span {
                shift_span(s, edits);
            }
            shift_expr(&mut p.value, edits);
        }
        Statement::Print(p) => {
            shift_span(&mut p.span, edits);
            shift_expr(&mut p.value, edits);
        }
        Statement::Play(p) => {
            shift_span(&mut p.span, edits);
            shift_expr(&mut p.value, edits);
        }
        Statement::Return(r) => {
            shift_span(&mut r.span, edits);
            shift_expr(&mut r.value, edits);
        }
        Statement::Dot(d) => {
            shift_span(&mut d.span, edits);
            shift_expr(&mut d.value, edits);
        }
        Statement::Break(s) | Statement::Continue(s) => shift_span(s, edits),
        Statement::If(if_) => {
            shift_span(&mut if_.span, edits);
            shift_expr(&mut if_.condition, edits);
            for s in &mut if_.then {
                shift_stmt(s, edits);
            }
            if let Some(es) = &mut if_.else_branch {
                for s in es {
                    shift_stmt(s, edits);
                }
            }
        }
        Statement::For(f) => {
            shift_span(&mut f.span, edits);
            shift_pattern(&mut f.pattern, edits);
            shift_expr(&mut f.iterable, edits);
            for s in &mut f.body {
                shift_stmt(s, edits);
            }
        }
        Statement::While(w) => {
            shift_span(&mut w.span, edits);
            shift_expr(&mut w.condition, edits);
            for s in &mut w.body {
                shift_stmt(s, edits);
            }
        }
        Statement::Expression(e) => shift_expr(e, edits),
    }
}

/// Rebase every span in a cached item from pre-edit to post-edit coords.
pub fn shift_item(item: &mut AstItem, edits: &[tree_sitter::InputEdit]) {
    if edits.is_empty() {
        return;
    }
    match item {
        AstItem::Import(i) => shift_span(&mut i.span, edits),
        AstItem::Statement(s) => shift_stmt(s, edits),
        AstItem::Slide(s) => {
            shift_span(&mut s.span, edits);
            shift_span(&mut s.header_span, edits);
            if let Some(ns) = &mut s.name_span {
                shift_span(ns, edits);
            }
            for st in &mut s.statements {
                shift_stmt(st, edits);
            }
        }
    }
}

/// Build the AST, reusing cached items for top-level CST nodes that are
/// provably unchanged.
///
/// Empirical finding (tree-sitter 0.26): `Node::id()` is *not* stable for
/// direct children of the root across incremental reparses — tree-sitter
/// re-creates those wrapper nodes even when their subtrees are reused
/// (descendant ids mostly survive). Keying on id therefore misses almost
/// always. Instead, cache entries are stored under their *current-build*
/// `(kind_id, byte_range)` with `CachedItem::byte_range` in the same
/// coordinates; at build start the snapshot pool is rekeyed once through
/// `edits` and indexed by `(kind, post-edit range, text_hash)`, so a hit
/// is a single hash-map probe requiring matching kind, range, and source
/// text. Each snapshot entry is consumed at most once (so entries
/// inserted during this build can never alias a different item), hits are
/// re-stored under their post-edit key with rebased spans (including
/// `byte_range`), and unconsumed old entries are dropped (pruning).
pub fn build_with_cache(
    tree: &Tree,
    source: &str,
    cache: &mut HashMap<(u16, std::ops::Range<usize>), CachedItem>,
    edits: &[tree_sitter::InputEdit],
    stats: &mut BuildStats,
) -> Ast {
    let root = tree.root_node();
    let children: Vec<_> = node_children(root);
    // Work against a snapshot; rebuild `cache` from scratch below.
    // Rekey the snapshot once through this build's edits.
    let snapshot = std::mem::take(cache);
    let mut pool: HashMap<(u16, std::ops::Range<usize>, u64), Vec<CachedItem>> =
        HashMap::with_capacity(snapshot.len());
    for item in snapshot.into_values() {
        let range = map_range_through_edits(edits, &item.byte_range);
        pool.entry((item.kind_id, range, item.text_hash))
            .or_default()
            .push(item);
    }
    let mut items = Vec::with_capacity(children.len());
    // Install the nested-statement cache for this build; nested
    // groups (slides, blocks, lambda bodies, …) share the same snapshot,
    // consume-once rules as the top level.
    let previous = GROUP_CACHE.with(|c| {
        c.replace(Some(GroupCache {
            cache: HashMap::new(),
            pool,
            edits: edits.to_vec(),
            hits: 0,
            misses: 0,
        }))
    });
    debug_assert!(
        previous.is_none(),
        "build_with_cache must not be re-entrant"
    );
    let result = (|| {
        for child in &children {
            let key = (child.kind_id(), child.byte_range());
            let hash = text_hash(source, *child);
            let hit = GROUP_CACHE.with(|c| {
                let mut borrow = c.borrow_mut();
                let gc = borrow.as_mut().expect("group cache installed above");
                take_from_pool(&mut gc.pool, *child, hash)
            });
            match hit {
                Some(mut cached) => {
                    stats.hits += 1;
                    shift_cached(&mut cached, edits);
                    debug_assert_eq!(cached.byte_range, key.1);
                    if let CachedNode::Item(it) = &cached.node {
                        items.push(it.clone());
                    }
                    GROUP_CACHE.with(|c| {
                        c.borrow_mut()
                            .as_mut()
                            .expect("group cache installed above")
                            .cache
                            .insert(key, cached)
                    });
                }
                None => {
                    stats.misses += 1;
                    if let Some(it) = top_level_item(*child, source) {
                        let entry = CachedItem {
                            kind_id: key.0,
                            byte_range: key.1.clone(),
                            node: CachedNode::Item(it.clone()),
                            text_hash: hash,
                        };
                        GROUP_CACHE.with(|c| {
                            c.borrow_mut()
                                .as_mut()
                                .expect("group cache installed above")
                                .cache
                                .insert(key, entry)
                        });
                        items.push(it);
                    }
                }
            }
        }
        Ast { items }
    })();
    // Restore the caches into the caller's map (top-level + nested entries);
    // unconsumed snapshot entries are intentionally pruned.
    let restored = GROUP_CACHE
        .with(|c| c.take())
        .expect("group cache still installed");
    *cache = restored.cache;
    stats.hits += restored.hits;
    stats.misses += restored.misses;
    result
}
