use mcld::server::Backend;
use mcld::stdlib::{AsyncStdlibIndex, StdlibIndex};
use ropey::Rope;

#[tokio::test]
async fn stdlib_index_and_positions() {
    // M2: stdlib index builds with all six modules and known symbols.
    let index = StdlibIndex::build();
    assert_eq!(index.modules.len(), 6);
    for m in [
        "std.anim",
        "std.color",
        "std.math",
        "std.mesh",
        "std.scene",
        "std.util",
    ] {
        assert!(index.modules.contains_key(m), "module {m} missing");
    }
    let math = index.modules.get("std.math").unwrap();
    assert!(math.symbols.iter().any(|s| s.name == "PI"));
    assert!(math.symbols.iter().any(|s| s.name == "E"));

    // M1: position conversions round-trip for ASCII text.
    let text = "let x = 1\n";
    let rope = Rope::from_str(text);
    let pos = mcld::positions::byte_offset_to_position(&rope, 4); // the 'x'
    assert_eq!(pos.line, 0);
    assert_eq!(pos.character, 4);
    assert_eq!(mcld::positions::position_to_byte(&rope, pos), 4);
}

#[tokio::test]
async fn mainloop_constructs() {
    // M1/M3: the Backend + Router + Lifecycle wiring must construct without
    // panicking (the full stdio handshake is exercised by the Python smoke
    // test / editors).
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let (_server_io, _client_io) = tokio::io::duplex(1024);
    let (_mainloop, _client_socket) = async_lsp::MainLoop::new_server(move |client| {
        let backend = Backend::new(stdlib, client);

        async_lsp::router::Router::from_language_server(backend)
    });
}
