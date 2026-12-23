//! Redundant-parentheses detection.
//!
//! Walks the AST with parent context and reports every
//! `Expression::Parenthesized` whose parens can be removed without
//! changing meaning, mirroring the grammar's precedence table
//! (tree-sitter-monocurl, git dependency on branch `main`, `grammar.js`):
//!
//! ```text
//! POSTFIX 10 > POWER 9 > UNARY 8 > MULTIPLICATIVE 7 > ADDITIVE 6
//!   > COMPARISON 5 > AND 4 > OR 3 > APPEND 2 > ASSIGNMENT 1
//! ```
//!
//! In "full expression" positions (statement values, `print`/`play`
//! values, let/var/return/dot values, call arguments, subscript index,
//! lambda-arg defaults, list/map elements, conditions, assignment RHS)
//! parens are always removable. In operand/base positions removability
//! depends on the inner expression's precedence vs. the context,
//! including associativity for equal-precedence binary operands.
//!
//! Conservative exclusions: unary operand of a unary op (`-(-a)`),
//! call-function/subscript-base/access-base of a unary/binary inner.

use crate::ast::*;

/// A removable paren layer: outer span (includes parens) + inner source span slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RedundantParen {
    pub span: Span,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ctx {
    /// Full-expression position: parens always removable.
    Free,
    /// Left operand of binary op with given precedence/associativity.
    BinLhs { prec: i32, right_assoc: bool },
    /// Right operand of binary op.
    BinRhs { prec: i32, right_assoc: bool },
    /// Unary operand.
    UnaryOperand,
    /// Postfix base: call function, subscript base, access base, operator target.
    PostfixBase,
    /// Assignment LHS.
    AssignLhs,
}

fn op_prec(op: BinaryOp) -> i32 {
    match op {
        BinaryOp::Append => 2,
        BinaryOp::Or => 3,
        BinaryOp::And => 4,
        BinaryOp::Eq
        | BinaryOp::Ne
        | BinaryOp::Lt
        | BinaryOp::Le
        | BinaryOp::Gt
        | BinaryOp::Ge
        | BinaryOp::In => 5,
        BinaryOp::Add | BinaryOp::Subtract => 6,
        BinaryOp::Multiply | BinaryOp::Divide | BinaryOp::IntegerDivide => 7,
        BinaryOp::Power => 9,
    }
}

fn is_right_assoc(op: BinaryOp) -> bool {
    matches!(op, BinaryOp::Power)
}

/// Precedence of an expression's top-level operator (10 = primary/postfix).
fn expr_prec(e: &Expression) -> i32 {
    match e {
        Expression::Parenthesized { inner, .. } => expr_prec(inner),
        Expression::Assignment { .. } => 1,
        Expression::Binary { op, .. } => op_prec(*op),
        Expression::Unary { .. } => 8,
        _ => 10,
    }
}

/// Can the parens around `inner` (as seen through `unparen`) be dropped in `ctx`?
fn removable(ctx: Ctx, inner: &Expression) -> bool {
    let inner = unparen(inner);
    let p = expr_prec(inner);
    match ctx {
        Ctx::Free => true,
        Ctx::BinLhs { prec, right_assoc } => {
            p > prec || (p == prec && !right_assoc && matches!(inner, Expression::Binary { .. }))
        }
        Ctx::BinRhs { prec, right_assoc } => {
            p > prec || (p == prec && right_assoc && matches!(inner, Expression::Binary { .. }))
        }
        Ctx::UnaryOperand => {
            // `-(a + b)` needs parens; `-(-a)` excluded (lexical safety).
            p > 8
        }
        Ctx::PostfixBase => p >= 10,
        Ctx::AssignLhs => matches!(inner, Expression::Identifier(_)),
    }
}

/// Collect every redundant paren in the AST, outermost layer first.
pub fn redundant_parens(ast: &Ast) -> Vec<RedundantParen> {
    let mut out = Vec::new();
    for item in &ast.items {
        match item {
            AstItem::Import(_) => {}
            AstItem::Statement(st) => walk_stmt(st, &mut out),
            AstItem::Slide(s) => {
                for st in &s.statements {
                    walk_stmt(st, &mut out);
                }
            }
        }
    }
    out
}

/// Source-aware variant used by diagnostics and quick fixes. Parentheses
/// which span physical lines are intentional layout delimiters, not redundant
/// grouping parentheses, even when their contents would otherwise be removable.
pub fn redundant_parens_with_source(ast: &Ast, source: &str) -> Vec<RedundantParen> {
    redundant_parens(ast)
        .into_iter()
        .filter(|paren| {
            source
                .get(paren.span.start..paren.span.end)
                .is_some_and(|text| !text.contains(['\n', '\r']))
        })
        .collect()
}

