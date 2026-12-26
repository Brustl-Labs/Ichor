use std::collections::HashMap;

use crate::model::{Diagnostic, Severity};

/// Default maximum number of reported error diagnostics per file.
pub const DEFAULT_MAX_ERRORS_PER_FILE: usize = 50;

/// Collects, deduplicates, deterministically sorts, and caps compiler diagnostics per file.
#[derive(Debug, Clone)]
pub struct DiagnosticCollector {
    diagnostics: Vec<Diagnostic>,
    max_errors_per_file: usize,
    truncated_per_file: HashMap<String, usize>,
}

impl Default for DiagnosticCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl DiagnosticCollector {
    pub fn new() -> Self {
        Self::with_max_errors_per_file(DEFAULT_MAX_ERRORS_PER_FILE)
    }

    pub fn with_max_errors_per_file(max_errors_per_file: usize) -> Self {
        Self {
            diagnostics: Vec::new(),
            max_errors_per_file,
            truncated_per_file: HashMap::new(),
        }
    }

    pub fn max_errors_per_file(&self) -> usize {
        self.max_errors_per_file
    }

    pub fn push(&mut self, diag: Diagnostic) {
        self.diagnostics.push(diag);
    }

    pub fn extend<I: IntoIterator<Item = Diagnostic>>(&mut self, iter: I) {
        self.diagnostics.extend(iter);
    }

    pub fn is_empty(&self) -> bool {
        self.diagnostics.is_empty()
    }

    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error)
    }

    /// Number of errors dropped per file due to the configured cap after `finalize()`.
    pub fn truncated_counts(&self) -> &HashMap<String, usize> {
        &self.truncated_per_file
    }

    /// Deterministically sorts by `(file, start_offset, end_offset, code, message)`,
    /// deduplicates identical diagnostics, and applies the per-file error cap.
    pub fn finalize(&mut self) -> Vec<Diagnostic> {
        self.truncated_per_file.clear();

        // Deterministic sort: file path -> start byte offset -> end byte offset -> code -> message
        self.diagnostics.sort_by(|a, b| {
            let fa = a.file.as_deref().unwrap_or("");
            let fb = b.file.as_deref().unwrap_or("");
            fa.cmp(fb)
                .then(a.span.start.cmp(&b.span.start))
                .then(a.span.end.cmp(&b.span.end))
                .then(a.code.cmp(b.code))
                .then(a.message.cmp(&b.message))
        });

        // Deduplicate exact duplicates at the same file/span/code/message
        self.diagnostics.dedup_by(|a, b| {
            a.file == b.file
                && a.span == b.span
                && a.code == b.code
                && a.severity == b.severity
                && a.message == b.message
        });

        // Apply per-file error cap
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut kept = Vec::with_capacity(self.diagnostics.len());
        for diag in self.diagnostics.drain(..) {
            if diag.severity == Severity::Error {
                let file_key = diag.file.clone().unwrap_or_default();
                let count = counts.entry(file_key.clone()).or_insert(0);
                if *count >= self.max_errors_per_file {
                    *self.truncated_per_file.entry(file_key).or_insert(0) += 1;
                    continue;
                }
                *count += 1;
            }
            kept.push(diag);
        }

        kept
    }
}

/// Convenience helper: sorts, deduplicates, and caps a slice/vec of diagnostics with the given limit.
pub fn collect_and_sort(diags: Vec<Diagnostic>, max_errors_per_file: usize) -> Vec<Diagnostic> {
    let mut collector = DiagnosticCollector::with_max_errors_per_file(max_errors_per_file);
    collector.extend(diags);
    collector.finalize()
}
