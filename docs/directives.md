# Directives

`mcld` understands directive-shaped comments without requiring new Monocurl
grammar constructs. Directives are single-line comments and must occupy a whole
line. They provide editor-specific formatting and diagnostic behavior; they are
not Monocurl runtime syntax.

## Forms and targets

| Form | Target | Placement rules |
| --- | --- | --- |
| `#[name]` | The next item | The item must follow without a blank line. |
| `##[name]` | The next item | Doc-comment-style spelling for the same next-item target. It does not target the parent item. |
| `#![name]` | The enclosing item, or the file at top level | The directive must be leading in its scope. |

A next-item directive can be followed by other comments without a blank line.
It can also target an element of a list, map, or argument list; the target is
that element rather than the enclosing delimiter node. A blank line ends the
attachment: the directive is then unattached and has no effect. A next-item
directive at end of file is also unattached. Inner (`#![...]`) directives must
be leading in their scope; misplaced inner directives are diagnosed and have no
effect.

Malformed, unknown, or misplaced directives produce diagnostics and are inert.
See [Diagnostics](#diagnostics) below.

## `suppress(...)`

`suppress` hides matching builtin lint diagnostics in its target item or scope.
It takes one or more string literals containing exact diagnostic codes, for
example:

```mcl
#[suppress("mcld/unused")]
let x = 1
let y = 2
```

Only `x` is targeted by the directive; the unused `y` binding is still
reported. Multiple codes are comma-separated:

```mcl
#[suppress("mcld/unused", "mcld/expression-unused")]
let f = |x| {
    let y = 1
    x
}
```

Use the `#![...]` form for a file or enclosing scope:

```mcl
#![suppress("mcld/unused")]
let x = 1
let y = 2
```

Arguments must be strings and must name codes from the
[builtin lint reference](lints.md). At least one argument is required. Unknown
codes, non-string arguments, missing arguments, malformed argument lists, and
trailing commas produce `mcld/directive-args`.

Suppression applies to ordinary diagnostics whose ranges are inside the
target. It does not suppress syntax errors or directive configuration
diagnostics, so a malformed `suppress` directive cannot hide its own error.

## `fmt::skip`

`fmt::skip` leaves the targeted item unchanged by the formatter. It takes no
arguments:

```mcl
#[fmt::skip]
let   x=1+2
let y = 3 + 4
```

The first binding retains its original formatting, while the second is
formatted normally. The `#![fmt::skip]` form can target an enclosing item or the
file at top level. Like other directives, it must be attached and valid to have
an effect.

## Diagnostics

Directive configuration diagnostics are warnings with these stable codes:

| Code | Meaning |
| --- | --- |
| `mcld/directive-unknown` | The directive name is not a builtin directive. |
| `mcld/directive-args` | Arguments are missing, malformed, have the wrong type or count, contain an unknown lint code, or have invalid syntax such as a trailing comma. |
| `mcld/directive-placement` | A directive does not occupy a whole line, an inner directive is not leading in its scope, or an inner directive has no enclosing item. |
| `mcld/directive-unattached` | A next-item directive has no following item, including when a blank line separates it from the item or it appears at end of file. |

These diagnostics are deliberately not suppressible by `suppress(...)`.

## Editor integration

Directive names and lint codes have completion support. Semantic tokens
highlight directive punctuation and string arguments, and hover explains a
builtin directive or the lint code in a `suppress(...)` argument.
