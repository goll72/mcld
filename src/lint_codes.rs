//! Suppressible diagnostic codes understood by the language server.
//!
//! Keep this list in one place: directive validation and directive completion
//! both use it, so a code cannot be offered for suppression without being a
//! real diagnostic code (and vice versa).  Directive-configuration diagnostics
//! are intentionally excluded: malformed directives must remain visible rather
//! than being able to suppress their own validation errors.

pub const LINT_CODES: &[&str] = &[
    "mcld/arg-count",
    "mcld/arg-duplicate",
    "mcld/arg-order",
    "mcld/assign-let",
    "mcld/assign-target",
    "mcld/constant-condition",
    "mcld/default-lvalue-ref",
    "mcld/destructuring",
    "mcld/duplicate-argument",
    "mcld/duplicate-pattern",
    "mcld/expression-unused",
    "mcld/lambda-capture",
    "mcld/line-too-long",
    "mcld/parallel-leader",
    "mcld/param-context",
    "mcld/play-context",
    "mcld/redeclaration",
    "mcld/redundant-parens",
    "mcld/ref-syntax",
    "mcld/shadow-param",
    "mcld/slide-in-library",
    "mcld/stateful-placement",
    "mcld/stateful-reference",
    "mcld/stateful-return",
    "mcld/stateful-storage",
    "mcld/unknown-attribute",
    "mcld/unknown-name",
    "mcld/unreachable",
    "mcld/unresolved-import",
    "mcld/underscore-prefix-used",
    "mcld/underscore-used",
    "mcld/unused",
    "mcld/unused-import",
];

pub fn is_known(code: &str) -> bool {
    LINT_CODES.contains(&code)
}

/// A short explanation of a builtin, suppressible lint.
///
/// Directive-configuration diagnostics are intentionally not in `LINT_CODES`
/// and therefore do not get suppression documentation here.
pub fn explanation(code: &str) -> Option<&'static str> {
    Some(match code {
        "mcld/arg-count" => "Checks that a call supplies the required number of arguments.",
        "mcld/arg-duplicate" => {
            "Checks that a call does not supply the same parameter or alias more than once."
        }
        "mcld/arg-order" => {
            "Checks that required parameters precede parameters with default values."
        }
        "mcld/assign-let" => "Checks that assignments do not target immutable `let` bindings.",
        "mcld/assign-target" => "Checks that assignment targets are valid, assignable expressions.",
        "mcld/constant-condition" => {
            "Checks constant or invalid condition values in `if` and `while` conditions."
        }
        "mcld/default-lvalue-ref" => "Checks reference (`&`) usage in lambda default arguments.",
        "mcld/destructuring" => "Checks destructuring patterns and literal-list arity.",
        "mcld/duplicate-argument" => {
            "Warns when a lambda or operator argument list binds the same name more than once. The discard binding `_` may be repeated."
        }
        "mcld/duplicate-pattern" => {
            "Warns when a destructuring pattern binds the same name more than once."
        }
        "mcld/expression-unused" => "Warns about expression statements whose values are not used.",
        "mcld/lambda-capture" => {
            "Checks lambda captures, including captures of immutable or stateful values."
        }
        "mcld/line-too-long" => "Warns when a source line exceeds the 120-character limit.",
        "mcld/parallel-leader" => {
            "Checks that parallel animation branches do not animate the same leader."
        }
        "mcld/param-context" => "Checks where `param` declarations are allowed.",
        "mcld/play-context" => "Checks that `play` is used inside a slide or animation block.",
        "mcld/redeclaration" => "Warns when a binding is redeclared in the same scope.",
        "mcld/redundant-parens" => {
            "Suggests removing parentheses that do not affect expression grouping."
        }
        "mcld/ref-syntax" => "Checks reference (`&`) syntax and reference alignment.",
        "mcld/shadow-param" => "Checks invalid shadowing of parameters.",
        "mcld/slide-in-library" => {
            "Warns that slide sections in library (`.mcl`) files are ignored."
        }
        "mcld/stateful-placement" => "Checks where stateful values may be placed.",
        "mcld/stateful-reference" => "Checks references to stateful values.",
        "mcld/stateful-return" => {
            "Checks that lambdas and blocks do not improperly return stateful values."
        }
        "mcld/stateful-storage" => "Checks where stateful values may be stored.",
        "mcld/unknown-attribute" => "Warns about unknown labeled arguments or attributes.",
        "mcld/unknown-name" => "Warns about identifiers that cannot be resolved.",
        "mcld/unreachable" => {
            "Warns about code that cannot be reached after a terminating statement."
        }
        "mcld/unresolved-import" => "Reports imports whose modules cannot be resolved.",
        "mcld/underscore-prefix-used" => {
            "Notes when a binding whose name starts with `_` is referenced; such names are intended to remain unused."
        }
        "mcld/underscore-used" => {
            "Warns when a binding named exactly `_` is referenced. Rename the binding instead of using the discard name."
        }
        "mcld/unused" => "Warns about bindings that are never used.",
        "mcld/unused-import" => "Warns about explicit imports that are never used.",
        _ => return None,
    })
}

/// Markdown documentation shared by suppress hover and completion items.
pub fn markdown(code: &str) -> Option<String> {
    explanation(code).map(|explanation| format!("**{code}**\n\n{explanation}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_suppressible_builtin_lint_has_an_explanation() {
        for code in LINT_CODES {
            assert!(
                explanation(code).is_some(),
                "missing explanation for {code}"
            );
        }
        assert!(explanation("mcld/not-a-lint").is_none());
    }
}
