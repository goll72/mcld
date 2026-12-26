//! W5.2: rename, document highlight, folding ranges, selection ranges.

use async_lsp::lsp_types::Url;
use mcld::document::Document;
use mcld::positions::byte_offset_to_position;
use mcld::stdlib::{AsyncStdlibIndex, StdlibIndex};

fn doc_for(src: &str) -> Document {
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let path = std::path::PathBuf::from("/tmp/x.mcl");
    Document::new(url, path, src)
}

fn pos_at(doc: &Document, needle: &str) -> async_lsp::lsp_types::Position {
    pos_at_in(doc, needle, 0)
}

/// Position of `needle` + `skip` bytes (to land on an identifier inside
/// a keyword-prefixed construct like `print x`).
fn pos_at_in(doc: &Document, needle: &str, skip: usize) -> async_lsp::lsp_types::Position {
    let byte = doc.text().find(needle).unwrap() + skip;
    byte_offset_to_position(&doc.rope, byte)
}

fn line_of(doc: &Document, needle: &str) -> u32 {
    pos_at(doc, needle).line
}

// ---------------------------------------------------------------------------
// rename
// ---------------------------------------------------------------------------

#[test]
fn prepare_rename_on_local() {
    let src = "let x = 1\nprint x\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let pos = pos_at_in(&doc, "print x", "print ".len());
    let range = mcld::rename::prepare_rename(&stdlib, &doc, pos).expect("renameable");
    assert_eq!(range.start.line, 1);
    assert_eq!(
        range.end.character - range.start.character,
        1,
        "the token `x`"
    );
}

#[test]
fn rename_local_rewrites_all_occurrences() {
    let src = "let x = 1\nprint x\nlet y = x + 2\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let pos = pos_at_in(&doc, "print x", "print ".len());
    let edit = mcld::rename::rename(&stdlib, &doc, pos, "renamed").expect("edit");
    let changes = edit.changes.unwrap();
    let edits = changes.get(&doc.url).unwrap();
    assert_eq!(edits.len(), 3, "definition + 2 uses: {edits:?}");
    for e in edits {
        assert_eq!(e.new_text, "renamed");
    }
    // The line of every edited range must be one of the three lines.
    let lines: Vec<u32> = edits.iter().map(|e| e.range.start.line).collect();
    assert_eq!(lines, vec![0, 1, 2]);
}

#[test]
fn rename_respects_shadowing() {
    let src = "let x = 1\nlet f = |x| x + 1\nprint x\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let pos = pos_at_in(&doc, "print x", "print ".len());
    let edit = mcld::rename::rename(&stdlib, &doc, pos, "outer").expect("edit");
    let edits = edit.changes.unwrap().remove(&doc.url).unwrap();
    let lines: Vec<u32> = edits.iter().map(|e| e.range.start.line).collect();
    assert_eq!(
        lines,
        vec![0, 2],
        "the lambda's x must not be renamed: {lines:?}"
    );
}

#[test]
fn rename_rejects_capture_of_an_existing_binding() {
    let src = "let x = 2\nlet y = 3\n\nlet u = 5 * x + 7 * y\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let pos = pos_at_in(&doc, "let y", "let ".len());
    assert!(
        mcld::rename::rename(&stdlib, &doc, pos, "x").is_none(),
        "renaming y to x would capture the existing use of x"
    );
    assert!(
        mcld::rename::rename_in_workspace_result(&stdlib, &doc, pos, "x", None, &[]).is_err(),
        "the LSP-facing path reports the semantic rename failure"
    );
}

#[test]
fn rename_rejects_nested_capture_but_allows_safe_shadowing() {
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let capturing = doc_for("let x = 1\nlet f = |y| x + y\n");
    let pos = pos_at_in(&capturing, "|y|", 1);
    assert!(
        mcld::rename::rename(&stdlib, &capturing, pos, "x").is_none(),
        "the outer x use would be captured by the renamed lambda argument"
    );

    let safe = doc_for("let x = 1\nlet f = |y| y\nprint x\n");
    let pos = pos_at_in(&safe, "|y|", 1);
    assert!(
        mcld::rename::rename(&stdlib, &safe, pos, "x").is_some(),
        "shadowing an outer binding is safe when no outer use is captured"
    );
}

#[test]
fn rename_mesh_leader_name_only() {
    let src = "mesh ball = Circle(1)\nlet x = ball\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let pos = pos_at_in(&doc, "mesh ball", "mesh ".len());
    let edit = mcld::rename::rename(&stdlib, &doc, pos, "sphere").expect("edit");
    let edits = edit.changes.unwrap().remove(&doc.url).unwrap();
    assert_eq!(edits.len(), 2, "name + use: {edits:?}");
    // Definition edit covers only the name (5..9), not the whole statement.
    assert_eq!(edits[0].range.start.character, 5);
    assert_eq!(edits[0].range.end.character, 9);
}

