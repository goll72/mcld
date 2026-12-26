use std::path::{Path, PathBuf};
use std::process::Command;

use async_lsp::lsp_types::{DiagnosticSeverity, Url};
use mcld::document::Document;
use mcld::formatting::{diff_source, format, format_with_options, FormatOptions, SourceEdit};
use mcld::stdlib::{AsyncStdlibIndex, StdlibIndex};

fn assert_idempotent(source: &str) -> String {
    let once = format(source).expect("format source");
    let twice = format(&once).expect("format formatted source");
    assert_eq!(
        once, twice,
        "formatter must be idempotent\nonce:\n{once}\ntwice:\n{twice}"
    );
    once
}

#[test]
fn formats_statements_calls_slides_and_braces() {
    let source = "let   x=1\nprint   x\nif(x){print 1}else if(y){print 2}else{print 3}\nslide \"s\"\nmesh y=shift{1} scale{2} Circle(3)\n";
    let expected = "let x = 1\nprint x\nif (x) {\n    print 1\n} else if (y) {\n    print 2\n} else {\n    print 3\n}\nslide \"s\"\n    mesh y = shift{1} scale{2} Circle(3)\n";
    assert_eq!(assert_idempotent(source), expected);
}

#[test]
fn short_operator_chains_stay_flat_and_long_chains_break_together() {
    let short = "mesh disk=center{[0,0.3,0]} fill{alpha{0.25} BLUE} Circle(0.6)\n";
    assert_eq!(
        assert_idempotent(short),
        "mesh disk = center{[0, 0.3, 0]} fill{alpha{0.25} BLUE} Circle(0.6)\n"
    );

    let long = "mesh this_is_a_very_long_mesh_name = first_operator{first_argument} second_operator{second_argument} third_operator{third_argument} FinalConstructor(final_argument)\n";
    let expected = "mesh this_is_a_very_long_mesh_name =\n    first_operator{first_argument}\n    second_operator{second_argument}\n    third_operator{third_argument}\n    FinalConstructor(final_argument)\n";
    let formatted = assert_idempotent(long);
    assert_eq!(formatted, expected);
    assert!(formatted.lines().all(|line| line.chars().count() <= 120));
}

#[test]
fn long_calls_break_at_legal_argument_boundaries() {
    let source = "let result = some_function_with_a_long_name(first_argument, second_argument, third_argument, fourth_argument, fifth_argument, sixth_argument)\n";
    let expected = "let result =\n    some_function_with_a_long_name(\n        first_argument,\n        second_argument,\n        third_argument,\n        fourth_argument,\n        fifth_argument,\n        sixth_argument\n    )\n";
    assert_eq!(assert_idempotent(source), expected);
}

#[test]
fn lambdas_patterns_and_multiline_parentheses_are_stable() {
    let source = "let f=|x,y=2|x+y\nlet g=|x|{\nreturn x\n}\nlet y=(\na+b\n)\nlet [first_long_pattern_name,second_long_pattern_name,third_long_pattern_name,fourth_long_pattern_name]=some_function_with_a_long_name(first_argument,second_argument,third_argument)\n";
    let formatted = assert_idempotent(source);
    assert!(formatted.contains("let f = |x, y = 2| x + y"));
    assert!(formatted.contains("let g = |x| {\n    return x\n}"));
    assert!(formatted.contains("let y = (\n    a + b\n)"));
    assert!(formatted.contains("let [\n    first_long_pattern_name,\n    second_long_pattern_name,\n    third_long_pattern_name,\n    fourth_long_pattern_name\n] = some_function_with_a_long_name(first_argument, second_argument, third_argument)"));
}

#[test]
fn expression_lambda_body_does_not_force_short_arguments_to_break() {
    let source = "let f = |x, y| some_function_with_a_very_long_name(x, y, third_argument, fourth_argument, fifth_argument, sixth_argument, seventh_argument)\n";
    let formatted = assert_idempotent(source);
    assert!(
        formatted.contains("let f =\n    |x, y|\n    some_function_with_a_very_long_name("),
        "short arguments must remain on one line: {formatted}"
    );
    assert!(!formatted.contains("|\n    x,"), "{formatted}");
}

