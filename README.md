# mcld

mcld is a language server for Monocurl scene (`.mcs`) and library (`.mcl`)
files. It is built in Rust on [async-lsp](https://github.com/oxalica/async-lsp),
uses a [tree-sitter grammar](https://github.com/goll72/tree-sitter-monocurl) for
incremental parsing, and embeds a copy of the Monocurl standard library.

## Usage

```sh
# LSP server over stdio (for editors)
mcld

# Parse a file for syntax errors, check and report lints
mcld check path/to/file.mcl

# Format a file in-place to follow existing Monocurl conventions
mcld fmt -i path/to/file.mcl
```

## Features

### Language Intelligence

- **Diagnostics** — incremental syntax errors and `mcld/*` semantic lints with
  tags and did-you-mean suggestions (see [Diagnostics](#diagnostics) below).
- **Completion** — scoped locals, stdlib symbols (auto-inserts missing
  `import`), member completion after `.`, keywords, and doc-comment snippets
  (`## [parameters]`, …).
- **Hover** — innermost token with exact ranges and rendered stdlib docs.
- **Signature help** — innermost call with parameter label offsets.
- **Inlay hints** — parameter-name hints for unlabeled positional arguments
  (prefixing reference parameters with `&`), skipping already-labeled and
  matching-name arguments.
- **Semantic tokens** — full and range highlighting from the CST plus analysis
  and stdlib classification, with UTF-16 columns.

### Navigation & Refactoring

- **Go to definition & references** — scope-correct and shadow-safe; stdlib
  locations point to real declarations, and references span defining modules,
  open buffers, and importing workspace files.
- **Rename** — `prepareRename` and multi-file rename for exported user-module
  symbols, identifier/keyword validation, and `&`/`$` sigil preservation.
- **Code actions** — quickfixes (unused bindings → `_`, redundant parens,
  `var` → `let`, add missing stdlib/user imports, remove unused imports) plus
  `source.organizeImports`.
- **Symbols & structure** — document symbols, workspace symbols, document
  highlight, folding ranges, and selection ranges.

### Workspace & Sync

- **Incremental sync** — tree-sitter incremental reparse, nested AST reuse
  cache, and one cached analysis per edit.
- **File watching & events** — handles `didChangeWatchedFiles` (with dynamic
  registration for `**/*.mcl` and `**/*.mcs`), `didCreateFiles`,
  `didRenameFiles`, and `didDeleteFiles` to invalidate module caches and
  refresh open-document diagnostics.

### Live Bridge

mcld discovers a running Monocurl desktop app over its local JSON-RPC socket,
syncs open/edited buffers for live previews, merges app compile/runtime
diagnostics and `print` transcript entries into `publishDiagnostics`,
reconnects across app restarts, exposes `workspace/executeCommand` actions, and
tracks document/playback notifications. See
[docs/live-bridge.md](docs/live-bridge.md).

## Diagnostics

All diagnostics emit stable `mcld/*` codes and use LSP tags (e.g.
`UNNECESSARY`) where appropriate. See the [builtin lint reference](docs/lints.md)
for every suppressible code and the [directive reference](docs/directives.md)
for directive syntax, placement, and examples.

- **Syntax & placement** — parse errors with explanations for restricted
  constructs, misplaced imports, and `play` context.
- **Names & scope** — unknown names (with suggestions), redeclarations,
  parameter shadowing, immutable lambda captures, unused bindings, and unused
  or unresolved imports.
- **Calls & references** — argument count and missing required arguments,
  duplicate parameter/alias labels, `&ref` usage and reference alignment, and
  required-before-default lambda ordering. (Unknown call labels are valid
  aliases in Monocurl and are intentionally not flagged.)
- **Monocurl semantics** — assign-to-`let` and unassignable targets, stateful
  `$param` placement/storage/return rules, destructuring restrictions and
  literal-list arity, parallel animation leader conflicts, unreachable
  statements, and redundant parentheses.

## Imports

Monocurl imports resolve relative to the importing file's directory first
(`foo.bar` → `foo/bar.mcl`, `.mcs` also accepted), then the stdlib assets
directory. User modules are first-class: exported names enter scope, call-site
checks and inlay hints inspect their signatures, goto/references/rename cross
file boundaries, and workspace symbols include them.

## Environment Variables

| Variable | Meaning |
|---|---|
| `RUST_LOG` | Log filter (`error`, `warn`, `info`, `debug`, `trace`; default `info`) |
| `MCLD_LOG_FILE` | Append logs to this file instead of stderr |
| `MONOCURL_ASSETS_DIR` | Path to a Monocurl checkout's `assets` directory (preferred over embedded stdlib copies) |
| `MCLD_STDLIB_DIR` | Directory where the embedded stdlib is materialized (default `$XDG_RUNTIME_DIR/mcld-stdlib-<uid>` or `$TMPDIR/mcld-stdlib-<uid>`) |
| `MONOCURL_LIVE` | Set to `0` to disable connecting to the Monocurl desktop app's live bridge |
| `MONOCURL_LIVE_DIR` | Directory containing the app's discovery files (must match the app) |
| `MCLD_REAL_LIVE` | Set to `1` to opt in to the real live-bridge integration tests |
| `MONOCURL_BIN` | Monocurl executable for those tests (default `monocurl`) |

## Development

```sh
# unit, integration, regression tests
cargo test
cargo check --all-targets
cargo fmt --check
```

The real live-bridge integration tests are opt-in because they launch a desktop
Monocurl app and need a working graphical display. They use the `monocurl live`
CLI against a dedicated app and temporary live/config/data/state directories:

```sh
MCLD_REAL_LIVE=1 cargo test --test real_live_bridge -- --ignored --test-threads=1
```

Set `MONOCURL_BIN` to use a particular executable (the default is `monocurl`):

```sh
MCLD_REAL_LIVE=1 MONOCURL_BIN=/path/to/monocurl \
  cargo test --test real_live_bridge -- --ignored --test-threads=1
```

These tests remain `#[ignore]`d during ordinary `cargo test`; the serial flag is
required because each test starts its own app instance. See
[docs/live-bridge.md](docs/live-bridge.md#real-live-bridge-integration-tests)
for the scenarios covered.

The workspace index scans `*.mcl` / `*.mcs` files under opened folders
(skipping `target/`, `.git/`, `node_modules/`, `submodules/`, and hidden dirs;
capped at 2000 files / 2 MB each). Files are parsed lazily and share the module
cache with import resolution.
