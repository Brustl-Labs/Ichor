use std::path::{Path, PathBuf};

use ichor_span::{Diagnostic, Span};

use crate::{discover_source_files, load_source_file};

#[derive(Debug, Clone)]
pub struct FormatReport {
    pub files_checked: usize,
    pub files_changed: Vec<PathBuf>,
}

/// Formats a `.ichor` source string into canonical 4-space-indented style while
/// preserving all comments and blank-line structure.
///
/// Validates that the input lexes and parses cleanly before formatting.
pub fn format_source(source: &str) -> Result<String, Vec<Diagnostic>> {
    let tokens = ichor_lexer::lex(source)?;
    let _ = ichor_parser::parse(&tokens)?;

    let mut out = String::with_capacity(source.len() + 16);
    let mut indent: usize = 0;
    let mut prev_blank = false;

    for raw_line in source.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            if !out.is_empty() && !prev_blank {
                out.push('\n');
                prev_blank = true;
            }
            continue;
        }
        prev_blank = false;

        // Dedent leading closing braces before emitting the line.
        let leading_closes = trimmed.chars().take_while(|&c| c == '}').count();
        let line_indent = indent.saturating_sub(leading_closes);

        for _ in 0..line_indent {
            out.push_str("    ");
        }
        out.push_str(trimmed);
        out.push('\n');

        // Update brace depth ignoring strings and line comments.
        let (opens, closes) = count_braces_outside_literals(trimmed);
        indent = indent.saturating_add(opens).saturating_sub(closes);
    }

    // Remove trailing extra blank line if present, keeping a single trailing newline.
    while out.ends_with("\n\n") {
        out.pop();
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }

    Ok(out)
}

fn count_braces_outside_literals(line: &str) -> (usize, usize) {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut opens = 0usize;
    let mut closes = 0usize;
    let mut in_str = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            break;
        }
        if b == b'"' {
            in_str = true;
            i += 1;
            continue;
        }
        if b == b'{' {
            opens += 1;
        } else if b == b'}' {
            closes += 1;
        }
        i += 1;
    }
    (opens, closes)
}

/// Formats a single `.ichor` file or all `.ichor` files recursively under a directory.
/// If `check_only` is true, no files are modified and `files_changed` lists files that
/// differ from canonical formatting.
pub fn format_path(path: &Path, check_only: bool) -> Result<FormatReport, Vec<Diagnostic>> {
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
        let src = load_source_file(file).map_err(|e| {
            vec![Diagnostic::error("E0123", e, Span::dummy()).with_file(file.display().to_string())]
        })?;
        let formatted = format_source(&src).map_err(|diags| {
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
