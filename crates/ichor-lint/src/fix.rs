use ichor_fmt::unified_diff;
use ichor_span::{Diagnostic, DiagnosticFix, FixApplicability};
use serde::{Deserialize, Serialize};

/// Record of a candidate autofix that failed in-memory validation and was rolled back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedFix {
    pub code: String,
    pub message: String,
    pub reason: String,
    pub start_byte: usize,
    pub end_byte: usize,
}

/// Result of running the in-memory validated autofix engine on a single source buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixOutcome {
    pub original: String,
    pub updated: String,
    pub changed: bool,
    pub applied_count: usize,
    pub skipped: Vec<SkippedFix>,
    pub diff: String,
}

/// Applies `MachineApplicable` fixes from `diagnostics` in memory, validating every
/// candidate edit by re-lexing and re-parsing the full file before accepting it.
///
/// If a candidate edit produces lex or parse errors, it is rolled back immediately
/// and recorded in `FixOutcome::skipped`, guaranteeing zero syntactically corrupt files.
pub fn apply_fixes_validated(
    path: &str,
    source: &str,
    diagnostics: &[Diagnostic],
) -> FixOutcome {
    let mut candidates: Vec<(&str, &DiagnosticFix)> = Vec::new();
    for diag in diagnostics {
        for fix in &diag.fixes {
            if fix.applicability == FixApplicability::MachineApplicable {
                candidates.push((diag.code, fix));
            }
        }
    }

    // Sort descending by start byte so applying later edits doesn't shift earlier spans.
    candidates.sort_by(|a, b| {
        b.1.span
            .start
            .cmp(&a.1.span.start)
            .then_with(|| b.1.span.end.cmp(&a.1.span.end))
    });

    let mut current = source.to_string();
    let mut applied_count = 0usize;
    let mut skipped = Vec::new();
    let mut last_applied_start = usize::MAX;

    for (code, fix) in candidates {
        let start = fix.span.start;
        let end = fix.span.end;

        // Skip overlapping edits against an already-applied edit.
        if end > last_applied_start {
            skipped.push(SkippedFix {
                code: code.to_string(),
                message: fix.message.clone(),
                reason: "overlaps with an already-applied edit".to_string(),
                start_byte: start,
                end_byte: end,
            });
            continue;
        }

        if start > end
            || end > current.len()
            || !current.is_char_boundary(start)
            || !current.is_char_boundary(end)
        {
            skipped.push(SkippedFix {
                code: code.to_string(),
                message: fix.message.clone(),
                reason: "invalid UTF-8 byte span for edit".to_string(),
                start_byte: start,
                end_byte: end,
            });
            continue;
        }

        let mut candidate_buf = String::with_capacity(current.len() + fix.replacement.len());
        candidate_buf.push_str(&current[..start]);
        candidate_buf.push_str(&fix.replacement);
        candidate_buf.push_str(&current[end..]);

        match validate_source_in_memory(&candidate_buf) {
            Ok(()) => {
                current = candidate_buf;
                applied_count += 1;
                last_applied_start = start;
            }
            Err(reason) => {
                // Roll back: do not update `current`.
                skipped.push(SkippedFix {
                    code: code.to_string(),
                    message: fix.message.clone(),
                    reason,
                    start_byte: start,
                    end_byte: end,
                });
            }
        }
    }

    let changed = current != source;
    let diff = if changed {
        unified_diff(path, source, &current)
    } else {
        String::new()
    };

    FixOutcome {
        original: source.to_string(),
        updated: current,
        changed,
        applied_count,
        skipped,
        diff,
    }
}

/// Validates that `source` lexes and parses cleanly with the compiler frontend.
pub fn validate_source_in_memory(source: &str) -> Result<(), String> {
    let tokens = ichor_lexer::lex(source).map_err(|diags| {
        let msg = diags
            .first()
            .map(|d| format!("[{}] {}", d.code, d.message))
            .unwrap_or_else(|| "lexer error".to_string());
        format!("re-lex failed after autofix: {}", msg)
    })?;
    ichor_parser::parse(&tokens).map_err(|diags| {
        let msg = diags
            .first()
            .map(|d| format!("[{}] {}", d.code, d.message))
            .unwrap_or_else(|| "parser error".to_string());
        format!("re-parse failed after autofix: {}", msg)
    })?;
    Ok(())
}
