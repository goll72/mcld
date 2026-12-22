# mcld — Monocurl Language Server

`mcld` is a language server for Monocurl, supporting Monocurl scene (`.mcs`) and
Monocurl library (`.mcl`) files, implemented in Rust on [async-lsp](https://github.com/oxalica/async-lsp),
using a [tree-sitter grammar](https://github.com/goll72/tree-sitter-monocurl)
for incremental parsing and an embedded copy of the Monocurl standard library.

## Usage

```sh
# LSP server over stdio (for editor usage)
mcld

# one-shot parse + lint check of a file
mcld check path/to/file.mcl
```

## Features

| Capability | Notes |
|---|---|
| Diagnostics | syntax errors, scoped analysis (unknown names, shadowing, lambda captures, `&ref` misuse, assign-to-let, redeclaration, unused bindings, redundant parens, unresolved imports), with `mcld/*` codes, tags and did-you-mean suggestions |
| Completion | scoped locals, every stdlib symbol (auto-inserts the missing `import`), member completion after `.`, keywords, doc-comment snippets (`## [parameters]`, …) |
| Hover | innermost token, `range` always set, stdlib docs included |
| Goto / references | cursor-precise, scope-correct (shadow-safe), stdlib locations point at the real declaration, cross-file navigation for imported user modules |
| Signature help | innermost call, parameter label offsets into the label string |
| Semantic tokens | full + range; keywords/punctuation/comments from the CST, identifiers classified via analysis + stdlib, UTF-16 columns |
| Rename / highlight / folding / selection range | scope-correct occurrence sets |
| Document + workspace symbols | workspace symbols scan the indexed workspace files |
| Code actions | quickfixes keyed to diagnostics (`unused` → `_`, redundant parens, `var` → `let`, …) |
| Incremental sync | real tree-sitter incremental reparse, nested AST cache, one analysis per keystroke |
| Live bridge | discovers the running Monocurl app over its local JSON-RPC socket, forwards open/edited buffers for live previews, and merges app compile/runtime diagnostics and inline `print` output into `publishDiagnostics`; reconnects across app restarts |

## Environment variables

| Variable | Meaning |
|---|---|
| `RUST_LOG` | log filter (`error`, `warn`, `info`, `debug`, `trace`; default `info`) |
| `MCLD_LOG_FILE` | append logs to this file instead of stderr |
| `MONOCURL_ASSETS_DIR` | path to a Monocurl checkout's `assets` directory: stdlib locations then point at the real files (preferred over the embedded copies) |
| `MCLD_STDLIB_DIR` | where the embedded stdlib is materialized (default `$XDG_RUNTIME_DIR/mcld-stdlib-<uid>` or `$TMPDIR/mcld-stdlib-<uid>`) |
| `MONOCURL_LIVE` | set to `0` to disable connecting to the Monocurl desktop app's live bridge |
| `MONOCURL_LIVE_DIR` | directory containing the app's discovery files (must match the value the app was started with) |

## Imports

Monocurl imports resolve like the reference compiler: relative to the
importing file's directory first (`foo.bar` → `foo/bar.mcl`, `.mcs` also
accepted), then the stdlib assets directory. User modules are first-class:
their exported names are in scope, goto/references cross file boundaries,
and workspace symbols include them.

## Development

```sh
cargo test            # unit + integration tests (drives the real binary over stdio)
cargo check --all-targets
cargo fmt --check
```

The workspace scan (`workspace/didChangeWatchedFiles`) keeps an index of
`*.mcl` / `*.mcs` files under the opened folders (skipping `target/`,
`.git/`, hidden dirs; capped at 2000 files / 2 MB each).
