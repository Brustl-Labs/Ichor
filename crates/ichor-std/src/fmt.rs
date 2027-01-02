//! Safe string and numeric formatting routines with bounded output limits.

use core::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatError {
    UnclosedBrace,
    UnmatchedClosingBrace,
    InvalidSpec,
    MissingArgument,
    OutputLimitExceeded,
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnclosedBrace => write!(f, "unclosed `{{` in format string"),
            Self::UnmatchedClosingBrace => write!(f, "unmatched `}}` in format string"),
            Self::InvalidSpec => write!(f, "invalid format specifier"),
            Self::MissingArgument => write!(f, "not enough arguments for format string"),
            Self::OutputLimitExceeded => write!(f, "formatted output exceeded maximum byte limit"),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum FormatArg<'a> {
    I64(i64),
    U64(u64),
    F64(f64),
    Bool(bool),
    Str(&'a str),
}

/// Formats a signed 64-bit integer in base 10.
pub fn format_i64(val: i64) -> String {
    if val == 0 {
        return "0".to_string();
    }
    let negative = val < 0;
    let mag: u64 = val.unsigned_abs();
    let digits = format_u64_radix(mag, 10, false);
    if negative {
        format!("-{}", digits)
    } else {
        digits
    }
}

/// Formats an unsigned 64-bit integer in radix `2..=36` (clamped safely to base 10 if invalid).
pub fn format_u64_radix(mut val: u64, radix: u32, uppercase: bool) -> String {
    let base = if (2..=36).contains(&radix) {
        radix as u64
    } else {
        10u64
    };
    if val == 0 {
        return "0".to_string();
    }
    let alphabet: &[u8] = if uppercase {
        b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ"
    } else {
        b"0123456789abcdefghijklmnopqrstuvwxyz"
    };
    let mut buf = [0u8; 64];
    let mut i = buf.len();
    while val > 0 {
        i -= 1;
        buf[i] = alphabet[(val % base) as usize];
        val /= base;
    }
    std::str::from_utf8(&buf[i..]).unwrap_or("0").to_string()
}

/// Formats a floating-point number with clamped precision (`0..=12`).
pub fn format_f64(val: f64, precision: usize) -> String {
    let prec = precision.min(12);
    format!("{:.*}", prec, val)
}

#[derive(Debug, Clone, Copy)]
struct FormatSpec {
    radix: Option<(u32, bool)>,
    zero_pad: usize,
    precision: Option<usize>,
}

fn parse_spec(spec: &str) -> Result<FormatSpec, FormatError> {
    if spec.is_empty() {
        return Ok(FormatSpec {
            radix: None,
            zero_pad: 0,
            precision: None,
        });
    }
    let Some(rest) = spec.strip_prefix(':') else {
        return Err(FormatError::InvalidSpec);
    };
    if rest.is_empty() {
        return Ok(FormatSpec {
            radix: None,
            zero_pad: 0,
            precision: None,
        });
    }
    let mut radix = None;
    let mut zero_pad = 0usize;
    let mut precision = None;

    let bytes = rest.as_bytes();
    let mut idx = 0usize;

    // Optional zero-padding width: `0<digits>` (capped at 64)
    if idx < bytes.len() && bytes[idx] == b'0' {
        idx += 1;
        let start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx > start {
            let width = rest[start..idx]
                .parse::<usize>()
                .map_err(|_| FormatError::InvalidSpec)?;
            zero_pad = width.min(64);
        }
    }

    // Optional precision: `.<digits>` (capped at 12)
    if idx < bytes.len() && bytes[idx] == b'.' {
        idx += 1;
        let start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx == start {
            return Err(FormatError::InvalidSpec);
        }
        let prec = rest[start..idx]
            .parse::<usize>()
            .map_err(|_| FormatError::InvalidSpec)?;
        precision = Some(prec.min(12));
    }

    // Optional radix suffix: `x`, `X`, `b`, `o`
    if idx < bytes.len() {
        if idx + 1 != bytes.len() {
            return Err(FormatError::InvalidSpec);
        }
        radix = match bytes[idx] {
            b'x' => Some((16, false)),
            b'X' => Some((16, true)),
            b'b' => Some((2, false)),
            b'o' => Some((8, false)),
            _ => return Err(FormatError::InvalidSpec),
        };
    }

    Ok(FormatSpec {
        radix,
        zero_pad,
        precision,
    })
}

fn render_arg(arg: FormatArg<'_>, spec: FormatSpec) -> String {
    let raw = match arg {
        FormatArg::I64(v) => match spec.radix {
            Some((r, upper)) => format_u64_radix(v as u64, r, upper),
            None => format_i64(v),
        },
        FormatArg::U64(v) => match spec.radix {
            Some((r, upper)) => format_u64_radix(v, r, upper),
            None => format_u64_radix(v, 10, false),
        },
        FormatArg::F64(v) => format_f64(v, spec.precision.unwrap_or(4)),
        FormatArg::Bool(b) => if b { "true" } else { "false" }.to_string(),
        FormatArg::Str(s) => s.to_string(),
    };

    if spec.zero_pad > raw.len() {
        let pad = spec.zero_pad - raw.len();
        if let Some(rest) = raw.strip_prefix('-') {
            let mut out = String::with_capacity(spec.zero_pad);
            out.push('-');
            for _ in 0..pad {
                out.push('0');
            }
            out.push_str(rest);
            return out;
        }
        let mut out = String::with_capacity(spec.zero_pad);
        for _ in 0..pad {
            out.push('0');
        }
        out.push_str(&raw);
        return out;
    }

    raw
}

/// Renders a format template safely with a strict output byte cap.
/// Supports `{{`, `}}`, `{}`, `{:x}`, `{:X}`, `{:b}`, `{:o}`, `{:0N}`, and `{:.N}`.
pub fn format_template(
    template: &str,
    args: &[FormatArg<'_>],
    max_output_bytes: usize,
) -> Result<String, FormatError> {
    let mut out = String::new();
    let bytes = template.as_bytes();
    let mut pos = 0usize;
    let mut arg_idx = 0usize;

    let push_checked = |buf: &mut String, s: &str| -> Result<(), FormatError> {
        if buf.len().saturating_add(s.len()) > max_output_bytes {
            return Err(FormatError::OutputLimitExceeded);
        }
        buf.push_str(s);
        Ok(())
    };

    while pos < bytes.len() {
        match bytes[pos] {
            b'{' => {
                if pos + 1 < bytes.len() && bytes[pos + 1] == b'{' {
                    push_checked(&mut out, "{")?;
                    pos += 2;
                    continue;
                }
                let start = pos + 1;
                let Some(rel_end) = bytes[start..].iter().position(|&b| b == b'}') else {
                    return Err(FormatError::UnclosedBrace);
                };
                let end = start + rel_end;
                let spec_str = &template[start..end];
                let spec = parse_spec(spec_str)?;
                let arg = *args.get(arg_idx).ok_or(FormatError::MissingArgument)?;
                arg_idx += 1;
                let rendered = render_arg(arg, spec);
                push_checked(&mut out, &rendered)?;
                pos = end + 1;
            }
            b'}' => {
                if pos + 1 < bytes.len() && bytes[pos + 1] == b'}' {
                    push_checked(&mut out, "}")?;
                    pos += 2;
                    continue;
                }
                return Err(FormatError::UnmatchedClosingBrace);
            }
            _ => {
                let ch = template[pos..].chars().next().unwrap();
                let mut tmp = [0u8; 4];
                push_checked(&mut out, ch.encode_utf8(&mut tmp))?;
                pos += ch.len_utf8();
            }
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(clippy::approx_constant)]
    fn formats_templates_and_escapes() {
        let rendered = format_template(
            "{{val}}={:04x}, pi={:.2}, ok={}",
            &[FormatArg::I64(42), FormatArg::F64(3.14159), FormatArg::Bool(true)],
            256,
        )
        .unwrap();
        assert_eq!(rendered, "{val}=002a, pi=3.14, ok=true");
    }

    #[test]
    fn enforces_output_limit_and_brace_errors() {
        assert_eq!(
            format_template("{unclosed", &[], 64),
            Err(FormatError::UnclosedBrace)
        );
        assert_eq!(
            format_template("oops}", &[], 64),
            Err(FormatError::UnmatchedClosingBrace)
        );
        assert_eq!(
            format_template("abcdef", &[], 4),
            Err(FormatError::OutputLimitExceeded)
        );
    }
}
