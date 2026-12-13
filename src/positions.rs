//! Position conversion between LSP `Position`, rope char offsets, and
//! tree-sitter byte offsets / `Point`s.
//!
//! All internal analysis works in byte offsets / `tree_sitter::Point`;
//! conversion to LSP `Range` happens only at the boundary.

use async_lsp::lsp_types::{Position, Range};
use ropey::Rope;
use std::ops::Range as StdRange;
use tree_sitter::Point;

/// Convert an LSP `Position` (line/character, utf-16 code units) to a rope
/// character index. Out-of-range positions (buggy editors, stale requests)
/// are clamped to the document's end instead of panicking.
pub fn position_to_char(rope: &Rope, pos: Position) -> usize {
    let last_line = rope.len_lines().saturating_sub(1);
    let line = (pos.line as usize).min(last_line);
    let line_slice = rope.line(line);
    let line_len_utf16 = line_slice.len_utf16_cu();
    let utf16 = (pos.character as usize).min(line_len_utf16);
    let line_char = rope.line_to_char(line);
    let char_offset = line_slice.utf16_cu_to_char(utf16);
    line_char + char_offset
}

/// Convert an LSP `Position` to a tree-sitter `Point` (row, utf-8 column).
pub fn position_to_point(rope: &Rope, pos: Position) -> Point {
    let byte = position_to_byte(rope, pos);
    let last_line = rope.len_lines().saturating_sub(1);
    let line = (pos.line as usize).min(last_line);
    let line_start_byte = rope.line_to_byte(line);
    let col = byte.saturating_sub(line_start_byte);
    Point {
        row: line,
        column: col,
    }
}

/// Convert an LSP `Position` to a rope byte offset.
pub fn position_to_byte(rope: &Rope, pos: Position) -> usize {
    let char = position_to_char(rope, pos);
    rope.char_to_byte(char)
}

/// Convert a rope character index to an LSP `Position`.
pub fn char_to_position(rope: &Rope, char: usize) -> Position {
    let line = rope.char_to_line(char);
    let line_char_start = rope.line_to_char(line);
    let line_slice = rope.line(line);
    let char_in_line = char - line_char_start;
    let character = line_slice.char_to_utf16_cu(char_in_line);
    Position {
        line: line as u32,
        character: character as u32,
    }
}

/// Convert a tree-sitter byte range to an LSP `Range`.
pub fn byte_range_to_lsp(rope: &Rope, range: StdRange<usize>) -> Range {
    Range {
        start: byte_offset_to_position(rope, range.start),
        end: byte_offset_to_position(rope, range.end),
    }
}

/// Convert a tree-sitter node's range to an LSP `Range` (byte-based, correct
/// for utf-8 since rope char<->byte handles multibyte).
pub fn node_range_to_lsp(rope: &Rope, node: tree_sitter::Node) -> Range {
    byte_range_to_lsp(rope, node.byte_range())
}

/// Convert a rope byte offset to an LSP `Position`.
pub fn byte_offset_to_position(rope: &Rope, byte: usize) -> Position {
    let char = rope.byte_to_char(byte);
    char_to_position(rope, char)
}

/// Convert a byte range to an LSP `Range` using a temporary rope.
pub fn byte_range_to_lsp_text(text: &str, range: StdRange<usize>) -> Range {
    let rope = Rope::from_str(text);
    byte_range_to_lsp(&rope, range)
}

/// Convert a byte offset to an LSP `Position` using a temporary rope.
pub fn byte_offset_to_position_str(text: &str, byte: usize) -> Position {
    let rope = Rope::from_str(text);
    byte_offset_to_position(&rope, byte)
}
