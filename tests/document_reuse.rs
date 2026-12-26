use async_lsp::lsp_types::{Range, Url};
use mcld::ast_build;
use mcld::document::Document;
use std::path::PathBuf;

fn make_doc(text: &str) -> Document {
    let url = Url::from_file_path(std::path::Path::new("/tmp/test.mcl")).unwrap();
    Document::new(url, PathBuf::from("/tmp/test.mcl"), text)
}

/// LSP range covering bytes [start, end) of the document's current text.
fn byte_range(doc: &Document, start: usize, end: usize) -> Range {
    Range {
        start: mcld::positions::byte_offset_to_position(&doc.rope, start),
        end: mcld::positions::byte_offset_to_position(&doc.rope, end),
    }
}

fn apply(doc: &mut Document, start: usize, end: usize, text: &str) {
    let range = byte_range(doc, start, end);
    doc.apply_change(range, text);
    doc.reparse();
}

fn assert_matches_fresh(doc: &Document) {
    let text = doc.text();
    let fresh = ast_build::build(&doc.tree, &text);
    assert_eq!(doc.ast, fresh);
}

#[test]
fn reparse_updates_only_the_changed_top_level_item() {
    let mut doc = make_doc("let a = 1\nlet b = 2\n");
    let first_before = doc.ast.items[0].clone();
    let second_before = doc.ast.items[1].clone();

    // Change only the second top-level item: "2" -> "3".
    let text = doc.text();
    let base = text.find("let b = ").unwrap();
    let pos = base + "let b = ".len();
    apply(&mut doc, pos, pos + 1, "3");

    assert_eq!(doc.ast.items[0], first_before);
    assert_ne!(doc.ast.items[1], second_before);
    assert_matches_fresh(&doc);
}

#[test]
fn reuse_actually_triggers_on_single_char_edit() {
    let mut doc = make_doc("let a = 1\nlet b = 2\nlet c = 3\nlet d = 4\n");
    let text = doc.text();
    let pos = text.find("let c = ").unwrap() + "let c = ".len();
    apply(&mut doc, pos, pos + 1, "33");
    let stats = doc.cache_stats();
    // Items a, b, d are untouched top-level subtrees: they must be hits.
    assert!(
        stats.hits >= 3,
        "expected >=3 cache hits, got hits={} misses={} rejected={}",
        stats.hits,
        stats.misses,
        stats.rejected
    );
    assert_matches_fresh(&doc);
}

#[test]
fn spans_shift_after_insert_before() {
    let mut doc = make_doc("let a = 1\nlet b = 2\n");
    let second_before = doc.ast.items[1].clone();

    // Insert a new line at the top; the second item must shift by its length.
    let inserted = "let z = 9\n";
    apply(&mut doc, 0, 0, inserted);

    assert_eq!(doc.ast.items.len(), 3);
    let second_after = doc.ast.items[2].clone();
    assert_ne!(second_after, second_before);
    assert_matches_fresh(&doc);
}

#[test]
fn moved_node_still_hits_on_second_sequential_insert() {
    // Regression: after a hit shifted a cached node, its stored
    // byte_range must move with it; a second insert-before must still hit.
    let mut doc = make_doc("let a = 1\nlet b = 2\nlet c = 3\n");
    apply(&mut doc, 0, 0, "let z1 = 9\n");
    let stats1 = doc.cache_stats();
    assert!(stats1.hits >= 2, "first insert: {stats1:?}");
    apply(&mut doc, 0, 0, "let z2 = 9\n");
    let stats2 = doc.cache_stats();
    assert!(
        stats2.hits >= stats1.hits,
        "second insert must still hit moved nodes, got hits={} misses={} (first: hits={})",
        stats2.hits,
        stats2.misses,
        stats1.hits
    );
    assert_matches_fresh(&doc);
}

#[test]
fn deeply_nested_statement_hit_after_inner_edit() {
    // slide -> if -> let: the inner `let` is at depth 2 and must be
    // reused when only the `if` condition changes.
    let mut doc =
        make_doc("slide \"s\"\n  if true\n    let inner = 42\n  print inner\nlet other = 1\n");
    let text = doc.text();
    let pos = text.find("true").unwrap();
    apply(&mut doc, pos, pos + 4, "false");
    let stats = doc.cache_stats();
    assert!(
        stats.hits >= 2,
        "depth-2 nested statement should hit, got hits={} misses={}",
        stats.hits,
        stats.misses
    );
    assert_matches_fresh(&doc);
}

