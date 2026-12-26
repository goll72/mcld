//! Syntax diagnostics for grammar-restricted statements and extra-comment
//! handling in recovered tree-sitter error ranges.

use async_lsp::lsp_types::{Diagnostic, DiagnosticSeverity};
use mcld::parse::{syntax_errors, MonocurlParser};
use ropey::Rope;

fn diagnostics(src: &str) -> Vec<Diagnostic> {
    let mut parser = MonocurlParser::new().unwrap();
    let tree = parser.parse(src, None);
    syntax_errors(&Rope::from_str(src), &tree)
}

fn messages(src: &str) -> Vec<String> {
    diagnostics(src).into_iter().map(|d| d.message).collect()
}

#[test]
fn invalid_placement_messages_explain_the_construct() {
    assert!(
        messages("if (true) {\n  param p = 1\n}\n")
            .iter()
            .any(|m| m == "syntax error: param can only be used in a top-level context"),
        "{:?}",
        messages("if (true) {\n  param p = 1\n}\n")
    );
    assert!(
        messages("return 1\n")
            .iter()
            .any(|m| m == "syntax error: return can only be used inside a lambda or block"),
        "{:?}",
        messages("return 1\n")
    );
    assert!(
        messages("play Set(1)\n")
            .iter()
            .any(|m| m == "syntax error: play can only be used inside a slide or anim block"),
        "{:?}",
        messages("play Set(1)\n")
    );
    assert!(
        messages("break\n")
            .iter()
            .any(|m| m == "syntax error: break can only be used inside a loop"),
        "{:?}",
        messages("break\n")
    );
    assert!(
        messages("continue\n")
            .iter()
            .any(|m| m == "syntax error: continue can only be used inside a loop"),
        "{:?}",
        messages("continue\n")
    );
}

#[test]
fn invalid_placement_messages_follow_compiler_frames() {
    assert!(
        messages("for (i in [1]) {\n  let f = |x| {\n    break\n  }\n}\n")
            .iter()
            .any(|m| m == "syntax error: break can only be used inside a loop"),
        "{:?}",
        messages("for (i in [1]) {\n  let f = |x| {\n    break\n  }\n}\n")
    );
    assert!(
        messages("let a = anim {\n  return 1\n}\n")
            .iter()
            .any(|m| m == "syntax error: return can only be used inside a lambda or block"),
        "{:?}",
        messages("let a = anim {\n  return 1\n}\n")
    );
    assert!(
        messages("let b = block {\n  play Set(1)\n}\n")
            .iter()
            .any(|m| m == "syntax error: play can only be used inside a slide or anim block"),
        "{:?}",
        messages("let b = block {\n  play Set(1)\n}\n")
    );
    assert!(
        messages("let a = anim {\n  param p = 1\n}\n")
            .iter()
            .any(|m| m == "syntax error: param can only be used in a top-level context"),
        "{:?}",
        messages("let a = anim {\n  param p = 1\n}\n")
    );
}

#[test]
fn valid_placements_have_no_syntax_errors() {
    let src = "param p = 1\n\
               print p\n\
               for (i in [1]) {\n\
                 if (i == 1) {\n\
                   break\n\
                 } else {\n\
                   continue\n\
                 }\n\
               }\n\
               let f = |x| {\n\
                 return x\n\
               }\n\
               let b = block {\n\
                 return 1\n\
               }\n\
               slide \"s\"\n\
                 param q = 2\n\
                 play Set(1)\n\
               let a = anim {\n\
                 play Set(1)\n\
               }\n";
    let diags = diagnostics(src);
    assert!(diags.is_empty(), "expected no syntax errors: {diags:?}");
}

#[test]
fn destructuring_bindings_explain_the_restriction() {
    for src in ["param [a, b] = [1, 2]\n", "mesh [a, b] = Circle(1)\n"] {
        assert!(
            messages(src)
                .iter()
                .any(|m| m == "syntax error: cannot destructure initialize a mesh or parameter"),
            "{src:?}: {:?}",
            messages(src)
        );
    }
}

#[test]
fn syntax_error_ranges_trim_boundary_whitespace_and_comments() {
    // The parsed error node covers the trailing line comment; the diagnostic
    // should stop at the end of the offending syntax instead.
    let src = "play @ # trailing comment\n";
    let diags = diagnostics(src);
    assert!(!diags.is_empty(), "expected syntax errors");
    for diag in &diags {
        assert_eq!(diag.severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(diag.range.start.line, 0);
        assert_eq!(diag.range.end.line, 0, "comment newline must be trimmed");
        assert!(
            diag.range.end.character as usize <= "play @".len(),
            "diagnostic must not span the trailing comment: {:?}",
            diag.range
        );
    }
    assert!(
        diags.iter().any(
            |d| d.message == "syntax error: play can only be used inside a slide or anim block"
        ),
        "{diags:?}"
    );
}

#[test]
fn crlf_comments_keep_their_cr_but_do_not_pollute_error_ranges() {
    let src = "play @ # trailing comment\r\n";
    let mut parser = MonocurlParser::new().unwrap();
    let tree = parser.parse(src, None);
    let comments = mcld::parse::comments(&tree, src);
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].text, "# trailing comment\r");
    let diags = syntax_errors(&Rope::from_str(src), &tree);
    let play = diags
        .iter()
        .find(|d| d.message.contains("play can only be used"))
        .expect("play diagnostic");
    assert_eq!(play.range.end.line, 0);
    assert!(play.range.end.character <= "play @".len() as u32);

    let src = "let f = |a # c| a\r\n";
    let tree = parser.parse(src, None);
    let diags = syntax_errors(&Rope::from_str(src), &tree);
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].range.end.line, 0);
    assert_eq!(diags[0].range.end.character, "let f = |a".len() as u32);
}

