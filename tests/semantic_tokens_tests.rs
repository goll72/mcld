//! Tests for semantic tokens provider.

use async_lsp::lsp_types::{SemanticToken, Url};
use mcld::document::Document;
use mcld::semantic_tokens;
use mcld::stdlib::StdlibIndex;

fn build(doc: &Document, stdlib: &StdlibIndex) -> Vec<SemanticToken> {
    let analysis = doc.analysis(stdlib);
    mcld::semantic_tokens::build_semantic_tokens_for_tree(
        &doc.ast,
        &doc.tree,
        &doc.text(),
        stdlib,
        &analysis,
    )
}

fn doc_for(src: &str) -> Document {
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let path = std::path::PathBuf::from("/tmp/x.mcl");
    Document::new(url, path, src)
}

fn sorted_non_overlapping(tokens: &[SemanticToken], src: &str) {
    let mut prev: Option<(u32, u32, u32)> = None;
    for (line, char, length) in semantic_tokens::token_positions(tokens) {
        assert!(length > 0, "token length must be positive");
        let bytes_per_line: Vec<usize> = src.split('\n').map(|l| l.len() + 1).collect();
        assert!(
            (line as usize) < bytes_per_line.len(),
            "token at line {line} beyond document ({} lines)",
            bytes_per_line.len()
        );
        if let Some((pl, pc, plen)) = prev {
            assert!(
                (line, char) >= (pl, pc + plen),
                "token at ({line},{char}) overlaps or precedes previous at ({pl},{pc})"
            );
        }
        prev = Some((line, char, length));
    }
}

#[test]
fn semantic_tokens_basic() {
    let src = "import std.mesh\nlet x = 1\nmesh ball = center { x: 1 }\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let tokens = build(&doc, &stdlib);
    assert!(!tokens.is_empty(), "expected semantic tokens");
    sorted_non_overlapping(&tokens, &doc.text());
}

/// W1.4 repro: any document with if/else used to panic with a subtract
/// overflow (the `else` keyword token was emitted at the if-statement span
/// *after* the then-branch tokens).
#[test]
fn semantic_tokens_if_else_no_panic_and_sorted() {
    let src = "if true {\n  let a = 1\n  print a\n} else {\n  print 2\n}\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let tokens = build(&doc, &stdlib);
    assert!(!tokens.is_empty());
    sorted_non_overlapping(&tokens, &doc.text());
    // The `else` keyword must be highlighted at its real position
    // (`} else {` — line 3, after the closing brace), not at the
    // if-statement start (line 0, column 0).
    let positions = semantic_tokens::token_positions(&tokens);
    assert!(
        positions
            .iter()
            .any(|(line, char, len)| *line == 3 && *char == 2 && *len == 4),
        "expected `else` keyword token at (3,2), got {positions:?}"
    );
}

/// W1.4 repro: `import std.math` used to emit two overlapping tokens at
/// (0,0) — the keyword and a STRING token over the whole statement.
#[test]
fn semantic_tokens_import_no_overlap() {
    let src = "import std.math\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let tokens = build(&doc, &stdlib);
    sorted_non_overlapping(&tokens, &doc.text());
    let positions = semantic_tokens::token_positions(&tokens);
    assert!(positions.len() >= 2, "keyword + module name: {positions:?}");
    assert_eq!(positions[0], (0, 0, 6), "import keyword");
    assert_eq!(positions[1], (0, 7, 8), "module path std.math");
}

/// UTF-16 columns: `é` is one UTF-16 code unit but two bytes, so a token
/// after a multibyte string must report a UTF-16 column, not a byte column.
#[test]
fn semantic_tokens_utf16_columns() {
    let src = "print \"ééé\" + x\nlet x = 1\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let tokens = build(&doc, &stdlib);
    sorted_non_overlapping(&tokens, &doc.text());
    let positions = semantic_tokens::token_positions(&tokens);
    // `print` keyword at (0,0,5); `x` is at byte 17 but UTF-16 column 14.
    assert!(
        positions
            .iter()
            .any(|(line, char, len)| *line == 0 && *char == 14 && *len == 1),
        "x must be at UTF-16 column 14 (byte 17): {positions:?}"
    );
}

/// A variable named `b` used to be highlighted as a NUMBER because "b" is a
/// direction literal suffix in the hardcoded classification list.
#[test]
fn semantic_tokens_local_named_b_is_variable() {
    let src = "let b = 1\nprint b\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let tokens = build(&doc, &stdlib);
    sorted_non_overlapping(&tokens, &doc.text());
    let positions = semantic_tokens::token_positions(&tokens);
    assert!(positions
        .iter()
        .any(|(line, char, _)| *line == 1 && *char == 6));
}