#[test]
fn delete_all_and_retype_matches_fresh() {
    let mut doc = make_doc("let a = 1\nlet b = 2\nlet c = 3\n");
    // Delete everything, then type unrelated text of similar size.
    let len = doc.text().len();
    apply(&mut doc, 0, len, "");
    assert_matches_fresh(&doc);

    apply(&mut doc, 0, 0, "let x = 100\nlet y = 200\n");
    assert_matches_fresh(&doc);

    // And once more, exercising allocator reuse of the freed subtrees.
    let len = doc.text().len();
    apply(&mut doc, 0, len, "var p = 1\nprint p\n");
    assert_matches_fresh(&doc);
}

#[test]
fn multi_change_apply_matches_fresh() {
    let mut doc = make_doc("let a = 1\nlet b = 2\nlet c = 3\n");

    // Two disjoint changes in one didChange batch: change item 1's value
    // and item 3's value. Ranges are sequential (second is in post-first
    // coordinates), per LSP.
    let t1 = doc.text();
    let p1 = t1.find("let a = ").unwrap() + "let a = ".len();
    let first_range = byte_range(&doc, p1, p1 + 1);
    doc.apply_change(first_range, "10");
    doc.reparse();

    let t2 = doc.text();
    let p3 = t2.find("let c = ").unwrap() + "let c = ".len();
    let second_range = byte_range(&doc, p3, p3 + 1);
    doc.apply_change(second_range, "30");
    doc.reparse();

    assert_matches_fresh(&doc);
}

// ---------------------------------------------------------------------------
// W4.1/W4.5: randomized incremental equivalence
// ---------------------------------------------------------------------------

/// Seeded pseudo-random edits (a plain LCG); after every edit the
/// incremental AST must equal a fresh build from the same tree and text.
#[test]
fn randomized_edits_match_fresh_builds() {
    let mut doc = make_doc(
        "import std.mesh\nlet a = 1\nlet b = [1, 2]\nmesh ball = center { x: 1 } circle\nlet f = |x, y| x + y\nprint f(a, b)\nslide \"s\"\n  let c = 3\n  print c\n",
    );
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = move || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize
    };
    for step in 0..60 {
        let text = doc.text();
        let len = text.len();
        if len < 8 {
            break;
        }
        // Pick a random byte range inside the document and replace it with
        // a random snippet (keeping the edit on one line so the fixture
        // stays mostly valid).
        let start = next() % len;
        let end = (start + next() % 6).min(len);
        let snippets = [
            "1",
            "x",
            "let q = 2",
            "a + b",
            "[1]",
            "\"s\"",
            "|z| z",
            "center",
        ];
        let snippet = snippets[next() % snippets.len()];
        // Keep the edit within a single line: don't let it span a newline.
        let _line_start = text[..start].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let line_end = text[start..].find('\n').map(|i| start + i).unwrap_or(len);
        let end = end.min(line_end);
        if end <= start {
            continue;
        }
        let range = byte_range(&doc, start, end);
        doc.apply_change(range, snippet);
        doc.reparse();
        let fresh = ast_build::build(&doc.tree, &doc.text());
        assert_eq!(norm(&doc.ast), norm(&fresh), "step {step} diverged");
    }
}

// ---------------------------------------------------------------------------
// W4.3: no-op reparse
// ---------------------------------------------------------------------------

#[test]
fn no_op_reparse_does_not_bump_version() {
    let mut doc = make_doc("let a = 1\n");
    let version = doc.version;
    doc.reparse();
    assert_eq!(doc.version, version, "a reparse without edits is a no-op");
    doc.reparse();
    doc.reparse();
    assert_eq!(doc.version, version);

    // A real edit bumps exactly once.
    let text = doc.text();
    let pos = text.find("1").unwrap();
    doc.apply_change(byte_range(&doc, pos, pos + 1), "2");
    doc.reparse();
    assert_eq!(doc.version, version + 1, "one edit, one version bump");
    assert_matches_fresh(&doc);
}

