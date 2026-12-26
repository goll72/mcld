use mcld::analysis::analyze;
use mcld::ast_build;
use mcld::parse::MonocurlParser;
use mcld::stdlib::{AsyncStdlibIndex, StdlibIndex};

fn parse(src: &str) -> mcld::ast::Ast {
    let mut parser = MonocurlParser::new().unwrap();
    let tree = parser.parse(src, None);
    ast_build::build(&tree, src)
}

#[test]
fn let_x_equals_x_uses_outer_scope() {
    let src = r#"
let x = 1
let x = x
"#;
    let ast = parse(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let analysis = analyze(&ast, &stdlib, &[]);

    let defs = analysis.definitions();
    let x_defs: Vec<_> = defs.iter().filter(|d| d.name == "x").collect();
    assert_eq!(x_defs.len(), 2, "Should have two x definitions");

    let uses = analysis.uses();
    let rhs_uses: Vec<_> = uses
        .iter()
        .filter(|u| u.name == "x" && u.span.start > 10)
        .collect();
    let rhs_use = &rhs_uses[0];
    let resolved = analysis.resolve_use(rhs_use);
    assert!(resolved.is_some(), "RHS x should resolve");
    assert_eq!(resolved.unwrap().seq, 0, "RHS x should resolve to first x");
}

#[test]
fn var_x_equals_x_uses_outer_scope() {
    let src = r#"
var x = 1
var x = x
"#;
    let ast = parse(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let analysis = analyze(&ast, &stdlib, &[]);

    let x_defs: Vec<_> = analysis
        .definitions()
        .iter()
        .filter(|d| d.name == "x")
        .collect();
    assert_eq!(x_defs.len(), 2);

    let uses = analysis.uses();
    let rhs_uses: Vec<_> = uses
        .iter()
        .filter(|u| u.name == "x" && u.span.start > 10)
        .collect();
    let rhs_use = &rhs_uses[0];
    let resolved = analysis.resolve_use(rhs_use);
    assert_eq!(resolved.unwrap().seq, 0, "RHS x should resolve to first x");
}
