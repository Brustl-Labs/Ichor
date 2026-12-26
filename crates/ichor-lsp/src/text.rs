use std::path::{Path, PathBuf};

use ichor_span::Span;

use crate::protocol::{Position, Range, TextDocumentContentChangeEvent};

/// Fast bidirectional index between UTF-8 byte offsets and LSP UTF-16 `(line, character)` positions.
#[derive(Debug, Clone)]
pub struct LineIndex {
    line_starts: Vec<usize>,
    len: usize,
}

impl LineIndex {
    pub fn new(text: &str) -> Self {
        let mut line_starts = vec![0usize];
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i + 1);
            }
        }
        Self {
            line_starts,
            len: text.len(),
        }
    }

    pub fn line_count(&self) -> usize {
        self.line_starts.len()
    }

    pub fn offset_to_position(&self, text: &str, byte_offset: usize) -> Position {
        let mut clamped = byte_offset.min(self.len);
        while clamped > 0 && !text.is_char_boundary(clamped) {
            clamped -= 1;
        }
        let line_idx = match self.line_starts.binary_search(&clamped) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let line_start = self.line_starts[line_idx];
        let utf16_col: usize = text[line_start..clamped]
            .chars()
            .map(|c| c.len_utf16())
            .sum();
        Position::new(line_idx as u32, utf16_col as u32)
    }

    pub fn span_to_range(&self, text: &str, span: Span) -> Range {
        Range::new(
            self.offset_to_position(text, span.start),
            self.offset_to_position(text, span.end),
        )
    }

    pub fn position_to_offset(&self, text: &str, pos: Position) -> usize {
        let line_idx = (pos.line as usize).min(self.line_starts.len().saturating_sub(1));
        let line_start = self.line_starts[line_idx];
        let line_end = if line_idx + 1 < self.line_starts.len() {
            let mut end = self.line_starts[line_idx + 1];
            if end > line_start && text.as_bytes().get(end - 1) == Some(&b'\n') {
                end -= 1;
            }
            if end > line_start && text.as_bytes().get(end - 1) == Some(&b'\r') {
                end -= 1;
            }
            end
        } else {
            self.len
        };

        let line_slice = &text[line_start..line_end];
        let mut utf16_acc = 0u32;
        let mut byte_acc = 0usize;
        for ch in line_slice.chars() {
            if utf16_acc >= pos.character {
                break;
            }
            utf16_acc += ch.len_utf16() as u32;
            byte_acc += ch.len_utf8();
        }
        (line_start + byte_acc).min(self.len)
    }
}

/// Applies incremental (`range: Some(..)`) and full-document (`range: None`) LSP content changes.
pub fn apply_content_changes(text: &mut String, changes: &[TextDocumentContentChangeEvent]) {
    for change in changes {
        match change.range {
            Some(range) => {
                let index = LineIndex::new(text);
                let start = index.position_to_offset(text, range.start);
                let end = index.position_to_offset(text, range.end).max(start);
                text.replace_range(start..end, &change.text);
            }
            None => {
                text.clear();
                text.push_str(&change.text);
            }
        }
    }
}

/// Converts a `file://` URI into a filesystem `PathBuf`.
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let raw = uri.strip_prefix("file://")?;
    let decoded = percent_decode(raw);
    Some(PathBuf::from(decoded))
}

/// Converts a filesystem path into a canonical `file://` URI.
pub fn path_to_uri(path: &Path) -> String {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let s = abs.to_string_lossy();
    let mut encoded = String::with_capacity(s.len() + 8);
    encoded.push_str("file://");
    for b in s.bytes() {
        match b {
            b' ' => encoded.push_str("%20"),
            b'#' => encoded.push_str("%23"),
            b'?' => encoded.push_str("%3F"),
            b'%' => encoded.push_str("%25"),
            _ => encoded.push(b as char),
        }
    }
    encoded
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Fast FNV-1a 64-bit content hash for incremental cache invalidation.
pub fn hash_str(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_and_full_sync_edits() {
        let mut text = "fn main() {\n    let x = 1;\n}\n".to_string();
        apply_content_changes(
            &mut text,
            &[TextDocumentContentChangeEvent {
                range: Some(Range::new(Position::new(1, 12), Position::new(1, 13))),
                range_length: None,
                text: "42".to_string(),
            }],
        );
        assert_eq!(text, "fn main() {\n    let x = 42;\n}\n");

        // Full-document fallback
        apply_content_changes(
            &mut text,
            &[TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: "fn alt() {}\n".to_string(),
            }],
        );
        assert_eq!(text, "fn alt() {}\n");
    }

    #[test]
    fn utf16_position_roundtrip() {
        let text = "// 🚀\nlet x = 1;\n";
        let idx = LineIndex::new(text);
        // "// " is 3 UTF-16 units, rocket emoji is 2 UTF-16 units -> col 5
        let pos = idx.offset_to_position(text, "// 🚀".len());
        assert_eq!(pos, Position::new(0, 5));
        assert_eq!(idx.position_to_offset(text, pos), "// 🚀".len());
    }
}