#[test]
fn over_width_lambda_arguments_still_break() {
    let source = "let f = |first_argument_with_a_long_name, second_argument_with_a_long_name, third_argument_with_a_long_name, fourth_argument_with_a_long_name| x + y\n";
    let formatted = assert_idempotent(source);
    assert!(
        formatted.contains("first_argument_with_a_long_name,\n"),
        "{formatted}"
    );
    assert!(
        formatted.contains("second_argument_with_a_long_name,\n"),
        "{formatted}"
    );
    assert!(
        formatted.contains("third_argument_with_a_long_name,\n"),
        "{formatted}"
    );
}

#[test]
fn near_width_block_lambda_arguments_account_for_following_brace() {
    // The mandatory ` {` after block-lambda arguments must be charged
    // against the width: previously this produced a 121-column line.
    let source = "let f = |first_argument_with_a_long_name, second_argument_with_a_long_name, third_argument_with_a_long_name, fourthxxxxxxx| { return 1 }\n";
    let formatted = assert_idempotent(source);
    for line in formatted.lines() {
        assert!(
            line.chars().count() <= 120,
            "line exceeds width ({} cols): {line}",
            line.chars().count()
        );
    }
}

#[test]
fn comments_semicolons_and_multiline_literals_are_preserved() {
    let source = "## [overview]\n## A value.\nlet x=1 # trailing\nlet y = a + # plus\n    b\nif (x) { print 1 } # between\nelse { print 2 }\nlet z=[=[\n  hello  \nworld\n]=]\n";
    let formatted = assert_idempotent(source);
    assert!(formatted.contains("## [overview]\n## A value."));
    assert!(formatted.contains("let x = 1 # trailing"));
    assert!(formatted.contains("let y = a + # plus\n    b"));
    assert!(formatted.contains("} # between\nelse {\n    print 2\n}"));
    assert!(formatted.contains("[=[\n  hello  \nworld\n]=]"));

    let semicolons = assert_idempotent("let x=1;print x;if(x){print 1;print 2;}\n");
    assert_eq!(
        semicolons,
        "let x = 1\nprint x\nif (x) {\n    print 1\n    print 2\n}\n"
    );
}

#[test]
fn blank_lines_between_comments_are_preserved() {
    let source = concat!(
        "# first\n",
        "\n",
        "# second\n",
        "# third\n",
        "\n",
        "let   x=1\n",
        "if (x) {\n",
        "    # one\n",
        "\n",
        "    # two\n",
        "    print 1\n",
        "}\n",
        "slide \"s\"\n",
        "    # slide one\n",
        "\n",
        "    # slide two\n",
        "    let y=2\n",
    );
    let expected = concat!(
        "# first\n",
        "\n",
        "# second\n",
        "# third\n",
        "\n",
        "let x = 1\n",
        "if (x) {\n",
        "    # one\n",
        "\n",
        "    # two\n",
        "    print 1\n",
        "}\n",
        "slide \"s\"\n",
        "    # slide one\n",
        "\n",
        "    # slide two\n",
        "    let y = 2\n",
    );
    assert_eq!(assert_idempotent(source), expected);

    let chain = "# chain\n\nmesh   m=first{1} second{2} Circle(3)\n";
    assert_eq!(
        assert_idempotent(chain),
        "# chain\n\nmesh m = first{1} second{2} Circle(3)\n"
    );
}

#[test]
fn blank_lines_around_if_else_comments_are_preserved() {
    let source = "if (x) { print 1 }\n\n# one\n\n# two\n\nelse { print 2 }\n";
    let expected = "if (x) {\n    print 1\n}\n\n# one\n\n# two\n\nelse {\n    print 2\n}\n";
    assert_eq!(assert_idempotent(source), expected);
}