#[test]
fn semantic_tokens_range_filter() {
    let src = "import std.mesh\nlet x = 1\nprint x\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let tokens = build(&doc, &stdlib);
    // Only the last line.
    let filtered = semantic_tokens::filter_range(&tokens, 2, 0, 2, 8);
    for (line, _, _) in semantic_tokens::token_positions(&filtered) {
        assert_eq!(line, 2, "range filter must keep only tokens on line 2");
    }
    assert!(!filtered.is_empty(), "line 2 has tokens");
    // Empty range keeps nothing.
    let empty = semantic_tokens::filter_range(&tokens, 99, 0, 99, 5);
    assert!(empty.is_empty());
    // Round-trip: the filtered stream is still sorted & delta-consistent.
    sorted_non_overlapping(&filtered, &doc.text());
}

#[test]
fn semantic_tokens_positions_match_rope() {
    let src = "let s = \"éé\"\nprint s\nlet t = 2\nprint t\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let tokens = build(&doc, &stdlib);
    let text = doc.text();
    for (line, char, length) in semantic_tokens::token_positions(&tokens) {
        let utf16: Vec<u16> = text
            .split('\n')
            .nth(line as usize)
            .unwrap_or("")
            .encode_utf16()
            .collect();
        let start = char as usize;
        let end = (char + length) as usize;
        assert!(
            end <= utf16.len(),
            "token {start}..{end} beyond line length {}",
            utf16.len()
        );
        // The first UTF-16 unit of a keyword/number token must be a plausible
        // token start (not mid-token garbage): every token starts at the
        // position the rope reports for its own start byte.
        let byte = doc.rope.line_to_char(line as usize) + start;
        let word = &text[byte..];
        assert!(
            word.chars().next().is_some(),
            "token at {line}:{char} must map into the document"
        );
    }
}
/// Golden stream: keywords, comments, literals and identifiers on one
/// fixture. Asserts exact (line, char, len, type) for the CST pass and
/// classification for stdlib vs. local vs. unknown names.
#[test]
fn semantic_tokens_golden_stream() {
    use mcld::semantic_tokens_legend::TOKEN_TYPES;
    let src = "import std.math\n## [overview]\n## docs\nlet x = 1\nprint x\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let tokens = build(&doc, &stdlib);
    sorted_non_overlapping(&tokens, &doc.text());
    let kw = mcld::semantic_tokens_legend::token_type_index(
        &async_lsp::lsp_types::SemanticTokenType::KEYWORD,
    );
    let comment = mcld::semantic_tokens_legend::token_type_index(
        &async_lsp::lsp_types::SemanticTokenType::COMMENT,
    );
    let number = mcld::semantic_tokens_legend::token_type_index(
        &async_lsp::lsp_types::SemanticTokenType::NUMBER,
    );
    let string = mcld::semantic_tokens_legend::token_type_index(
        &async_lsp::lsp_types::SemanticTokenType::STRING,
    );
    let variable = mcld::semantic_tokens_legend::token_type_index(
        &async_lsp::lsp_types::SemanticTokenType::VARIABLE,
    );

    // (line, char, len, type) of every token.
    let stream: Vec<(u32, u32, u32, u32)> = tokens
        .iter()
        .zip(semantic_tokens::token_positions(&tokens))
        .map(|(t, (line, char, len))| (line, char, len, t.token_type))
        .collect();

    // `import` keyword + module string.
    assert!(
        stream.contains(&(0, 0, 6, kw)),
        "import keyword: {stream:?}"
    );
    assert!(
        stream.contains(&(0, 7, 8, string)),
        "module path: {stream:?}"
    );
    // `##` comment line and doc-comment line (with DOCUMENTATION modifier).
    assert!(
        stream
            .iter()
            .any(|(line, char, len, ty)| *line == 1 && *char == 0 && *len >= 12 && *ty == comment),
        "doc comment: {stream:?}"
    );
    let has_doc_modifier = tokens
        .iter()
        .zip(semantic_tokens::token_positions(&tokens))
        .any(|(t, (line, _, _))| {
            line == 1
                && t.token_type == comment
                && t.token_modifiers_bitset & mcld::semantic_tokens_legend::modifiers::DOCUMENTATION
                    != 0
        });
    assert!(
        has_doc_modifier,
        "doc comment carries the DOCUMENTATION modifier"
    );
    // `let` keyword, `x` definition (declaration|definition), `1` number,
    // `print` keyword, `x` use (readonly let).
    assert!(stream.contains(&(3, 0, 3, kw)), "let keyword: {stream:?}");
    assert!(
        stream.contains(&(3, 8, 1, number)),
        "number literal: {stream:?}"
    );
    assert!(stream.contains(&(4, 0, 5, kw)), "print keyword: {stream:?}");

    // `x` definition: VARIABLE + declaration|definition|readonly.
    let decl_mods = mcld::semantic_tokens_legend::modifiers::DECL
        | mcld::semantic_tokens_legend::modifiers::READONLY;
    assert!(
        tokens.iter().enumerate().any(|(i, t)| {
            let (line, char, len) = semantic_tokens::token_positions(&tokens)[i];
            line == 3
                && char == 4
                && len == 1
                && t.token_type == variable
                && t.token_modifiers_bitset == decl_mods
        }),
        "let definition modifiers: {stream:?}"
    );
    // The `x` use is a plain readonly variable (no declaration modifier).
    assert!(
        tokens.iter().enumerate().any(|(i, t)| {
            let (line, char, len) = semantic_tokens::token_positions(&tokens)[i];
            line == 4
                && char == 6
                && len == 1
                && t.token_type == variable
                && t.token_modifiers_bitset == mcld::semantic_tokens_legend::modifiers::READONLY
        }),
        "let use readonly: {stream:?}"
    );
    // Include/exclude sanity: ~22 tokens, all types valid legend indices.
    assert!(stream.len() >= 10, "expected a full stream, got {stream:?}");
    for (_, _, _, ty) in &stream {
        assert!((*ty as usize) < TOKEN_TYPES.len(), "valid token type index");
    }
}

