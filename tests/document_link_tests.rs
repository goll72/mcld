//! Tests for clickable import document links.

use async_lsp::lsp_types::Url;
use mcld::document::Document;
use mcld::document_links::document_links;
use mcld::positions::byte_range_to_lsp;
use mcld::state::State;
use mcld::stdlib::{AsyncStdlibIndex, StdlibIndex};

fn test_dir(name: &str) -> std::path::PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "mcld-document-links-{name}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn links_cover_only_resolved_module_paths() {
    let dir = test_dir("resolved");
    let main = dir.join("main.mcl");
    let utils = dir.join("utils.mcl");
    std::fs::write(&utils, "let add = |x| x\n").unwrap();
    let src = "import std.math\nimport   utils   \nimport missing\n";
    let doc = Document::new(Url::from_file_path(&main).unwrap(), main, src);
    let state = State::new(AsyncStdlibIndex::from_sync(StdlibIndex::build()));

    let links = document_links(&state, &doc);
    assert_eq!(links.len(), 2, "unresolved imports have no link: {links:?}");

    let math_start = src.find("std.math").unwrap();
    assert_eq!(
        links[0].range,
        byte_range_to_lsp(&doc.rope, math_start..math_start + "std.math".len())
    );
    assert!(links[0]
        .target
        .as_ref()
        .is_some_and(|target| target.path().ends_with("math.mcl")));

    let utils_start = src.find("utils").unwrap();
    assert_eq!(
        links[1].range,
        byte_range_to_lsp(&doc.rope, utils_start..utils_start + "utils".len())
    );
    assert_eq!(
        links[1]
            .target
            .as_ref()
            .and_then(|target| target.to_file_path().ok()),
        Some(utils)
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn links_use_workspace_roots_for_user_modules() {
    let dir = test_dir("workspace");
    let src_dir = dir.join("src");
    let lib_dir = dir.join("lib");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&lib_dir).unwrap();
    let main = src_dir.join("main.mcl");
    let module = lib_dir.join("utils.mcl");
    std::fs::write(&module, "let add = |x| x\n").unwrap();
    let src = "import lib.utils\n";
    let doc = Document::new(Url::from_file_path(&main).unwrap(), main, src);
    let state = State::new(AsyncStdlibIndex::from_sync(StdlibIndex::build()));
    state.workspace.set_roots(vec![dir.clone()]);

    let links = document_links(&state, &doc);
    assert_eq!(links.len(), 1);
    assert_eq!(
        links[0]
            .target
            .as_ref()
            .and_then(|target| target.to_file_path().ok()),
        Some(module)
    );

    let _ = std::fs::remove_dir_all(dir);
}