#[test]
fn mismatched_delimiters_report_the_expected_closer() {
    for (src, expected) in [
        (
            "let x = (1]\n",
            "syntax error: mismatched ']' (expected ')' to close '(')",
        ),
        (
            "let x = [1)\n",
            "syntax error: mismatched ')' (expected ']' to close '[')",
        ),
        (
            "let x = [1, 2}\n",
            "syntax error: mismatched '}' (expected ']' to close '[')",
        ),
        (
            "let x = (1 + [2 * 3})\n",
            "syntax error: mismatched '}' (expected ']' to close '[')",
        ),
        (
            "let b = block {\n  return 1\n)\n",
            "syntax error: mismatched ')' (expected '}' to close '{')",
        ),
        (
            "for (i in [1]) {\n  print i\n]\n",
            "syntax error: mismatched ']' (expected '}' to close '{')",
        ),
    ] {
        let msgs = messages(src);
        assert!(
            msgs.iter().any(|m| m == expected),
            "{src:?}: expected {expected:?}, got {msgs:?}"
        );
    }

    let diags = diagnostics("let x = (1]\n");
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].range.start.line, 0);
    assert_eq!(diags[0].range.start.character, 10);
    assert_eq!(diags[0].range.end.character, 11);
}

#[test]
fn unclosed_delimiters_report_the_unclosed_opener() {
    for (src, expected, byte_col) in [
        (
            "let x = (1 + 2\n",
            "syntax error: unclosed '(' (expected ')')",
            8,
        ),
        (
            "let x = [1, 2\n",
            "syntax error: unclosed '[' (expected ']')",
            8,
        ),
        (
            "if (1 < 2) {\n  print 1\n",
            "syntax error: unclosed '{' (expected '}')",
            11,
        ),
    ] {
        let diags = diagnostics(src);
        assert_eq!(diags.len(), 1, "{src:?}: {diags:?}");
        assert_eq!(diags[0].message, expected);
        assert_eq!(diags[0].range.start.line, 0);
        assert_eq!(diags[0].range.start.character, byte_col);
        assert_eq!(diags[0].range.end.character, byte_col + 1);
    }
}

#[test]
fn unmatched_closing_delimiters_are_flagged() {
    for (src, expected) in [
        ("print 1)\n", "syntax error: unmatched closing ')'"),
        ("print 1]\n", "syntax error: unmatched closing ']'"),
        ("print 1}\n", "syntax error: unmatched closing '}'"),
    ] {
        let diags = diagnostics(src);
        assert_eq!(diags.len(), 1, "{src:?}: {diags:?}");
        assert_eq!(diags[0].message, expected);
        assert_eq!(diags[0].range.start.line, 0);
        assert_eq!(diags[0].range.start.character, 7);
        assert_eq!(diags[0].range.end.character, 8);
    }
}

#[test]
fn delimiters_in_strings_and_comments_are_ignored() {
    let src = "let x = \"(]}\"\n\
               # ([{\n\
               ## <[{\n\
               let y = [(1 + 2), 3]\n\
               print x\n\
               print y\n";
    let diags = diagnostics(src);
    assert!(diags.is_empty(), "{diags:?}");
}

#[test]
fn block_comment_syntax_is_rejected() {
    let diags = diagnostics("/* comment */\nlet x = 1\n");
    assert!(!diags.is_empty(), "block comments are not valid Monocurl");
}

#[test]
fn syntax_error_ranges_trim_comment_only_tail() {
    // The whole line after `#` is a comment, so the recovered error ends inside
    // that comment. Trimming it leaves only the incomplete pipeline syntax.
    let src = "let f = |a # c| a\n";
    let diags = diagnostics(src);
    assert_eq!(diags.len(), 1, "{diags:?}");
    let diag = &diags[0];
    assert_eq!(diag.message, "syntax error");
    assert_eq!(diag.range.start.line, 0);
    assert_eq!(diag.range.start.character, 0);
    assert_eq!(diag.range.end.line, 0);
    assert_eq!(diag.range.end.character, "let f = |a".len() as u32);
}

#[test]
fn misplaced_imports_explain_the_ordering_rule() {
    const MSG: &str = "syntax error: import statements must appear at the top of the file, before all other statements";
    for (src, import_line) in [
        ("let x = 1\nimport std.math\nprint x\n", 1),
        ("import std.util\nlet x = 1\nimport std.math\nprint x\n", 2),
        ("let b = block {\n  import std.math\n  print 1\n}\n", 1),
        ("slide \"s\"\n  print 1\nimport std.math\n", 2),
    ] {
        let diags = diagnostics(src);
        let diag = diags.iter().find(|d| d.message == MSG).unwrap_or_else(|| {
            panic!("expected misplaced-import diagnostic for {src:?}: {diags:?}")
        });
        assert_eq!(
            diag.range.start.line, import_line,
            "diagnostic should point at the misplaced import: {diag:?}"
        );
        assert_eq!(
            diag.range.start.character,
            src.lines().nth(import_line as usize).unwrap().len() as u32
                - src
                    .lines()
                    .nth(import_line as usize)
                    .unwrap()
                    .trim_start()
                    .len() as u32
        );
    }

    assert!(
        diagnostics("import std.math\nimport std.util\nlet x = 1\n").is_empty(),
        "valid leading imports stay clean"
    );

    // A malformed import already at the top of the file is not "misplaced".
    let diags = diagnostics("import\n");
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].message, "syntax error");
}
