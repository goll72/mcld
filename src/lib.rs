//! mcld — Monocurl Language Server.
//!
//! LSP server providing completion, lint-style diagnostics, and hover for
//! Monocurl source files (`.mcl` / `.mcs`), with an embedded stdlib.

pub mod analysis;
pub mod ast;
pub mod ast_build;
pub mod check;
pub mod code_actions;
pub mod code_lens;
pub mod complete;
pub mod cursor;
pub mod directives;
pub mod document;
pub mod document_links;
pub mod document_symbols;
pub mod folding;
pub mod formatting;
pub mod goto;
pub mod highlight;
pub mod hover;
pub mod imports;
pub mod inlay_hints;
pub mod lint_codes;
pub mod lints;
pub mod live;
pub mod parens;
pub mod parse;
pub mod positions;
pub mod rename;
pub mod scope_lints;
pub mod selection_range;
pub mod semantic_lints;
pub mod semantic_tokens;
pub mod semantic_tokens_legend;
pub mod server;
pub mod signature_help;
pub mod state;
pub mod stdlib;
pub mod workspace;
pub mod workspace_symbols;

pub use state::State;