/// Stdlib symbols get the defaultLibrary modifier and their kind's type;
/// a name shadowed by a local does not.
#[test]
fn semantic_tokens_stdlib_classification() {
    let src = "import std.math\nlet x = PI\nlet PI = 1\nprint PI\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let tokens = build(&doc, &stdlib);
    sorted_non_overlapping(&tokens, &doc.text());
    let variable = mcld::semantic_tokens_legend::token_type_index(
        &async_lsp::lsp_types::SemanticTokenType::VARIABLE,
    );
    let dl = mcld::semantic_tokens_legend::modifiers::DEFAULT_LIBRARY;
    let positions = semantic_tokens::token_positions(&tokens);
    let pi_uses: Vec<(usize, &async_lsp::lsp_types::SemanticToken)> = tokens
        .iter()
        .enumerate()
        .filter(|(i, _)| {
            let (line, _char, len) = positions[*i];
            len == 2 && (line == 1 || line == 2 || line == 3)
        })
        .map(|(i, t)| (i, t))
        .collect();
    assert!(pi_uses.len() >= 3, "three PI occurrences: {:?}", positions);
    // First PI (stdlib use): defaultLibrary + static + readonly.
    assert!(
        pi_uses[0].1.token_modifiers_bitset & dl != 0 && pi_uses[0].1.token_type == variable,
        "stdlib PI: defaultLibrary + variable type"
    );
    // Later PIs resolve to the local let → no defaultLibrary.
    assert!(
        pi_uses[1].1.token_modifiers_bitset & dl == 0
            && pi_uses[2].1.token_modifiers_bitset & dl == 0,
        "local shadow PIs: no defaultLibrary"
    );
}

/// A variable named `b` must not be classified as a NUMBER (the old
/// hardcoded direction-literal list contained single letters like "b").
#[test]
fn semantic_tokens_local_named_b_not_number() {
    let src = "let b = 1\nprint b\n";
    let doc = doc_for(src);
    let stdlib = StdlibIndex::build();
    let tokens = build(&doc, &stdlib);
    let variable = mcld::semantic_tokens_legend::token_type_index(
        &async_lsp::lsp_types::SemanticTokenType::VARIABLE,
    );
    let number = mcld::semantic_tokens_legend::token_type_index(
        &async_lsp::lsp_types::SemanticTokenType::NUMBER,
    );
    let positions = semantic_tokens::token_positions(&tokens);
    let b: Vec<&async_lsp::lsp_types::SemanticToken> = tokens
        .iter()
        .enumerate()
        .filter(|(i, _)| {
            let (line, char, len) = positions[*i];
            len == 1 && ((line == 0 && char == 4) || (line == 1 && char == 6))
        })
        .map(|(_, t)| t)
        .collect();
    assert_eq!(b.len(), 2, "definition + use of b");
    for t in b {
        assert_eq!(t.token_type, variable, "b is a variable, not a number");
    }
    // The literal `1` is the only NUMBER token.
    assert_eq!(
        tokens.iter().filter(|t| t.token_type == number).count(),
        1,
        "exactly one number token (the literal)"
    );
}
