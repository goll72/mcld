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
            .any(|(t, nt)| t == "convert to list literal" && nt == "[a, b]"),
        "{acts:?}"
    );
}

#[test]
fn lambda_single_return() {
    let src = "let f = |x| {\n    return x\n}\n";
    let acts = actions_for(src);
    assert!(
        acts.iter()
            .any(|(t, _nt)| t == "convert to expression lambda"),
        "{acts:?}"
    );
}

#[test]
fn empty_block_to_empty_list() {
    let src = "let g = block {\n}\n";
    let acts = actions_for(src);
    assert!(
        acts.iter()
            .any(|(t, nt)| t == "convert to list literal" && nt == "[]"),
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
        message: "redundant parentheses".to_string(),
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

/// Unused expression warning -> quickfix inserting `let _ =` at statement start.
#[test]
fn expression_unused_quickfix() {
    let src = "1 + 2\n";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let path = std::path::PathBuf::from("/tmp/x.mcl");
    let doc = Document::new(url.clone(), path.clone(), src);
    let stdlib = StdlibIndex::build();
    let diagnostics = mcld::lints::compute(&doc, &stdlib, &None);
    let diag = diagnostics
        .iter()
        .find(|d| {
            matches!(
                &d.code,
                Some(async_lsp::lsp_types::NumberOrString::String(c))
                    if c == "mcld/expression-unused"
            )
        })
        .expect("expression-unused diagnostic");
    assert_eq!(diag.message, "expression unused");

    let c = ctx(&diagnostics, 2);
    let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
    let fix = actions
        .iter()
        .find(|a| a.code == Some("mcld/expression-unused"))
        .expect("quickfix for unused expression");
    assert_eq!(fix.title, "prefix unused expression with 'let _ ='");
    assert_eq!(fix.start, 0);
    assert_eq!(fix.end, 0);
    assert_eq!(fix.new_text, "let _ = ");
    assert_eq!(fix.diagnostic, Some(diag.clone()));
    assert!(fix.preferred, "the fix is preferred at the diagnostic");

    // Applying the insertion silences the warning.
    let fixed_src = "let _ = 1 + 2\n";
    let fixed_doc = Document::new(url, path, fixed_src);
    let fixed_diags = mcld::lints::compute(&fixed_doc, &stdlib, &None);
    assert!(
        !fixed_diags.iter().any(|d| d.message == "expression unused"),
        "{fixed_diags:?}"
    );
}

// ---------------------------------------------------------------------------
// Import actions
// ---------------------------------------------------------------------------

/// `mcld/unknown-name` quickfix adds the missing stdlib import at the top of
/// the file and stays keyed to the unknown-name diagnostic.
#[test]
fn unknown_name_quickfix_adds_stdlib_import() {
    let src = "let c = Circle(1)\nprint c\n";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let doc = Document::new(url, std::path::PathBuf::from("/tmp/x.mcl"), src);
    let stdlib = StdlibIndex::build();
    let start = src.find("Circle").unwrap();
    let diagnostics = [diag(
        src,
        "mcld/unknown-name",
        start,
        start + "Circle".len(),
    )];
    let c = ctx(&diagnostics, start);
    let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
    let add = actions
        .iter()
        .find(|a| a.code == Some("mcld/unknown-name"))
        .expect("add-import quickfix");
    assert_eq!(add.title, "add import 'std.mesh'");
    assert_eq!(add.new_text, "import std.mesh\n");
    assert_eq!((add.start, add.end), (0, 0));
    assert_eq!(add.diagnostic, Some(diagnostics[0].clone()));
    assert!(add.preferred, "the fix is preferred at the unknown name");
}

/// An `unknown-name` diagnostic for a user-module export gets a quickfix that
/// inserts `import <module>` for the module found relative to the document.
#[test]
fn unknown_name_quickfix_adds_user_module_import() {
    let dir = std::env::temp_dir().join(format!(
        "mcld-import-action-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("lib.mcl"), "let helper = |x| x\n").unwrap();

    let src = "let y = helper(1)\nprint y\n";
    let path = dir.join("main.mcl");
    let url = Url::from_file_path(&path).unwrap();
    let doc = Document::new(url, path.clone(), src);
    let stdlib = StdlibIndex::build();
    let diagnostics = mcld::lints::compute(&doc, &stdlib, &None);
    let unknown = diagnostics
        .iter()
        .find(|d| d.message.contains("unknown name 'helper'"))
        .cloned()
        .expect("unknown-name diagnostic for user symbol");
    let start = src.find("helper").unwrap();
    let c = ctx(&diagnostics, start);
    let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
    let add = actions
        .iter()
        .find(|a| a.new_text.contains("import lib"))
        .expect("add user-module import quickfix");
    assert_eq!(add.title, "add import 'lib'");
    assert_eq!(add.new_text, "import lib\n");
    assert_eq!(add.code, Some("mcld/unknown-name"));
    assert_eq!(add.diagnostic, Some(unknown));
    assert!(add.preferred);

    // Applying the edit makes the name resolve.
    let fixed_src = format!("import lib\n{src}");
    let fixed_path = dir.join("fixed.mcl");
    let fixed_url = Url::from_file_path(&fixed_path).unwrap();
    let fixed_doc = Document::new(fixed_url, fixed_path, &fixed_src);
    let fixed_diags = mcld::lints::compute(&fixed_doc, &stdlib, &None);
    assert!(
        !fixed_diags
            .iter()
            .any(|d| d.message.contains("unknown name 'helper'")),
        "{fixed_diags:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `mcld/unused-import` quickfix deletes the whole import line.
#[test]
fn unused_import_quickfix_removes_line() {
    let src = "import std.math\nlet x = 1\nprint x\n";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let path = std::path::PathBuf::from("/tmp/x.mcl");
    let doc = Document::new(url.clone(), path.clone(), src);
    let stdlib = StdlibIndex::build();
    let diagnostics = mcld::lints::compute(&doc, &stdlib, &None);
    let unused = diagnostics
        .iter()
        .find(|d| {
            matches!(
                &d.code,
                Some(async_lsp::lsp_types::NumberOrString::String(c))
                    if c == "mcld/unused-import"
            )
        })
        .cloned()
        .expect("unused-import diagnostic");
    let c = ctx(&diagnostics, 0);
    let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
    let remove = actions
        .iter()
        .find(|a| a.code == Some("mcld/unused-import"))
        .expect("remove-unused-import quickfix");
    assert_eq!(remove.title, "remove unused import 'std.math'");
    assert_eq!(remove.new_text, "");
    assert_eq!(remove.start, 0);
    assert_eq!(remove.end, "import std.math\n".len());
    assert_eq!(remove.diagnostic, Some(unused));
    assert!(remove.preferred);

    let fixed_src = &src["import std.math\n".len()..];
    let fixed_doc = Document::new(url, path, fixed_src);
    let fixed_diags = mcld::lints::compute(&fixed_doc, &stdlib, &None);
    assert!(
        !fixed_diags.iter().any(|d| matches!(&d.code,
                Some(async_lsp::lsp_types::NumberOrString::String(c))
                    if c == "mcld/unused-import")),
        "{fixed_diags:?}"
    );
}

/// `source.organizeImports` sorts and de-duplicates the leading import block.
#[test]
fn organize_imports_sorts_and_dedupes() {
    let src = "import std.util\nimport std.color\nimport std.util\nlet x = 1\nprint x\n";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let doc = Document::new(url, std::path::PathBuf::from("/tmp/x.mcl"), src);
    let stdlib = StdlibIndex::build();
    let cursor = src.find("std.util").unwrap();
    let c = ctx(&[], cursor);
    let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
    let org = actions
        .iter()
        .find(|a| a.kind == code_actions::ActionKind::OrganizeImports)
        .expect("organize imports source action");
    assert_eq!(org.title, "organize imports");
    assert_eq!(org.new_text, "import std.color\nimport std.util");
    assert_eq!(org.start, 0);
    assert_eq!(
        org.end,
        "import std.util\nimport std.color\nimport std.util".len()
    );
    assert!(org.diagnostic.is_none());

    let lsp = code_actions::to_lsp_actions(&doc, code_actions::compute(&doc, &stdlib));
    let lsp_org = lsp
        .iter()
        .find_map(|a| match a {
            async_lsp::lsp_types::CodeActionOrCommand::CodeAction(a)
                if a.title == "organize imports" =>
            {
                Some(a)
            }
            _ => None,
        })
        .expect("organize imports LSP action");
    assert_eq!(
        lsp_org.kind,
        Some(async_lsp::lsp_types::CodeActionKind::SOURCE_ORGANIZE_IMPORTS)
    );
}

/// Organize-imports kind filtering: quickfix-only excludes it; `source` and
/// `source.organizeImports` include it.
#[test]
fn organize_imports_respects_only_filter() {
    let src = "import std.util\nimport std.color\nlet x = 1\nprint x\n";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let doc = Document::new(url, std::path::PathBuf::from("/tmp/x.mcl"), src);
    let stdlib = StdlibIndex::build();
    let cursor = src.find("std.util").unwrap();

    let quickfix = vec![async_lsp::lsp_types::CodeActionKind::QUICKFIX];
    let c = mcld::code_actions::Context {
        diagnostics: &[],
        only: Some(&quickfix),
        cursor_byte: cursor,
    };
    let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
    assert!(
        actions
            .iter()
            .all(|a| a.kind != code_actions::ActionKind::OrganizeImports),
        "quickfix-only request excludes source action"
    );

    for kind in [
        async_lsp::lsp_types::CodeActionKind::SOURCE,
        async_lsp::lsp_types::CodeActionKind::SOURCE_ORGANIZE_IMPORTS,
    ] {
        let only = vec![kind];
        let c = mcld::code_actions::Context {
            diagnostics: &[],
            only: Some(&only),
            cursor_byte: cursor,
        };
        let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
        assert!(
            actions
                .iter()
                .any(|a| a.kind == code_actions::ActionKind::OrganizeImports),
            "source request includes organize imports"
        );
        assert!(
            actions
                .iter()
                .all(|a| a.kind == code_actions::ActionKind::OrganizeImports),
            "source-only request excludes quickfixes"
        );
    }
}

#[test]
fn organize_imports_requires_import_statement_context() {
    let src = "import std.util\n# between imports\nimport std.color\nlet x = 1\nprint x\n";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let doc = Document::new(url, std::path::PathBuf::from("/tmp/x.mcl"), src);
    let stdlib = StdlibIndex::build();
    for cursor in [
        src.find("# between imports").unwrap(),
        src.find("let x").unwrap(),
        src.find("print").unwrap(),
    ] {
        let c = ctx(&[], cursor);
        let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
        assert!(
            actions
                .iter()
                .all(|action| action.kind != code_actions::ActionKind::OrganizeImports),
            "organize imports offered outside an import statement at byte {cursor}"
        );
    }
    let c = ctx(&[], src.find("std.color").unwrap());
    let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
    assert!(actions
        .iter()
        .any(|action| action.kind == code_actions::ActionKind::OrganizeImports));
}

#[test]
fn organize_imports_preserves_comments_and_blank_line_groups() {
    let src = "import std.zeta # zeta trailing\n# alpha docs\nimport std.alpha\n\n# beta docs\nimport std.yeta\nimport std.beta\nlet x = 1\n";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let doc = Document::new(url, std::path::PathBuf::from("/tmp/x.mcl"), src);
    let stdlib = StdlibIndex::build();
    let c = ctx(&[], src.find("std.zeta").unwrap());
    let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
    let org = actions
        .iter()
        .find(|action| action.kind == code_actions::ActionKind::OrganizeImports)
        .expect("organize imports action");
    let expected = "# alpha docs\nimport std.alpha\nimport std.zeta # zeta trailing\n\nimport std.beta\n# beta docs\nimport std.yeta";
    assert_eq!(org.new_text, expected);
    let edited = format!("{}{}{}", &src[..org.start], org.new_text, &src[org.end..]);
    assert_eq!(
        edited,
        "# alpha docs\nimport std.alpha\nimport std.zeta # zeta trailing\n\nimport std.beta\n# beta docs\nimport std.yeta\nlet x = 1\n"
    );
}

#[test]
fn organize_imports_does_not_reorder_across_blank_line_groups() {
    let src = "import std.zeta\n\nimport std.alpha\nlet x = 1\n";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let doc = Document::new(url, std::path::PathBuf::from("/tmp/x.mcl"), src);
    let stdlib = StdlibIndex::build();
    let c = ctx(&[], src.find("std.zeta").unwrap());
    let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
    assert!(actions
        .iter()
        .all(|action| action.kind != code_actions::ActionKind::OrganizeImports));
}

#[test]
fn organize_imports_preserves_standalone_comment_groups() {
    let src = "import std.z\n\n# standalone\n\n\nimport std.b\nimport std.a\nlet x = 1\n";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let doc = Document::new(url, std::path::PathBuf::from("/tmp/x.mcl"), src);
    let stdlib = StdlibIndex::build();
    let c = ctx(&[], src.find("std.b").unwrap());
    let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
    let org = actions
        .iter()
        .find(|action| action.kind == code_actions::ActionKind::OrganizeImports)
        .expect("organize imports action");
    let edited = format!("{}{}{}", &src[..org.start], org.new_text, &src[org.end..]);
    let expected = src.replacen(
        "import std.b\nimport std.a",
        "import std.a\nimport std.b",
        1,
    );
    assert_eq!(edited, expected);
}

#[test]
fn organize_imports_preserves_crlf_when_sorting() {
    let src = "import std.z\r\nimport std.a";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let doc = Document::new(url, std::path::PathBuf::from("/tmp/x.mcl"), src);
    let stdlib = StdlibIndex::build();
    let c = ctx(&[], src.find("std.z").unwrap());
    let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
    let org = actions
        .iter()
        .find(|action| action.kind == code_actions::ActionKind::OrganizeImports)
        .expect("organize imports action");
    assert_eq!(org.new_text, "import std.a\r\nimport std.z");
}

/// Already-sorted, unique imports need no organize-imports action.
#[test]
fn organize_imports_noop_when_sorted() {
    let src = "import std.color\nimport std.util\nlet x = 1\nprint x\n";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let doc = Document::new(url, std::path::PathBuf::from("/tmp/x.mcl"), src);
    let stdlib = StdlibIndex::build();
    let c = ctx(&[], 0);
    let actions = code_actions::compute_with(&doc, &stdlib, Some(&c));
    assert!(
        actions
            .iter()
            .all(|a| a.kind != code_actions::ActionKind::OrganizeImports),
        "{:?}",
        actions.iter().map(|a| &a.title).collect::<Vec<_>>()
    );
}
