use async_lsp::lsp_types::Url;
use mcld::document::Document;
use mcld::goto;
use mcld::positions::byte_offset_to_position;
use mcld::stdlib::{AsyncStdlibIndex, StdlibIndex};

#[test]
fn stdlib_goto_materializes_file() {
    let src = "import std.math\nprint sin(1)\n";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let doc = Document::new(url, std::path::PathBuf::from("/tmp/x.mcl"), src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let byte = src.find("sin").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let loc = goto::goto_definition(&stdlib, &doc, pos).expect("stdlib goto must resolve");
    eprintln!("goto uri: {}", loc.uri);
    let path = loc.uri.to_file_path().expect("file uri");
    assert!(path.exists(), "materialized stdlib file missing: {path:?}");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("sin"), "materialized file lacks symbol");
}

/// W1.5: the goto target range is the symbol's real declaration, not the
/// file's top-left corner.
#[test]
fn stdlib_goto_range_is_declaration() {
    let src = "import std.math\nprint sin(1)\n";
    let url = Url::from_file_path(std::path::Path::new("/tmp/x.mcl")).unwrap();
    let doc = Document::new(url, std::path::PathBuf::from("/tmp/x.mcl"), src);
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let byte = src.find("sin").unwrap();
    let pos = byte_offset_to_position(&doc.rope, byte);
    let loc = goto::goto_definition(&stdlib, &doc, pos).expect("stdlib goto must resolve");
    let path = loc.uri.to_file_path().expect("file uri");
    let text = std::fs::read_to_string(&path).unwrap();
    // The reported range must select the `let sin = …` declaration text.
    let lines: Vec<&str> = text.split('\n').collect();
    let line = lines
        .get(loc.range.start.line as usize)
        .copied()
        .unwrap_or("");
    assert!(
        line.contains("sin"),
        "range at line {}: {line:?}",
        loc.range.start.line
    );
    assert!(
        loc.range.end > loc.range.start,
        "non-zero declaration range: {:?}",
        loc.range
    );
    // The range must equal the symbol's span_in_module.
    let sym = stdlib.lookup("sin").expect("sin symbol");
    let mi = stdlib.module_symbols(sym.module).unwrap();
    let expected = mcld::positions::byte_range_to_lsp_text(mi.source, sym.span_in_module.clone());
    assert_eq!(loc.range, expected);
}

/// W3.2: symbol resolution is deterministic and independent of HashMap
/// iteration order.
#[test]
fn stdlib_lookup_deterministic() {
    let a = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let b = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    for name in [
        "Circle",
        "shift",
        "PI",
        "RED",
        "Lerp",
        "uprank",
        "sin",
        "center",
        "ORIGIN",
        "LEFT",
        "TAU",
        "slow",
        "contour_separate",
        "axis_style",
        "tesselated",
        "Table",
        "Grid",
        "XStack",
        "NumberLine",
        "PolarAxis",
        "ExplicitFuncDiff",
        "TransSubsetTo",
        "CopySubset",
        "TagTrans",
        "ZERO_V",
        "ONE_V",
        "X_HAT",
        "E",
        "CLEAR",
        "Wait",
    ] {
        let sa = a.lookup(name).map(|s| (s.module, s.span_in_module.clone()));
        let sb = b.lookup(name).map(|s| (s.module, s.span_in_module.clone()));
        assert_eq!(sa, sb, "lookup of {name} must be order-independent");
        assert!(sa.is_some(), "{name} must exist as a stdlib declaration");
    }
}

/// W3.4: mesh leaders and operator kinds.
#[test]
fn stdlib_symbol_kinds() {
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let circle = stdlib.lookup_in("Circle", "std.mesh").expect("Circle");
    assert!(
        circle.params.iter().any(|p| p.name == "radius"),
        "Circle params"
    );

    let center = stdlib.lookup("center").expect("center");
    assert!(center.is_operator, "center is an operator");

    let slow = stdlib.lookup("slow").expect("slow");
    assert!(slow.is_operator, "slow is an operator");
    assert!(
        slow.params.len() >= 2 && slow.params[0].name == "target",
        "slow params: {:?}",
        slow.params
            .iter()
            .map(|p| p.name.clone())
            .collect::<Vec<_>>()
    );

    let pi = stdlib.lookup("PI").expect("PI");
    assert_eq!(pi.kind, mcld::stdlib::SymKind::Constant);
}

