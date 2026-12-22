//! AST data model for Monocurl.
//!
//! The AST is a refinement of the tree-sitter CST: every node that can be
//! the subject of a diagnostic carries a `Span` (byte range into the source).

/// Byte range into the source text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }
}

/// A binding pattern: either a single identifier or a destructuring list.
#[derive(Debug, Clone, PartialEq)]
pub enum Pattern {
    Identifier { span: Span, name: String },
    List { span: Span, items: Vec<Pattern> },
}

impl Pattern {
    /// A display label for symbols: the identifier, or `[a, b]` for list
    /// patterns (nested lists included). `None` when nothing names a symbol.
    pub fn label(&self) -> Option<String> {
        match self {
            Pattern::Identifier { name, .. } => Some(name.clone()),
            Pattern::List { items, .. } => {
                let names: Vec<String> = items.iter().filter_map(|i| i.label()).collect();
                if names.is_empty() {
                    None
                } else {
                    Some(format!("[{}]", names.join(", ")))
                }
            }
        }
    }
}

/// Literal values. Every variant carries the byte span of its literal
/// text so span computations never have to guess or operand-derive.
#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    Nil {
        span: Span,
    },
    Int {
        span: Span,
        value: i64,
    },
    Float {
        span: Span,
        value: f64,
    },
    Imaginary {
        span: Span,
        value: f64,
    },
    String {
        span: Span,
        value: String,
    },
    MultilineString {
        span: Span,
        value: String,
    },
    Direction {
        span: Span,
        magnitude: f64,
        direction: char,
    },
    List {
        span: Span,
        items: Vec<Expression>,
    },
    Map {
        span: Span,
        entries: Vec<(Expression, Expression)>,
    },
}

impl Literal {
    pub fn span(&self) -> Span {
        match self {
            Literal::Nil { span }
            | Literal::Int { span, .. }
            | Literal::Float { span, .. }
            | Literal::Imaginary { span, .. }
            | Literal::String { span, .. }
            | Literal::MultilineString { span, .. }
            | Literal::Direction { span, .. }
            | Literal::List { span, .. }
            | Literal::Map { span, .. } => *span,
        }
    }
}

/// How an identifier is referenced: by value, by reference (`&x`) or by
/// stateful reference (`$x`).
#[derive(Debug, Clone, PartialEq)]
pub enum IdentifierRef {
    Value(String),
    Reference(String),
    Stateful(String),
}

/// An identifier expression (use of a name).
#[derive(Debug, Clone, PartialEq)]
pub struct IdentifierExpr {
    pub span: Span,
    pub name: IdentifierRef,
}

/// Binary operator kinds (from the CST operator nodes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Append,
    And,
    Or,
    Add,
    Subtract,
    Multiply,
    Divide,
    IntegerDivide,
    Power,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
}

/// Assignment operator kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    DotAssign,
}

/// Unary operator kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Negate,
    Not,
}

/// An expression argument of a call / operator_call.
#[derive(Debug, Clone, PartialEq)]
pub struct CallArg {
    pub span: Span,
    pub label: Option<String>,
    pub value: Box<Expression>,
}

/// A lambda parameter.
#[derive(Debug, Clone, PartialEq)]
pub struct LambdaArg {
    pub span: Span,
    pub name: String,
    /// Span of just the parameter name, for navigation/rename.
    pub name_span: Option<Span>,
    pub default: Option<Box<Expression>>,
    pub default_span: Option<Span>,
    pub is_reference: bool,
}

/// The body of a lambda: an inline expression or a block of statements.
#[derive(Debug, Clone, PartialEq)]
pub enum LambdaBody {
    Inline(Box<Expression>),
    Block(Vec<Statement>),
}

/// A lambda expression.
#[derive(Debug, Clone, PartialEq)]
pub struct Lambda {
    pub id: usize,
    pub span: Span,
    pub args: Vec<LambdaArg>,
    pub body: LambdaBody,
}

/// A `block { ... }` expression.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub span: Span,
    pub body: Vec<Statement>,
}

/// An `anim { ... }` expression.
#[derive(Debug, Clone, PartialEq)]
pub struct Anim {
    pub span: Span,
    pub body: Vec<Statement>,
}

