//! W6.2: unicode / multibyte correctness.
//!
//! Monocurl identifiers, strings, slides and comments may all contain
//! multibyte UTF-8 text: positions must be byte-exact internally and UTF-16
//! columns must count code units, not bytes.

use async_lsp::lsp_types::Url;
use mcld::document::Document;
use mcld::positions::{byte_offset_to_position, byte_range_to_lsp, position_to_byte};
use mcld::stdlib::{AsyncStdlibIndex, StdlibIndex};
use std::path::PathBuf;

fn doc_for(src: &str) -> Document {
    let url = Url::from_file_path(std::path::Path::new("/tmp/uni.mcl")).unwrap();
    Document::new(url, PathBuf::from("/tmp/uni.mcl"), src)
}

#[test]
fn positions_around_multibyte_strings() {
    // `é` is 2 bytes / 1 UTF-16 unit; `😀` is 4 bytes / 2 UTF-16 units.
    let src = "let s = \"héllo 😀\"\nprint s\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());

    // The identifier `s` after the multibyte string is at byte 21 but
    // UTF-16 character 20.
    let analysis = doc.analysis(&stdlib);
    let syntax = mcld::parse::syntax_tokens(&doc.tree, &doc.text());
    let tokens = mcld::semantic_tokens::build_semantic_tokens(
        &doc.ast,
        &doc.text(),
        &stdlib,
        &analysis,
        &syntax,
    );
    let positions = mcld::semantic_tokens::token_positions(&tokens);
    let s_use = positions
        .iter()
        .find(|(line, char, len)| *line == 1 && *len == 1 && *char > 0)
        .expect("the `s` use");
    assert_eq!(s_use.1, 6, "`print s`: s at UTF-16 column 6: {s_use:?}");
    // And the byte offset the rope reports for it is 21+6 = 27 (line 1
    // starts at byte 21), so the string's 9 UTF-16 units counted right.
    let byte = doc.rope.line_to_byte(1) + s_use.1 as usize;
    assert_eq!(byte, 28, "rope byte for column 6 on line 1");
}

#[test]
fn did_change_across_multibyte_text() {
    let mut doc = doc_for("let s = \"éé\"\nlet t = 1\n");
    let text = doc.text();
    // Replace the two é characters (bytes 9..13) with "e".
    let start = text.find('"').unwrap() + 1;
    let range = byte_range_to_lsp(&doc.rope, start..start + 4);
    doc.apply_change(range, "e");
    doc.reparse();
    assert_eq!(doc.text(), "let s = \"e\"\nlet t = 1\n");
    // The AST of the changed statement is correct.
    match &doc.ast.items[0] {
        mcld::ast::AstItem::Statement(mcld::ast::Statement::Let(l)) => {
            let value = format!("{:?}", l.value);
            assert!(value.contains("String"), "string literal kept: {value}");
        }
        other => panic!("expected let, got {other:?}"),
    }
    // A fresh build matches (incremental correctness across multibyte).
    let fresh = mcld::ast_build::build(&doc.tree, &doc.text());
    assert_eq!(doc.ast, fresh);
}

#[test]
fn hover_after_multibyte_slide_name() {
    let src = "slide \"café ☕\"\n  let a = 1\n  print a\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let text = doc.text();
    let byte = text.find("print a").unwrap() + "print ".len();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let h = mcld::hover::hover(&stdlib, &doc, pos).expect("hover");
    let value = match h.contents {
        async_lsp::lsp_types::HoverContents::Markup(m) => m.value,
        _ => panic!("markup expected"),
    };
    assert!(value.contains("let binding"), "{value}");
    // The hover range points at the `a` (1 char wide).
    let range = h.range.expect("range");
    assert_eq!(range.end.character - range.start.character, 1);
}

#[test]
fn goto_on_identifier_after_emoji_comment() {
    let src = "# emoji 😀😀\nlet a = 1\nprint a\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let text = doc.text();
    let byte = text.find("print a").unwrap() + "print ".len();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let loc = mcld::goto::goto_definition(&stdlib, &doc, pos).expect("definition");
    assert_eq!(loc.uri, doc.url);
    assert_eq!(loc.range.start.line, 1, "definition on the `let a` line");
}

#[test]
fn semantic_tokens_utf16_columns_with_emoji() {
    let src = "let s = \"😀😀\" + a\nlet a = 1\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let analysis = doc.analysis(&stdlib);
    let syntax = mcld::parse::syntax_tokens(&doc.tree, &doc.text());
    let tokens = mcld::semantic_tokens::build_semantic_tokens(
        &doc.ast,
        &doc.text(),
        &stdlib,
        &analysis,
        &syntax,
    );
    let positions = mcld::semantic_tokens::token_positions(&tokens);
    // `a` in the binary: bytes are `let s = "😀😀" + a` — the `a` sits at
    // byte 8 + 8 (two emoji) + 4 (`" + `) = 20, UTF-16 column 8 + 4 + 4 = 16.
    let a_pos = positions
        .iter()
        .find(|(line, char, len)| *line == 0 && *len == 1 && *char >= 10)
        .expect("the `a` use");
    assert_eq!(a_pos.1, 17, "emoji count as 2 UTF-16 units each: {a_pos:?}");
}

