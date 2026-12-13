//! Tests for code actions.

use async_lsp::lsp_types::Url;
use mcld::code_actions;
use mcld::document::Document;
use mcld::stdlib::StdlibIndex;

fn actions_for(src: &str) -> Vec<(String, String)> {
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let path = std::path::PathBuf::from("/tmp/x.mcl");
    let doc = Document::new(url, path, src);
    let stdlib = StdlibIndex::build();
    code_actions::compute(&doc, &stdlib)
        .into_iter()
        .map(|a| (a.title, a.new_text))
        .collect()
}

#[test]
fn var_to_let_and_unused_prefix() {
    let src = "var v = 1\nlet x = v\n";
    let acts = actions_for(src);
    assert!(
        acts.iter().any(|(t, _)| t == "convert var to let"),
        "{acts:?}"
    );
    assert!(
        acts.iter()
            .any(|(t, _)| t.contains("prefix unused binding 'x'")),
        "{acts:?}"
    );
}

#[test]
fn block_of_dots_to_list_literal() {
    let src = "let g = block {\n    .a\n    .b\n}\n";
    let acts = actions_for(src);
    assert!(
        acts.iter()
            .any(|(t, nt)| t.contains("convert block expression") && nt == "[a, b]"),
        "{acts:?}"
    );
}

#[test]
fn lambda_single_return() {
    let src = "let f = |x| {\n    return x\n}\n";
    let acts = actions_for(src);
    assert!(
        acts.iter()
            .any(|(t, _nt)| t.contains("convert lambda with a single return statement")),
        "{acts:?}"
    );
}

#[test]
fn empty_block_to_empty_list() {
    let src = "let g = block {\n}\n";
    let acts = actions_for(src);
    assert!(
        acts.iter()
            .any(|(t, nt)| t.contains("convert block expression") && nt == "[]"),
        "{acts:?}"
    );
}

#[test]
fn remove_redundant_parens_action() {
    let acts = actions_for("let a = 1\nprint (a)\n");
    assert!(
        acts.iter()
            .any(|(t, nt)| t == "remove redundant parentheses" && nt == "a"),
        "{acts:?}"
    );
}

#[test]
fn no_paren_action_when_needed() {
    let acts = actions_for("let a = (1 + 2) * 3\nprint a\n");
    assert!(
        !acts
            .iter()
            .any(|(t, _)| t == "remove redundant parentheses"),
        "{acts:?}"
    );
}

#[test]
fn paren_action_strips_one_layer() {
    let acts = actions_for("let a = 1\nprint ((a))\n");
    // Outer layer action replaces `((a))` with `(a)`.
    assert!(
        acts.iter()
            .any(|(t, nt)| t == "remove redundant parentheses" && nt == "(a)"),
        "{acts:?}"
    );
}

// ---------------------------------------------------------------------------
// W5.5: context-driven actions
// ---------------------------------------------------------------------------

fn ctx(
    diagnostics: &[async_lsp::lsp_types::Diagnostic],
    cursor_byte: usize,
) -> mcld::code_actions::Context<'_> {
    mcld::code_actions::Context {
        diagnostics,
        only: None,
        cursor_byte,
    }
}

fn diag(src: &str, code: &str, start: usize, end: usize) -> async_lsp::lsp_types::Diagnostic {
    async_lsp::lsp_types::Diagnostic {
        range: async_lsp::lsp_types::Range {
            start: mcld::positions::byte_offset_to_position_str(src, start),
            end: mcld::positions::byte_offset_to_position_str(src, end),
        },
        severity: Some(async_lsp::lsp_types::DiagnosticSeverity::HINT),
        code: Some(async_lsp::lsp_types::NumberOrString::String(
            code.to_string(),
        )),
        code_description: None,
        source: Some("mcld".to_string()),
        message: "unnecessary parentheses".to_string(),
        related_information: None,
        tags: None,
        data: None,
    }
}

