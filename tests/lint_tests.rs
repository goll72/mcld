//! Regression tests for the reference-compiler semantic lints.

use async_lsp::lsp_types::Url;
use mcld::document::Document;
use mcld::lints;
use mcld::stdlib::{AsyncStdlibIndex, StdlibIndex};

fn messages(src: &str) -> Vec<String> {
    messages_in(src, "mcl")
}

fn messages_in(src: &str, ext: &str) -> Vec<String> {
    diagnostics_in(src, ext)
        .into_iter()
        .map(|d| d.message)
        .collect()
}

fn diagnostics_in(src: &str, ext: &str) -> Vec<async_lsp::lsp_types::Diagnostic> {
    let path = format!("/tmp/x.{ext}");
    let url = Url::from_file_path(std::path::Path::new(&path)).unwrap();
    let doc = Document::new(url, std::path::PathBuf::from(path), src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    lints::compute(&doc, &stdlib, &None)
}

#[test]
fn inferred_function_parameters_are_used_for_call_validation() {
    let msgs = messages("let f = |x, y| |z| x - y / z\nlet g = f(1, 2)\nprint g()\n");
    assert!(
        msgs.iter()
            .any(|m| m.contains("too few arguments: expected at least 1, got 0")),
        "{msgs:?}"
    );
}

#[test]
fn required_args_before_defaults() {
    let msgs = messages("let f = |a = 1, b| b");
    assert!(
        msgs.iter()
            .any(|m| m.contains("required arguments must come before default arguments")),
        "{msgs:?}"
    );
}

#[test]
fn duplicate_lambda_and_operator_argument_bindings_are_reported() {
    for source in [
        "let f = |x, y, x| x\nprint f(1, 2, 3)\n",
        "let f = operator |x, x| x\n",
    ] {
        let diagnostics = diagnostics_in(source, "mcl");
        let duplicates: Vec<_> = diagnostics
            .iter()
            .filter(|diagnostic| {
                matches!(&diagnostic.code, Some(async_lsp::lsp_types::NumberOrString::String(code)) if code == "mcld/duplicate-argument")
            })
            .collect();
        assert_eq!(duplicates.len(), 1, "{diagnostics:?}");
        assert!(duplicates[0]
            .message
            .contains("duplicate argument binding 'x'"));
        assert_eq!(
            duplicates[0].severity,
            Some(async_lsp::lsp_types::DiagnosticSeverity::WARNING)
        );
        assert!(
            !diagnostics.iter().any(|diagnostic| {
                matches!(&diagnostic.code, Some(async_lsp::lsp_types::NumberOrString::String(code)) if code == "mcld/redeclaration")
            }),
            "duplicate arguments should use their specific lint: {diagnostics:?}"
        );
    }
}

#[test]
fn repeated_discard_arguments_are_not_duplicate_argument_lints() {
    let diagnostics = diagnostics_in(
        "let f = |_, _| { print _; return nil; }\nprint f(0, 10)\n",
        "mcl",
    );
    assert!(!diagnostics.iter().any(|diagnostic| {
        matches!(&diagnostic.code, Some(async_lsp::lsp_types::NumberOrString::String(code)) if code == "mcld/duplicate-argument")
    }));
}

#[test]
fn argument_count_validation_local_and_stdlib() {
    let diags = |src: &str| {
        let path = "/tmp/arg_check.mcl";
        let url = Url::from_file_path(std::path::Path::new(path)).unwrap();
        let doc = Document::new(url, std::path::PathBuf::from(path), src);
        let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
        lints::compute(&doc, &stdlib, &None)
    };

    // Too few / too many on a local lambda.
    let d = diags("let f = |a, b = 1| a + b\nprint f()\n");
    assert!(
        d.iter().any(|x| x
            .message
            .contains("too few arguments: expected at least 1, got 0")),
        "{d:?}"
    );
    let d = diags("let f = |a, b = 1| a + b\nprint f(1, 2, 3)\n");
    assert!(
        d.iter().any(|x| x
            .message
            .contains("too many arguments: expected at most 2, got 3")),
        "{d:?}"
    );

    // Missing required parameter when a labeled argument skips it.
    let d = diags("let f = |a, b = 1| a + b\nprint f(b: 2)\n");
    assert!(
        d.iter()
            .any(|x| x.message.contains("missing required argument 'a'")),
        "{d:?}"
    );

    // Duplicate parameter label (ERROR) and duplicate alias label (WARNING).
    let d = diags("let f = |a, b = 1| a + b\nprint f(a: 1, a: 2)\n");
    assert!(
        d.iter().any(|x| {
            x.message.contains("argument 'a' given more than once")
                && x.severity == Some(async_lsp::lsp_types::DiagnosticSeverity::ERROR)
        }),
        "{d:?}"
    );
    let d = diags("let f = |a, b = 1| a + b\nprint f(foo: 1, foo: 2)\n");
    assert!(
        d.iter().any(|x| {
            x.message.contains("duplicate argument label 'foo'")
                && x.severity == Some(async_lsp::lsp_types::DiagnosticSeverity::WARNING)
        }),
        "{d:?}"
    );

    // Valid alias label and positional-after-labeled must NOT error.
    let d = diags("let f = |a, b = 1| a + b\nprint f(x_arg: 2)\nprint f(b: 2, 1)\n");
    assert!(
        !d.iter().any(|x| x.code.as_ref().is_some_and(|c| match c {
            async_lsp::lsp_types::NumberOrString::String(s) => s.starts_with("mcld/arg-"),
            _ => false,
        })),
        "aliases and reordered labeled calls must be valid: {d:?}"
    );

    // Stdlib function and operator calls.
    let d = diags("import std.mesh\nmesh c = Circle()\n");
    assert!(
        d.iter().any(|x| x
            .message
            .contains("too few arguments: expected at least 1, got 0")),
        "{d:?}"
    );
    let d = diags("import std.mesh\nmesh c = Circle(1, 32, 99)\n");
    assert!(
        d.iter().any(|x| x
            .message
            .contains("too many arguments: expected at most 2, got 3")),
        "{d:?}"
    );
    let d = diags("import std.mesh\nmesh c = Circle(rad: 0.5)\n");
    assert!(
        !d.iter().any(|x| x.code.as_ref().is_some_and(|c| match c {
            async_lsp::lsp_types::NumberOrString::String(s) => s.starts_with("mcld/arg-"),
            _ => false,
        })),
        "alias label on Circle must be valid: {d:?}"
    );
    let d = diags("import std.mesh\nmesh c = shift{} Circle(1)\n");
    assert!(
        d.iter().any(|x| x
            .message
            .contains("too few arguments for operator: expected at least 1, got 0")),
        "{d:?}"
    );
    let d = diags("import std.mesh\nmesh c = shift{1r, nil, 2} Circle(1)\n");
    assert!(
        d.iter().any(|x| x
            .message
            .contains("too many arguments for operator: expected at most 2, got 3")),
        "{d:?}"
    );
    let d = diags("import std.mesh\nmesh c = shift{delta: 1r, delta: 2r} Circle(1)\n");
    assert!(
        d.iter()
            .any(|x| x.message.contains("argument 'delta' given more than once")),
        "{d:?}"
    );

    // Reference alignment follows labeled slot binding (not raw position).
    let d = diags("param p = 1\nlet f = |&a, b| b\nprint f(b: 1, 2)\n");
    assert!(
        d.iter()
            .any(|x| x.message.contains("reference arguments must be explicit")),
        "reordered unlabeled arg bound to &a must be checked: {d:?}"
    );
}

#[test]
fn unknown_attribute_and_constant_condition_lints() {
    let diags = |src: &str| {
        let path = "/tmp/quality_lints.mcl";
        let url = Url::from_file_path(std::path::Path::new(path)).unwrap();
        let doc = Document::new(url, std::path::PathBuf::from(path), src);
        let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
        lints::compute(&doc, &stdlib, &None)
    };

    // Unknown attribute on labeled call binding & direct call expression.
    let d = diags("import std.mesh\nlet c = Circle(radius: 1)\nprint c.radius\nprint c.bogus\n");
    assert!(
        d.iter()
            .any(|x| x.message.contains("no labeled argument 'bogus'")),
        "{d:?}"
    );
    assert!(
        !d.iter()
            .any(|x| x.message.contains("no labeled argument 'radius'")),
        "{d:?}"
    );

    // Chained labeled operator call unions labels with target labels.
    let d = diags(
        "import std.mesh\nlet c = shift{delta: 1r} Circle(radius: 1)\nprint c.delta\nprint c.radius\nprint c.missing\n",
    );
    assert!(
        d.iter()
            .any(|x| x.message.contains("no labeled argument 'missing'")),
        "{d:?}"
    );
    assert!(
        !d.iter()
            .any(|x| x.message.contains("no labeled argument 'delta'")
                || x.message.contains("no labeled argument 'radius'")),
        "{d:?}"
    );

    // Operator chains can also target a named binding with known labels.
    let d = diags(
        "import std.mesh\nlet c = Circle(radius: 1)\nlet shifted = shift{delta: 1r} c\nprint shifted.missing\n",
    );
    assert!(
        d.iter()
            .any(|x| x.message.contains("no labeled argument 'missing'")),
        "named operator target should retain its labels: {d:?}"
    );
    let d = diags(
        "import std.mesh\nlet c = Circle(radius: 1)\nlet shifted = shift c\nprint shifted.missing\n",
    );
    assert!(
        d.iter()
            .any(|x| x.message.contains("no labeled argument 'missing'")),
        "unlabeled operator falls through to a closed target: {d:?}"
    );

    // Unlabeled call result is opaque: no false positive.
    let d = diags("import std.mesh\nlet c = Circle(1)\nprint c.anything\n");
    assert!(
        !d.iter().any(|x| x.message.contains("no labeled argument")),
        "{d:?}"
    );

    // Reassigned var with opaque RHS invalidates closed attribute set.
    let d = diags("import std.mesh\nvar c = Circle(radius: 1)\nc = Circle(2)\nprint c.other\n");
    assert!(
        !d.iter().any(|x| x.message.contains("no labeled argument")),
        "{d:?}"
    );

    // Constant conditions.
    let d = diags("if (0) {\n    print 1\n}\n");
    assert!(
        d.iter()
            .any(|x| x.message.contains("condition is always false")),
        "{d:?}"
    );
    let d = diags("if (2 > 1) {\n    print 1\n}\n");
    assert!(
        d.iter()
            .any(|x| x.message.contains("condition is always true")),
        "{d:?}"
    );
    let d = diags("if (nil) {\n    print 1\n}\n");
    assert!(
        d.iter()
            .any(|x| x.message.contains("invalid condition type 'nil'")),
        "{d:?}"
    );
    let d = diags("if (not nil) {\n    print 1\n}\n");
    assert!(
        d.iter()
            .any(|x| x.message.contains("invalid condition type 'nil'")),
        "not must preserve an invalid constant condition: {d:?}"
    );
    let d = diags("if (0 or nil) {\n    print 1\n}\n");
    assert!(
        d.iter()
            .any(|x| x.message.contains("invalid condition type 'nil'")),
        "or must evaluate a needed invalid RHS: {d:?}"
    );
    let d = diags("if (0 and nil) {\n    print 1\n}\n");
    assert!(
        d.iter()
            .any(|x| x.message.contains("condition is always false"))
            && !d.iter().any(|x| x.message.contains("invalid condition")),
        "or/and short-circuiting must not diagnose an unevaluated RHS: {d:?}"
    );

    let d = diags("while (0) {\n    print 1\n}\n");
    assert!(
        d.iter()
            .any(|x| x.message.contains("condition is always false")),
        "{d:?}"
    );
    let d = diags("while (1) {\n    break\n}\n");
    assert!(
        !d.iter().any(|x| x.message.contains("condition is always")),
        "while (1) should be allowed as an intentional loop: {d:?}"
    );
}

#[test]
fn prelude_globals_are_known_without_imports() {
    // `camera` and `background` are implicit top-level params defined by the
    // reference compiler's prelude; assigning/referencing them is valid.
    let msgs = messages("background = [1, 1, 1, 1]\nprint camera\nprint background\n");
    assert!(
        !msgs.iter().any(|m| m.contains("unknown name")),
        "prelude globals must be known: {msgs:?}"
    );
    assert!(
        !msgs.iter().any(|m| m.contains("cannot assign")),
        "prelude globals are mutable params: {msgs:?}"
    );
}

#[test]
fn prelude_globals_cannot_be_redeclared() {
    let msgs = messages("let background = 1\n");
    assert!(
        msgs.iter()
            .any(|m| m.contains("cannot shadow 'param' variable 'background'")),
        "shadowing a prelude param is an error: {msgs:?}"
    );
}

#[test]
fn parameter_shadowing_in_lambda_args_still_allowed() {
    // The reference compiler does not check lambda arguments against the
    // prelude, so stdlib helpers like `|&camera|` remain valid.
    let msgs = messages("let f = |camera| camera\nprint f(camera)\n");
    assert!(
        !msgs.iter().any(|m| m.contains("cannot shadow")),
        "lambda arg may shadow a prelude global: {msgs:?}"
    );
}

#[test]
fn let_cannot_shadow_param() {
    let msgs = messages("param x = 1\nlet x = 2");
    assert!(
        msgs.iter()
            .any(|m| m.contains("cannot shadow 'param' variable 'x'")),
        "{msgs:?}"
    );
}

#[test]
fn param_cannot_shadow_existing() {
    let msgs = messages("let x = 1\nparam x = 2");
    assert!(
        msgs.iter()
            .any(|m| m.contains("'param' variable 'x' cannot shadow an existing variable")),
        "{msgs:?}"
    );
}

#[test]
fn lambda_cannot_capture_mutable() {
    let msgs = messages("var v = 1\nlet f = |x| v");
    assert!(
        msgs.iter()
            .any(|m| m.contains("cannot capture variable 'v' as it is mutable")),
        "{msgs:?}"
    );
}

#[test]
fn lambda_can_capture_let() {
    let msgs = messages("let v = 1\nlet f = |x| v");
    assert!(
        !msgs.iter().any(|m| m.contains("cannot capture variable")),
        "{msgs:?}"
    );
}

#[test]
fn reference_use_of_non_param_mesh() {
    let msgs = messages("let x = 1\nlet y = &x");
    assert!(
        msgs.iter()
            .any(|m| m.contains("cannot reference 'x' as it is not a mesh or param variable")),
        "{msgs:?}"
    );
}

#[test]
fn sibling_scope_defs_do_not_leak() {
    // `x` bound only inside the if-branch must not resolve outside it.
    let src = "if (true) {\nlet x = 1\nprint x\n}\nprint x\n";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let path = std::path::PathBuf::from("/tmp/x.mcl");
    let doc = Document::new(url, path, src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let analysis = doc.analysis(&stdlib);
    // The second use of x (after the if) must resolve to nothing local.
    let uses: Vec<_> = analysis.uses().iter().filter(|u| u.name == "x").collect();
    assert_eq!(uses.len(), 2);
    assert!(analysis.resolve_use(uses[0]).is_some());
    assert!(
        analysis.resolve_use(uses[1]).is_none(),
        "x leaked out of its scope"
    );
}

#[test]
fn inner_def_shadows_outer_for_resolution() {
    let src = "let x = 1\nif (true) {\nlet x = 2\nprint x\n}\n";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let path = std::path::PathBuf::from("/tmp/x.mcl");
    let doc = Document::new(url, path, src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let analysis = doc.analysis(&stdlib);
    let u = analysis.uses().iter().find(|u| u.name == "x").unwrap();
    let d = analysis.resolve_use(u).expect("use must resolve");
    // The inner `let x = 2` (later span) must win over the outer one.
    assert!(d.span.start > 15, "resolved to outer def: {d:?}");
}

#[test]
fn use_before_def_in_same_scope_is_unknown() {
    let msgs = messages("print y\nlet y = 1\n");
    // Sequential visibility: the use precedes its definition.
    assert!(
        msgs.iter().any(|m| m.contains("unknown name 'y'")),
        "{msgs:?}"
    );
}

#[test]
fn ident_bound_lambda_ref_alignment() {
    // let f = |&x| x ; f(1)  -- passing a non-reference to a ref param.
    let msgs = messages("let f = |&x| x\nf(1)\n");
    assert!(
        msgs.iter()
            .any(|m| m.contains("reference arguments must be explicit")),
        "{msgs:?}"
    );
}

// ---------------------------------------------------------------------------
// Assign-to-let coverage (visitor-based)
// ---------------------------------------------------------------------------

#[test]
fn assign_to_let_in_print_value() {
    let msgs = messages("let x = 1\nprint x = 2\n");
    assert!(
        msgs.iter()
            .any(|m| m.contains("cannot assign to let-bound 'x'")),
        "{msgs:?}"
    );
}

#[test]
fn assign_to_let_in_lambda_body() {
    let msgs = messages("let x = 1\nlet f = |a| (x = 2)\nprint f\n");
    assert!(
        msgs.iter()
            .any(|m| m.contains("cannot assign to let-bound 'x'")),
        "{msgs:?}"
    );
}

#[test]
fn assign_to_let_in_condition() {
    let msgs = messages("let x = 1\nif (x = 2) { print x }\n");
    assert!(
        msgs.iter()
            .any(|m| m.contains("cannot assign to let-bound 'x'")),
        "{msgs:?}"
    );
}

#[test]
fn assign_to_var_is_ok() {
    let msgs = messages("var x = 1\nx = 2\nprint x\n");
    assert!(
        !msgs.iter().any(|m| m.contains("cannot assign")),
        "{msgs:?}"
    );
}

// ---------------------------------------------------------------------------
// Scope-aware redeclaration / resolution-based unused
// ---------------------------------------------------------------------------

#[test]
fn sibling_scopes_do_not_redeclare() {
    let msgs = messages("if (true) { let x = 1\nprint x }\nif (true) { let x = 2\nprint x }\n");
    assert!(
        !msgs.iter().any(|m| m.contains("redeclaration")),
        "{msgs:?}"
    );
}

#[test]
fn nested_shadow_is_not_redeclaration() {
    let msgs = messages("let x = 1\nif (true) { let x = 2\nprint x }\nprint x\n");
    assert!(
        !msgs.iter().any(|m| m.contains("redeclaration")),
        "{msgs:?}"
    );
}

#[test]
fn same_scope_redeclaration_flagged() {
    let msgs = messages("let x = 1\nlet x = 2\nprint x\n");
    assert!(
        msgs.iter().any(|m| m.contains("redeclaration of 'x'")),
        "{msgs:?}"
    );
}

#[test]
fn wildcard_redeclaration_not_flagged() {
    let msgs = messages_in("let _ = 1\nlet _ = 2\nlet _ = 3\n", "mcs");
    assert!(
        !msgs.iter().any(|m| m.contains("redeclaration")),
        "repeated `let _ =` is intentional: {msgs:?}"
    );
}

#[test]
fn unused_lambda_argument_is_not_hidden_by_same_named_outer_use() {
    let src = "let f = |x| 1\nlet x = 2\nprint f(3)\nprint x\n";
    let diagnostics = diagnostics_in(src, "mcl");
    let unused: Vec<_> = diagnostics
        .iter()
        .filter(|d| {
            d.message == "unused 'x'"
                && matches!(&d.code, Some(async_lsp::lsp_types::NumberOrString::String(code)) if code == "mcld/unused")
        })
        .collect();
    assert_eq!(unused.len(), 1, "{diagnostics:?}");
    assert_eq!(unused[0].range.start.line, 0, "{unused:?}");
}

#[test]
fn exact_underscore_use_is_a_warning() {
    let src = "let _ = 1\nprint _\n";
    let diagnostics = diagnostics_in(src, "mcl");
    let diagnostic = diagnostics
        .iter()
        .find(|d| {
            matches!(&d.code, Some(async_lsp::lsp_types::NumberOrString::String(code)) if code == "mcld/underscore-used")
        })
        .expect("exact underscore use diagnostic");
    assert_eq!(
        diagnostic.severity,
        Some(async_lsp::lsp_types::DiagnosticSeverity::WARNING)
    );
    assert_eq!(diagnostic.range.start.line, 1);
    assert!(!diagnostics.iter().any(|d| d.message == "unused '_'"));
}

#[test]
fn prefixed_underscore_use_is_informational() {
    let src = "let _value = 1\nprint _value\n";
    let diagnostics = diagnostics_in(src, "mcl");
    let diagnostic = diagnostics
        .iter()
        .find(|d| {
            matches!(&d.code, Some(async_lsp::lsp_types::NumberOrString::String(code)) if code == "mcld/underscore-prefix-used")
        })
        .expect("prefixed underscore use diagnostic");
    assert_eq!(
        diagnostic.severity,
        Some(async_lsp::lsp_types::DiagnosticSeverity::INFORMATION)
    );
    assert_eq!(diagnostic.range.start.line, 1);
}

#[test]
fn repeated_underscore_lambda_uses_the_last_binding() {
    let src = "let f = |_, _| { print _; return nil; }\nprint f(0, 10)\n";
    let diagnostics = diagnostics_in(src, "mcl");
    let diagnostic = diagnostics
        .iter()
        .find(|d| {
            matches!(&d.code, Some(async_lsp::lsp_types::NumberOrString::String(code)) if code == "mcld/underscore-used")
        })
        .expect("the reference to the second underscore argument is a use");
    assert_eq!(diagnostic.range.start.line, 0);

    let path = std::path::PathBuf::from("/tmp/x.mcl");
    let url = Url::from_file_path(&path).unwrap();
    let doc = Document::new(url, path, src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let analysis = doc.analysis(&stdlib);
    let usage = analysis
        .uses()
        .iter()
        .find(|u| {
            u.name == "_"
                && &src[u.span.start..u.span.end] == "_"
                && u.span.start > src.find("print _").unwrap()
        })
        .expect("print underscore use");
    let definition = analysis
        .resolve_use(usage)
        .expect("resolved underscore argument");
    let underscore_bytes: Vec<usize> = src.match_indices('_').map(|(i, _)| i).collect();
    assert_eq!(definition.span.start, underscore_bytes[1]);
    assert_ne!(definition.span.start, underscore_bytes[0]);
}

#[test]
fn unused_inner_shadow_flagged_outer_not() {
    // Outer x is used after the if; inner x never used.
    let msgs = messages("let x = 1\nif (true) { let x = 2 }\nprint x\n");
    assert_eq!(
        msgs.iter().filter(|m| m.contains("unused 'x'")).count(),
        1,
        "{msgs:?}"
    );
}

// ---------------------------------------------------------------------------
// Redundant parentheses
// ---------------------------------------------------------------------------

fn paren_msgs(src: &str) -> Vec<String> {
    messages(src)
        .into_iter()
        .filter(|m| m.contains("redundant parentheses"))
        .collect()
}

#[test]
fn paren_in_print_flagged() {
    assert_eq!(paren_msgs("let a = 1\nprint (a)\n").len(), 1);
}

#[test]
fn double_paren_in_print_flagged_twice() {
    assert_eq!(paren_msgs("let a = 1\nprint ((a))\n").len(), 2);
}

#[test]
fn paren_in_let_value_flagged() {
    assert_eq!(paren_msgs("let a = (1 + 2)\nprint a\n").len(), 1);
}

#[test]
fn paren_lhs_of_division_not_flagged() {
    // `/` is multiplicative (precedence 7): `(a + b) / c` needs the parens,
    // while `(a * b) / c` does not.
    assert_eq!(
        paren_msgs("let a = 1\nlet b = 2\nlet c = 3\nlet d = (a + b) / c\nprint d\n").len(),
        0
    );
    assert_eq!(
        paren_msgs("let a = 1\nlet b = 2\nlet c = 3\nlet d = (a * b) / c\nprint d\n").len(),
        1
    );
    assert_eq!(
        paren_msgs("let a = 1\nlet b = 2\nlet c = 3\nlet d = (a + b) // c\nprint d\n").len(),
        0
    );
}

#[test]
fn needed_paren_lower_prec_operand_not_flagged() {
    // (1 + 2) * 3 : additive inside multiplicative multiply RHS/LHS needs parens.
    assert_eq!(paren_msgs("let a = (1 + 2) * 3\nprint a\n").len(), 0);
}

#[test]
fn higher_prec_operand_paren_flagged() {
    // (a * b) + c : multiplicative inside additive does not need parens.
    assert_eq!(
        paren_msgs("let a = 1\nlet b = 2\nlet c = 3\nlet d = (a * b) + c\nprint d\n").len(),
        1
    );
}

#[test]
fn same_prec_left_assoc_lhs_flagged() {
    // (a + b) + c parses as a + b + c.
    assert_eq!(
        paren_msgs("let a = 1\nlet b = 2\nlet c = 3\nlet d = (a + b) + c\nprint d\n").len(),
        1
    );
}

#[test]
fn same_prec_rhs_not_flagged() {
    // a + (b + c) : dropping parens regroups to (a + b) + c.
    assert_eq!(
        paren_msgs("let a = 1\nlet b = 2\nlet c = 3\nlet d = a + (b + c)\nprint d\n").len(),
        0
    );
}

#[test]
fn unary_operand_paren_flagged_for_primary() {
    assert_eq!(paren_msgs("let a = 1\nlet b = -(a)\nprint b\n").len(), 1);
}

#[test]
fn unary_operand_binary_not_flagged() {
    assert_eq!(
        paren_msgs("let a = 1\nlet b = 2\nlet c = -(a + b)\nprint c\n").len(),
        0
    );
}

#[test]
fn call_arg_paren_flagged() {
    assert_eq!(paren_msgs("let a = 1\nprint f((a))\n").len(), 1);
}

#[test]
fn subscript_index_paren_flagged() {
    assert_eq!(
        paren_msgs("let a = [1, 2]\nlet b = a[(0)]\nprint b\n").len(),
        1
    );
}

#[test]
fn paren_no_false_unknown_name() {
    // Regression: `(a)` must not produce unknown name '('.
    let msgs = messages("let a = 1\nprint (a)\n");
    assert!(
        !msgs.iter().any(|m| m.contains("unknown name '('")),
        "{msgs:?}"
    );
}

#[test]
fn slide_in_library_file_warned() {
    // Slide sections in .mcl files should produce a warning
    let src = r#"
slide "Test"
    print 1
"#;
    let msgs = messages(src);
    assert!(
        msgs.iter()
            .any(|m| m.contains("slide sections in library files (.mcl) are ignored")),
        "{msgs:?}"
    );
}

#[test]
fn slide_in_scene_file_not_warned() {
    // Slide sections in .mcs files should NOT produce a warning
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcs")).unwrap();
    let path = std::path::PathBuf::from("/tmp/x.mcs");
    let doc = Document::new(
        url,
        path,
        r#"
slide "Test"
    print 1
"#,
    );
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let diagnostics = mcld::lints::compute(&doc, &stdlib, &None);
    let msgs: Vec<_> = diagnostics.into_iter().map(|d| d.message).collect();
    assert!(
        !msgs
            .iter()
            .any(|m| m.contains("slide sections in library files")),
        "{msgs:?}"
    );
}

// ---------------------------------------------------------------------------
// W1.7: for-loop iterable resolves in the enclosing scope
// ---------------------------------------------------------------------------

#[test]
fn for_iterable_self_reference_is_unknown() {
    // `for (q in q)` used to self-resolve (the loop variable was defined
    // before the iterable was walked), producing no diagnostic at all.
    let msgs = messages("for (q in q) { print q }");
    assert!(
        msgs.iter().any(|m| m.contains("unknown name 'q'")),
        "iterable must not resolve to the loop variable itself: {msgs:?}"
    );
}

#[test]
fn for_iterable_outer_binding_resolves() {
    let msgs = messages("let w = [1, 2]\nfor (q in w) { print q }");
    assert!(
        !msgs.iter().any(|m| m.contains("unknown name 'w'")),
        "outer binding resolves in the iterable: {msgs:?}"
    );
    // The outer `w` is used by the loop, so it is not unused.
    assert!(
        !msgs.iter().any(|m| m.contains("unused 'w'")),
        "the iterable use keeps `w` used: {msgs:?}"
    );
}

// ---------------------------------------------------------------------------
// W1.8: nested-lambda capture diagnostics are emitted once
// ---------------------------------------------------------------------------

#[test]
fn nested_lambda_capture_reported_once() {
    let msgs = messages("var m = 1\nlet f = |a|\n  |b| m + a + b\n");
    let captures: Vec<&String> = msgs
        .iter()
        .filter(|m| m.contains("cannot capture variable 'm'"))
        .collect();
    assert_eq!(
        captures.len(),
        1,
        "one capture diagnostic, got {captures:?}"
    );
}

#[test]
fn sibling_lambdas_capture_each_reported() {
    let msgs = messages("var m = 1\nlet f = |a| m\nlet g = |b| m\n");
    let captures: Vec<&String> = msgs
        .iter()
        .filter(|m| m.contains("cannot capture variable 'm'"))
        .collect();
    assert_eq!(
        captures.len(),
        2,
        "two sibling lambdas, two diagnostics: {captures:?}"
    );
}

// ---------------------------------------------------------------------------
// W1.11: diagnostics polish
// ---------------------------------------------------------------------------

#[test]
fn unknown_name_suggests_near_miss() {
    let msgs = messages("let value = 1\nprint valu\n");
    let unknown = msgs
        .iter()
        .find(|m| m.contains("unknown name 'valu'"))
        .expect("unknown name");
    assert!(unknown.contains("did you mean 'value'"), "{unknown}");
}

#[test]
fn redeclaration_points_at_first_declaration() {
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let doc = Document::new(
        url,
        std::path::PathBuf::from("/tmp/x.mcl"),
        "let x = 1\nlet x = 2\n",
    );
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let diagnostics = lints::compute(&doc, &stdlib, &None);
    let redecl = diagnostics
        .iter()
        .find(|d| d.message.contains("redeclaration of 'x'"))
        .expect("redeclaration diagnostic");
    let related = redecl
        .related_information
        .as_ref()
        .expect("related information");
    assert_eq!(related.len(), 1);
    assert_eq!(related[0].location.range.start.line, 0, "first declaration");
    assert_eq!(related[0].message, "first declaration here");
}

#[test]
fn unused_and_parens_tagged_unnecessary() {
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let doc = Document::new(
        url,
        std::path::PathBuf::from("/tmp/x.mcl"),
        "let x = (1 + 2)\nlet unused_var = 3\n",
    );
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let diagnostics = lints::compute(&doc, &stdlib, &None);
    let unused = diagnostics
        .iter()
        .find(|d| d.message.contains("unused 'unused_var'"))
        .expect("unused diagnostic");
    assert_eq!(
        unused.tags,
        Some(vec![async_lsp::lsp_types::DiagnosticTag::UNNECESSARY])
    );
    let parens = diagnostics
        .iter()
        .find(|d| d.message.contains("redundant parentheses"))
        .expect("parens diagnostic");
    assert_eq!(
        parens.tags,
        Some(vec![async_lsp::lsp_types::DiagnosticTag::UNNECESSARY])
    );
}

#[test]
fn diagnostics_sorted_by_position() {
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let doc = Document::new(
        url,
        std::path::PathBuf::from("/tmp/x.mcl"),
        "let b = 1\nlet a = 2\nprint a\nprint b\n",
    );
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let diagnostics = lints::compute(&doc, &stdlib, &None);
    let positions: Vec<(u32, u32)> = diagnostics
        .iter()
        .map(|d| (d.range.start.line, d.range.start.character))
        .collect();
    let mut sorted = positions.clone();
    sorted.sort();
    assert_eq!(positions, sorted, "diagnostics in document order");
}

#[test]
fn severities_come_from_the_table() {
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let doc = Document::new(
        url,
        std::path::PathBuf::from("/tmp/x.mcl"),
        "var v = 1\nlet f = |x| v\nprint unknownx\n",
    );
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let diagnostics = lints::compute(&doc, &stdlib, &None);
    let capture = diagnostics
        .iter()
        .find(|d| d.message.contains("cannot capture"))
        .expect("capture diagnostic");
    assert_eq!(
        capture.severity,
        Some(async_lsp::lsp_types::DiagnosticSeverity::ERROR)
    );
    let unknown = diagnostics
        .iter()
        .find(|d| d.message.contains("unknown name"))
        .expect("unknown name diagnostic");
    assert_eq!(
        unknown.severity,
        Some(async_lsp::lsp_types::DiagnosticSeverity::WARNING)
    );
}

#[test]
fn power_operator_newline_uses_right_associative_precedence() {
    let diagnostics = diagnostics_in("let x = 1 ^\n(2 ^ 3)\n", "mcl");
    assert!(
        !diagnostics
            .iter()
            .any(|d| d.message.starts_with("syntax error")),
        "{diagnostics:?}"
    );
    assert!(
        diagnostics.iter().any(|diagnostic| {
            matches!(&diagnostic.code, Some(async_lsp::lsp_types::NumberOrString::String(code)) if code == "mcld/redundant-parens")
        }),
        "right-associative power parentheses should be redundant: {diagnostics:?}"
    );
}

#[test]
fn statement_condition_parens_not_flagged() {
    // The grammar requires `if (cond)` / `while (cond)`: those parens are
    // statement syntax, not a user-written parenthesized expression.
    assert_eq!(
        paren_msgs("if (1 < 2) {\n print 1\n}\n").len(),
        0,
        "if condition parens are required by the grammar"
    );
    assert_eq!(
        paren_msgs("while (1 < 2) {\n break\n}\n").len(),
        0,
        "while condition parens are required by the grammar"
    );
    // Nested if statements (else-if) too.
    assert_eq!(
        paren_msgs("if (1 < 2) {\n print 1\n} else if (2 < 3) {\n print 2\n}\n").len(),
        0
    );
}

#[test]
fn extra_parens_inside_a_condition_are_flagged() {
    // Only the *inner* parens are the user's.
    assert_eq!(
        paren_msgs("if ((1 < 2)) {\n print 1\n}\n").len(),
        1,
        "the doubled parens around a condition are redundant"
    );
}

// ---------------------------------------------------------------------------
// Reference-compiler statement / expression lints
// ---------------------------------------------------------------------------

#[test]
fn param_disallowed_in_library_files() {
    let msgs = messages("param size = 1\nprint size\n");
    assert!(
        msgs.iter()
            .any(|m| m.contains("'param' declarations are not allowed in user libraries")),
        "{msgs:?}"
    );
}

#[test]
fn param_allowed_at_scene_and_slide_root() {
    let msgs = messages_in(
        "param size = 1\nprint size\nslide \"s\"\n  param p = 2\n  print p\n",
        "mcs",
    );
    assert!(
        !msgs.iter().any(|m| m.contains("param")),
        "param at a section root is valid: {msgs:?}"
    );
}

#[test]
fn duplicate_binding_pattern_flagged() {
    let msgs = messages_in("let [a, a] = [1, 2]\nprint a\n", "mcs");
    assert_eq!(
        msgs.iter()
            .filter(|m| m.contains("duplicate binding pattern identifier 'a'"))
            .count(),
        1,
        "{msgs:?}"
    );
}

#[test]
fn duplicate_for_binding_pattern_flagged() {
    let msgs = messages_in("for ([z, z] in [[1, 2]]) { print z }\n", "mcs");
    assert!(
        msgs.iter()
            .any(|m| m.contains("duplicate binding pattern identifier 'z'")),
        "{msgs:?}"
    );
}

#[test]
fn effectless_expressions_are_unused_warnings() {
    let src = "1 + 2\nlet x = 5\nx\nprint x\n";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcs")).unwrap();
    let doc = Document::new(url, std::path::PathBuf::from("/tmp/x.mcs"), src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let diags = lints::compute(&doc, &stdlib, &None);
    let unused: Vec<_> = diags
        .iter()
        .filter(|d| d.message == "expression unused")
        .collect();
    assert_eq!(unused.len(), 2, "{diags:?}");
    assert_eq!(
        unused[0].severity,
        Some(async_lsp::lsp_types::DiagnosticSeverity::WARNING)
    );
    assert_eq!(
        unused[0].tags,
        Some(vec![async_lsp::lsp_types::DiagnosticTag::UNNECESSARY])
    );
}

#[test]
fn single_effectless_expression_is_reported_once() {
    let src = "let x = 1\nx";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let doc = Document::new(url, std::path::PathBuf::from("/tmp/x.mcl"), src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let diags = lints::compute(&doc, &stdlib, &None);
    let unused: Vec<_> = diags
        .iter()
        .filter(|d| d.code.as_ref().is_some_and(|code| {
            matches!(code, async_lsp::lsp_types::NumberOrString::String(code) if code == "mcld/expression-unused")
        }))
        .collect();
    assert_eq!(unused.len(), 1, "{diags:?}");
    assert_eq!(unused[0].range.start.line, 1, "{diags:?}");
}

#[test]
fn effectful_expressions_are_not_flagged_unused() {
    let msgs = messages_in(
        "var v = 1\nv = 2\nvar arr = [1, 2]\narr[0] = 3\nprint v\nprint arr\n",
        "mcs",
    );
    assert!(!msgs.iter().any(|m| m == "expression unused"), "{msgs:?}");
}

#[test]
fn stateful_return_flagged() {
    let msgs = messages_in("let f = |a| {\n  return $a\n}\nprint f\n", "mcs");
    assert!(
        msgs.iter().any(|m| m == "cannot return a stateful value"),
        "{msgs:?}"
    );
}

#[test]
fn stateful_inline_lambda_flagged() {
    let msgs = messages_in("let f = |a| $a\nprint f\n", "mcs");
    assert!(
        msgs.iter()
            .any(|m| m.contains("cannot return a stateful value from an inline lambda")),
        "{msgs:?}"
    );
}

#[test]
fn lambda_default_cannot_take_lvalue_ref() {
    let msgs = messages_in("let x = 1\nlet f = |a = &x| a\nprint f\n", "mcs");
    assert!(
        msgs.iter()
            .any(|m| m.contains("default value for 'a' cannot take a lvalue reference to 'x'")),
        "{msgs:?}"
    );
}

#[test]
fn assignment_target_must_be_assignable() {
    let msgs = messages_in("1 = 2\nlet b = 2\n[1, b] = [2, b]\nprint b\n", "mcs");
    assert_eq!(
        msgs.iter()
            .filter(|m| m.as_str() == "expression is not assignable")
            .count(),
        2,
        "{msgs:?}"
    );
}

#[test]
fn destructuring_assignment_to_vars_is_assignable() {
    let msgs = messages_in(
        "var a = 1\nvar b = 2\n[a, b] = [2, 1]\nprint a + b\n",
        "mcs",
    );
    assert!(
        !msgs.iter().any(|m| m.contains("not assignable")),
        "{msgs:?}"
    );
}

// ---------------------------------------------------------------------------
// Stateful $param placement/storage, destructuring, scene and general lints
// ---------------------------------------------------------------------------

#[test]
fn stateful_values_in_mesh_calls_are_allowed() {
    let msgs = messages_in(
        "param radius = 0.36\nmesh ball = Circle(radius: $radius)\nmesh shifted = shift{d: $radius} Circle(1)\nprint ball\nprint shifted\n",
        "mcs",
    );
    let stateful: Vec<_> = msgs.iter().filter(|m| m.contains("stateful")).collect();
    assert!(stateful.is_empty(), "{stateful:?}\nall: {msgs:?}");
}

#[test]
fn stateful_values_cannot_be_stored_in_let_var_or_param() {
    let src = "param p = 1\nlet a = $p\nvar b = Circle(radius: $p)\nparam c = $p\nprint a\nprint b\nprint c\n";
    let msgs = messages_in(src, "mcs");
    let storage: Vec<_> = msgs
        .iter()
        .filter(|m| {
            m.contains("Stateful values must only be assigned to meshes")
                || m.contains("stateful values can only be assigned to mesh variables")
        })
        .collect();
    assert_eq!(storage.len(), 3, "{msgs:?}");
}

#[test]
fn stateful_mesh_initializer_requires_call_shape() {
    let msgs = messages_in("param p = 1\nmesh m = $p\nprint m\n", "mcs");
    assert!(
        msgs.iter().any(|m| m.contains(
            "stateful values must be part of a function or operator call assigned to a mesh"
        )),
        "{msgs:?}"
    );
}

#[test]
fn stateful_reference_only_targets_params() {
    let msgs = messages_in("mesh m = [1, 2]\nprint $m\n", "mcs");
    assert!(
        msgs.iter()
            .any(|m| m.contains("stateful reference '$m' can only target a param variable")),
        "{msgs:?}"
    );
}

#[test]
fn stateful_values_in_print_are_rejected() {
    let msgs = messages_in("param p = 1\nprint $p\n", "mcs");
    assert!(
        msgs.iter()
            .any(|m| m.contains("stateful values must be part of")),
        "{msgs:?}"
    );
}

#[test]
fn nested_destructuring_pattern_is_flagged() {
    let msgs = messages_in(
        "let [a, [b, c]] = [1, [2, 3]]\nprint a\nprint b\nprint c\n",
        "mcs",
    );
    assert!(
        msgs.iter()
            .any(|m| m == "nested destructuring patterns are not supported"),
        "{msgs:?}"
    );
}

#[test]
fn destructuring_arity_mismatch_flagged() {
    let let_msgs = messages_in("let [a, b] = [1, 2, 3]\nprint a\n", "mcs");
    assert!(
        let_msgs
            .iter()
            .any(|m| m.contains("cannot assign 3 values into a list of length 2")),
        "{let_msgs:?}"
    );
    let assign_msgs = messages_in(
        "var a = 1\nvar b = 2\n[a, b] = [1, 2, 3]\nprint a\nprint b\n",
        "mcs",
    );
    assert!(
        assign_msgs
            .iter()
            .any(|m| m.contains("cannot assign 3 values into a list of length 2")),
        "{assign_msgs:?}"
    );
    let for_msgs = messages_in("for ([a, b, c] in [[1, 2]]) { print a }\n", "mcs");
    assert!(
        for_msgs
            .iter()
            .any(|m| m.contains("cannot assign 2 values into a list of length 3")),
        "{for_msgs:?}"
    );
    let enum_msgs = messages_in("for ([a, b, c] in enumerate([1, 2])) { print a }\n", "mcs");
    assert!(
        enum_msgs
            .iter()
            .any(|m| m.contains("cannot assign 2 values into a list of length 3")),
        "{enum_msgs:?}"
    );
}

#[test]
fn nested_destructuring_assignment_targets_are_valid() {
    let msgs = messages_in(
        "var a = 1\nvar b = 2\nvar c = 3\nvar d = 4\n[c, [d, a]] = [1, [2, 3]]\nprint b\nprint c\nprint d\nprint a\n",
        "mcs",
    );
    assert!(
        !msgs
            .iter()
            .any(|m| m.contains("destructuring assignment error")
                || m.contains("nested destructuring patterns")),
        "{msgs:?}"
    );
}

#[test]
fn parallel_animation_branches_cannot_animate_same_leader() {
    let src = "slide \"s\"\n  mesh pair = Circle(1)\n  let move_pair = anim {\n    pair = Circle(2)\n    play Lerp(1, [&pair])\n  }\n  let same = anim {\n    pair = Circle(3)\n    play Lerp(1, [&pair])\n  }\n  play [move_pair, same]\n";
    let msgs = messages_in(src, "mcs");
    assert!(
        msgs.iter().any(
            |m| m.contains("parallel animation branches cannot animate the same leader 'pair'")
        ),
        "{msgs:?}"
    );
}

#[test]
fn unreachable_statement_flagged() {
    let msgs = messages_in("let f = |x| {\n  return x\n  print x\n}\nprint f\n", "mcs");
    assert!(
        msgs.iter().any(|m| m.contains("unreachable statement")),
        "{msgs:?}"
    );
}

#[test]
fn unused_import_flagged() {
    let msgs = messages_in("import std.math\nlet x = 1\nprint x\n", "mcs");
    assert!(
        msgs.iter().any(|m| m.contains("unused import 'std.math'")),
        "{msgs:?}"
    );
    let used = messages_in("import std.math\nprint PI\n", "mcs");
    assert!(
        !used.iter().any(|m| m.contains("unused import")),
        "{used:?}"
    );
}