fn walk_stmt(st: &Statement, out: &mut Vec<RedundantParen>) {
    match st {
        Statement::Expression(e) => walk_expr(e, Ctx::Free, out),
        Statement::Let(l) => walk_expr(&l.value, Ctx::Free, out),
        Statement::Var(v) => walk_expr(&v.value, Ctx::Free, out),
        Statement::Mesh(m) => walk_expr(&m.value, Ctx::Free, out),
        Statement::Param(p) => walk_expr(&p.value, Ctx::Free, out),
        Statement::Print(p) => walk_expr(&p.value, Ctx::Free, out),
        Statement::Play(p) => walk_expr(&p.value, Ctx::Free, out),
        Statement::Return(r) => walk_expr(&r.value, Ctx::Free, out),
        Statement::Dot(d) => walk_expr(&d.value, Ctx::Free, out),
        Statement::If(i) => {
            walk_expr(&i.condition, Ctx::Free, out);
            for s in &i.then {
                walk_stmt(s, out);
            }
            if let Some(es) = &i.else_branch {
                for s in es {
                    walk_stmt(s, out);
                }
            }
        }
        Statement::For(f) => {
            walk_expr(&f.iterable, Ctx::Free, out);
            for s in &f.body {
                walk_stmt(s, out);
            }
        }
        Statement::While(w) => {
            walk_expr(&w.condition, Ctx::Free, out);
            for s in &w.body {
                walk_stmt(s, out);
            }
        }
        _ => {}
    }
}

fn walk_expr(e: &Expression, ctx: Ctx, out: &mut Vec<RedundantParen>) {
    // Peel a paren layer if present; check it in the current context,
    // then continue into the inner expression in the same context.
    if let Expression::Parenthesized { span, inner } = e {
        if removable(ctx, inner) {
            out.push(RedundantParen { span: *span });
        }
        walk_expr(inner, ctx, out);
        return;
    }
    match e {
        Expression::Literal(l) => match l {
            Literal::List { items, .. } => {
                for i in items {
                    walk_expr(i, Ctx::Free, out);
                }
            }
            Literal::Map { entries, .. } => {
                for (k, v) in entries {
                    walk_expr(k, Ctx::Free, out);
                    walk_expr(v, Ctx::Free, out);
                }
            }
            _ => {}
        },
        Expression::Identifier(_) => {}
        Expression::Lambda(l) => {
            for a in &l.args {
                if let Some(d) = &a.default {
                    walk_expr(d, Ctx::Free, out);
                }
            }
            match &l.body {
                LambdaBody::Inline(inner) => walk_expr(inner, Ctx::Free, out),
                LambdaBody::Block(stmts) => {
                    for s in stmts {
                        walk_stmt(s, out);
                    }
                }
            }
        }
        Expression::Operator(inner) => walk_expr(inner, Ctx::PostfixBase, out),
        Expression::Block(b) => {
            for s in &b.body {
                walk_stmt(s, out);
            }
        }
        Expression::Anim(a) => {
            for s in &a.body {
                walk_stmt(s, out);
            }
        }
        Expression::Binary { lhs, op, rhs } => {
            let prec = op_prec(*op);
            let ra = is_right_assoc(*op);
            walk_expr(
                lhs,
                Ctx::BinLhs {
                    prec,
                    right_assoc: ra,
                },
                out,
            );
            walk_expr(
                rhs,
                Ctx::BinRhs {
                    prec,
                    right_assoc: ra,
                },
                out,
            );
        }
        Expression::Assignment { lhs, rhs, .. } => {
            walk_expr(lhs, Ctx::AssignLhs, out);
            walk_expr(rhs, Ctx::Free, out);
        }
        Expression::Unary { operand, .. } => walk_expr(operand, Ctx::UnaryOperand, out),
        Expression::Call {
            function,
            arguments,
            ..
        } => {
            walk_expr(function, Ctx::PostfixBase, out);
            for a in arguments {
                walk_expr(&a.value, Ctx::Free, out);
            }
        }
        Expression::OperatorCall {
            operator,
            arguments,
            target,
            ..
        } => {
            walk_expr(operator, Ctx::PostfixBase, out);
            for a in arguments {
                walk_expr(&a.value, Ctx::Free, out);
            }
            walk_expr(target, Ctx::PostfixBase, out);
        }
        Expression::Subscript { base, index, .. } => {
            walk_expr(base, Ctx::PostfixBase, out);
            walk_expr(index, Ctx::Free, out);
        }
        Expression::Access { base, .. } => walk_expr(base, Ctx::PostfixBase, out),
        Expression::Parenthesized { .. } => unreachable!(),
    }
}
