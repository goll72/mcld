# mcld — Monocurl Language Server

`mcld` is a language server for Monocurl (`.mcl` / `.mcs`), implemented in
Rust on [async-lsp](https://github.com/oxalica/async-lsp) with a
tree-sitter grammar and an embedded copy of the Monocurl standard library.

## Usage

```sh
# LSP server over stdio (what editors launch)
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

## Environment variables

| Variable | Meaning |
|---|---|
| `RUST_LOG` | log filter (`error`, `warn`, `info`, `debug`, `trace`; default `info`) |
| `MCLD_LOG_FILE` | append logs to this file instead of stderr |
| `MONOCURL_ASSETS_DIR` | path to a Monocurl checkout's `assets` directory: stdlib locations then point at the real files (preferred over the embedded copies) |
| `MCLD_STDLIB_DIR` | where the embedded stdlib is materialized (default `$XDG_RUNTIME_DIR/mcld-stdlib-<uid>` or `$TMPDIR/mcld-stdlib-<uid>`) |

## Imports

Monocurl imports resolve like the reference compiler: relative to the
importing file's directory first (`foo.bar` → `foo/bar.mcl`, `.mcs` also
accepted), then the stdlib assets directory. User modules are first-class:
their exported names are in scope, goto/references cross file boundaries,
and workspace symbols include them.

## Development

```sh
cargo test            # unit + integration tests (drives the real binary over stdio)
cargo check --all-targets   # zero warnings
cargo fmt --check
```

The workspace scan (`workspace/didChangeWatchedFiles`) keeps an index of
`*.mcl` / `*.mcs` files under the opened folders (skipping `target/`,
`.git/`, hidden dirs; capped at 2000 files / 2 MB each).