/// A Monocurl expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Expression {
    Literal(Literal),
    Identifier(IdentifierExpr),
    Lambda(Lambda),
    Operator(Box<Expression>),
    Block(Box<Block>),
    Anim(Box<Anim>),
    Binary {
        lhs: Box<Expression>,
        op: BinaryOp,
        rhs: Box<Expression>,
    },
    Assignment {
        lhs: Box<Expression>,
        op: AssignOp,
        rhs: Box<Expression>,
    },
    Unary {
        op: UnaryOp,
        operand: Box<Expression>,
        /// Span of the operator token itself (`-`, `not`).
        operator_span: Option<Span>,
    },
    Call {
        function: Box<Expression>,
        arguments: Vec<CallArg>,
        /// Span of the closing `)` token, when the CST provided it.
        close_span: Option<Span>,
        /// `__monocurl__native__ f(…)`: the callee is a runtime binding,
        /// not a user name — never flagged as unknown.
        native: bool,
    },
    OperatorCall {
        operator: Box<Expression>,
        arguments: Vec<CallArg>,
        target: Box<Expression>,
        /// Spans of the `{` and `}` delimiters, when present in the CST.
        open_brace_span: Option<Span>,
        close_brace_span: Option<Span>,
    },
    Subscript {
        base: Box<Expression>,
        index: Box<Expression>,
        /// Span of the closing `]` token, when the CST provided it.
        close_span: Option<Span>,
    },
    Access {
        base: Box<Expression>,
        attribute: String,
        /// Span of the attribute identifier, when the CST provided it.
        attribute_span: Option<Span>,
    },
    /// A parenthesized expression: `(inner)`. `span` covers the parens.
    /// Kept in the AST so lints/code-actions can flag removable parens;
    /// everywhere else it is transparent (analysis resolves through it).
    Parenthesized {
        span: Span,
        inner: Box<Expression>,
    },
}

impl Expression {
    /// The byte span covering this expression's whole text. This is the
    /// single total span function: every feature (hover, signature
    /// help, code actions, semantic tokens, the cursor pass) uses it instead
    /// of operand-derived guesses.
    pub fn span(&self) -> Span {
        match self {
            Expression::Literal(l) => l.span(),
            Expression::Identifier(id) => id.span,
            Expression::Lambda(l) => l.span,
            Expression::Operator(inner) => inner.span(),
            Expression::Block(b) => b.span,
            Expression::Anim(a) => a.span,
            Expression::Binary { lhs, rhs, .. } | Expression::Assignment { lhs, rhs, .. } => {
                Span::new(lhs.span().start, rhs.span().end)
            }
            Expression::Unary {
                operand,
                operator_span,
                ..
            } => {
                let start = operator_span
                    .map(|s| s.start)
                    .unwrap_or_else(|| operand.span().start);
                Span::new(start, operand.span().end)
            }
            Expression::Call {
                function,
                arguments,
                close_span,
                native: _,
            } => {
                let start = function.span().start;
                let end = close_span
                    .map(|s| s.end)
                    .or_else(|| arguments.last().map(|a| a.span.end))
                    .unwrap_or_else(|| function.span().end);
                Span::new(start, end)
            }
            Expression::OperatorCall {
                operator,
                arguments,
                target,
                ..
            } => {
                let start = operator.span().start;
                let end = arguments
                    .last()
                    .map(|a| a.span.end.max(target.span().end))
                    .unwrap_or_else(|| target.span().end);
                Span::new(start, end)
            }
            Expression::Subscript {
                base,
                index,
                close_span,
            } => {
                let start = base.span().start;
                let end = close_span
                    .map(|s| s.end)
                    .unwrap_or_else(|| index.span().end);
                Span::new(start, end)
            }
            Expression::Access {
                base,
                attribute_span,
                attribute,
            } => {
                let start = base.span().start;
                let end = attribute_span
                    .map(|s| s.end)
                    .unwrap_or_else(|| base.span().end + 1 + attribute.len());
                Span::new(start, end)
            }
            Expression::Parenthesized { span, .. } => *span,
        }
    }
}

/// An import statement.
#[derive(Debug, Clone, PartialEq)]
pub struct Import {
    pub span: Span,
    pub module: String,
}

/// A `let` binding.
#[derive(Debug, Clone, PartialEq)]
pub struct Let {
    pub span: Span,
    pub name: Pattern,
    pub value: Box<Expression>,
}

/// A `var` binding.
#[derive(Debug, Clone, PartialEq)]
pub struct Var {
    pub span: Span,
    pub name: Pattern,
    pub value: Box<Expression>,
}

/// A `mesh` binding.
#[derive(Debug, Clone, PartialEq)]
pub struct Mesh {
    pub span: Span,
    pub name: String,
    /// Span of just the name identifier, for navigation/rename.
    pub name_span: Option<Span>,
    pub value: Box<Expression>,
}