#[test]
fn out_of_range_positions_clamp() {
    let src = "let s = \"😀\"\n";
    let doc = doc_for(src);
    // Far-past-EOF line and column must clamp (not panic).
    let byte = mcld::positions::position_to_byte(
        &doc.rope,
        async_lsp::lsp_types::Position::new(9999, 9999),
    );
    assert!(byte <= src.len(), "clamped to EOF: {byte}");
}

#[test]
fn every_utf8_boundary_round_trips_through_lsp_positions() {
    for src in [
        "let s = \"😀é☕\"\n# comment 🥐\nprint s\n",
        "let café = \"naïve\"\r\nlet emoji = \"😀\"\r\n",
    ] {
        let doc = doc_for(src);
        let mut offsets: Vec<usize> = src.char_indices().map(|(index, _)| index).collect();
        offsets.push(src.len());
        for byte in offsets {
            let position = byte_offset_to_position(&doc.rope, byte);
            let round_trip = position_to_byte(&doc.rope, position);
            assert_eq!(
                round_trip, byte,
                "source {src:?}, byte {byte}, position {position:?}"
            );
            assert!(src.is_char_boundary(round_trip));
        }
    }
}

#[test]
fn unicode_identifiers_are_defined_used_and_navigable() {
    let src = "let café = 1\nprint café\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let analysis = doc.analysis(&stdlib);
    assert!(analysis
        .definitions()
        .iter()
        .any(|definition| definition.name == "café"));
    assert!(analysis.uses().iter().any(|usage| usage.name == "café"));

    let byte = src.rfind("café").unwrap();
    let location =
        mcld::goto::goto_definition(&stdlib, &doc, byte_offset_to_position(&doc.rope, byte))
            .expect("Unicode identifier definition");
    assert_eq!(location.range.start.line, 0);

    let hover = mcld::hover::hover(&stdlib, &doc, byte_offset_to_position(&doc.rope, byte))
        .expect("Unicode identifier hover");
    let async_lsp::lsp_types::HoverContents::Markup(markup) = hover.contents else {
        panic!("expected markup hover");
    };
    assert!(markup.value.contains("café"), "{}", markup.value);
}

#[test]
fn unicode_identifier_completion() {
    let src = "let café = 1\nprint caf\n";
    let doc = doc_for(src);
    let byte = src.find("caf").unwrap() + "caf".len();
    let state = mcld::state::State::new(AsyncStdlibIndex::from_sync(StdlibIndex::build()));
    let items = mcld::complete::CompletionContext::new(
        &state,
        &doc,
        byte_offset_to_position(&doc.rope, byte),
    )
    .provide();
    assert!(items.iter().any(|item| item.label == "café"));
}

#[test]
fn incremental_edit_across_emoji_and_unicode_identifier() {
    let mut doc = doc_for("let café = \"😀😀\"\nlet other = 1\n");
    let text = doc.text();
    let start = text.find('"').unwrap() + 1;
    let range = byte_range_to_lsp(&doc.rope, start..start + 8);
    doc.apply_change(range, "ok");
    doc.reparse();
    assert_eq!(doc.text(), "let café = \"ok\"\nlet other = 1\n");
    let fresh = mcld::ast_build::build(&doc.tree, &doc.text());
    assert_eq!(doc.ast, fresh);
}

#[test]
fn semantic_tokens_cover_unicode_import_paths() {
    let src = "import naïve\nlet x = 1\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let analysis = doc.analysis(&stdlib);
    let tokens = mcld::semantic_tokens::build_semantic_tokens_for_tree(
        &doc.ast, &doc.tree, src, &stdlib, &analysis,
    );
    let positions = mcld::semantic_tokens::token_positions(&tokens);
    let string_type = mcld::semantic_tokens_legend::token_type_index(
        &async_lsp::lsp_types::SemanticTokenType::STRING,
    );
    assert!(
        tokens
            .iter()
            .zip(&positions)
            .any(|(token, (line, character, length))| {
                *line == 0 && *character == 7 && *length == 5 && token.token_type == string_type
            }),
        "tokens: {tokens:?}, positions: {positions:?}"
    );
}

#[test]
fn export_scanner_handles_unicode_identifiers_and_comments() {
    let exports =
        mcld::imports::scan_exported_names("let naïve = 1\n# 😀 comment\nlet other = 2\n");
    let names: Vec<_> = exports.into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, vec!["naïve", "other"]);
}

#[test]
fn formatter_preserves_unicode_atoms() {
    let source = "let café=\"😀é\"\nlet   other=1+2\n";
    let formatted = mcld::formatting::format(source).unwrap();
    assert!(formatted.contains("let café = \"😀é\""), "{formatted}");
    assert!(formatted.contains("let other = 1 + 2"), "{formatted}");
}

