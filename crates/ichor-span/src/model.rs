use serde::{Deserialize, Serialize};
use std::fmt;
use std::ops::{Deref, DerefMut};

use crate::registry::{lookup_code, DiagnosticCodeInfo};

/// Byte-offset span into a UTF-8 source file (`start..end`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    pub const fn dummy() -> Self {
        Self { start: 0, end: 0 }
    }

    pub fn merge(self, other: Span) -> Span {
        Span {
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }

    pub const fn len(self) -> usize {
        self.end.saturating_sub(self.start)
    }

    pub const fn is_empty(self) -> bool {
        self.start >= self.end
    }
}

/// Resolved UTF-8 byte offsets and 1-based line/column coordinates for a `Span`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourcePos {
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: usize,
    pub start_col: usize,
    pub end_line: usize,
    pub end_col: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
    Note,
}

impl Severity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Note => "note",
        }
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Secondary labeled span attached to a diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabeledSpan {
    pub span: Span,
    pub label: String,
    pub file: Option<String>,
}

impl LabeledSpan {
    pub fn new(span: Span, label: impl Into<String>) -> Self {
        Self {
            span,
            label: label.into(),
            file: None,
        }
    }

    pub fn with_file(mut self, file: impl Into<String>) -> Self {
        self.file = Some(file.into());
        self
    }
}

/// Causal note attached to a diagnostic, optionally anchored to a source span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticNote {
    pub message: String,
    pub span: Option<Span>,
    pub file: Option<String>,
}

impl DiagnosticNote {
    pub fn new(message: impl Into<String>, span: Option<Span>) -> Self {
        Self {
            message: message.into(),
            span,
            file: None,
        }
    }

    pub fn with_file(mut self, file: impl Into<String>) -> Self {
        self.file = Some(file.into());
        self
    }
}

/// Safety level for a machine-applicable fix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FixApplicability {
    /// Safe to apply automatically without changing program intent.
    MachineApplicable,
    /// Suggested edit that may need developer confirmation (e.g. near-name suggestion).
    MaybeIncorrect,
}

impl FixApplicability {
    pub const fn as_str(self) -> &'static str {
        match self {
            FixApplicability::MachineApplicable => "machine_applicable",
            FixApplicability::MaybeIncorrect => "maybe_incorrect",
        }
    }
}

/// Structured replacement edit with exact byte range and safety tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticFix {
    pub message: String,
    pub file: Option<String>,
    pub span: Span,
    pub replacement: String,
    pub applicability: FixApplicability,
}

impl DiagnosticFix {
    pub fn new(
        message: impl Into<String>,
        span: Span,
        replacement: impl Into<String>,
        applicability: FixApplicability,
    ) -> Self {
        Self {
            message: message.into(),
            file: None,
            span,
            replacement: replacement.into(),
            applicability,
        }
    }

    pub fn with_file(mut self, file: impl Into<String>) -> Self {
        self.file = Some(file.into());
        self
    }
}

/// Heap-allocated inner payload of [`Diagnostic`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticInner {
    pub code: &'static str,
    pub severity: Severity,
    pub message: String,
    pub span: Span,
    pub file: Option<String>,
    pub primary_label: Option<String>,
    pub secondary_spans: Vec<LabeledSpan>,
    pub notes: Vec<DiagnosticNote>,
    pub fixes: Vec<DiagnosticFix>,
}

/// Unified structured compiler diagnostic record.
///
/// Stores its payload behind a `Box<DiagnosticInner>` so `Diagnostic` stays
/// pointer-sized and can be returned directly in `Result<T, Diagnostic>`
/// without inflating stack frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    inner: Box<DiagnosticInner>,
}