/// A `param` binding.
#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub span: Span,
    pub name: String,
    /// Span of just the name identifier, for navigation/rename.
    pub name_span: Option<Span>,
    pub value: Box<Expression>,
}

/// A `print` statement.
#[derive(Debug, Clone, PartialEq)]
pub struct Print {
    pub span: Span,
    pub value: Box<Expression>,
}

/// A `play` statement.
#[derive(Debug, Clone, PartialEq)]
pub struct Play {
    pub span: Span,
    pub value: Box<Expression>,
}

/// A `return` statement.
#[derive(Debug, Clone, PartialEq)]
pub struct Return {
    pub span: Span,
    pub value: Box<Expression>,
}

/// A `.` statement (block continuation).
#[derive(Debug, Clone, PartialEq)]
pub struct Dot {
    pub span: Span,
    pub value: Box<Expression>,
}

/// An `if` statement.
#[derive(Debug, Clone, PartialEq)]
pub struct If {
    pub span: Span,
    pub condition: Box<Expression>,
    pub then: Vec<Statement>,
    pub else_branch: Option<Vec<Statement>>,
}

/// A `for` statement.
#[derive(Debug, Clone, PartialEq)]
pub struct For {
    pub span: Span,
    pub pattern: Pattern,
    pub iterable: Box<Expression>,
    pub body: Vec<Statement>,
}

/// A `while` statement.
#[derive(Debug, Clone, PartialEq)]
pub struct While {
    pub span: Span,
    pub condition: Box<Expression>,
    pub body: Vec<Statement>,
}

/// A Monocurl statement.
#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    Import(Import),
    Let(Let),
    Var(Var),
    Mesh(Mesh),
    Param(Param),
    Print(Print),
    Play(Play),
    Return(Return),
    Dot(Dot),
    Break(Span),
    Continue(Span),
    If(If),
    For(For),
    While(While),
    Expression(Box<Expression>),
}

impl Statement {
    /// The byte span covering this statement's whole text. Single total
    /// function; features must not re-implement it.
    pub fn span(&self) -> Span {
        match self {
            Statement::Import(i) => i.span,
            Statement::Let(l) => l.span,
            Statement::Var(v) => v.span,
            Statement::Mesh(m) => m.span,
            Statement::Param(p) => p.span,
            Statement::Print(p) => p.span,
            Statement::Play(p) => p.span,
            Statement::Return(r) => r.span,
            Statement::Dot(d) => d.span,
            Statement::If(i) => i.span,
            Statement::For(f) => f.span,
            Statement::While(w) => w.span,
            Statement::Break(s) | Statement::Continue(s) => *s,
            Statement::Expression(e) => e.span(),
        }
    }
}

/// A slide section.
#[derive(Debug, Clone, PartialEq)]
pub struct Slide {
    pub span: Span,
    pub name: String,
    /// Span of just the name string literal, for navigation/highlighting.
    pub name_span: Option<Span>,
    /// Span of the slide header: the `slide` keyword through the optional
    /// name (for anonymous slides, just the keyword). Hover/goto treat the
    /// whole header as the target so anonymous slides work too.
    pub header_span: Span,
    pub statements: Vec<Statement>,
}

/// A top-level AST item.
#[derive(Debug, Clone, PartialEq)]
pub enum AstItem {
    Import(Import),
    Statement(Statement),
    Slide(Slide),
}

/// The root of the AST.
#[derive(Debug, Clone, PartialEq)]
pub struct Ast {
    pub items: Vec<AstItem>,
}

// ---------------------------------------------------------------------------
// Expression visitor
// ---------------------------------------------------------------------------

/// Visit every expression in the AST (pre-order), including those nested
/// in statements, slides, lambdas, blocks, and anims. Replaces the old
/// allocating `collect_all_exprs`. Built on the generic walk, so the
/// descent order (and any future fixes) live in one place.
pub fn for_each_expr(ast: &Ast, f: &mut dyn FnMut(&Expression)) {
    walk_events(ast, &mut |ev| {
        if let WalkEvent::Expr(e) = ev {
            f(e);
        }
    })
}

/// Strip `Parenthesized` layers (borrowed).
pub fn unparen(e: &Expression) -> &Expression {
    match e {
        Expression::Parenthesized { inner, .. } => unparen(inner),
        _ => e,
    }
}

/// Strip `Parenthesized` layers (owned).
pub fn unparen_owned(e: Expression) -> Expression {
    match e {
        Expression::Parenthesized { inner, .. } => unparen_owned(*inner),
        other => other,
    }
}

