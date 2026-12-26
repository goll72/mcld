# Builtin lint reference

`mcld` reports syntax errors separately from its semantic lints. The codes below
are the builtin lints accepted by `suppress(...)`; see
[Directives](directives.md#suppress) for how to suppress them.

Severity and tags are attached to individual diagnostics by the LSP. In
particular, unused-code and redundant-parentheses diagnostics can be hints and
may carry the `UNNECESSARY` tag.

## Calls, arguments, and references

| Code | What it checks |
| --- | --- |
| `mcld/arg-count` | Call arity: too many or too few arguments, and required parameters left unfilled by labeled arguments. |
| `mcld/arg-duplicate` | Duplicate parameter labels or duplicate alias labels in a call. Unknown labels can be valid aliases; they are not inherently errors. |
| `mcld/arg-order` | Required lambda or operator parameters appearing after parameters with default values. |
| `mcld/duplicate-argument` | Duplicate bindings in one lambda or operator argument list (warning). The later binding shadows the earlier one; repeated `_` discard parameters are allowed. |
| `mcld/ref-syntax` | Reference (`&`) usage and reference-argument alignment, including explicit references or lists of references where required. |
| `mcld/unknown-attribute` | Attribute accesses that are not present in a known set of labeled arguments or attributes. |

## Bindings, names, and imports

| Code | What it checks |
| --- | --- |
| `mcld/assign-let` | Assignments to immutable `let` bindings. |
| `mcld/assign-target` | Assignment targets that are not valid, assignable expressions. |
| `mcld/lambda-capture` | Captures of mutable bindings (`var`, `param`, `mesh`, or reference arguments), since lambdas must be pure functions. |
| `mcld/redeclaration` | Redeclaration of a binding in the same scope. Nested shadowing is a separate rule. |
| `mcld/shadow-param` | Invalid shadowing involving `param` variables. |
| `mcld/unknown-name` | Identifiers that cannot be resolved; suggestions are included when a close match is available. |
| `mcld/unresolved-import` | Imports whose modules cannot be resolved relative to the file or in the stdlib assets directory. |
| `mcld/underscore-prefix-used` | References to other local bindings whose names begin with `_` (informational). The quickfix automatically removes the leading underscores from the definition and all resolved references, including workspace imports; it is withheld when that would capture another binding. |
| `mcld/underscore-used` | References to a local binding named exactly `_` (warning). The quickfix is a `mcld/rename` command carrying the document and resolved use position for clients that implement a rename workflow. |
| `mcld/unused` | Bindings that are never used, including unused lambda arguments. Names beginning with `_` are ignored by this lint, and exported bindings used by other workspace modules are retained. |
| `mcld/unused-import` | Explicit imports that contribute no used exported symbol. |

The exact `_` rename command is intentionally command-only: it does not guess a
replacement identifier. Clients without support for that command can still use
their normal rename operation at the diagnostic's resolved reference. Manual
and automatic renames both reject proposals that would change which binding an
existing use resolves to.

## Monocurl semantics

| Code | What it checks |
| --- | --- |
| `mcld/constant-condition` | Constant conditions and invalid condition types in `if` and `while` conditions. A deliberate `while (1)` loop-until-break pattern is allowed. |
| `mcld/default-lvalue-ref` | Free lvalue (`&`) references in lambda default arguments. |
| `mcld/destructuring` | Unsupported nested destructuring patterns and list-arity mismatches in bindings, loops, and destructuring assignments. |
| `mcld/duplicate-pattern` | A binding name occurring more than once in one destructuring pattern. |
| `mcld/expression-unused` | Expression statements whose values have no effect. |
| `mcld/parallel-leader` | Parallel animation branches that animate the same leader. |
| `mcld/param-context` | `param` declarations in user library (`.mcl`) files, where they are not allowed. |
| `mcld/play-context` | `play` used outside a slide or animation block. |
| `mcld/stateful-placement` | Stateful values used outside a function or operator call assigned to a mesh. |
| `mcld/stateful-reference` | Stateful (`$name`) references that do not target a `param` variable. |
| `mcld/stateful-return` | Stateful values returned from lambdas, blocks, or `return` statements. |
| `mcld/stateful-storage` | Stateful values assigned to storage other than meshes. |
| `mcld/unreachable` | Statements that cannot be reached after `return`, `break`, or `continue`. |

## Formatting and library checks

| Code | What it checks |
| --- | --- |
| `mcld/line-too-long` | Physical lines longer than 120 Unicode scalar values, excluding line endings and including indentation. Embedded stdlib documents are exempt. |
| `mcld/redundant-parens` | Parentheses that do not affect expression grouping. |
| `mcld/slide-in-library` | Slide sections in library (`.mcl`) files, which are ignored. |

## Non-suppressible diagnostics

Syntax errors are reported with source `mcld-syntax` and do not have a
suppressible `mcld/*` lint code. Directive configuration problems use the
`mcld/directive-*` codes documented in [Directives](directives.md#diagnostics);
they are intentionally not suppressible by `suppress(...)`.
