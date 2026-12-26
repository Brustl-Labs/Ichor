//! Safe numeric parsing routines supporting radix prefixes and `_` separators.

use core::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseNumError {
    Empty,
    InvalidRadix,
    InvalidDigit,
    Overflow,
    Underflow,
    InvalidFormat,
}

impl fmt::Display for ParseNumError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "cannot parse empty numeric string"),
            Self::InvalidRadix => write!(f, "radix must be in 2..=36"),
            Self::InvalidDigit => write!(f, "invalid digit found in string"),
            Self::Overflow => write!(f, "number too large to fit in target type"),
            Self::Underflow => write!(f, "number too small to fit in target type"),
            Self::InvalidFormat => write!(f, "malformed numeric literal"),
        }
    }
}

fn digit_value(b: u8, radix: u32) -> Option<u32> {
    let val = match b {
        b'0'..=b'9' => (b - b'0') as u32,
        b'a'..=b'z' => (b - b'a') as u32 + 10,
        b'A'..=b'Z' => (b - b'A') as u32 + 10,
        _ => return None,
    };
    if val < radix {
        Some(val)
    } else {
        None
    }
}

/// Parses a signed 64-bit integer with optional sign, radix prefix (`0x`, `0b`, `0o`),
/// and `_` digit separators.
pub fn parse_i64(input: &str) -> Result<i64, ParseNumError> {
    let s = input.trim();
    if s.is_empty() {
        return Err(ParseNumError::Empty);
    }
    let (negative, rest) = if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (false, s)
    };
    let (radix, digits) = if let Some(r) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        (16, r)
    } else if let Some(r) = rest.strip_prefix("0b").or_else(|| rest.strip_prefix("0B")) {
        (2, r)
    } else if let Some(r) = rest.strip_prefix("0o").or_else(|| rest.strip_prefix("0O")) {
        (8, r)
    } else {
        (10, rest)
    };

    parse_i64_signed_digits(digits, radix, negative)
}

/// Parses a signed 64-bit integer in an explicit radix (`2..=36`).
pub fn parse_i64_radix(input: &str, radix: u32) -> Result<i64, ParseNumError> {
    if !(2..=36).contains(&radix) {
        return Err(ParseNumError::InvalidRadix);
    }
    let s = input.trim();
    if s.is_empty() {
        return Err(ParseNumError::Empty);
    }
    let (negative, digits) = if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (false, s)
    };
    parse_i64_signed_digits(digits, radix, negative)
}

fn parse_i64_signed_digits(digits: &str, radix: u32, negative: bool) -> Result<i64, ParseNumError> {
    let mut saw_digit = false;
    let mut acc: i64 = 0;
    let radix_i64 = radix as i64;

    for b in digits.bytes() {
        if b == b'_' {
            continue;
        }
        let d = digit_value(b, radix).ok_or(ParseNumError::InvalidDigit)? as i64;
        saw_digit = true;
        if negative {
            acc = acc
                .checked_mul(radix_i64)
                .and_then(|v| v.checked_sub(d))
                .ok_or(ParseNumError::Underflow)?;
        } else {
            acc = acc
                .checked_mul(radix_i64)
                .and_then(|v| v.checked_add(d))
                .ok_or(ParseNumError::Overflow)?;
        }
    }

    if !saw_digit {
        return Err(ParseNumError::Empty);
    }
    Ok(acc)
}

/// Parses an unsigned 64-bit integer with optional `+`, radix prefix, and `_` separators.
pub fn parse_u64(input: &str) -> Result<u64, ParseNumError> {
    let s = input.trim();
    if s.is_empty() {
        return Err(ParseNumError::Empty);
    }
    let rest = s.strip_prefix('+').unwrap_or(s);
    if rest.starts_with('-') {
        return Err(ParseNumError::Underflow);
    }
    let (radix, digits) = if let Some(r) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        (16u64, r)
    } else if let Some(r) = rest.strip_prefix("0b").or_else(|| rest.strip_prefix("0B")) {
        (2u64, r)
    } else if let Some(r) = rest.strip_prefix("0o").or_else(|| rest.strip_prefix("0O")) {
        (8u64, r)
    } else {
        (10u64, rest)
    };

    let mut saw_digit = false;
    let mut acc: u64 = 0;
    for b in digits.bytes() {
        if b == b'_' {
            continue;
        }
        let d = digit_value(b, radix as u32).ok_or(ParseNumError::InvalidDigit)? as u64;
        saw_digit = true;
        acc = acc
            .checked_mul(radix)
            .and_then(|v| v.checked_add(d))
            .ok_or(ParseNumError::Overflow)?;
    }

    if !saw_digit {
        return Err(ParseNumError::Empty);
    }
    Ok(acc)
}

/// Parses a 64-bit floating-point number with optional `_` separators.
pub fn parse_f64(input: &str) -> Result<f64, ParseNumError> {
    let s = input.trim();
    if s.is_empty() {
        return Err(ParseNumError::Empty);
    }
    // Reject overly long strings early to bound allocation during fuzzing.
    if s.len() > 1024 {
        return Err(ParseNumError::InvalidFormat);
    }

    let mut clean = String::with_capacity(s.len());
    let mut saw_digit = false;
    for b in s.bytes() {
        if b == b'_' {
            continue;
        }
        if b.is_ascii_digit() {
            saw_digit = true;
        }
        if !b.is_ascii() {
            return Err(ParseNumError::InvalidFormat);
        }
        clean.push(b as char);
    }

    if !saw_digit {
        return Err(ParseNumError::InvalidFormat);
    }

    let val = clean.parse::<f64>().map_err(|_| ParseNumError::InvalidFormat)?;
    if val.is_nan() {
        return Err(ParseNumError::InvalidFormat);
    }
    Ok(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_signed_and_prefixed_integers() {
        assert_eq!(parse_i64("0"), Ok(0));
        assert_eq!(parse_i64("-9223372036854775808"), Ok(i64::MIN));
        assert_eq!(parse_i64("9_223_372_036_854_775_807"), Ok(i64::MAX));
        assert_eq!(parse_i64("0xff_00"), Ok(0xff00));
        assert_eq!(parse_i64("-0b1010_0101"), Ok(-0b1010_0101));
        assert_eq!(parse_i64("0o755"), Ok(0o755));
        assert_eq!(parse_i64("9223372036854775808"), Err(ParseNumError::Overflow));
        assert_eq!(parse_i64("-9223372036854775809"), Err(ParseNumError::Underflow));
    }

    #[test]
    fn parses_unsigned_and_floats() {
        assert_eq!(parse_u64("18_446_744_073_709_551_615"), Ok(u64::MAX));
        assert_eq!(parse_u64("-1"), Err(ParseNumError::Underflow));
        assert!((parse_f64("3.14_159").unwrap() - 3.14159).abs() < 1e-12);
        assert_eq!(parse_f64("NaN"), Err(ParseNumError::InvalidFormat));
    }
}
