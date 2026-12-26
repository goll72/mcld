//! `mcld check <FILE>`: parse a file and print its diagnostics.

use std::path::Path;

use crate::document::Document;
use crate::lints;
use async_lsp::lsp_types::{DiagnosticSeverity, Url};

use crate::stdlib::AsyncStdlibIndex;

pub fn run_check(file: &Path, stdlib: &AsyncStdlibIndex) -> Result<(), String> {
    let text = std::fs::read_to_string(file)
        .map_err(|e| format!("cannot read '{}': {e}", file.display()))?;
    let path = file
        .canonicalize()
        .map_err(|e| format!("cannot resolve {}: {e}", file.display()))?;
    let url = Url::from_file_path(&path).map_err(|()| "invalid file uri".to_string())?;
    let root = file.parent().map(|p| p.to_path_buf());
    let doc = Document::new(url, path, &text);
    let diagnostics = lints::compute(&doc, stdlib, &root);

    let mut has_error = false;
    for d in &diagnostics {
        let severity = match d.severity {
            Some(s) => s,
            None => continue,
        };
        if matches!(severity, DiagnosticSeverity::ERROR) {
            has_error = true;
        }
        let pos = d.range.start;
        let sev = if matches!(severity, DiagnosticSeverity::ERROR) {
            "error"
        } else if matches!(severity, DiagnosticSeverity::WARNING) {
            "warning"
        } else if matches!(severity, DiagnosticSeverity::INFORMATION) {
            "information"
        } else {
            "hint"
        };
        println!(
            "{}:{}:{}: {}: {}",
            file.display(),
            pos.line + 1,
            pos.character + 1,
            sev,
            d.message
        );
    }
    if has_error {
        Err("diagnostics found".to_string())
    } else {
        Ok(())
    }
}
