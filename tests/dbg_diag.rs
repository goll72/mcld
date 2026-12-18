//! does replace_all + reparse actually rebuild?

#[test]
fn full_sync_change_rebuilds() {
    let url = async_lsp::lsp_types::Url::parse("file:///tmp/fs.mcl").unwrap();
    let mut doc =
        mcld::document::Document::new(url, std::path::PathBuf::from("/tmp/fs.mcl"), "let x = 1\n");
    doc.replace_all("let x = 2\n");
    doc.reparse();
    let dbg = format!("{:?}", doc.ast);
    assert!(
        dbg.contains("value: 2"),
        "AST must reflect the replacement: {dbg}"
    );
    assert_eq!(doc.text(), "let x = 2\n");
}
