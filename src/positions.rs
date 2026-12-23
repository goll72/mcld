//! Position conversion between LSP `Position`, rope char offsets, and
//! tree-sitter byte offsets / `Point`s.
//!
//! All internal analysis works in byte offsets / `tree_sitter::Point`.
//! Conversion to and from LSP happens at the boundary and is parameterized by
//! the negotiated position encoding.  The original UTF-16 functions remain as
//! wrappers for embedders and tests; the server uses the `_with_encoding`
//! variants (or the `Document` convenience methods).

use async_lsp::lsp_types::{Position, PositionEncodingKind, Range};
use ropey::Rope;
use std::ops::Range as StdRange;
use tree_sitter::Point;

/// The position encodings understood by mcld.  UTF-16 is the protocol default
/// and is always supported; UTF-8 is selected when the client offers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PositionEncoding {
    Utf8,
    Utf16,
    Utf32,
}

impl Default for PositionEncoding {
    fn default() -> Self {
        Self::Utf16
    }
}

impl PositionEncoding {
    pub fn from_lsp(kind: &PositionEncodingKind) -> Option<Self> {
        match kind.as_str() {
            "utf-8" => Some(Self::Utf8),
            "utf-16" => Some(Self::Utf16),
            "utf-32" => Some(Self::Utf32),
            _ => None,
        }
    }

    pub fn as_lsp(self) -> PositionEncodingKind {
        match self {
            Self::Utf8 => PositionEncodingKind::UTF8,
            Self::Utf16 => PositionEncodingKind::UTF16,
            Self::Utf32 => PositionEncodingKind::UTF32,
        }
    }
}

/// Convert an LSP `Position` to a rope character index using `encoding`.
/// Out-of-range positions are clamped to the document's end.  A column in the
/// middle of a UTF-8 scalar or UTF-16 surrogate pair is clamped to its start.
pub fn position_to_char_with_encoding(
    rope: &Rope,
    pos: Position,
    encoding: PositionEncoding,
) -> usize {
    let last_line = rope.len_lines().saturating_sub(1);
    let line = (pos.line as usize).min(last_line);
    let line_slice = rope.line(line);
    let requested = pos.character as usize;
    let char_offset = match encoding {
        PositionEncoding::Utf16 => {
            let line_len = line_slice.len_utf16_cu();
            line_slice.utf16_cu_to_char(requested.min(line_len))
        }
        PositionEncoding::Utf32 => requested.min(line_slice.chars().count()),
        PositionEncoding::Utf8 => {
            let line_len = line_slice.len_bytes();
            utf8_column_to_char(&line_slice, requested.min(line_len))
        }
    };
    rope.line_to_char(line) + char_offset
}

/// Convert a UTF-8 byte column within one rope line to a char index without
/// slicing at a non-character boundary.
fn utf8_column_to_char(line: &ropey::RopeSlice<'_>, column: usize) -> usize {
    let mut bytes = 0usize;
    let mut chars = 0usize;
    for character in line.chars() {
        if bytes >= column {
            break;
        }
        let next = bytes + character.len_utf8();
        if next > column {
            break;
        }
        bytes = next;
        chars += 1;
    }
    chars
}

/// Convert an LSP `Position` to a rope character index (UTF-16 default).
pub fn position_to_char(rope: &Rope, pos: Position) -> usize {
    position_to_char_with_encoding(rope, pos, PositionEncoding::Utf16)
}

/// Convert an LSP `Position` to a tree-sitter `Point` (row, UTF-8 byte column).
pub fn position_to_point_with_encoding(
    rope: &Rope,
    pos: Position,
    encoding: PositionEncoding,
) -> Point {
    let byte = position_to_byte_with_encoding(rope, pos, encoding);
    let last_line = rope.len_lines().saturating_sub(1);
    let line = (pos.line as usize).min(last_line);
    let line_start_byte = rope.line_to_byte(line);
    let col = byte.saturating_sub(line_start_byte);
    Point {
        row: line,
        column: col,
    }
}

/// Convert an LSP `Position` to a tree-sitter `Point` (UTF-16 default).
pub fn position_to_point(rope: &Rope, pos: Position) -> Point {
    position_to_point_with_encoding(rope, pos, PositionEncoding::Utf16)
}

/// Convert an LSP `Position` to a rope byte offset using `encoding`.
pub fn position_to_byte_with_encoding(
    rope: &Rope,
    pos: Position,
    encoding: PositionEncoding,
) -> usize {
    let char = position_to_char_with_encoding(rope, pos, encoding);
    rope.char_to_byte(char)
}

