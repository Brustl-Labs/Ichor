use std::collections::BTreeMap;
use ichor_span::{Diagnostic, Span};

/// A parsed TOML value with its source span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TomlValue {
    Str(String, Span),
    Bool(bool, Span),
    Array(Vec<TomlValue>, Span),
    InlineTable(BTreeMap<String, TomlValue>, Span),
}

impl TomlValue {
    pub fn span(&self) -> Span {
        match self {
            TomlValue::Str(_, s)
            | TomlValue::Bool(_, s)
            | TomlValue::Array(_, s)
            | TomlValue::InlineTable(_, s) => *s,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            TomlValue::Str(s, _) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            TomlValue::Bool(b, _) => Some(*b),
            _ => None,
        }
    }

    pub fn as_str_array(&self) -> Option<Vec<(String, Span)>> {
        match self {
            TomlValue::Array(items, _) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        TomlValue::Str(s, sp) => out.push((s.clone(), *sp)),
                        _ => return None,
                    }
                }
                Some(out)
            }
            _ => None,
        }
    }

    pub fn as_table(&self) -> Option<&BTreeMap<String, TomlValue>> {
        match self {
            TomlValue::InlineTable(map, _) => Some(map),
            _ => None,
        }
    }
}

/// A parsed TOML document supporting standard tables (`[a.b]`) and array-of-tables (`[[a]]`).
#[derive(Debug, Clone, Default)]
pub struct TomlDoc {
    /// Regular tables keyed by dotted header name (e.g. `"package"`, `"dependencies"`, `"capabilities.foo"`).
    pub tables: BTreeMap<String, BTreeMap<String, TomlValue>>,
    /// Array-of-tables keyed by header name (e.g. `"package"` for `[[package]]` in `ichor.lock`).
    pub array_tables: BTreeMap<String, Vec<BTreeMap<String, TomlValue>>>,
}

fn err(file: &str, msg: impl Into<String>, span: Span) -> Diagnostic {
    Diagnostic::error("E0504", msg, span).with_file(file)
}

/// Parses a zero-dependency TOML subset sufficient for `ichor.toml` and `ichor.lock`.
pub fn parse_toml(source: &str, file: &str) -> Result<TomlDoc, Diagnostic> {
    let mut doc = TomlDoc::default();
    let mut current_table: Option<String> = None;
    let mut current_array_table: Option<String> = None;

    let bytes = source.as_bytes();
    let mut offset = 0usize;

    while offset < bytes.len() {
        let line_start = offset;
        let line_end = match bytes[offset..].iter().position(|&b| b == b'\n') {
            Some(rel) => offset + rel,
            None => bytes.len(),
        };
        let raw_line = &source[line_start..line_end];
        let trimmed_start = raw_line.len() - raw_line.trim_start().len();
        let line = raw_line.trim();
        offset = if line_end < bytes.len() { line_end + 1 } else { bytes.len() };

        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let content_offset = line_start + trimmed_start;

        // Array-of-tables header: [[name]]
        if line.starts_with("[[") {
            let without_comment = strip_inline_comment(line).trim();
            if !without_comment.ends_with("]]") || without_comment.len() < 5 {
                return Err(err(
                    file,
                    format!("malformed TOML array-of-tables header `{}`", without_comment),
                    Span::new(content_offset, content_offset + without_comment.len()),
                ));
            }
            let name = without_comment[2..without_comment.len() - 2].trim().to_string();
            doc.array_tables.entry(name.clone()).or_default().push(BTreeMap::new());
            current_array_table = Some(name);
            current_table = None;
            continue;
        }

        // Standard table header: [section] or [section.sub]
        if line.starts_with('[') {
            let without_comment = strip_inline_comment(line).trim();
            if !without_comment.ends_with(']') || without_comment.len() < 3 {
                return Err(err(
                    file,
                    format!("malformed TOML table header `{}`", without_comment),
                    Span::new(content_offset, content_offset + without_comment.len()),
                ));
            }
            let name = without_comment[1..without_comment.len() - 1].trim().to_string();
            doc.tables.entry(name.clone()).or_default();
            current_table = Some(name);
            current_array_table = None;
            continue;
        }

        // Key = Value
        let Some(eq_idx) = find_unquoted_char(line, b'=') else {
            return Err(err(
                file,
                format!("expected `key = value` in manifest, found `{}`", line),
                Span::new(content_offset, content_offset + line.len()),
            ));
        };

        let key = line[..eq_idx].trim().trim_matches('"').to_string();
        if key.is_empty() {
            return Err(err(
                file,
                "empty key in manifest",
                Span::new(content_offset, content_offset + eq_idx + 1),
            ));
        }

        let val_slice = &line[eq_idx + 1..];
        let val_trim_start = val_slice.len() - val_slice.trim_start().len();
        let val_str = strip_inline_comment(val_slice.trim()).trim();
        let val_offset = content_offset + eq_idx + 1 + val_trim_start;

        let value = parse_value(val_str, val_offset, file)?;

        if let Some(arr_name) = &current_array_table {
            if let Some(vec) = doc.array_tables.get_mut(arr_name) {
                if let Some(last) = vec.last_mut() {
                    last.insert(key, value);
                }
            }
        } else {
            let table_name = current_table.clone().unwrap_or_default();
            doc.tables.entry(table_name).or_default().insert(key, value);
        }
    }

    Ok(doc)
}

