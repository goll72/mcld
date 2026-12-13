//! Shared semantic tokens legend definition.
//!
//! This module defines the semantic tokens legend in a single place so that
//! both the server capabilities (server.rs) and the token builder (semantic_tokens.rs)
//! can reference the same legend order.

use async_lsp::lsp_types::{SemanticTokenModifier, SemanticTokenType};

/// The standard semantic token types in legend order.
/// This must match the legend defined in server.rs capabilities.
pub const TOKEN_TYPES: &[SemanticTokenType] = &[
    SemanticTokenType::NAMESPACE,
    SemanticTokenType::TYPE,
    SemanticTokenType::CLASS,
    SemanticTokenType::ENUM,
    SemanticTokenType::INTERFACE,
    SemanticTokenType::STRUCT,
    SemanticTokenType::TYPE_PARAMETER,
    SemanticTokenType::PARAMETER,
    SemanticTokenType::VARIABLE,
    SemanticTokenType::PROPERTY,
    SemanticTokenType::ENUM_MEMBER,
    SemanticTokenType::EVENT,
    SemanticTokenType::FUNCTION,
    SemanticTokenType::METHOD,
    SemanticTokenType::MACRO,
    SemanticTokenType::KEYWORD,
    SemanticTokenType::MODIFIER,
    SemanticTokenType::COMMENT,
    SemanticTokenType::STRING,
    SemanticTokenType::NUMBER,
    SemanticTokenType::REGEXP,
    SemanticTokenType::OPERATOR,
    SemanticTokenType::DECORATOR,
];

/// The standard token modifiers in legend order.
pub const TOKEN_MODIFIERS: &[SemanticTokenModifier] = &[
    SemanticTokenModifier::DECLARATION,
    SemanticTokenModifier::DEFINITION,
    SemanticTokenModifier::READONLY,
    SemanticTokenModifier::STATIC,
    SemanticTokenModifier::DEPRECATED,
    SemanticTokenModifier::ABSTRACT,
    SemanticTokenModifier::ASYNC,
    SemanticTokenModifier::MODIFICATION,
    SemanticTokenModifier::DOCUMENTATION,
    SemanticTokenModifier::DEFAULT_LIBRARY,
];

/// Get the index of a token type in the legend.
/// Returns 0 if not found (defaulting to first type).
pub fn token_type_index(token_type: &async_lsp::lsp_types::SemanticTokenType) -> u32 {
    TOKEN_TYPES
        .iter()
        .position(|t| *t == *token_type)
        .map(|i| i as u32)
        .unwrap_or(0)
}

/// Get the index of a token modifier in the legend (bitset position).
/// Returns 0 if not found.
pub fn modifier_index(modifier: &async_lsp::lsp_types::SemanticTokenModifier) -> u32 {
    TOKEN_MODIFIERS
        .iter()
        .position(|m| *m == *modifier)
        .map(|i| i as u32)
        .unwrap_or(0)
}

/// Named modifier bits used by the token builder. The bit positions match
/// `TOKEN_MODIFIERS` above; `modifier_indices_match` in the tests asserts
/// they stay in sync.
pub mod modifiers {
    pub const DECLARATION: u32 = 1 << 0;
    pub const DEFINITION: u32 = 1 << 1;
    pub const READONLY: u32 = 1 << 2;
    pub const STATIC: u32 = 1 << 3;
    pub const MODIFICATION: u32 = 1 << 7;
    pub const DOCUMENTATION: u32 = 1 << 8;
    pub const DEFAULT_LIBRARY: u32 = 1 << 9;

    pub const DECL: u32 = DECLARATION | DEFINITION;
}

/// Get the legend for use in server capabilities.
pub fn legend() -> async_lsp::lsp_types::SemanticTokensLegend {
    async_lsp::lsp_types::SemanticTokensLegend {
        token_types: TOKEN_TYPES.to_vec(),
        token_modifiers: TOKEN_MODIFIERS.to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifier_indices_match() {
        assert_eq!(modifier_index(&SemanticTokenModifier::DECLARATION), 0);
        assert_eq!(modifier_index(&SemanticTokenModifier::DEFINITION), 1);
        assert_eq!(modifier_index(&SemanticTokenModifier::READONLY), 2);
        assert_eq!(modifier_index(&SemanticTokenModifier::STATIC), 3);
        assert_eq!(modifier_index(&SemanticTokenModifier::MODIFICATION), 7);
        assert_eq!(modifier_index(&SemanticTokenModifier::DOCUMENTATION), 8);
        assert_eq!(modifier_index(&SemanticTokenModifier::DEFAULT_LIBRARY), 9);
        assert_eq!(modifiers::DECLARATION, 1 << 0);
        assert_eq!(modifiers::DEFINITION, 1 << 1);
        assert_eq!(modifiers::READONLY, 1 << 2);
        assert_eq!(modifiers::STATIC, 1 << 3);
        assert_eq!(modifiers::MODIFICATION, 1 << 7);
        assert_eq!(modifiers::DOCUMENTATION, 1 << 8);
        assert_eq!(modifiers::DEFAULT_LIBRARY, 1 << 9);
    }
}