/// Text of a literal default value, when it has one (for signatures and
/// parameter hovers).
pub fn literal_default_text(e: &Expression) -> String {
    match e {
        Expression::Literal(Literal::Int { value, .. }) => value.to_string(),
        Expression::Literal(Literal::Float { value, .. }) => value.to_string(),
        Expression::Literal(Literal::String { value, .. }) => format!("{value:?}"),
        Expression::Literal(Literal::MultilineString { value, .. }) => format!("{value:?}"),
        Expression::Literal(Literal::Nil { .. }) => "nil".to_string(),
        Expression::Literal(Literal::Direction {
            magnitude,
            direction,
            ..
        }) => {
            format!("{magnitude}{direction}")
        }
        _ => "…".to_string(),
    }
}

/// Render a lambda's parameter list the way stdlib signatures do:
/// `|a, &b = 2|`.
pub fn lambda_signature(l: &Lambda) -> String {
    let parts: Vec<String> = l
        .args
        .iter()
        .map(|a| {
            let mut s = if a.is_reference {
                format!("&{}", a.name)
            } else {
                a.name.clone()
            };
            if let Some(d) = &a.default {
                s.push_str(" = ");
                s.push_str(&literal_default_text(d));
            }
            s
        })
        .collect();
    format!("|{}|", parts.join(", "))
}

/// Render the call syntax of an operator binding: the first lambda
/// parameter is the implicit trailing target, so it appears after the
/// braces as `foo` while the remaining parameters fill the braces —
/// `op{x, y = 1} foo` for `let op = operator |target, x, y = 1| ...`.
pub fn operator_call_signature(name: &str, l: &Lambda) -> String {
    let parts: Vec<String> = l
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
                s.push_str(&literal_default_text(d));
            }
            s
        })
        .collect();
    format!("{name}{{{}}} foo", parts.join(", "))
}

/// The lambda behind a binding value, through the `operator` wrapper.
pub fn value_lambda(value: &Expression) -> Option<&Lambda> {
    match unparen(value) {
        Expression::Lambda(l) => Some(l),
        Expression::Operator(inner) => match unparen(inner) {
            Expression::Lambda(l) => Some(l),
            _ => None,
        },
        _ => None,
    }
}

/// Whether a binding value is an operator definition, ignoring transparent
/// parentheses around either the operator or its lambda.
pub fn value_is_operator(value: &Expression) -> bool {
    matches!(unparen(value), Expression::Operator(_))
}

// ---------------------------------------------------------------------------
// Generic AST walk
// ---------------------------------------------------------------------------