fn strip_inline_comment(s: &str) -> &str {
    let mut in_str = false;
    let mut escape = false;
    for (i, b) in s.bytes().enumerate() {
        if escape {
            escape = false;
            continue;
        }
        if in_str {
            if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        if b == b'"' {
            in_str = true;
        } else if b == b'#' {
            return &s[..i];
        }
    }
    s
}

fn find_unquoted_char(s: &str, target: u8) -> Option<usize> {
    let mut in_str = false;
    let mut escape = false;
    for (i, b) in s.bytes().enumerate() {
        if escape {
            escape = false;
            continue;
        }
        if in_str {
            if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        if b == b'"' {
            in_str = true;
        } else if b == target {
            return Some(i);
        }
    }
    None
}

fn split_top_level_commas(s: &str, base_offset: usize) -> Vec<(&str, usize)> {
    let mut parts = Vec::new();
    let mut depth_bracket = 0usize;
    let mut depth_brace = 0usize;
    let mut in_str = false;
    let mut escape = false;
    let mut start = 0usize;

    for (i, b) in s.bytes().enumerate() {
        if escape {
            escape = false;
            continue;
        }
        if in_str {
            if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'[' => depth_bracket += 1,
            b']' => depth_bracket = depth_bracket.saturating_sub(1),
            b'{' => depth_brace += 1,
            b'}' => depth_brace = depth_brace.saturating_sub(1),
            b',' if depth_bracket == 0 && depth_brace == 0 => {
                let seg = &s[start..i];
                let lead = seg.len() - seg.trim_start().len();
                let trimmed = seg.trim();
                if !trimmed.is_empty() {
                    parts.push((trimmed, base_offset + start + lead));
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    let tail = &s[start..];
    let lead = tail.len() - tail.trim_start().len();
    let trimmed = tail.trim();
    if !trimmed.is_empty() {
        parts.push((trimmed, base_offset + start + lead));
    }
    parts
}

fn parse_string_literal(s: &str, offset: usize, file: &str) -> Result<String, Diagnostic> {
    if !s.starts_with('"') || !s.ends_with('"') || s.len() < 2 {
        return Err(err(
            file,
            format!("invalid TOML string literal `{}`", s),
            Span::new(offset, offset + s.len()),
        ));
    }
    let inner = &s[1..s.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => {
                    return Err(err(
                        file,
                        "unterminated escape sequence in TOML string",
                        Span::new(offset, offset + s.len()),
                    ));
                }
            }
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

fn parse_value(s: &str, offset: usize, file: &str) -> Result<TomlValue, Diagnostic> {
    let span = Span::new(offset, offset + s.len());
    if s == "true" {
        return Ok(TomlValue::Bool(true, span));
    }
    if s == "false" {
        return Ok(TomlValue::Bool(false, span));
    }
    if s.starts_with('"') {
        let parsed = parse_string_literal(s, offset, file)?;
        return Ok(TomlValue::Str(parsed, span));
    }
    if s.starts_with('[') && s.ends_with(']') {
        let inner = &s[1..s.len() - 1];
        let mut items = Vec::new();
        for (part, part_off) in split_top_level_commas(inner, offset + 1) {
            items.push(parse_value(part, part_off, file)?);
        }
        return Ok(TomlValue::Array(items, span));
    }
    if s.starts_with('{') && s.ends_with('}') {
        let inner = &s[1..s.len() - 1];
        let mut map = BTreeMap::new();
        for (part, part_off) in split_top_level_commas(inner, offset + 1) {
            let Some(eq_idx) = find_unquoted_char(part, b'=') else {
                return Err(err(
                    file,
                    format!("expected `key = value` inside inline table, found `{}`", part),
                    Span::new(part_off, part_off + part.len()),
                ));
            };
            let k = part[..eq_idx].trim().trim_matches('"').to_string();
            let v_raw = &part[eq_idx + 1..];
            let v_lead = v_raw.len() - v_raw.trim_start().len();
            let v_trimmed = v_raw.trim();
            let v_val = parse_value(v_trimmed, part_off + eq_idx + 1 + v_lead, file)?;
            map.insert(k, v_val);
        }
        return Ok(TomlValue::InlineTable(map, span));
    }
    Err(err(
        file,
        format!("unsupported TOML value `{}`", s),
        span,
    ))
}