#[test]
fn invalid_empty_and_line_ending_options_are_conservative() {
    assert!(format("let x = (1 + )\n").is_err());
    assert_eq!(format(" \n\t").unwrap(), "");

    let no_final_newline = FormatOptions {
        insert_final_newline: false,
        ..FormatOptions::default()
    };
    assert_eq!(
        format_with_options("let   x=1", &no_final_newline).unwrap(),
        "let x = 1"
    );

    let crlf = assert_idempotent("let   x=1\r\nprint   x\r\n");
    assert_eq!(crlf, "let x = 1\r\nprint x\r\n");
}

#[test]
fn revised_binary_operators_can_break_after_operator() {
    for operator in ["*", "/", "//", "^", ".."] {
        let names = [
            "first_long_operand",
            "first_long_operand",
            "first_long_operand",
            "first_long_operand",
            "first_long_operand",
            "first_long_operand",
            "second_long_operand",
        ];
        let separator = format!(" {operator}\n");
        let source = format!("let result = {}\n", names.join(&separator));
        let formatted = assert_idempotent(&source);
        assert!(
            formatted.contains(&separator),
            "operator {operator:?} should have a legal break: {formatted:?}"
        );
        assert!(
            formatted.lines().all(|line| line.chars().count() <= 120),
            "operator {operator:?} exceeded the line width: {formatted:?}"
        );
    }
}

#[test]
fn revised_unary_operators_can_break_without_changing_flat_style() {
    for (prefix, operand_len, operator) in [("not ", 115, "not"), ("-", 116, "-")] {
        let source = format!("let x = {prefix}{}\n", "x".repeat(operand_len));
        let formatted = assert_idempotent(&source);
        assert!(
            formatted.contains(&format!("{operator}\n")),
            "unary {operator:?} should have a legal break: {formatted:?}"
        );
        assert!(
            formatted.lines().all(|line| line.chars().count() <= 120),
            "unary {operator:?} exceeded the line width: {formatted:?}"
        );
    }
    assert_eq!(format("let x = not y\n").unwrap(), "let x = not y\n");
    assert_eq!(format("let x = -y\n").unwrap(), "let x = -y\n");
}

#[test]
fn crlf_comments_are_preserved_without_duplicate_cr() {
    let source = "let   x=1\r\n# middle\r\nprint   x # trailing\r\n";
    let expected = "let x = 1\r\n# middle\r\nprint x # trailing\r\n";
    assert_eq!(assert_idempotent(source), expected);

    let no_final_newline = FormatOptions {
        insert_final_newline: false,
        ..FormatOptions::default()
    };
    assert_eq!(
        format_with_options("let   x=1\r\n# comment\r\n", &no_final_newline).unwrap(),
        "let x = 1\r\n# comment\r"
    );
}

fn apply_edits(source: &str, edits: &[SourceEdit]) -> String {
    let mut result = source.to_string();
    for edit in edits.iter().rev() {
        result.replace_range(edit.range.clone(), &edit.new_text);
    }
    result
}

#[test]
fn source_diff_edits_reproduce_the_formatted_document() {
    let original = "let   a=1\nprint a\nif(x){print 1}\n";
    let formatted = format(original).unwrap();
    let edits = diff_source(original, &formatted);
    assert!(!edits.is_empty());
    assert_eq!(apply_edits(original, &edits), formatted);
    assert!(diff_source(original, original).is_empty());

    let cases = [
        ("a\nb\nc\n", "a\nx\nc\n"),
        ("a\nb\n", "x\ny\nz\n"),
        ("a\nb\nc\n", "x\n"),
        ("a\n", "x\ny\nz\n"),
        ("a\nb\nc\n", "a\nx\ny\nc\n"),
        ("a\nb\nc\nd\n", "a\nx\nd\n"),
        ("", "x\ny\n"),
        ("x\ny\n", ""),
    ];
    for (original, formatted) in cases {
        let edits = diff_source(original, formatted);
        assert_eq!(
            apply_edits(original, &edits),
            formatted,
            "diff failed for {original:?} -> {formatted:?}: {edits:?}"
        );
        for pair in edits.windows(2) {
            assert!(
                pair[0].range.end <= pair[1].range.start,
                "overlapping edits: {edits:?}"
            );
        }
    }
}