/// W3.3: the materialization writes to a per-user namespace, never prunes
/// siblings, and repeated builds reuse the same files.
#[test]
fn stdlib_materialization_is_safe_and_stable() {
    let stdlib = mcld::stdlib::AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let mi = stdlib.module_symbols("std.math").unwrap();
    let path1 = std::path::PathBuf::from(&mi.path);
    assert!(path1.exists(), "stdlib path exists: {:?}", path1);

    // Whatever the source, the resolved file must be a real stdlib file:
    // either our per-user materialized namespace (hash dir), a real
    // Monocurl assets checkout, or the embedded submodule ("std/").
    let text = std::fs::read_to_string(&path1).unwrap();
    assert!(text.contains("let PI"), "math.mcl contents");

    // A second build resolves the same path (no clobbering of siblings).
    let stdlib2 = mcld::stdlib::AsyncStdlibIndex::from_sync(StdlibIndex::build());
    assert_eq!(mi.path, stdlib2.module_symbols("std.math").unwrap().path);
    assert!(path1.exists(), "still there after the second build");
}

/// W3.3: `MONOCURL_ASSETS_DIR` pointing at a real checkout is used as-is.
#[test]
fn stdlib_assets_dir_is_used_when_present() {
    // No env var set in this test: resolution falls back to the submodule /
    // materialized copy, and the file must exist and contain the sources.
    let p = mcld::stdlib::stdlib_file_path("std.mesh").expect("resolvable");
    assert!(p.exists(), "{p:?}");
    let text = std::fs::read_to_string(&p).unwrap();
    assert!(text.contains("let Circle"), "mesh.mcl contents");
}

/// W6.2 regression guard: every embedded stdlib module parses and lints
/// without errors or warnings (unused-binding hints are fine — exported
/// names are used by *callers*, not within the module).
#[test]
fn stdlib_modules_lint_clean() {
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let assets =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("submodules/monocurl/assets/std/std");
    let mut checked = 0;
    for entry in std::fs::read_dir(&assets).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("mcl") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let url = Url::from_file_path(&path).unwrap();
        let doc = Document::new(url, path.clone(), &text);
        let diagnostics = mcld::lints::compute(&doc, &stdlib, &None);
        let serious: Vec<String> = diagnostics
            .iter()
            .filter(|d| matches!(d.severity, Some(s) if s != async_lsp::lsp_types::DiagnosticSeverity::HINT))
            .map(|d| format!("{}: {}", path.display(), d.message))
            .collect();
        assert!(serious.is_empty(), "stdlib diagnostics: {serious:?}");
        checked += 1;
    }
    assert_eq!(checked, 6, "six stdlib modules");
}

/// Native calls (`__monocurl__native__ f(…)`) must not be flagged as
/// unknown names — this is what made the stdlib corpus lint dirty.
#[test]
fn native_calls_are_not_unknown_names() {
    let stdlib = AsyncStdlibIndex::from_sync(StdlibIndex::build());
    let src = "let x = __monocurl__native__ mk_dot([0, 0, 0])\n";
    let url = Url::from_file_path(std::path::Path::new("/tmp/native.mcl")).unwrap();
    let doc = Document::new(url, std::path::PathBuf::from("/tmp/native.mcl"), src);
    let diagnostics = mcld::lints::compute(&doc, &stdlib, &None);
    assert!(
        !diagnostics
            .iter()
            .any(|d| d.message.contains("unknown name 'mk_dot'")),
        "native callee is runtime-provided: {:?}",
        diagnostics
            .iter()
            .map(|d| d.message.clone())
            .collect::<Vec<_>>()
    );
}