/// With a diagnostics context, only fixes for those diagnostics survive.
#[test]
fn context_actions_keyed_to_diagnostics() {
    let src = "let x = (1 + 2)\nvar v = 1\nlet y = v\n";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let doc = Document::new(url, std::path::PathBuf::from("/tmp/x.mcl"), src);
    let stdlib = StdlibIndex::build();

    // Diagnostic for the redundant parens only.
    let paren_start = src.find("(1 + 2)").unwrap();
    let parens = [diag(
        src,
        "mcld/redundant-parens",
        paren_start,
        paren_start + 7,
    )];
    let c = ctx(&parens, paren_start + 1);
    let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
    assert_eq!(
        actions.len(),
        1,
        "only the paren fix: {:?}",
        actions.iter().map(|a| a.title.clone()).collect::<Vec<_>>()
    );
    assert_eq!(actions[0].code, Some("mcld/redundant-parens"));
    assert!(
        actions[0].diagnostic.is_some(),
        "the action carries its diagnostic"
    );

    // Diagnostic for the unused binding only.
    let unused_start = src.find("let y").unwrap() + "let ".len();
    let unused = [diag(src, "mcld/unused", unused_start, unused_start + 1)];
    let c = ctx(&unused, unused_start);
    let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
    assert_eq!(actions.len(), 1, "only the unused fix");
    assert_eq!(actions[0].code, Some("mcld/unused"));
    assert_eq!(actions[0].new_text, "_y");
}

/// The fix of the diagnostic under the cursor is `is_preferred`.
#[test]
fn context_actions_is_preferred() {
    let src = "let x = (1 + 2)\n";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let doc = Document::new(url, std::path::PathBuf::from("/tmp/x.mcl"), src);
    let stdlib = StdlibIndex::build();
    let paren_start = src.find("(1 + 2)").unwrap();
    let parens = [diag(
        src,
        "mcld/redundant-parens",
        paren_start,
        paren_start + 7,
    )];
    let c = ctx(&parens, paren_start + 2);
    let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
    assert_eq!(actions.len(), 1);
    assert!(
        actions[0].preferred,
        "the paren fix is preferred at the cursor"
    );

    // A cursor far from any diagnostic: nothing preferred.
    let c = ctx(&parens, 0);
    let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
    assert!(
        actions.is_empty() || actions.iter().all(|a| !a.preferred),
        "no preferred fix away from the diagnostic"
    );
}

/// `only: [quickfix]` keeps our actions; an empty-only request keeps them too.
#[test]
fn context_actions_only_filter() {
    let src = "let x = (1 + 2)\n";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let doc = Document::new(url, std::path::PathBuf::from("/tmp/x.mcl"), src);
    let stdlib = StdlibIndex::build();
    let paren_start = src.find("(1 + 2)").unwrap();
    let parens = [diag(
        src,
        "mcld/redundant-parens",
        paren_start,
        paren_start + 7,
    )];
    let only = vec![async_lsp::lsp_types::CodeActionKind::QUICKFIX];
    let c = mcld::code_actions::Context {
        diagnostics: &parens,
        only: Some(&only),
        cursor_byte: paren_start,
    };
    let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
    assert_eq!(
        actions.len(),
        1,
        "quickfixes survive an `only: [quickfix]` filter"
    );

    // A non-quickfix-only request yields nothing (we only offer quickfixes).
    let only = vec![async_lsp::lsp_types::CodeActionKind::REFACTOR];
    let c = mcld::code_actions::Context {
        diagnostics: &parens,
        only: Some(&only),
        cursor_byte: paren_start,
    };
    let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
    assert!(actions.is_empty(), "no refactors offered");
}

/// LSP mapping: actions carry the QUICKFIX kind, their diagnostic, and
/// `is_preferred` when set.
#[test]
fn to_lsp_actions_carries_kind_and_diagnostic() {
    let src = "let x = (1 + 2)\n";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let doc = Document::new(url.clone(), std::path::PathBuf::from("/tmp/x.mcl"), src);
    let stdlib = StdlibIndex::build();
    let paren_start = src.find("(1 + 2)").unwrap();
    let parens = [diag(
        src,
        "mcld/redundant-parens",
        paren_start,
        paren_start + 7,
    )];
    let c = ctx(&parens, paren_start + 2);
    let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
    let lsp = code_actions::to_lsp_actions(&doc, actions);
    assert_eq!(lsp.len(), 1);
    let a = match &lsp[0] {
        async_lsp::lsp_types::CodeActionOrCommand::CodeAction(a) => a,
        _ => panic!("expected a code action"),
    };
    assert_eq!(a.kind, Some(async_lsp::lsp_types::CodeActionKind::QUICKFIX));
    assert_eq!(a.is_preferred, Some(true));
    assert_eq!(a.diagnostics.as_ref().map(|d| d.len()), Some(1));
}
