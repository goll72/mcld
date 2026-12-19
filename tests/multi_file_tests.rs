//! W5.3: multi-file support — import resolution, cross-file goto and
//! references, workspace indexing.

use async_lsp::lsp_types::Url;
use mcld::document::Document;
use mcld::goto;
use mcld::lints;
use mcld::positions::byte_offset_to_position;
use mcld::stdlib::StdlibIndex;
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
    let stdlib = StdlibIndex::build();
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
    let stdlib = StdlibIndex::build();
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
    let stdlib = StdlibIndex::build();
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
    let stdlib = StdlibIndex::build();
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
    let stdlib = StdlibIndex::build();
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

    let stdlib = StdlibIndex::build();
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