impl Deref for Diagnostic {
    type Target = DiagnosticInner;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl DerefMut for Diagnostic {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

impl Diagnostic {
    pub fn new(
        code: &'static str,
        severity: Severity,
        message: impl Into<String>,
        span: Span,
    ) -> Self {
        debug_assert!(
            lookup_code(code).is_some(),
            "unregistered diagnostic code `{}` — register it in ichor_span::registry::DIAGNOSTIC_REGISTRY",
            code
        );
        Self {
            inner: Box::new(DiagnosticInner {
                code,
                severity,
                message: message.into(),
                span,
                file: None,
                primary_label: None,
                secondary_spans: Vec::new(),
                notes: Vec::new(),
                fixes: Vec::new(),
            }),
        }
    }

    pub fn error(code: &'static str, message: impl Into<String>, span: Span) -> Self {
        Self::new(code, Severity::Error, message, span)
    }

    pub fn warning(code: &'static str, message: impl Into<String>, span: Span) -> Self {
        Self::new(code, Severity::Warning, message, span)
    }

    pub fn note_diag(code: &'static str, message: impl Into<String>, span: Span) -> Self {
        Self::new(code, Severity::Note, message, span)
    }

    pub fn code_info(&self) -> Option<&'static DiagnosticCodeInfo> {
        lookup_code(self.code)
    }

    pub fn with_file(mut self, file: impl Into<String>) -> Self {
        let f = file.into();
        if self.file.is_none() {
            self.file = Some(f.clone());
        }
        for s in &mut self.secondary_spans {
            if s.file.is_none() {
                s.file = Some(f.clone());
            }
        }
        for n in &mut self.notes {
            if n.file.is_none() && n.span.is_some() {
                n.file = Some(f.clone());
            }
        }
        for fix in &mut self.fixes {
            if fix.file.is_none() {
                fix.file = Some(f.clone());
            }
        }
        self
    }

    pub fn with_primary_label(mut self, label: impl Into<String>) -> Self {
        self.primary_label = Some(label.into());
        self
    }

    pub fn with_secondary_span(mut self, span: Span, label: impl Into<String>) -> Self {
        self.secondary_spans.push(LabeledSpan::new(span, label));
        self
    }

    pub fn with_note(mut self, note: impl Into<String>, span: Option<Span>) -> Self {
        self.notes.push(DiagnosticNote::new(note, span));
        self
    }

    pub fn with_fix(mut self, fix: DiagnosticFix) -> Self {
        self.fixes.push(fix);
        self
    }

    /// Renders a human-readable diagnostic with line/column numbers and caret highlighting (no ANSI colors).
    pub fn render(&self, filename: &str, source: &str) -> String {
        crate::render::render_single_tty(self, filename, source, false)
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}[{}]: {}", self.severity, self.code, self.message)
    }
}

/// Clamps `byte_offset` to a valid UTF-8 character boundary within `source`.
pub fn clamp_char_boundary(source: &str, byte_offset: usize) -> usize {
    let mut clamped = byte_offset.min(source.len());
    while clamped > 0 && !source.is_char_boundary(clamped) {
        clamped -= 1;
    }
    clamped
}

/// Computes `(1-based line, 1-based UTF-8 char column, line text)` for a byte offset.
pub fn line_col_info(source: &str, byte_offset: usize) -> (usize, usize, &str) {
    let clamped = clamp_char_boundary(source, byte_offset);
    let prefix = &source[..clamped];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
    let line_start = prefix.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let col = source[line_start..clamped].chars().count() + 1;
    let line_end = source[line_start..]
        .find('\n')
        .map(|i| line_start + i)
        .unwrap_or(source.len());
    let line_text = source[line_start..line_end].trim_end_matches('\r');
    (line, col, line_text)
}

/// Computes exact UTF-8 byte offsets and 1-based `(line, col)` start/end positions for a `Span`.
pub fn span_to_source_pos(source: &str, span: Span) -> SourcePos {
    let start_byte = clamp_char_boundary(source, span.start);
    let end_byte = clamp_char_boundary(source, span.end.max(start_byte));
    let (start_line, start_col, _) = line_col_info(source, start_byte);
    let (end_line, end_col, _) = line_col_info(source, end_byte);
    SourcePos {
        start_byte,
        end_byte,
        start_line,
        start_col,
        end_line,
        end_col,
    }
}