// ---------------------------------------------------------------------------
// W4.2: analysis cache reuse
// ---------------------------------------------------------------------------

#[test]
fn analysis_computed_once_per_change() {
    use mcld::analysis::ANALYZE_CALLS;
    use std::sync::atomic::Ordering;

    let stdlib = mcld::stdlib::AsyncStdlibIndex::from_sync(mcld::stdlib::StdlibIndex::build());
    let mut doc = make_doc("let a = 1\nprint a\n");

    let before = ANALYZE_CALLS.load(Ordering::SeqCst);
    // Repeated analysis calls for the same version: one computation.
    let a1 = doc.analysis(&stdlib);
    let a2 = doc.analysis(&stdlib);
    let after = ANALYZE_CALLS.load(Ordering::SeqCst);
    // `Analysis` is not `PartialEq`; compare a digest of its contents.
    assert_eq!(a1.definitions().len(), a2.definitions().len());
    assert_eq!(a1.diagnostics().len(), a2.diagnostics().len());
    assert_eq!(after, before + 1, "second call is a cache hit");

    // A change recomputes once.
    let text = doc.text();
    let pos = text.find("1").unwrap();
    doc.apply_change(byte_range(&doc, pos, pos + 1), "2");
    doc.reparse();
    let before = ANALYZE_CALLS.load(Ordering::SeqCst);
    let _ = doc.analysis(&stdlib);
    let _ = doc.analysis(&stdlib);
    let after = ANALYZE_CALLS.load(Ordering::SeqCst);
    assert_eq!(after, before + 1, "one analysis after the change");

    // Diagnostics (which may use an auto-imported import set) reuse their
    // own cache entry; the handler path still hits its own.
    let before = ANALYZE_CALLS.load(Ordering::SeqCst);
    let _ = mcld::lints::compute(&doc, &stdlib, &None);
    let _ = mcld::lints::compute(&doc, &stdlib, &None);
    let after = ANALYZE_CALLS.load(Ordering::SeqCst);
    assert!(
        after <= before + 1,
        "diagnostics reuse the analysis cache: {before} -> {after}"
    );

    // The analysis key includes the full import set (paths and exported
    // symbols), not just module names: same version + same module with
    // different exports must not return the stale analysis, and
    // alternating sets reuse both entries instead of evicting.
    use mcld::imports::ImportInfo;
    let doc2 = make_doc("print helper\n");
    let with_helper = vec![ImportInfo {
        module: "foo".to_string(),
        symbols: vec!["helper".to_string()],
        path: Some(PathBuf::from("/tmp/foo.mcl")),
    }];
    let without_helper = vec![ImportInfo {
        module: "foo".to_string(),
        symbols: Vec::new(),
        path: Some(PathBuf::from("/tmp/foo.mcl")),
    }];
    let before = ANALYZE_CALLS.load(Ordering::SeqCst);
    let a = doc2.analysis_with_modules(&stdlib, &with_helper);
    assert!(a.is_known("helper"));
    let b = doc2.analysis_with_modules(&stdlib, &without_helper);
    assert!(!b.is_known("helper"));
    let _ = doc2.analysis_with_modules(&stdlib, &with_helper);
    let _ = doc2.analysis_with_modules(&stdlib, &without_helper);
    let after = ANALYZE_CALLS.load(Ordering::SeqCst);
    assert_eq!(
        after,
        before + 2,
        "alternating import sets must not thrash the analysis cache"
    );
}

/// Debug-string normalization for AST comparison: the global lambda-id
/// counter differs between an incremental build (reused subtrees keep
/// their ids) and a fresh build (ids are reassigned), so ids are blanked.
fn norm(ast: &mcld::ast::Ast) -> String {
    let s = format!("{ast:?}");
    let mut out = String::new();
    let mut rest = s.as_str();
    while let Some(i) = rest.find("id: ") {
        out.push_str(&rest[..i + 4]);
        rest = &rest[i + 4..];
        let end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        out.push('_');
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}
