# Live bridge and editor integration

`mcld` talks to a running Monocurl desktop app over its local live-protocol
v1 socket. The app does the parsing, compiling and running; `mcld` forwards
editor buffers to it and merges the app's compile/runtime diagnostics and
`print` transcript back into LSP diagnostics.

## Discovery and connection

- The server finds the newest running app from the discovery JSON files in the
  platform live directory (or `MONOCURL_LIVE_DIR`), ordered by `(startedAt, pid)`.
- `MONOCURL_LIVE=0` disables the bridge completely, including all live
  commands and cached live state.
- The connection is retried in the background across app restarts. Stale
  discovery files whose port refuses connections are removed. After reconnect,
  open editor documents are re-opened in the app and their latest unsaved text
  is sent with `document/setText`.
- The bridge subscribes to all live topics: `documents`, `diagnostics`,
  `transcript` and `playback`.

## Document and result sync

- `textDocument/didOpen` sends `document/open` with `focus: false`.
- `textDocument/didChange` sends `document/setText` with the full editor
  buffer.
- `textDocument/didClose` sends `document/close` and forgets the tracked editor
  buffer. Closes received while disconnected are replayed after reconnecting, so
  the app cannot retain a stale open tab.
- `diagnostics/changed` and `transcript/changed` are merged into
  `publishDiagnostics` for the matching open editor buffer. Updates whose
  `sync.contentHash` does not match the editor buffer are dropped as stale.
- App diagnostics are published with source `monocurl` and codes `compile` or
  `runtime`. Transcript entries are published as information diagnostics with
  code `transcript`. A transcript entry without a range (for example a `print`
  inside an imported library) is kept and anchored at line 0, character 0.
- `documents/changed` and `playback/changed` update the server's cached view
  of the app; it is available without contacting the app via
  `mcld.live.state` (see below).

## `workspace/executeCommand` commands

The server advertises these commands through `executeCommandProvider`. Each
command forwards to the live protocol and returns the app's result as the LSP
response (or an LSP error with the app's message). A command takes zero or one
argument: a path string, a `file://` URI, or a JSON params object matching the
underlying live-protocol request. `uri` is accepted as an alias for `path` and
`file://` values are converted to filesystem paths.

| Command | Live request | Arguments |
| --- | --- | --- |
| `mcld.live.documents` | `documents/list` | none (or `{}`) |
| `mcld.live.open` | `document/open` | `path` (or path string), optional `focus` |
| `mcld.live.get` | `document/get` | `path`, optional `includeText`, `wait`, `matchDisk`, `timeoutMs` |
| `mcld.live.close` | `document/close` | `path` |
| `mcld.live.play` | `playback/play` | `path` |
| `mcld.live.pause` | `playback/pause` | `path` |
| `mcld.live.seek` | `playback/seek` | `path`, `slide`, optional `time` |
| `mcld.live.capture` | `viewport/capture` | `path`, optional `slide`, `time`, `width`, `height`, `output` |
| `mcld.live.state` | *(local)* | none — returns cached `{ documents, playback }` from notifications |

Examples:

```json
{
  "command": "mcld.live.open",
  "arguments": ["file:///home/me/scene.mcs"]
}
```

```json
{
  "command": "mcld.live.seek",
  "arguments": [{ "path": "/home/me/scene.mcs", "slide": 2 }]
}
```

`mcld.live.open` opens or focuses the file in Monocurl; combine `mcld.live.seek`
with `mcld.live.play` for preview controls. `mcld.live.capture` renders a PNG
of the live buffer (including unsaved text) and returns the app's
`{ output, width, height, transcript }` result.

Error behavior:

- Unknown commands, malformed arguments, or a missing `path` return LSP
  `InvalidParams` (`-32602`).
- If the live bridge is disabled or no app is connected, or the app returns a
  live-protocol error (for example `-32002` path not open or `-32003` wait
  timeout), the LSP request fails with `RequestFailed` (`-32803`) and a message
  containing the underlying app error and code.

## File watching and re-diagnosis

When the client advertises
`workspace.didChangeWatchedFiles.dynamicRegistration`, `mcld` registers
watchers with `client/registerCapability` for `**/*.mcl` and `**/*.mcs`.

On `workspace/didChangeWatchedFiles`, `mcld`:

1. invalidates the workspace index and the cached metadata/parsed AST for the
   changed paths;
2. drops cached import resolution and analyses for open documents;
3. re-lints and republishes diagnostics for open documents, preserving merged
   app diagnostics and transcripts.

This keeps diagnostics for an open importer up to date when an imported module
changes, is created, or is deleted on disk.

## Real live-bridge integration tests

`tests/real_live_bridge.rs` contains opt-in tests that drive the real `monocurl
live` CLI and a dedicated Monocurl desktop app, rather than a mock bridge. The
harness creates a new temporary live directory and isolated config, data and
state directories for each test, launches the app itself, waits for
`live status --pid`, and cleans up the app and temporary directory afterwards.
No externally supplied live directory is needed.

Run them with a desktop-capable Monocurl installation and a working graphical
display:

```sh
MCLD_REAL_LIVE=1 cargo test --test real_live_bridge -- --ignored --test-threads=1
```

`MONOCURL_BIN` can select a specific Monocurl executable; it defaults to
`monocurl`:

```sh
MCLD_REAL_LIVE=1 MONOCURL_BIN=/path/to/monocurl \
  cargo test --test real_live_bridge -- --ignored --test-threads=1
```

The tests are ignored by default and require both `MCLD_REAL_LIVE=1` and the
`--ignored` test flag. Use `--test-threads=1` because the tests launch separate
applications and exercise shared desktop resources. Coverage includes opening
and snapshotting scenes, listing and closing documents, valid and invalid
diagnostics, watch notifications, seeking and transcript output, PNG capture,
and live-protocol error propagation.
