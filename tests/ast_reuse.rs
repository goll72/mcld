use mcld::ast_build::{self, BuildStats};
use mcld::parse::MonocurlParser;
use std::collections::HashMap;

#[test]
fn build_with_cache_reuses_cached_items() {
    let src = "let a = 1\nlet b = 2\n";
    let mut parser = MonocurlParser::new().unwrap();
    let tree = parser.parse(src, None);
    let mut cache = HashMap::new();
    let mut stats = BuildStats::default();
    let ast1 = ast_build::build_with_cache(&tree, src, &mut cache, &[], &mut stats);
    assert_eq!(ast1.items.len(), 2);
    assert_eq!(cache.len(), 2);
    assert_eq!(stats.misses, 2);

    // Rebuild with the same tree: items must be reused from the cache.
    let mut stats2 = BuildStats::default();
    let ast2 = ast_build::build_with_cache(&tree, src, &mut cache, &[], &mut stats2);
    assert_eq!(ast1.items, ast2.items);
    assert_eq!(cache.len(), 2);
    assert_eq!(stats2.hits, 2);
    assert_eq!(stats2.misses, 0);
}

#[test]
fn build_with_cache_prunes_removed_items() {
    let src = "let a = 1\nlet b = 2\n";
    let src2 = "let a = 1\n";
    let mut parser = MonocurlParser::new().unwrap();
    let tree = parser.parse(src, None);
    let mut cache = HashMap::new();
    let mut stats = BuildStats::default();
    let ast1 = ast_build::build_with_cache(&tree, src, &mut cache, &[], &mut stats);
    assert_eq!(ast1.items.len(), 2);
    assert_eq!(cache.len(), 2);

    // Now the second top-level item is gone.
    let tree2 = parser.parse(src2, None);
    let ast2 = ast_build::build_with_cache(&tree2, src2, &mut cache, &[], &mut stats);
    assert_eq!(ast2.items.len(), 1);
    assert_eq!(cache.len(), 1);
}
#[test]
fn build_without_cache_builds_nested_statements() {
    let src = "slide \"s\"\n  let a = 1\n  let b = 2\n";
    let mut parser = MonocurlParser::new().unwrap();
    let tree = parser.parse(src, None);
    let ast = ast_build::build(&tree, src);
    let slide = match &ast.items[0] {
        mcld::ast::AstItem::Slide(s) => s.clone(),
        other => panic!("expected a slide, got {other:?}"),
    };
    assert_eq!(slide.statements.len(), 2);
}
#[test]
fn nested_statements_reused_after_real_edit() {
    let src = "slide \"s\"\n  let a = 1\n  let b = 2\n  let c = 3\n";
    let mut parser = MonocurlParser::new().unwrap();
    let tree = parser.parse(src, None);
    let mut cache = HashMap::new();
    let mut stats = BuildStats::default();
    let ast1 = ast_build::build_with_cache(&tree, src, &mut cache, &[], &mut stats);
    let slide1 = match &ast1.items[0] {
        mcld::ast::AstItem::Slide(s) => s.clone(),
        other => panic!("expected a slide, got {other:?}"),
    };

    // Real edit: "2" -> "33" inside the middle statement (grows by 1).
    let mut tree = tree;
    let pos = src.find("let b = ").unwrap() + "let b = ".len();
    let edit = tree_sitter::InputEdit {
        start_byte: pos,
        old_end_byte: pos + 1,
        new_end_byte: pos + 2,
        start_position: tree_sitter::Point { row: 2, column: 10 },
        old_end_position: tree_sitter::Point { row: 2, column: 11 },
        new_end_position: tree_sitter::Point { row: 2, column: 12 },
    };
    tree.edit(&edit);
    let src2 = format!("{}33{}", &src[..pos], &src[pos + 1..]);
    let tree2 = parser.parse(&src2, Some(&tree));
    let mut stats2 = BuildStats::default();
    let ast2 = ast_build::build_with_cache(&tree2, &src2, &mut cache, &[edit], &mut stats2);
    let slide2 = match &ast2.items[0] {
        mcld::ast::AstItem::Slide(s) => s.clone(),
        other => panic!("expected a slide, got {other:?}"),
    };
    assert_eq!(slide2.statements.len(), 3);
    // Rebased siblings match a fresh build exactly (correctness).
    let fresh = ast_build::build(&tree2, &src2);
    assert_eq!(ast2, fresh, "incremental AST must equal a fresh build");
    // Only the edited statement was rebuilt; both siblings came from the
    // nested cache.
    assert!(
        stats2.hits >= 2,
        "expected >=2 nested hits, got {}",
        stats2.hits
    );
    assert!(
        stats2.misses >= 1,
        "the edited statement (and its slide) are rebuilt"
    );
    // The edited statement really changed.
    assert_ne!(slide2.statements[1], slide1.statements[1]);
}