#[test]
fn rename_stdlib_symbol_is_rejected() {
    let src = "import std.math\nprint PI\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let pos = pos_at(&doc, "print PI");
    assert!(
        mcld::rename::prepare_rename(&stdlib, &doc, pos).is_none(),
        "stdlib symbols are not renameable in the user's document"
    );
}

// ---------------------------------------------------------------------------
// document highlight
// ---------------------------------------------------------------------------

#[test]
fn highlight_reads_and_writes() {
    let src = "var v = 1\nv = 2\nprint v\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let pos = pos_at_in(&doc, "print v", "print ".len());
    let highlights = mcld::highlight::document_highlight(&stdlib, &doc, pos).expect("highlights");
    assert_eq!(
        highlights.len(),
        3,
        "definition + assignment + read: {}",
        highlights.len()
    );
    // The assignment LHS is a WRITE.
    let write = highlights
        .iter()
        .find(|h| h.range.start.line == 1)
        .expect("assignment line");
    assert_eq!(
        write.kind,
        Some(async_lsp::lsp_types::DocumentHighlightKind::WRITE)
    );
    // The read is tagged READ.
    let read = highlights.iter().find(|h| h.range.start.line == 2).unwrap();
    assert_eq!(
        read.kind,
        Some(async_lsp::lsp_types::DocumentHighlightKind::READ)
    );
}

#[test]
fn highlight_shadowed_binding_only() {
    let src = "let x = 1\nlet f = |x| x + 1\nprint x\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let pos = pos_at_in(&doc, "print x", "print ".len());
    let highlights = mcld::highlight::document_highlight(&stdlib, &doc, pos).expect("highlights");
    let lines: Vec<u32> = highlights.iter().map(|h| h.range.start.line).collect();
    assert_eq!(lines, vec![0, 2], "only the outer x: {lines:?}");
}

// ---------------------------------------------------------------------------
// folding
// ---------------------------------------------------------------------------

#[test]
fn folding_ranges_for_blocks_and_lambdas() {
    let src = "slide \"s\"\n  let f = |a|\n    a + 1\n  let g = block {\n    let b = 1\n    print b\n  }\n";
    let doc = doc_for(src);
    let ranges = mcld::folding::folding_ranges(&doc);
    // The slide, the lambda and the block each fold.
    let starts: Vec<u32> = ranges.iter().map(|r| r.start_line).collect();
    assert!(starts.contains(&0), "slide folds: {starts:?}");
    assert!(starts.contains(&1), "lambda folds: {starts:?}");
    assert!(starts.contains(&3), "block folds: {starts:?}");
    for r in &ranges {
        assert!(r.end_line > r.start_line, "no single-line folds: {r:?}");
    }
}

#[test]
fn folding_ranges_multiline_literals_and_calls() {
    let src = "let x = Circle(\n  radius: 1,\n  samples: 64\n)\nlet y = [\n  1,\n  2\n]\n";
    let doc = doc_for(src);
    let ranges = mcld::folding::folding_ranges(&doc);
    let starts: Vec<u32> = ranges.iter().map(|r| r.start_line).collect();
    assert!(starts.contains(&0), "call folds: {starts:?}");
    assert!(starts.contains(&4), "list folds: {starts:?}");
}

#[test]
fn folding_ranges_doc_comment_block() {
    let src = "## [overview]\n## docs\n## more docs\nlet f = |x| x\n";
    let doc = doc_for(src);
    let ranges = mcld::folding::folding_ranges(&doc);
    assert!(
        ranges.iter().any(|r| r.start_line == 0 && r.end_line == 2),
        "doc block folds: {ranges:?}"
    );
}

#[test]
fn folding_ranges_split_comment_blocks_at_blank_lines() {
    use async_lsp::lsp_types::FoldingRangeKind;

    let src = concat!(
        "# one\n",
        "# two\n",
        "\n",
        "# three\n",
        "# four\n",
        " \t\n",
        "# five\n",
        "# six\n",
        "## seven\n",
        "\n",
        "## eight\n",
        "## nine\n",
    );
    let doc = doc_for(src);
    let ranges = mcld::folding::folding_ranges(&doc);
    let comment_lines: Vec<(u32, u32)> = ranges
        .iter()
        .filter(|r| r.kind == Some(FoldingRangeKind::Comment))
        .map(|r| (r.start_line, r.end_line))
        .collect();

    assert_eq!(comment_lines, vec![(0, 1), (3, 4), (6, 7), (10, 11)]);
    assert!(
        ranges
            .iter()
            .filter(|r| r.kind == Some(FoldingRangeKind::Comment))
            .all(|r| r.start_character.is_none()),
        "comment folds must leave their first line visible: {ranges:?}"
    );
}