#[test]
fn utf8_position_encoding_round_trips_every_boundary() {
    let src = "let s = \"😀é\"\nprint s\n";
    let doc = doc_for(src);
    let encoding = mcld::positions::PositionEncoding::Utf8;
    let mut offsets: Vec<usize> = src.char_indices().map(|(index, _)| index).collect();
    offsets.push(src.len());
    for byte in offsets {
        let position =
            mcld::positions::byte_offset_to_position_with_encoding(&doc.rope, byte, encoding);
        let line_start = src[..byte].rfind('\n').map(|index| index + 1).unwrap_or(0);
        assert_eq!(position.character as usize, byte - line_start);
        assert_eq!(
            mcld::positions::position_to_byte_with_encoding(&doc.rope, position, encoding),
            byte
        );
    }
    let after_emoji = src.find('😀').unwrap() + '😀'.len_utf8();
    let utf8 =
        mcld::positions::byte_offset_to_position_with_encoding(&doc.rope, after_emoji, encoding);
    let utf16 = byte_offset_to_position(&doc.rope, after_emoji);
    assert!(utf8.character > utf16.character);
}

#[test]
fn utf8_document_edits_use_byte_columns() {
    let mut doc = doc_for("let s = \"😀😀\"\nlet other = 1\n")
        .with_position_encoding(mcld::positions::PositionEncoding::Utf8);
    let text = doc.text();
    let start = text.find('"').unwrap() + 1;
    let range = doc.byte_range_to_lsp(start..start + 8);
    doc.apply_change(range, "ok");
    doc.reparse();
    assert_eq!(doc.text(), "let s = \"ok\"\nlet other = 1\n");
}

#[test]
fn utf8_semantic_tokens_use_byte_columns_and_lengths() {
    let src = "let s = 1\nprint \"😀\" + s\n";
    let doc = doc_for(src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let analysis = doc.analysis(&stdlib);
    let syntax = mcld::parse::syntax_tokens(&doc.tree, src);
    let encoding = mcld::positions::PositionEncoding::Utf8;
    let tokens = mcld::semantic_tokens::build_semantic_tokens_with_encoding(
        &doc.ast, src, &stdlib, &analysis, &syntax, encoding,
    );
    let positions = mcld::semantic_tokens::token_positions(&tokens);
    let line_start = src.find("\nprint").unwrap() + 1;
    let expected_byte = line_start + src[line_start..].rfind('s').unwrap();
    let expected =
        mcld::positions::byte_offset_to_position_with_encoding(&doc.rope, expected_byte, encoding);
    assert!(
        positions.iter().any(|(line, character, length)| {
            *line == expected.line && *character == expected.character && *length == 1
        }),
        "positions: {positions:?}, expected: {expected:?}"
    );
}

#[test]
fn utf8_symbol_builders_use_encoded_name_lengths() {
    let src = "let café = 1\n";
    let doc = doc_for(src);
    let encoding = mcld::positions::PositionEncoding::Utf8;
    let symbols =
        mcld::document_symbols::build_document_symbols_with_encoding(&doc.ast, &doc.rope, encoding);
    let symbol = symbols.iter().find(|symbol| symbol.name == "café").unwrap();
    assert_eq!(
        symbol.selection_range.end.character - symbol.selection_range.start.character,
        "café".len() as u32
    );

    let workspace = mcld::workspace::WorkspaceIndex::new();
    let docs = [(&doc.url, &doc)];
    let workspace_symbols = mcld::workspace_symbols::build_workspace_symbols_with_encoding(
        "café",
        &docs,
        &AsyncStdlibIndex::from_sync(StdlibIndex::build()),
        &workspace,
        encoding,
    );
    let symbol = workspace_symbols
        .iter()
        .find(|symbol| symbol.name == "let café")
        .unwrap();
    assert_eq!(symbol.location.range.start.character, 0);
    assert_eq!(
        symbol.location.range.end.character,
        src.trim_end().len() as u32
    );
}

#[test]
fn utf8_goto_uses_byte_ranges() {
    let src = "let café = 1\nprint café\n";
    let doc = doc_for(src).with_position_encoding(mcld::positions::PositionEncoding::Utf8);
    let byte = src.rfind("café").unwrap();
    let location = mcld::goto::goto_definition(
        &AsyncStdlibIndex::from_sync(StdlibIndex::build()),
        &doc,
        doc.byte_offset_to_position(byte),
    )
    .expect("Unicode definition");
    assert_eq!(
        location.range.end.character - location.range.start.character,
        "café".len() as u32
    );
}

#[test]
fn utf16_positions_never_split_a_surrogate_pair() {
    let src = "let s = \"😀\"\n";
    let doc = doc_for(src);
    let emoji = src.find('😀').unwrap();
    let start = byte_offset_to_position(&doc.rope, emoji);
    for character in start.character..=start.character + 2 {
        let byte = position_to_byte(
            &doc.rope,
            async_lsp::lsp_types::Position::new(start.line, character),
        );
        assert!(byte <= src.len());
        assert!(src.is_char_boundary(byte), "split UTF-8 scalar at {byte}");
    }
}
