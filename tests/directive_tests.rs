use async_lsp::lsp_types::{Position, Url};
use mcld::complete::CompletionContext;
use mcld::document::Document;
use mcld::positions::byte_offset_to_position;
use mcld::semantic_tokens;
use mcld::semantic_tokens_legend;
use mcld::state::State;
use mcld::stdlib::{AsyncStdlibIndex, StdlibIndex};

fn doc_for(src: &str) -> Document {
    Document::new(
        Url::from_file_path(std::path::Path::new("/tmp/clean/directives.mcs")).unwrap(),
        std::path::PathBuf::from("/tmp/clean/directives.mcs"),
        src,
    )
}

fn codes(doc: &Document) -> Vec<String> {
    mcld::lints::compute(
        doc,
        &AsyncStdlibIndex::from_sync(StdlibIndex::build()),
        &None,
    )
    .into_iter()
    .filter_map(|diagnostic| match diagnostic.code {
        Some(async_lsp::lsp_types::NumberOrString::String(code)) => Some(code),
        _ => None,
    })
    .collect()
}

fn completion_at(src: &str, byte: usize) -> Vec<async_lsp::lsp_types::CompletionItem> {
    let doc = doc_for(src);
    let position = byte_offset_to_position(&doc.rope, byte);
    CompletionContext::new(
        &State::new(AsyncStdlibIndex::from_sync(StdlibIndex::build())),
        &doc,
        position,
    )
    .provide()
}

fn documentation_text(item: &async_lsp::lsp_types::CompletionItem) -> String {
    match item.documentation.as_ref().expect("documentation") {
        async_lsp::lsp_types::Documentation::MarkupContent(markup) => markup.value.clone(),
        async_lsp::lsp_types::Documentation::String(text) => text.clone(),
    }
}

#[test]
fn outer_suppress_targets_only_the_next_item() {
    let doc = doc_for("#[suppress(\"mcld/unused\")]\nlet x = 1\nlet y = 2\n");
    let diagnostics = codes(&doc);
    assert!(!diagnostics.iter().any(|code| code == "mcld/directive-args"));
    assert_eq!(
        diagnostics
            .iter()
            .filter(|code| code.as_str() == "mcld/unused")
            .count(),
        1
    );
}

#[test]
fn blank_line_makes_next_item_directives_unattached_and_inert() {
    for source in [
        "#[suppress(\"mcld/unused\")]\n\nlet x = 1\n",
        "##[suppress(\"mcld/unused\")]\n\nlet x = 1\n",
        "#[suppress(\"mcld/unused\")]\n\n# explanation\nlet x = 1\n",
        "#[suppress(\"mcld/unused\")]\n# explanation\n\nlet x = 1\n",
    ] {
        let doc = doc_for(source);
        let diagnostics = codes(&doc);
        assert!(
            diagnostics
                .iter()
                .any(|code| code == "mcld/directive-unattached"),
            "missing unattached-directive diagnostic for {source:?}"
        );
        assert_eq!(
            diagnostics
                .iter()
                .filter(|code| code.as_str() == "mcld/unused")
                .count(),
            1,
            "an unattached directive must not suppress the next item: {source:?}"
        );
    }
}

#[test]
fn directive_at_end_of_file_is_unattached() {
    let doc = doc_for("#[fmt::skip]\n");
    assert!(codes(&doc)
        .iter()
        .any(|code| code == "mcld/directive-unattached"));
}

#[test]
fn directives_can_skip_comments_without_a_blank_line() {
    let doc = doc_for("#[suppress(\"mcld/unused\")]\n# explanation\nlet x = 1\nlet y = 2\n");
    let diagnostics = codes(&doc);
    assert!(!diagnostics
        .iter()
        .any(|code| code == "mcld/directive-unattached"));
    assert_eq!(
        diagnostics
            .iter()
            .filter(|code| code.as_str() == "mcld/unused")
            .count(),
        1
    );
}

