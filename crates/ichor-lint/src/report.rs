use std::collections::HashMap;

use ichor_span::{
    lookup_code, span_to_source_pos, Diagnostic, Severity, DIAGNOSTIC_SCHEMA_VERSION,
};
use serde::Serialize;

use crate::cache::LintCacheStats;
use crate::fix::SkippedFix;

#[derive(Debug, Clone, Serialize)]
pub struct JsonSpan {
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: usize,
    pub start_col: usize,
    pub end_line: usize,
    pub end_col: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonFix {
    pub message: String,
    pub file: String,
    pub span: JsonSpan,
    pub replacement: String,
    pub applicability: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonLintDiagnostic {
    pub code: &'static str,
    pub code_name: &'static str,
    pub severity: &'static str,
    pub file: String,
    pub span: JsonSpan,
    pub message: String,
    pub fix: Option<JsonFix>,
    pub fixes: Vec<JsonFix>,
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonLintReport {
    pub schema_version: &'static str,
    pub ok: bool,
    pub diagnostics: Vec<JsonLintDiagnostic>,
    pub applied_fixes: usize,
    pub skipped_fixes: Vec<SkippedFix>,
    pub cache_stats: LintCacheStats,
}

/// Renders lint diagnostics as structured JSON with `code`, `span`, `severity`, `message`, `file`, and `fix`.
pub fn render_lint_json(
    sources: &HashMap<String, String>,
    diagnostics: &[Diagnostic],
    applied_fixes: usize,
    skipped_fixes: &[SkippedFix],
    cache_stats: LintCacheStats,
) -> String {
    let mut json_diags = Vec::with_capacity(diagnostics.len());
    let mut has_error = false;

    for d in diagnostics {
        if d.severity == Severity::Error {
            has_error = true;
        }
        let file = d.file.as_deref().unwrap_or("<input>");
        let src = sources.get(file).map(|s| s.as_str()).unwrap_or("");
        let pos = span_to_source_pos(src, d.span);
        let span = JsonSpan {
            start_byte: pos.start_byte,
            end_byte: pos.end_byte,
            start_line: pos.start_line,
            start_col: pos.start_col,
            end_line: pos.end_line,
            end_col: pos.end_col,
        };
        let fixes: Vec<JsonFix> = d
            .fixes
            .iter()
            .map(|f| {
                let ff = f.file.as_deref().unwrap_or(file);
                let fs = sources.get(ff).map(|s| s.as_str()).unwrap_or(src);
                let fpos = span_to_source_pos(fs, f.span);
                JsonFix {
                    message: f.message.clone(),
                    file: ff.to_string(),
                    span: JsonSpan {
                        start_byte: fpos.start_byte,
                        end_byte: fpos.end_byte,
                        start_line: fpos.start_line,
                        start_col: fpos.start_col,
                        end_line: fpos.end_line,
                        end_col: fpos.end_col,
                    },
                    replacement: f.replacement.clone(),
                    applicability: f.applicability.as_str(),
                }
            })
            .collect();
        let primary_fix = fixes.first().cloned();
        let info = lookup_code(d.code);

        json_diags.push(JsonLintDiagnostic {
            code: d.code,
            code_name: info.map(|i| i.name).unwrap_or("unknown_lint"),
            severity: d.severity.as_str(),
            file: file.to_string(),
            span,
            message: d.message.clone(),
            fix: primary_fix,
            fixes,
        });
    }

    let report = JsonLintReport {
        schema_version: DIAGNOSTIC_SCHEMA_VERSION,
        ok: !has_error && json_diags.is_empty(),
        diagnostics: json_diags,
        applied_fixes,
        skipped_fixes: skipped_fixes.to_vec(),
        cache_stats,
    };
    serde_json::to_string_pretty(&report).expect("JSON lint report serialization cannot fail") + "\n"
}