/// Convert an LSP `Position` to a rope byte offset (UTF-16 default).
pub fn position_to_byte(rope: &Rope, pos: Position) -> usize {
    position_to_byte_with_encoding(rope, pos, PositionEncoding::Utf16)
}

/// Convert a rope character index to an LSP `Position` using `encoding`.
pub fn char_to_position_with_encoding(
    rope: &Rope,
    char: usize,
    encoding: PositionEncoding,
) -> Position {
    let line = rope.char_to_line(char);
    let line_char_start = rope.line_to_char(line);
    let line_slice = rope.line(line);
    let char_in_line = char - line_char_start;
    let character = match encoding {
        PositionEncoding::Utf8 => line_slice.char_to_byte(char_in_line),
        PositionEncoding::Utf16 => line_slice.char_to_utf16_cu(char_in_line),
        PositionEncoding::Utf32 => char_in_line,
    };
    Position {
        line: line as u32,
        character: character as u32,
    }
}

/// Convert a rope character index to an LSP `Position` (UTF-16 default).
pub fn char_to_position(rope: &Rope, char: usize) -> Position {
    char_to_position_with_encoding(rope, char, PositionEncoding::Utf16)
}

/// Convert a tree-sitter byte range to an LSP `Range` using `encoding`.
pub fn byte_range_to_lsp_with_encoding(
    rope: &Rope,
    range: StdRange<usize>,
    encoding: PositionEncoding,
) -> Range {
    Range {
        start: byte_offset_to_position_with_encoding(rope, range.start, encoding),
        end: byte_offset_to_position_with_encoding(rope, range.end, encoding),
    }
}

/// Convert a tree-sitter byte range to an LSP `Range` (UTF-16 default).
pub fn byte_range_to_lsp(rope: &Rope, range: StdRange<usize>) -> Range {
    byte_range_to_lsp_with_encoding(rope, range, PositionEncoding::Utf16)
}

/// Convert a tree-sitter node's range to an LSP `Range` using `encoding`.
pub fn node_range_to_lsp_with_encoding(
    rope: &Rope,
    node: tree_sitter::Node,
    encoding: PositionEncoding,
) -> Range {
    byte_range_to_lsp_with_encoding(rope, node.byte_range(), encoding)
}

/// Convert a tree-sitter node's range to an LSP `Range` (UTF-16 default).
pub fn node_range_to_lsp(rope: &Rope, node: tree_sitter::Node) -> Range {
    node_range_to_lsp_with_encoding(rope, node, PositionEncoding::Utf16)
}

/// Convert a rope byte offset to an LSP `Position` using `encoding`.
pub fn byte_offset_to_position_with_encoding(
    rope: &Rope,
    byte: usize,
    encoding: PositionEncoding,
) -> Position {
    let char = rope.byte_to_char(byte);
    char_to_position_with_encoding(rope, char, encoding)
}

/// Convert a rope byte offset to an LSP `Position` (UTF-16 default).
pub fn byte_offset_to_position(rope: &Rope, byte: usize) -> Position {
    byte_offset_to_position_with_encoding(rope, byte, PositionEncoding::Utf16)
}

/// Convert a byte range to an LSP `Range` using a temporary rope and `encoding`.
pub fn byte_range_to_lsp_text_with_encoding(
    text: &str,
    range: StdRange<usize>,
    encoding: PositionEncoding,
) -> Range {
    byte_range_to_lsp_with_encoding(&Rope::from_str(text), range, encoding)
}

/// Convert a byte range to an LSP `Range` using a temporary rope (UTF-16 default).
pub fn byte_range_to_lsp_text(text: &str, range: StdRange<usize>) -> Range {
    byte_range_to_lsp_text_with_encoding(text, range, PositionEncoding::Utf16)
}

/// Convert a byte offset to an LSP `Position` using a temporary rope and `encoding`.
pub fn byte_offset_to_position_str_with_encoding(
    text: &str,
    byte: usize,
    encoding: PositionEncoding,
) -> Position {
    byte_offset_to_position_with_encoding(&Rope::from_str(text), byte, encoding)
}

/// Convert a byte offset to an LSP `Position` using a temporary rope (UTF-16 default).
pub fn byte_offset_to_position_str(text: &str, byte: usize) -> Position {
    byte_offset_to_position_str_with_encoding(text, byte, PositionEncoding::Utf16)
}