#[test]
fn doc_style_outer_directive_targets_only_the_next_item() {
    let doc = doc_for("##[suppress(\"mcld/unused\")]\nlet x = 1\nlet y = 2\n");
    let diagnostics = codes(&doc);
    assert!(!diagnostics
        .iter()
        .any(|code| code.starts_with("mcld/directive-")));
    assert_eq!(
        diagnostics
            .iter()
            .filter(|code| code.as_str() == "mcld/unused")
            .count(),
        1
    );
}

#[test]
fn inner_file_suppress_targets_the_file() {
    let doc = doc_for("#![suppress(\"mcld/unused\")]\nlet x = 1\nlet y = 2\n");
    assert!(!codes(&doc).iter().any(|code| code == "mcld/unused"));
}

#[test]
fn misplaced_inner_directive_is_diagnosed_and_inert() {
    let doc = doc_for("let x = 1\n#![suppress(\"mcld/unused\")]\nlet y = 2\n");
    let diagnostics = codes(&doc);
    assert!(diagnostics
        .iter()
        .any(|code| code == "mcld/directive-placement"));
    assert_eq!(
        diagnostics
            .iter()
            .filter(|code| code.as_str() == "mcld/unused")
            .count(),
        2
    );
}

#[test]
fn unknown_and_invalid_directives_are_diagnosed() {
    let doc = doc_for("#[wat]\nlet x = 1\n");
    assert!(codes(&doc)
        .iter()
        .any(|code| code == "mcld/directive-unknown"));
    let doc = doc_for("#[suppress(mcld/unused)]\nlet x = 1\n");
    assert!(codes(&doc).iter().any(|code| code == "mcld/directive-args"));
    let doc = doc_for("#[suppress(\"mcld/not-a-lint\")]\nlet x = 1\n");
    assert!(codes(&doc).iter().any(|code| code == "mcld/directive-args"));
}

#[test]
fn outer_directive_targets_a_bare_expression_statement() {
    let doc = doc_for("let x = 1\n#[suppress(\"mcld/expression-unused\")]\nx\n");
    let diagnostics = codes(&doc);
    assert!(!diagnostics
        .iter()
        .any(|code| code == "mcld/expression-unused"));
    assert!(!diagnostics
        .iter()
        .any(|code| code == "mcld/directive-placement"));
}

#[test]
fn inner_suppress_targets_the_enclosing_item_and_supports_variadic_codes() {
    let doc = doc_for(
        "let f = |x| {\n    #![suppress(\"mcld/unused\", \"mcld/expression-unused\")]\n    let y = 1\n    x\n}\nprint f\n",
    );
    let diagnostics = codes(&doc);
    assert!(!diagnostics.iter().any(|code| code == "mcld/unused"));
    assert!(!diagnostics
        .iter()
        .any(|code| code == "mcld/expression-unused"));
}

#[test]
fn malformed_and_unicode_directives_do_not_panic() {
    for source in [
        "#[\nlet x = 1\n",
        "#[suppress(\nlet x = 1\n",
        "#[suppress(\"unterminated]\nlet x = 1\n",
        "#[suppress(\"mcld/unused\",)]\nlet x = 1\n",
        "#[suppress(😀)]\nlet x = 1\n",
        "#[suppress(\"😀\")]\nlet x = 1\n",
        "let x = 1 #[fmt::skip]\n",
    ] {
        let doc = doc_for(source);
        let _ = codes(&doc);
        let _ = mcld::formatting::format(source);
    }
}

#[test]
fn fmt_skip_preserves_only_the_target_item() {
    for directive in ["#[fmt::skip]", "##[fmt::skip]"] {
        let source = format!("{directive}\nlet   x=1+2\nlet   y=3+4\n");
        let formatted = mcld::formatting::format(&source).unwrap();
        assert!(formatted.contains("let   x=1+2"), "{formatted}");
        assert!(formatted.contains("let y = 3 + 4"), "{formatted}");
    }
}