/// One pre-order event from the generic walk. Features that used to
/// hand-roll their own descent subscribe to these instead.
#[derive(Debug, Clone, Copy)]
pub enum WalkEvent<'ast> {
    Item(&'ast AstItem),
    Stmt(&'ast Statement),
    Expr(&'ast Expression),
    Pattern(&'ast Pattern),
    LambdaArg(&'ast LambdaArg),
    CallArg(&'ast CallArg),
    /// The `operator` identifier of an `operator { … } target` call: a
    /// distinct token kind, never also a plain identifier use.
    OperatorName(&'ast IdentifierExpr),
}

/// Walk the whole AST pre-order, emitting one event per node before its
/// children, in a fixed order (bindings' patterns before values, lambda
/// args before bodies, call functions before arguments). The descent
/// order mirrors the old hand-rolled walks so occurrence order stays
/// stable for features that collect sequences.
pub fn walk_events<'ast>(ast: &'ast Ast, mut f: impl FnMut(WalkEvent<'ast>)) {
    for item in &ast.items {
        f(WalkEvent::Item(item));
        if let AstItem::Statement(st) = item {
            f(WalkEvent::Stmt(st));
        }
        walk_item_children(item, &mut f);
    }
}

fn walk_item_children<'ast>(item: &'ast AstItem, f: &mut impl FnMut(WalkEvent<'ast>)) {
    match item {
        AstItem::Import(_) => {}
        AstItem::Statement(st) => walk_stmt_children(st, f),
        AstItem::Slide(s) => {
            for st in &s.statements {
                f(WalkEvent::Stmt(st));
                walk_stmt_children(st, f);
            }
        }
    }
}

fn walk_stmt_children<'ast>(st: &'ast Statement, f: &mut impl FnMut(WalkEvent<'ast>)) {
    match st {
        Statement::Import(_) | Statement::Break(_) | Statement::Continue(_) => {}
        Statement::Let(l) => {
            walk_pattern_children(&l.name, f);
            walk_expr_children(&l.value, f);
        }
        Statement::Var(v) => {
            walk_pattern_children(&v.name, f);
            walk_expr_children(&v.value, f);
        }
        Statement::Mesh(m) => walk_expr_children(&m.value, f),
        Statement::Param(p) => walk_expr_children(&p.value, f),
        Statement::Print(p) => walk_expr_children(&p.value, f),
        Statement::Play(p) => walk_expr_children(&p.value, f),
        Statement::Return(r) => walk_expr_children(&r.value, f),
        Statement::Dot(d) => walk_expr_children(&d.value, f),
        Statement::Expression(e) => walk_expr_children(e, f),
        Statement::If(i) => {
            walk_expr_children(&i.condition, f);
            for s in &i.then {
                f(WalkEvent::Stmt(s));
                walk_stmt_children(s, f);
            }
            if let Some(es) = &i.else_branch {
                for s in es {
                    f(WalkEvent::Stmt(s));
                    walk_stmt_children(s, f);
                }
            }
        }
        Statement::For(fr) => {
            walk_pattern_children(&fr.pattern, f);
            walk_expr_children(&fr.iterable, f);
            for s in &fr.body {
                f(WalkEvent::Stmt(s));
                walk_stmt_children(s, f);
            }
        }
        Statement::While(w) => {
            walk_expr_children(&w.condition, f);
            for s in &w.body {
                f(WalkEvent::Stmt(s));
                walk_stmt_children(s, f);
            }
        }
    }
}

fn walk_pattern_children<'ast>(p: &'ast Pattern, f: &mut impl FnMut(WalkEvent<'ast>)) {
    f(WalkEvent::Pattern(p));
    if let Pattern::List { items, .. } = p {
        for item in items {
            walk_pattern_children(item, f);
        }
    }
}

fn walk_expr_children<'ast>(e: &'ast Expression, f: &mut impl FnMut(WalkEvent<'ast>)) {
    f(WalkEvent::Expr(e));
    match e {
        Expression::Literal(l) => match l {
            Literal::List { items, .. } => {
                for i in items {
                    walk_expr_children(i, f);
                }
            }
            Literal::Map { entries, .. } => {
                for (k, v) in entries {
                    walk_expr_children(k, f);
                    walk_expr_children(v, f);
                }
            }
            _ => {}
        },
        Expression::Identifier(_) => {}
        Expression::Lambda(l) => {
            for a in &l.args {
                f(WalkEvent::LambdaArg(a));
                if let Some(d) = &a.default {
                    walk_expr_children(d, f);
                }
            }
            match &l.body {
                LambdaBody::Inline(inner) => walk_expr_children(inner, f),
                LambdaBody::Block(stmts) => {
                    for s in stmts {
                        f(WalkEvent::Stmt(s));
                        walk_stmt_children(s, f);
                    }
                }
            }
        }
        Expression::Operator(inner) => walk_expr_children(inner, f),
        Expression::Block(b) => {
            for s in &b.body {
                f(WalkEvent::Stmt(s));
                walk_stmt_children(s, f);
            }
        }
        Expression::Anim(a) => {
            for s in &a.body {
                f(WalkEvent::Stmt(s));
                walk_stmt_children(s, f);
            }
        }
        Expression::Binary { lhs, rhs, .. } | Expression::Assignment { lhs, rhs, .. } => {
            walk_expr_children(lhs, f);
            walk_expr_children(rhs, f);
        }
        Expression::Unary { operand, .. } => walk_expr_children(operand, f),
        Expression::Call {
            function,
            arguments,
            ..
        } => {
            walk_expr_children(function, f);
            for a in arguments {
                f(WalkEvent::CallArg(a));
                walk_expr_children(&a.value, f);
            }
        }
        Expression::OperatorCall {
            operator,
            arguments,
            target,
            ..
        } => {
            match operator.as_ref() {
                Expression::Identifier(id) => f(WalkEvent::OperatorName(id)),
                _ => walk_expr_children(operator, f),
            }
            for a in arguments {
                f(WalkEvent::CallArg(a));
                walk_expr_children(&a.value, f);
            }
            walk_expr_children(target, f);
        }
        Expression::Subscript { base, index, .. } => {
            walk_expr_children(base, f);
            walk_expr_children(index, f);
        }
        Expression::Access { base, .. } => walk_expr_children(base, f),
        Expression::Parenthesized { inner, .. } => walk_expr_children(inner, f),
    }
}