fn diagnostics(source: &str) -> Vec<async_lsp::lsp_types::Diagnostic> {
    let path = PathBuf::from("/tmp/mcld-formatting-lint.mcl");
    let url = Url::from_file_path(&path).unwrap();
    let doc = Document::new(url, path, source);
    mcld::lints::compute(
        &doc,
        &AsyncStdlibIndex::from_sync(StdlibIndex::build()),
        &None,
    )
}

#[test]
fn multiline_parentheses_do_not_get_a_removal_quickfix() {
    let path = PathBuf::from("/tmp/mcld-multiline-parens.mcl");
    let url = Url::from_file_path(&path).unwrap();
    let doc = Document::new(url, path, "let x = (\n    1 + 2\n)\n");
    let actions =
        mcld::code_actions::compute(&doc, &AsyncStdlibIndex::from_sync(StdlibIndex::build()));
    assert!(!actions
        .iter()
        .any(|action| action.title == "remove redundant parentheses"));
}

#[test]
fn line_width_and_multiline_parenthesis_lints() {
    let long_source = format!("let x = {}\n", "a+".repeat(70) + "a");
    let long_diagnostics = diagnostics(&long_source);
    let width = long_diagnostics
        .iter()
        .find(|diagnostic| {
            matches!(&diagnostic.code, Some(async_lsp::lsp_types::NumberOrString::String(code)) if code == "mcld/line-too-long")
        })
        .expect("line-too-long diagnostic");
    assert_eq!(width.severity, Some(DiagnosticSeverity::WARNING));
    assert!(width.message.contains("120"));

    let multiline = diagnostics("let x = (\n    1 + 2\n)\n");
    assert!(!multiline.iter().any(|diagnostic| {
        matches!(&diagnostic.code, Some(async_lsp::lsp_types::NumberOrString::String(code)) if code == "mcld/redundant-parens")
    }));
    let single_line = diagnostics("let x = (1 + 2)\n");
    assert!(single_line.iter().any(|diagnostic| {
        matches!(&diagnostic.code, Some(async_lsp::lsp_types::NumberOrString::String(code)) if code == "mcld/redundant-parens")
    }));
}

fn temp_dir(name: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!("mcld-fmt-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

fn write(path: &Path, contents: &str) {
    std::fs::write(path, contents).unwrap();
}

#[test]
fn fmt_cli_supports_stdout_multiple_files_and_in_place() {
    let directory = temp_dir("cli");
    let first = directory.join("first.mcl");
    let second = directory.join("second.mcl");
    write(&first, "let   a=1\nprint   a\n");
    write(&second, "if(x){print 1}else{print 2}\n");

    let output = Command::new(env!("CARGO_BIN_EXE_mcld"))
        .arg("fmt")
        .arg(&first)
        .arg(&second)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "let a = 1\nprint a\nif (x) {\n    print 1\n} else {\n    print 2\n}\n"
    );

    let status = Command::new(env!("CARGO_BIN_EXE_mcld"))
        .arg("fmt")
        .arg("--in-place")
        .arg(&first)
        .arg(&second)
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        std::fs::read_to_string(&first).unwrap(),
        "let a = 1\nprint a\n"
    );
    assert_eq!(
        std::fs::read_to_string(&second).unwrap(),
        "if (x) {\n    print 1\n} else {\n    print 2\n}\n"
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn fmt_cli_does_not_rewrite_invalid_files() {
    let directory = temp_dir("invalid");
    let file = directory.join("bad.mcl");
    let valid = directory.join("valid.mcl");
    let source = "let x = (1 + )\n";
    let valid_source = "let   x=1\n";
    write(&file, source);
    write(&valid, valid_source);
    let output = Command::new(env!("CARGO_BIN_EXE_mcld"))
        .arg("fmt")
        .arg("-i")
        .arg(&valid)
        .arg(&file)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), source);
    assert_eq!(std::fs::read_to_string(&valid).unwrap(), valid_source);
    let _ = std::fs::remove_dir_all(directory);
}
