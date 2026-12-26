//! W5.3: multi-file support — import resolution, cross-file goto and
//! references, workspace indexing.

use async_lsp::lsp_types::Url;
use mcld::document::Document;
use mcld::goto;
use mcld::lints;
use mcld::positions::byte_offset_to_position;
use mcld::stdlib::{AsyncStdlibIndex, StdlibIndex};
use std::path::PathBuf;

/// The fixtures live next to this test file.
fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// Write a scratch copy of the fixtures into a temp dir so the importer's
/// directory-relative import resolves. The dir name is unique per call:
/// tests run in parallel threads of one process, and a shared name would
/// race remove_dir_all/create_dir_all between them.
fn scratch_pair() -> (PathBuf, PathBuf, String) {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("mcld-multifile-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let lib = dir.join("lib.mcl");
    let importer = dir.join("main.mcl");
    std::fs::copy(fixture("lib.mcl"), &lib).unwrap();
    let importer_src = std::fs::read_to_string(fixture("main.mcl")).unwrap();
    std::fs::write(&importer, &importer_src).unwrap();
    (dir, importer, importer_src)
}

fn doc_for_path(path: &PathBuf, src: &str) -> Document {
    let url = Url::from_file_path(path).unwrap();
    Document::new(url, path.clone(), src)
}

#[test]
fn user_import_resolves_without_diagnostic() {
    let (_dir, importer, src) = scratch_pair();
    let doc = doc_for_path(&importer, &src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let diagnostics = lints::compute(&doc, &stdlib, &None);
    let unresolved: Vec<String> = diagnostics
        .into_iter()
        .filter(|d| d.message.contains("unresolved import"))
        .map(|d| d.message)
        .collect();
    assert!(
        unresolved.is_empty(),
        "import lib must resolve: {unresolved:?}"
    );
    // And the imported symbol is known: no `unknown name 'helper'`.
    let diagnostics = lints::compute(&doc, &stdlib, &None);
    let unknown: Vec<String> = diagnostics
        .into_iter()
        .filter(|d| d.message.contains("unknown name 'helper'"))
        .map(|d| d.message)
        .collect();
    assert!(
        unknown.is_empty(),
        "imported names are in scope: {unknown:?}"
    );
}

#[test]
fn missing_import_is_a_diagnostic() {
    let dir = std::env::temp_dir().join(format!("mcld-multifile-missing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("main.mcl");
    let src = "import nonexistent\nlet x = 1\n";
    std::fs::write(&path, src).unwrap();
    let doc = doc_for_path(&path, src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let diagnostics = lints::compute(&doc, &stdlib, &None);
    assert!(
        diagnostics
            .iter()
            .any(|d| d.message.contains("unresolved import 'nonexistent'")),
        "missing import reported: {:?}",
        diagnostics
            .iter()
            .map(|d| d.message.clone())
            .collect::<Vec<_>>()
    );
    // The hint lists the searched directory.
    assert!(
        diagnostics.iter().any(|d| d.message.contains("searched")),
        "compiler-style hint: {:?}",
        diagnostics
            .iter()
            .map(|d| d.message.clone())
            .collect::<Vec<_>>()
    );
}

#[test]
fn goto_definition_lands_in_imported_file() {
    let (_dir, importer, src) = scratch_pair();
    let doc = doc_for_path(&importer, &src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    let byte = src.find("helper(1)").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let loc = goto::goto_definition(&stdlib, &doc, pos).expect("cross-file definition");
    assert_eq!(
        loc.uri,
        Url::from_file_path(importer.parent().unwrap().join("lib.mcl")).unwrap()
    );
    // The range must select the `helper` name in lib.mcl.
    let lib_src = std::fs::read_to_string(loc.uri.to_file_path().unwrap()).unwrap();
    let at = loc.range.start.line as usize;
    let line = lib_src.lines().nth(at).unwrap();
    assert!(line.contains("helper"), "definition line: {line:?}");
    assert!(loc.range.end.character - loc.range.start.character >= 6);
}

#[test]
fn goto_references_include_imported_file() {
    let (_dir, importer, src) = scratch_pair();
    let doc = doc_for_path(&importer, &src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    // References on the *library's* own use of `unit` (inside lib.mcl) are
    // about lib.mcl's bindings — covered there. Here: references on the
    // importer's top-level binding reported across files is exercised via
    // goto on `helper` in the import.
    let byte = src.find("helper(1)").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let locs = goto::goto_references(&stdlib, &doc, pos);
    assert!(locs.len() >= 2, "definition + use: {locs:?}");
    assert!(
        locs.iter().any(|l| l.uri.path().ends_with("lib.mcl")),
        "definition in lib.mcl: {locs:?}"
    );
    assert!(
        locs.iter().any(|l| l.uri == doc.url),
        "use in the importer: {locs:?}"
    );
}

#[test]
fn exports_top_level_binding_references_reach_importing_files() {
    // `lib.mcl` uses `unit`; main.mcl imports lib and uses `unit` too.
    // References on main's `unit` binding include the use inside lib.mcl
    // (shallow, name-based cross-file references).
    let (_dir, importer, src) = scratch_pair();
    let doc = doc_for_path(&importer, &src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = doc.text();
    // `unit` is imported from lib.mcl: references on its use here include
    // the definition and uses in lib.mcl.
    let byte = src.find("unit +").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let locs = goto::goto_references(&stdlib, &doc, pos);
    // `unit` comes from lib.mcl: its definition and lib-internal uses.
    assert!(
        locs.iter().any(|l| l.uri.path().ends_with("lib.mcl")),
        "definition/uses in lib.mcl: {locs:?}"
    );
    assert!(
        locs.iter().any(|l| l.uri == doc.url),
        "this file's use: {locs:?}"
    );
}

// ---------------------------------------------------------------------------
// Workspace index
// ---------------------------------------------------------------------------

#[test]
fn workspace_index_scans_and_invalidates() {
    let dir = std::env::temp_dir().join(format!("mcld-ws-index-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(fixture("lib.mcl"), dir.join("lib.mcl")).unwrap();
    std::fs::create_dir_all(dir.join("target")).unwrap();
    std::fs::write(dir.join("target/ignored.mcl"), "let junk = 1").unwrap();

    let index = mcld::workspace::WorkspaceIndex::new();
    index.set_roots(vec![dir.clone()]);
    index.scan();
    let entries = index.entries();
    let paths: Vec<&PathBuf> = entries.iter().map(|(p, _)| p).collect();
    assert_eq!(paths.len(), 1, "only lib.mcl is indexed: {paths:?}");
    assert!(
        entries[0].1.source.contains("circle"),
        "indexed source kept"
    );

    // A new file is picked up by invalidation (not a full rescan).
    std::fs::write(dir.join("extra.mcl"), "let extra = 2\n").unwrap();
    index.invalidate(&[dir.join("extra.mcl")]);
    let entries = index.entries();
    assert_eq!(entries.len(), 2, "new file added");

    // Deleting drops it.
    std::fs::remove_file(dir.join("extra.mcl")).unwrap();
    index.invalidate(&[dir.join("extra.mcl")]);
    assert_eq!(index.entries().len(), 1, "deleted file dropped");
}

#[test]
fn workspace_symbols_cover_indexed_files() {
    let dir = std::env::temp_dir().join(format!("mcld-ws-syms-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(fixture("lib.mcl"), dir.join("lib.mcl")).unwrap();

    let index = mcld::workspace::WorkspaceIndex::new();
    index.set_roots(vec![dir.clone()]);
    index.scan();

    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let _docs: Vec<(Url, Document)> = Vec::new();
    let open: Vec<(&Url, &Document)> = Vec::new();
    let symbols =
        mcld::workspace_symbols::build_workspace_symbols("circle", &open, &stdlib, &index);
    assert!(
        symbols
            .iter()
            .any(|s| { s.name.contains("circle") && s.location.uri.path().ends_with("lib.mcl") }),
        "indexed symbol found: {:?}",
        symbols
            .iter()
            .map(|s| (s.name.clone(), s.location.uri.to_string()))
            .collect::<Vec<_>>()
    );

    // Open documents win over the index for the same file (no duplicates).
    let url = Url::from_file_path(dir.join("lib.mcl")).unwrap();
    let src = std::fs::read_to_string(dir.join("lib.mcl")).unwrap();
    let doc = doc_for_path(&dir.join("lib.mcl"), &src);
    let owned = vec![(url.clone(), doc)];
    let open: Vec<(&Url, &Document)> = owned.iter().map(|(u, d)| (u, d)).collect();
    let symbols =
        mcld::workspace_symbols::build_workspace_symbols("circle", &open, &stdlib, &index);
    assert_eq!(
        symbols.iter().filter(|s| s.name.contains("circle")).count(),
        1,
        "open buffer wins over the index"
    );
}

#[test]
fn workspace_references_and_rename_across_importers() {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("mcld-ws-ref-ren-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let lib_path = dir.join("lib.mcl");
    let a_path = dir.join("a.mcl");
    let b_path = dir.join("b.mcl");
    let unrelated_path = dir.join("unrelated.mcl");

    let lib_src = "let helper = |x, y = 1| x + y\nlet local_only = |helper| helper + 1\nlet self_use = helper(2)\n";
    let a_src = "import lib\nlet res_a = helper(10)\nlet shadow = |helper| helper\n";
    let b_src = "import lib\nlet res_b = helper(20, 3)\n";
    let unrelated_src = "let helper = 99\nprint helper\n";

    std::fs::write(&lib_path, lib_src).unwrap();
    std::fs::write(&a_path, a_src).unwrap();
    std::fs::write(&b_path, b_src).unwrap();
    std::fs::write(&unrelated_path, unrelated_src).unwrap();

    let ws = mcld::workspace::WorkspaceIndex::new();
    ws.set_roots(vec![dir.clone()]);
    ws.scan();

    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let lib_doc = doc_for_path(&lib_path, lib_src);
    let a_doc = doc_for_path(&a_path, a_src);

    // References from defining module reach lib.mcl (def + self_use), a.mcl, b.mcl,
    // excluding shadowed lambda args and unrelated.mcl.
    let lib_pos = byte_offset_to_position(&lib_doc.rope, lib_src.find("helper =").unwrap());
    let refs = goto::goto_references_in_workspace(&stdlib, &lib_doc, lib_pos, Some(&ws), &[]);
    let by_file = |suffix: &str| {
        refs.iter()
            .filter(|l| l.uri.path().ends_with(suffix))
            .count()
    };
    assert_eq!(
        by_file("/lib.mcl"),
        2,
        "def + self_use in lib.mcl: {refs:?}"
    );
    assert_eq!(
        by_file("/a.mcl"),
        1,
        "only unshadowed use in a.mcl: {refs:?}"
    );
    assert_eq!(by_file("/b.mcl"), 1, "use in b.mcl: {refs:?}");
    assert_eq!(by_file("/unrelated.mcl"), 0, "unrelated skipped: {refs:?}");

    // References from importer a.mcl reach the exact same set.
    let a_pos = byte_offset_to_position(&a_doc.rope, a_src.find("helper(10)").unwrap());
    let refs_from_a = goto::goto_references_in_workspace(&stdlib, &a_doc, a_pos, Some(&ws), &[]);
    assert_eq!(refs_from_a, refs, "references symmetric from importer");

    // Multi-file rename from importer rewrites lib.mcl, a.mcl, and b.mcl.
    assert!(
        mcld::rename::prepare_rename_in_workspace(&stdlib, &a_doc, a_pos, Some(&ws), &[]).is_some(),
        "imported user-module symbol is renameable"
    );
    let edit =
        mcld::rename::rename_in_workspace(&stdlib, &a_doc, a_pos, "renamed_helper", Some(&ws), &[])
            .expect("multi-file rename edit");
    let changes = edit.changes.unwrap();
    let count_for = |suffix: &str| {
        changes
            .iter()
            .find(|(u, _)| u.path().ends_with(suffix))
            .map(|(_, es)| es.len())
            .unwrap_or(0)
    };
    assert_eq!(count_for("/lib.mcl"), 2);
    assert_eq!(count_for("/a.mcl"), 1);
    assert_eq!(count_for("/b.mcl"), 1);
    assert_eq!(count_for("/unrelated.mcl"), 0);

    // Invalid identifier names rejected.
    assert!(mcld::rename::validate_new_name("").is_err());
    assert!(mcld::rename::validate_new_name("123abc").is_err());
    assert!(mcld::rename::validate_new_name("let").is_err());
    assert!(mcld::rename::validate_new_name("foo-bar").is_err());
    assert!(mcld::rename::validate_new_name("valid_name2").is_ok());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn argument_validation_for_imported_user_module() {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("mcld-user-arg-check-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let lib_path = dir.join("math_helpers.mcl");
    let main_path = dir.join("main.mcl");
    std::fs::write(&lib_path, "let add = |a, b = 1| a + b\n").unwrap();
    let main_src = "import math_helpers\nprint add()\nprint add(1, 2, 3)\n";
    std::fs::write(&main_path, main_src).unwrap();

    let doc = doc_for_path(&main_path, main_src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let diags = lints::compute(&doc, &stdlib, &None);
    assert!(
        diags.iter().any(|d| d
            .message
            .contains("too few arguments: expected at least 1, got 0")),
        "{diags:?}"
    );
    assert!(
        diags.iter().any(|d| d
            .message
            .contains("too many arguments: expected at most 2, got 3")),
        "{diags:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unused_export_used_by_another_module_is_not_reported() {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("mcld-unused-export-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let lib_path = dir.join("lib.mcl");
    let main_path = dir.join("main.mcl");
    let lib_src = "let helper = |x| x\nlet unused_export = 1\n";
    let main_src = "import lib\nprint helper(1)\n";
    std::fs::write(&lib_path, lib_src).unwrap();
    std::fs::write(&main_path, main_src).unwrap();

    let doc = doc_for_path(&lib_path, &lib_src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let diagnostics = lints::compute(&doc, &stdlib, &Some(dir.clone()));
    assert!(
        !diagnostics.iter().any(|d| d.message == "unused 'helper'"),
        "helper is used by main.mcl: {diagnostics:?}"
    );
    assert!(
        diagnostics
            .iter()
            .any(|d| d.message == "unused 'unused_export'"),
        "an export with no caller is still reported: {diagnostics:?}"
    );

    // An open importer counts even when it has no on-disk counterpart.
    std::fs::remove_file(&main_path).unwrap();
    let main_doc = doc_for_path(&main_path, main_src);
    let docs = mcld::state::Docs::default();
    docs.insert(Url::from_file_path(&main_path).unwrap(), main_doc);
    let workspace = mcld::workspace::WorkspaceIndex::new();
    workspace.set_roots(vec![dir.clone()]);
    workspace.scan();
    let open_docs = docs.entries();
    let diagnostics = lints::compute_with_workspace(
        &doc,
        &stdlib,
        &Some(dir.clone()),
        Some(&workspace),
        &open_docs,
    );
    assert!(
        !diagnostics.iter().any(|d| d.message == "unused 'helper'"),
        "open importer use counts: {diagnostics:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn underscore_prefix_quickfix_renames_across_workspace() {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir =
        std::env::temp_dir().join(format!("mcld-underscore-rename-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let lib_path = dir.join("lib.mcl");
    let main_path = dir.join("main.mcl");
    let lib_src = "let _helper = 1\nlet result = _helper\n";
    let main_src = "import lib\nlet local = _helper\n";
    std::fs::write(&lib_path, lib_src).unwrap();
    std::fs::write(&main_path, main_src).unwrap();

    let ws = mcld::workspace::WorkspaceIndex::new();
    ws.set_roots(vec![dir.clone()]);
    ws.scan();
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let lib_doc = doc_for_path(&lib_path, lib_src);
    let main_doc = doc_for_path(&main_path, main_src);
    let lib_url = lib_doc.url.clone();
    let main_url = main_doc.url.clone();
    let borrowed = [(&lib_url, &lib_doc), (&main_url, &main_doc)];
    let diagnostics = lints::compute(&lib_doc, &stdlib, &None);
    let cursor = lib_src.rfind("_helper").unwrap();
    let context = mcld::code_actions::Context {
        diagnostics: &diagnostics,
        only: None,
        cursor_byte: cursor,
    };
    let actions = mcld::code_actions::compute_with_roots_and_workspace(
        &lib_doc,
        &stdlib,
        Some(&context),
        &ws.paths(),
        Some(&ws),
        &borrowed,
    );
    let fix = actions
        .iter()
        .find(|action| action.code == Some("mcld/underscore-prefix-used"))
        .expect("workspace underscore-prefix quickfix");
    assert!(fix.command.is_none());
    let edit = fix
        .workspace_edit
        .as_ref()
        .expect("cross-file workspace edit");
    let changes = edit.changes.as_ref().unwrap();
    assert!(changes.contains_key(&lib_doc.url));
    assert!(changes.contains_key(&main_doc.url));

    fn apply(doc: &Document, source: &str, edit: &async_lsp::lsp_types::WorkspaceEdit) -> String {
        let mut edits: Vec<_> = edit
            .changes
            .as_ref()
            .unwrap()
            .get(&doc.url)
            .into_iter()
            .flatten()
            .map(|edit| {
                (
                    doc.position_to_byte(edit.range.start),
                    doc.position_to_byte(edit.range.end),
                    edit.new_text.clone(),
                )
            })
            .collect();
        edits.sort_by(|a, b| b.0.cmp(&a.0));
        let mut result = source.to_string();
        for (start, end, replacement) in edits {
            result.replace_range(start..end, &replacement);
        }
        result
    }
    assert_eq!(
        apply(&lib_doc, lib_src, edit),
        "let helper = 1\nlet result = helper\n"
    );
    assert_eq!(
        apply(&main_doc, main_src, edit),
        "import lib\nlet local = helper\n"
    );

    let unsafe_src = "import lib\nlet helper = 10\nlet local = _helper\n";
    let unsafe_doc = doc_for_path(&main_path, unsafe_src);
    let unsafe_url = unsafe_doc.url.clone();
    let unsafe_borrowed = [(&lib_url, &lib_doc), (&unsafe_url, &unsafe_doc)];
    let position = byte_offset_to_position(&lib_doc.rope, lib_src.rfind("_helper").unwrap());
    assert!(
        mcld::rename::rename_in_workspace_result(
            &stdlib,
            &lib_doc,
            position,
            "helper",
            Some(&ws),
            &unsafe_borrowed,
        )
        .is_err(),
        "an importer's local helper must not capture the renamed import"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
