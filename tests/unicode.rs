//! W6.2: unicode / multibyte correctness.
//!
//! Monocurl identifiers are ASCII (the grammar's IDENT), but strings,
//! slides and comments carry multibyte text: positions must be byte-exact
//! and UTF-16 columns must count code units, not bytes.

use async_lsp::lsp_types::Url;
use mcld::document::Document;
use mcld::positions::{byte_offset_to_position, byte_range_to_lsp};
use mcld::stdlib::StdlibIndex;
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
    let stdlib = StdlibIndex::build();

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
    let stdlib = StdlibIndex::build();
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
    let stdlib = StdlibIndex::build();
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
    let stdlib = StdlibIndex::build();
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
