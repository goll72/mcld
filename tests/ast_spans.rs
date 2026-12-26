//! W2.1/W2.5/W2.3a: `Expression::span()`, literal spans, mesh/param name
//! spans, break/continue spans.
//!
//! Every case asserts `span()` against the *manually located* byte range of
//! the expression's text in the source.

use mcld::ast::{Ast, Expression, Literal, Statement};
use mcld::ast_build;
use mcld::parse::MonocurlParser;

fn parse(src: &str) -> Ast {
    let mut p = MonocurlParser::new().unwrap();
    let tree = p.parse(src, None);
    ast_build::build(&tree, src)
}

/// The single top-level statement's value expression (let binding).
fn let_value(ast: &Ast) -> &Expression {
    match &ast.items[0] {
        mcld::ast::AstItem::Statement(Statement::Let(l)) => &l.value,
        mcld::ast::AstItem::Statement(Statement::Var(v)) => &v.value,
        mcld::ast::AstItem::Statement(Statement::Expression(e)) => e,
        other => panic!("expected a binding, got {other:?}"),
    }
}

fn span_of(src: &str, needle: &str) -> (usize, usize) {
    let start = src
        .find(needle)
        .unwrap_or_else(|| panic!("{needle:?} not in {src:?}"));
    (start, start + needle.len())
}

fn assert_eq_span(e: &Expression, src: &str, needle: &str) {
    let (start, end) = span_of(src, needle);
    assert_eq!(
        e.span(),
        mcld::ast::Span::new(start, end),
        "span of {needle:?} in {src:?}"
    );
}

#[test]
fn span_literals() {
    let cases = [
        "let x = 42\n",
        "let x = 3.5\n",
        "let x = \"hello\"\n",
        "let x = nil\n",
        "let x = 1r\n",
        "let x = [1, 2, 3]\n",
        "let x = [a -> 1]\n",
    ];
    for src in cases {
        let ast = parse(src);
        let v = let_value(&ast);
        // The value starts right after "let x = ".
        let value_start = src.find("= ").unwrap() + 2;
        let value_end = src.trim_end().len();
        assert_eq!(
            v.span(),
            mcld::ast::Span::new(value_start, value_end),
            "value span in {src:?}"
        );
    }
}

#[test]
fn span_literal_variant_payload() {
    let src = "let x = 7\n";
    let ast = parse(src);
    let v = let_value(&ast);
    match v {
        Expression::Literal(Literal::Int { span, value }) => {
            assert_eq!(*value, 7);
            assert_eq!(span, &mcld::ast::Span::new(8, 9));
        }
        other => panic!("expected Int literal, got {other:?}"),
    }
}

#[test]
fn span_call_includes_closing_paren() {
    let src = "let x = f(1, 2)\n";
    let ast = parse(src);
    assert_eq_span(let_value(&ast), src, "f(1, 2)");
}

#[test]
fn span_zero_arg_call() {
    // uprank{} Circle(1) — an operator call with no arguments must still
    // span the braces and the target.
    let src = "let x = uprank{} Circle(1)\n";
    let ast = parse(src);
    let v = let_value(&ast);
    assert_eq_span(v, src, "uprank{} Circle(1)");
    match v {
        Expression::OperatorCall { arguments, .. } => {
            assert!(arguments.is_empty(), "uprank takes no arguments");
        }
        other => panic!("expected OperatorCall, got {other:?}"),
    }
}

#[test]
fn span_operator_call_covers_target() {
    let src = "let x = shift { delta: 1r } Circle(1)\n";
    let ast = parse(src);
    assert_eq_span(let_value(&ast), src, "shift { delta: 1r } Circle(1)");
}

#[test]
fn span_nested_calls() {
    let src = "let x = Circle(Sphere(1))\n";
    let ast = parse(src);
    let v = let_value(&ast);
    assert_eq_span(v, src, "Circle(Sphere(1))");
    // The inner call's span ends at its own closing paren.
    match v {
        Expression::Call { arguments, .. } => {
            let inner = &arguments[0].value;
            assert_eq_span(inner, src, "Sphere(1)");
        }
        other => panic!("expected Call, got {other:?}"),
    }
}

#[test]
fn span_unary_covers_operator() {
    let src = "let x = -5\n";
    let ast = parse(src);
    assert_eq_span(let_value(&ast), src, "-5");
}

#[test]
fn span_subscript_covers_bracket() {
    let src = "let x = m[0]\n";
    let ast = parse(src);
    assert_eq_span(let_value(&ast), src, "m[0]");
}