#[test]
fn fmt_skip_can_target_a_list_item() {
    for directive in ["#[fmt::skip]", "##[fmt::skip]"] {
        let source = format!("let x = [\n    {directive}\n    foo,\n    bar\n]\n");
        let doc = doc_for(&source);
        assert!(
            !codes(&doc)
                .iter()
                .any(|code| code == "mcld/directive-unattached"),
            "list item should be a directive target: {source}"
        );
        let directives = mcld::directives::collect(&doc);
        let target = directives
            .directives
            .iter()
            .find(|directive| directive.name == "fmt::skip")
            .and_then(|directive| directive.target)
            .expect("list item target");
        assert_eq!(&source[target.start..target.end], "foo");

        let formatted = mcld::formatting::format(&source).unwrap();
        assert!(
            formatted.contains(&format!("{directive}\n    foo")),
            "the directive and its target must stay together: {formatted}"
        );
    }
}

#[test]
fn blank_line_inside_a_list_still_detaches_a_directive() {
    let source = "let x = [\n    #[fmt::skip]\n\n    foo,\n    bar\n]\n";
    assert!(codes(&doc_for(source))
        .iter()
        .any(|code| code == "mcld/directive-unattached"));
}

#[test]
fn directive_semantic_tokens_do_not_overlap() {
    let source = "#[suppress(\"mcld/unused\")]\nlet x = 1\n";
    let doc = doc_for(source);
    let analysis = doc.analysis(&AsyncStdlibIndex::from_sync(StdlibIndex::build()));
    let tokens = semantic_tokens::build_semantic_tokens_for_tree(
        &doc.ast,
        &doc.tree,
        source,
        &AsyncStdlibIndex::from_sync(StdlibIndex::build()),
        &analysis,
    );
    let positions = semantic_tokens::token_positions(&tokens);
    let decorator = semantic_tokens_legend::token_type_index(
        &async_lsp::lsp_types::SemanticTokenType::DECORATOR,
    );
    let string =
        semantic_tokens_legend::token_type_index(&async_lsp::lsp_types::SemanticTokenType::STRING);
    assert!(tokens
        .iter()
        .zip(&positions)
        .any(|(token, (line, character, _))| *line == 0
            && *character == 2
            && token.token_type == decorator));
    assert!(tokens
        .iter()
        .zip(&positions)
        .any(|(token, (line, character, _))| *line == 0
            && *character == 11
            && token.token_type == string));
    let close = source.lines().next().unwrap().len() as u32 - 1;
    for character in [0, 1, close] {
        assert!(
            tokens.iter().zip(&positions).any(|(token, (line, at, _))| {
                *line == 0 && *at == character && token.token_type == decorator
            }),
            "missing decorator token at column {character}"
        );
    }
    for pair in positions.windows(2) {
        assert!(pair[0].0 < pair[1].0 || pair[0].1 + pair[0].2 <= pair[1].1);
    }
}

#[test]
fn doc_style_directive_semantic_tokens_do_not_overlap() {
    let source = "##[suppress(\"mcld/unused\")]\nlet x = 1\n";
    let doc = doc_for(source);
    let analysis = doc.analysis(&AsyncStdlibIndex::from_sync(StdlibIndex::build()));
    let tokens = semantic_tokens::build_semantic_tokens_for_tree(
        &doc.ast,
        &doc.tree,
        source,
        &AsyncStdlibIndex::from_sync(StdlibIndex::build()),
        &analysis,
    );
    let positions = semantic_tokens::token_positions(&tokens);
    let decorator = semantic_tokens_legend::token_type_index(
        &async_lsp::lsp_types::SemanticTokenType::DECORATOR,
    );
    assert!(tokens
        .iter()
        .zip(&positions)
        .any(|(token, (line, character, _))| *line == 0
            && *character == 3
            && token.token_type == decorator));
    let close = source.lines().next().unwrap().len() as u32 - 1;
    for character in [0, 1, 2, close] {
        assert!(
            tokens.iter().zip(&positions).any(|(token, (line, at, _))| {
                *line == 0 && *at == character && token.token_type == decorator
            }),
            "missing decorator token at column {character}"
        );
    }
    for pair in positions.windows(2) {
        assert!(pair[0].0 < pair[1].0 || pair[0].1 + pair[0].2 <= pair[1].1);
    }
}

