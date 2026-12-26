use std::fmt;

/// Byte-offset span into a source file (`start..end`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: &'static str,
    pub severity: Severity,
    pub message: String,
    pub span: Span,
    pub file: Option<String>,
    pub note: Option<(String, Option<Span>)>,
}

impl Diagnostic {
    pub fn error(code: &'static str, message: impl Into<String>, span: Span) -> Self {
        Self {
            code,
            severity: Severity::Error,
            message: message.into(),
            span,
            file: None,
            note: None,
        }
    }

    pub fn with_file(mut self, file: impl Into<String>) -> Self {
        self.file = Some(file.into());
        self
    }

    pub fn with_note(mut self, note: impl Into<String>, span: Option<Span>) -> Self {
        self.note = Some((note.into(), span));
        self
    }

    /// Renders a human-readable diagnostic with line/column numbers and caret highlighting.
    pub fn render(&self, filename: &str, source: &str) -> String {
        let owned_source: Option<String>;
        let (eff_filename, eff_source) = match &self.file {
            Some(f) if f != filename => {
                if let Ok(s) = std::fs::read_to_string(f) {
                    owned_source = Some(s);
                    (f.as_str(), owned_source.as_deref().unwrap())
                } else {
                    (f.as_str(), source)
                }
            }
            Some(f) => (f.as_str(), source),
            None => (filename, source),
        };
        let mut out = String::new();
        let sev = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        let (line, col, line_text) = line_col_info(eff_source, self.span.start);
        out.push_str(&format!(
            "{}[{}]: {}\n  --> {}:{}:{}\n",
            sev, self.code, self.message, eff_filename, line, col
        ));
        let line_num = format!("{}", line);
        let pad = " ".repeat(line_num.len());
        out.push_str(&format!(" {} |\n", pad));
        out.push_str(&format!(" {} | {}\n", line_num, line_text));
        let caret_len = self
            .span
            .end
            .saturating_sub(self.span.start)
            .max(1)
            .min(line_text.len().saturating_sub(col.saturating_sub(1)).max(1));
        let spaces = " ".repeat(col.saturating_sub(1));
        let carets = "^".repeat(caret_len);
        out.push_str(&format!(" {} | {}{}\n", pad, spaces, carets));

        if let Some((note_msg, note_span)) = &self.note {
            if let Some(ns) = note_span {
                let (nl, nc, _) = line_col_info(eff_source, ns.start);
                out.push_str(&format!(
                    " {} = note: {} ({}:{}:{})\n",
                    pad, note_msg, eff_filename, nl, nc
                ));
            } else {
                out.push_str(&format!(" {} = note: {}\n", pad, note_msg));
            }
        }
        out
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "error[{}]: {}", self.code, self.message)
    }
}

pub fn line_col_info(source: &str, byte_offset: usize) -> (usize, usize, &str) {
    let mut clamped = byte_offset.min(source.len());
    while clamped > 0 && !source.is_char_boundary(clamped) {
        clamped -= 1;
    }
    let prefix = &source[..clamped];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
    let line_start = prefix.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let col = clamped - line_start + 1;
    let line_end = source[line_start..]
        .find('\n')
        .map(|i| line_start + i)
        .unwrap_or(source.len());
    let line_text = source[line_start..line_end].trim_end_matches('\r');
    (line, col, line_text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_diagnostic_with_location() {
        let src = "fn main() {\n    let x = y;\n}\n";
        let start = src.find('y').unwrap();
        let diag = Diagnostic::error("E0201", "undefined variable `y`", Span::new(start, start + 1));
        let rendered = diag.render("test.ichor", src);
        assert!(rendered.contains("error[E0201]: undefined variable `y`"));
        assert!(rendered.contains("test.ichor:2:13"));
        assert!(rendered.contains("^"));
    }
}