#[test]
fn span_access_covers_attribute() {
    let src = "let x = ball.pos\n";
    let ast = parse(src);
    assert_eq_span(let_value(&ast), src, "ball.pos");
}

#[test]
fn span_access_chain() {
    let src = "let x = a.b.c\n";
    let ast = parse(src);
    assert_eq_span(let_value(&ast), src, "a.b.c");
}

#[test]
fn span_binary_covers_operands() {
    let src = "let x = 1 + 2\n";
    let ast = parse(src);
    assert_eq_span(let_value(&ast), src, "1 + 2");
}

#[test]
fn power_binary_with_newline_preserves_operator_and_span() {
    let src = "let x = 1 ^\n2\n";
    let ast = parse(src);
    let value = let_value(&ast);
    assert_eq_span(value, src, "1 ^\n2");
    match value {
        Expression::Binary { lhs, op, rhs } => {
            assert_eq!(*op, mcld::ast::BinaryOp::Power);
            assert_eq_span(lhs, src, "1");
            assert_eq_span(rhs, src, "2");
        }
        other => panic!("expected power binary, got {other:?}"),
    }
}

#[test]
fn span_parenthesized_covers_parens() {
    let src = "let x = (1 + 2)\n";
    let ast = parse(src);
    assert_eq_span(let_value(&ast), src, "(1 + 2)");
}

#[test]
fn span_parenthesized_operand() {
    let src = "let x = (1 + 2) * 3\n";
    let ast = parse(src);
    let v = let_value(&ast);
    assert_eq_span(v, src, "(1 + 2) * 3");
    if let Expression::Binary { lhs, .. } = v {
        assert_eq_span(lhs, src, "(1 + 2)");
    } else {
        panic!("expected Binary");
    }
}

#[test]
fn span_list_and_map_nested() {
    let src = "let x = [a, [b, c]]\n";
    let ast = parse(src);
    let v = let_value(&ast);
    assert_eq_span(v, src, "[a, [b, c]]");
    if let Expression::Literal(Literal::List { items, .. }) = v {
        assert_eq_span(&items[1], src, "[b, c]");
    } else {
        panic!("expected List literal");
    }
}

#[test]
fn span_map_entry_values() {
    let src = "let x = [k -> [1, 2]]\n";
    let ast = parse(src);
    let v = let_value(&ast);
    assert_eq!(v.span(), mcld::ast::Span::new(8, 21));
    if let Expression::Literal(Literal::Map { entries, .. }) = v {
        assert_eq_span(&entries[0].1, src, "[1, 2]");
    } else {
        panic!("expected Map literal");
    }
}

#[test]
fn span_lambda_and_block_and_anim() {
    let src = "let x = |a| a + 1\n";
    let ast = parse(src);
    assert_eq_span(let_value(&ast), src, "|a| a + 1");

    let src = "let x = block {\n  let a = 1\n  print a\n}\n";
    let ast = parse(src);
    let v = let_value(&ast);
    let start = src.find("block").unwrap();
    assert_eq!(v.span(), mcld::ast::Span::new(start, src.len() - 1));
}

#[test]
fn span_mesh_and_param_name_spans() {
    let src = "mesh ball = Circle(1)\n";
    let ast = parse(src);
    match &ast.items[0] {
        mcld::ast::AstItem::Statement(Statement::Mesh(m)) => {
            let name_span = m.name_span.expect("mesh name span");
            assert_eq!(name_span, mcld::ast::Span::new(5, 9), "name 'ball'");
            assert!(m.span.start < name_span.start && name_span.end <= m.span.end);
        }
        other => panic!("expected mesh, got {other:?}"),
    }
    let src = "param size = 1\n";
    let ast = parse(src);
    match &ast.items[0] {
        mcld::ast::AstItem::Statement(Statement::Param(p)) => {
            let name_span = p.name_span.expect("param name span");
            assert_eq!(name_span, mcld::ast::Span::new(6, 10), "name 'size'");
        }
        other => panic!("expected param, got {other:?}"),
    }
}

#[test]
fn span_break_continue() {
    let src = "for (q in w) {\n  break\n  continue\n}\n";
    let ast = parse(src);
    let spans: Vec<(usize, usize)> = match &ast.items[0] {
        mcld::ast::AstItem::Statement(Statement::For(f)) => f
            .body
            .iter()
            .map(|s| match s {
                Statement::Break(s) | Statement::Continue(s) => (s.start, s.end),
                other => panic!("expected break/continue, got {other:?}"),
            })
            .collect(),
        other => panic!("expected for, got {other:?}"),
    };
    assert_eq!(spans[0], span_of(src, "break"));
    assert_eq!(spans[1], span_of(src, "continue"));
}