#[test]
fn directive_name_and_argument_completion() {
    let items = completion_at("#[", 2);
    let labels: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
    assert!(labels.contains(&"fmt::skip"));
    assert!(labels.contains(&"suppress"));

    let source = "#[suppress(\"mcld/un\")]\nlet x = 1\n";
    let byte = source.find("mcld/un").unwrap() + "mcld/un".len();
    let items = completion_at(source, byte);
    assert!(items.iter().any(|item| item.label == "mcld/unused"));
}

#[test]
fn suppress_completion_documents_builtin_lints_initially_and_on_resolve() {
    let source = "#[suppress(\"mcld/un\")]\nlet x = 1\n";
    let byte = source.find("mcld/un").unwrap() + "mcld/un".len();
    let items = completion_at(source, byte);
    let item = items
        .iter()
        .find(|item| item.label == "mcld/unused")
        .expect("unused lint suggestion");
    let documentation = documentation_text(item);
    assert!(documentation.contains("mcld/unused"), "{documentation}");
    assert!(documentation.contains("never used"), "{documentation}");

    let doc = doc_for(source);
    let state = State::new(AsyncStdlibIndex::from_sync(StdlibIndex::build()));
    let resolved = mcld::complete::resolve_completion_item_in_document(&state, &doc, item.clone());
    assert_eq!(documentation_text(&resolved), documentation);
}

#[test]
fn doc_style_directive_completion() {
    let items = completion_at("##[", 3);
    let labels: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
    assert!(labels.contains(&"fmt::skip"));
    assert!(labels.contains(&"suppress"));

    let source = "##[suppress(\"mcld/un\")]\nlet x = 1\n";
    let byte = source.find("mcld/un").unwrap() + "mcld/un".len();
    let items = completion_at(source, byte);
    assert!(items.iter().any(|item| item.label == "mcld/unused"));
}

#[test]
fn directive_completion_can_start_after_hash() {
    let items = completion_at("#", 1);
    let edit = items
        .iter()
        .find(|item| item.label == "fmt::skip")
        .and_then(|item| item.text_edit.clone());
    assert!(edit.is_some());
    let async_lsp::lsp_types::CompletionTextEdit::Edit(edit) = edit.unwrap() else {
        panic!("expected a plain text edit");
    };
    assert_eq!(edit.new_text, "[fmt::skip]");
    assert_eq!(edit.range.start, Position::new(0, 1));
}

#[test]
fn directive_completion_preserves_existing_hashes_and_adds_suppress_parentheses() {
    for (source, byte, expected) in [
        ("#", 1, "#[suppress()]"),
        ("#[]", 2, "#[suppress()]"),
        ("##[]", 3, "##[suppress()]"),
        ("#!", 2, "#![suppress()]"),
    ] {
        let items = completion_at(source, byte);
        let edit = items
            .iter()
            .find(|item| item.label == "suppress")
            .and_then(|item| item.text_edit.clone())
            .expect("suppress completion edit");
        let async_lsp::lsp_types::CompletionTextEdit::Edit(edit) = edit else {
            panic!("expected a plain text edit");
        };
        assert_eq!(edit.range.start, Position::new(0, byte as u32));
        let applied = format!("{}{}{}", &source[..byte], edit.new_text, &source[byte..]);
        assert_eq!(applied, expected);
    }
}
