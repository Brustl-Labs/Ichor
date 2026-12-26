use std::path::{Path, PathBuf};

pub use ichor_fmt::FormatConfig;
use ichor_span::{Diagnostic, Span};

use crate::{discover_source_files, load_source_file};

#[derive(Debug, Clone)]
pub struct FormatReport {
    pub files_checked: usize,
    pub files_changed: Vec<PathBuf>,
}

/// Formats a `.ichor` source string into canonical style using the lossless CST formatter.
///
/// Validates that the input lexes and parses cleanly before formatting, and never mutates
/// bytes inside string literals, multiline raw strings, char literals, or comments.
pub fn format_source(source: &str) -> Result<String, Vec<Diagnostic>> {
    ichor_fmt::format_source(source)
}

/// Formats a `.ichor` source string using the lossless CST formatter and an explicit `FormatConfig`.
pub fn format_source_with_config(
    source: &str,
    config: &FormatConfig,
) -> Result<String, Vec<Diagnostic>> {
    ichor_fmt::format_source_with_config(source, config)
}

/// Formats a single `.ichor` file or all `.ichor` files recursively under a directory.
/// If `check_only` is true, no files are modified and `files_changed` lists files that
/// differ from canonical formatting.
pub fn format_path(path: &Path, check_only: bool) -> Result<FormatReport, Vec<Diagnostic>> {
    format_path_with_config(path, check_only, None)
}

/// Formats a single `.ichor` file or all `.ichor` files recursively under a directory using
/// either an explicit `FormatConfig` or auto-discovered `ichorfmt.toml`.
pub fn format_path_with_config(
    path: &Path,
    check_only: bool,
    config: Option<&FormatConfig>,
) -> Result<FormatReport, Vec<Diagnostic>> {
    let files = if path.is_file() {
        vec![path.to_path_buf()]
    } else if path.is_dir() {
        discover_source_files(path).map_err(|e| {
            vec![Diagnostic::error("E0123", e, Span::dummy()).with_file(path.display().to_string())]
        })?
    } else {
        return Err(vec![Diagnostic::error(
            "E0123",
            format!("path `{}` does not exist", path.display()),
            Span::dummy(),
        )
        .with_file(path.display().to_string())]);
    };

    let mut changed = Vec::new();
    for file in &files {
        let resolved_cfg = match config {
            Some(c) => c.clone(),
            None => FormatConfig::discover(file).map_err(|e| {
                vec![Diagnostic::error("E0123", e, Span::dummy())
                    .with_file(file.display().to_string())]
            })?,
        };
        let src = load_source_file(file).map_err(|e| {
            vec![Diagnostic::error("E0123", e, Span::dummy()).with_file(file.display().to_string())]
        })?;
        let formatted = format_source_with_config(&src, &resolved_cfg).map_err(|diags| {
            let fstr = file.display().to_string();
            diags.into_iter().map(|d| d.with_file(&fstr)).collect::<Vec<_>>()
        })?;
        if formatted != src {
            if !check_only {
                std::fs::write(file, &formatted).map_err(|e| {
                    vec![Diagnostic::error(
                        "E0123",
                        format!("failed to write formatted file `{}`: {}", file.display(), e),
                        Span::dummy(),
                    )
                    .with_file(file.display().to_string())]
                })?;
            }
            changed.push(file.clone());
        }
    }

    Ok(FormatReport {
        files_checked: files.len(),
        files_changed: changed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driver_format_source_preserves_multiline_raw_strings_and_char_literals() {
        let raw = "r\"line 1\n    indented\n\n  keep trailing \\\"";
        let src = format!(
            "fn main() {{\n    let s = {};\n    let brace = '{{';\n    let q = '\"';\n}}\n",
            raw
        );
        let formatted = format_source(&src).expect("should format");
        assert!(formatted.contains(raw));
        assert!(formatted.contains("let brace = '{';"));
        assert!(formatted.contains("let q = '\"';"));
        assert_eq!(formatted, format_source(&formatted).unwrap());
    }
}