#[test]
fn span_multiline_call_args() {
    let src = "let x = Circle(\n  radius: 1,\n  samples: 64\n)\n";
    let ast = parse(src);
    let v = let_value(&ast);
    assert_eq!(v.span(), mcld::ast::Span::new(8, src.len() - 1));
}

#[test]
fn span_unicode_before_token() {
    // `é` is two bytes but one UTF-16 unit; span() must be byte-exact.
    let src = "let x = \"éé\" + y\n";
    let ast = parse(src);
    let v = let_value(&ast);
    assert_eq!(v.span(), mcld::ast::Span::new(8, src.trim_end().len()));
    if let Expression::Binary { rhs, .. } = v {
        assert_eq!(rhs.span(), mcld::ast::Span::new(17, 18), "identifier y");
    } else {
        panic!("expected Binary");
    }
}
/// W1.10: out-of-range positions clamp instead of panicking.
#[test]
fn position_conversion_clamps() {
    use mcld::positions::{position_to_byte, position_to_char};
    let src = "let x = 1\nlet y = 2\n";
    let rope = ropey::Rope::from_str(src);
    // Line far past EOF clamps to the last line.
    let b = position_to_byte(&rope, async_lsp::lsp_types::Position::new(9999, 0));
    assert!(b <= src.len(), "clamped byte {b}");
    // Character far past the line end clamps to the line's length.
    let b = position_to_byte(&rope, async_lsp::lsp_types::Position::new(0, 1_000_000));
    assert!(b <= "let x = 1\n".len(), "clamped to line length: {b}");
    // A line past EOF with a huge column lands at the document end.
    let b = position_to_byte(&rope, async_lsp::lsp_types::Position::new(500, 1_000_000));
    assert_eq!(b, src.len(), "past-the-end position clamps to EOF");
    // Valid positions still work.
    assert_eq!(
        position_to_char(&rope, async_lsp::lsp_types::Position::new(1, 4)),
        14
    );
}

#[test]
fn nested_parens_rebuild_layers() {
    let src = "let x = ((1))\n";
    let ast = parse(src);
    let v = let_value(&ast);
    assert_eq_span(v, src, "((1))");
    let Expression::Parenthesized { inner, span } = v else {
        panic!("outer parens lost");
    };
    assert_eq!(*span, mcld::ast::Span::new(8, 13));
    assert_eq_span(inner, src, "(1)");
    let Expression::Parenthesized { inner: inner2, .. } = &**inner else {
        panic!("inner parens lost");
    };
    assert_eq_span(inner2, src, "1");
}

#[test]
fn parens_around_binding_value() {
    let src = "let x = (1)\n";
    let ast = parse(src);
    let v = let_value(&ast);
    assert_eq_span(v, src, "(1)");
    let Expression::Parenthesized { inner, .. } = v else {
        panic!("expected Parenthesized");
    };
    assert_eq_span(inner, src, "1");
}

#[test]
fn degree_literal_builds_radians() {
    let src = "let x = 90dg\n";
    let ast = parse(src);
    let v = let_value(&ast);
    assert_eq_span(v, src, "90dg");
    match v {
        Expression::Literal(Literal::Float { value, .. }) => {
            assert!((*value - std::f64::consts::FRAC_PI_2).abs() < 1e-12);
        }
        other => panic!("expected Float literal, got {other:?}"),
    }
}

#[test]
fn imaginary_literal_builds() {
    let src = "let x = 2i\nlet y = -2.5i\n";
    let ast = parse(src);
    let v = let_value(&ast);
    assert_eq_span(v, src, "2i");
    let Expression::Literal(Literal::Imaginary { value, .. }) = v else {
        panic!("expected Imaginary");
    };
    assert_eq!(*value, 2.0);
    let v2 = match &ast.items[1] {
        mcld::ast::AstItem::Statement(Statement::Let(l)) => &l.value,
        other => panic!("{other:?}"),
    };
    assert_eq_span(v2, src, "-2.5i");
    let Expression::Literal(Literal::Imaginary { value: v2v, .. }) = &**v2 else {
        panic!("expected Imaginary");
    };
    assert_eq!(*v2v, -2.5);
}