// ---------------------------------------------------------------------------
// selection range
// ---------------------------------------------------------------------------

#[test]
fn selection_range_chain() {
    let src = "let x = 1 + 2\n";
    let doc = doc_for(src);
    let pos = pos_at(&doc, "1 + 2");
    let ranges = mcld::selection_range::selection_ranges(&doc, std::slice::from_ref(&pos));
    let chain = &ranges[0];
    // Walk the chain and collect ranges: literal 1 → binary → statement.
    let mut collected = Vec::new();
    let mut cur = Some(chain);
    while let Some(r) = cur {
        collected.push(r.range);
        cur = r.parent.as_deref();
    }
    assert!(collected.len() >= 3, "chain: {collected:?}");
    // Innermost first, then widening.
    let lens: Vec<u32> = collected
        .iter()
        .map(|r| r.end.character - r.start.character + (r.end.line - r.start.line) * 100)
        .collect();
    assert!(
        lens[0] <= lens[1] && lens[1] <= lens[2],
        "innermost → outermost: {collected:?}"
    );
}

#[test]
fn selection_range_multiple_positions() {
    let src = "let x = 1\nprint x\n";
    let doc = doc_for(src);
    let p1 = pos_at(&doc, "let x");
    let p2 = pos_at(&doc, "print x");
    let ranges = mcld::selection_range::selection_ranges(&doc, &[p1, p2]);
    assert_eq!(ranges.len(), 2);
}

// ---------------------------------------------------------------------------
// cross-feature consistency
// ---------------------------------------------------------------------------

/// References and rename must agree on the occurrence set.
#[test]
fn references_and_rename_agree() {
    let src = "let x = 1\nprint x\nlet y = x + 2\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let pos = pos_at_in(&doc, "print x", "print ".len());
    let refs = mcld::goto::goto_references(&stdlib, &doc, pos);
    let ranges = mcld::rename::rename_ranges(&stdlib, &doc, pos);
    assert_eq!(refs.len(), ranges.len(), "same occurrence count");
    for (r, range) in refs.iter().zip(ranges.iter()) {
        assert_eq!(r.range, *range);
    }
    let _ = (line_of(&doc, "let x"), line_of(&doc, "print x"));
}

#[test]
fn rename_preserves_ref_and_stateful_sigils() {
    let src = "param radius = 1\nmesh c = Circle($radius)\nlet f = |&x| x\nlet g = f(&radius)\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let pos = pos_at_in(&doc, "param radius", "param ".len());
    let edit = mcld::rename::rename(&stdlib, &doc, pos, "size").expect("edit");
    let edits = edit.changes.unwrap().remove(&doc.url).unwrap();
    assert_eq!(edits.len(), 3, "def + $radius + &radius: {edits:?}");
    // Edit for `$radius`: starts AFTER `$` (col 17, not 16).
    let stateful_edit = edits.iter().find(|e| e.range.start.line == 1).unwrap();
    assert_eq!(stateful_edit.range.start.character, 17);
    assert_eq!(stateful_edit.range.end.character, 23);
    // Edit for `&radius`: starts AFTER `&` (col 11, not 10).
    let ref_edit = edits.iter().find(|e| e.range.start.line == 3).unwrap();
    assert_eq!(ref_edit.range.start.character, 11);
    assert_eq!(ref_edit.range.end.character, 17);
}

#[test]
fn folding_ranges_split_comment_blocks_without_folding_imports() {
    use async_lsp::lsp_types::FoldingRangeKind;
    let src = concat!(
        "import std.math\n",
        "import std.mesh\n",
        "## doc 1\n",
        "## doc 2\n",
        "let a = 1\n",
        "## doc 3\n",
        "## doc 4\n",
        "let b = 2\n",
        "# note 1\n",
        "# note 2\n",
        "let c = 3\n",
    );
    let doc = doc_for(src);
    let ranges = mcld::folding::folding_ranges(&doc);
    assert!(
        ranges
            .iter()
            .all(|r| r.kind != Some(FoldingRangeKind::Imports)),
        "imports must not fold: {ranges:?}"
    );
    assert!(
        ranges.iter().any(|r| {
            r.kind == Some(FoldingRangeKind::Comment) && r.start_line == 2 && r.end_line == 3
        }),
        "first doc block folds independently: {ranges:?}"
    );
    assert!(
        ranges.iter().any(|r| {
            r.kind == Some(FoldingRangeKind::Comment) && r.start_line == 5 && r.end_line == 6
        }),
        "second doc block folds independently: {ranges:?}"
    );
    assert!(
        ranges.iter().any(|r| {
            r.kind == Some(FoldingRangeKind::Comment) && r.start_line == 8 && r.end_line == 9
        }),
        "ordinary multi-line # comment block folds: {ranges:?}"
    );
}
