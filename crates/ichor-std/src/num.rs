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

/// Trait providing explicit checked, wrapping, and saturating integer arithmetic.
pub trait CheckedArith: Copy + Sized {
    fn checked_add(self, rhs: Self) -> Option<Self>;
    fn checked_sub(self, rhs: Self) -> Option<Self>;
    fn checked_mul(self, rhs: Self) -> Option<Self>;
    fn wrapping_add(self, rhs: Self) -> Self;
    fn wrapping_sub(self, rhs: Self) -> Self;
    fn wrapping_mul(self, rhs: Self) -> Self;
    fn saturating_add(self, rhs: Self) -> Self;
    fn saturating_sub(self, rhs: Self) -> Self;
    fn saturating_mul(self, rhs: Self) -> Self;
}

macro_rules! impl_checked_arith {
    ($($t:ty),* $(,)?) => {
        $(
            impl CheckedArith for $t {
                #[inline]
                fn checked_add(self, rhs: Self) -> Option<Self> {
                    <$t>::checked_add(self, rhs)
                }
                #[inline]
                fn checked_sub(self, rhs: Self) -> Option<Self> {
                    <$t>::checked_sub(self, rhs)
                }
                #[inline]
                fn checked_mul(self, rhs: Self) -> Option<Self> {
                    <$t>::checked_mul(self, rhs)
                }
                #[inline]
                fn wrapping_add(self, rhs: Self) -> Self {
                    <$t>::wrapping_add(self, rhs)
                }
                #[inline]
                fn wrapping_sub(self, rhs: Self) -> Self {
                    <$t>::wrapping_sub(self, rhs)
                }
                #[inline]
                fn wrapping_mul(self, rhs: Self) -> Self {
                    <$t>::wrapping_mul(self, rhs)
                }
                #[inline]
                fn saturating_add(self, rhs: Self) -> Self {
                    <$t>::saturating_add(self, rhs)
                }
                #[inline]
                fn saturating_sub(self, rhs: Self) -> Self {
                    <$t>::saturating_sub(self, rhs)
                }
                #[inline]
                fn saturating_mul(self, rhs: Self) -> Self {
                    <$t>::saturating_mul(self, rhs)
                }
            }
        )*
    };
}

impl_checked_arith!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

#[inline]
pub fn checked_add<T: CheckedArith>(a: T, b: T) -> Option<T> {
    a.checked_add(b)
}

#[inline]
pub fn checked_sub<T: CheckedArith>(a: T, b: T) -> Option<T> {
    a.checked_sub(b)
}

#[inline]
pub fn checked_mul<T: CheckedArith>(a: T, b: T) -> Option<T> {
    a.checked_mul(b)
}

#[inline]
pub fn wrapping_add<T: CheckedArith>(a: T, b: T) -> T {
    a.wrapping_add(b)
}

#[inline]
pub fn wrapping_sub<T: CheckedArith>(a: T, b: T) -> T {
    a.wrapping_sub(b)
}

#[inline]
pub fn wrapping_mul<T: CheckedArith>(a: T, b: T) -> T {
    a.wrapping_mul(b)
}

#[inline]
pub fn saturating_add<T: CheckedArith>(a: T, b: T) -> T {
    a.saturating_add(b)
}

#[inline]
pub fn saturating_sub<T: CheckedArith>(a: T, b: T) -> T {
    a.saturating_sub(b)
}

#[inline]
pub fn saturating_mul<T: CheckedArith>(a: T, b: T) -> T {
    a.saturating_mul(b)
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
    #[allow(clippy::approx_constant)]
    fn parses_unsigned_and_floats() {
        assert_eq!(parse_u64("18_446_744_073_709_551_615"), Ok(u64::MAX));
        assert_eq!(parse_u64("-1"), Err(ParseNumError::Underflow));
        assert!((parse_f64("3.14_159").unwrap() - 3.14159).abs() < 1e-12);
        assert_eq!(parse_f64("NaN"), Err(ParseNumError::InvalidFormat));
    }

    #[test]
    fn checked_wrapping_saturating_i64_edge_cases() {
        assert_eq!(checked_add(i64::MAX, 1), None);
        assert_eq!(checked_add(i64::MIN, -1), None);
        assert_eq!(checked_add(i64::MAX, 0), Some(i64::MAX));
        assert_eq!(checked_sub(i64::MIN, 1), None);
        assert_eq!(checked_sub(i64::MAX, -1), None);
        assert_eq!(checked_mul(i64::MAX, 2), None);
        assert_eq!(checked_mul(i64::MIN, -1), None);
        assert_eq!(checked_mul(i64::MIN, 0), Some(0));

        assert_eq!(wrapping_add(i64::MAX, 1), i64::MIN);
        assert_eq!(wrapping_sub(i64::MIN, 1), i64::MAX);
        assert_eq!(wrapping_mul(i64::MIN, -1), i64::MIN);
        assert_eq!(wrapping_mul(i64::MAX, 2), -2);

        assert_eq!(saturating_add(i64::MAX, 1), i64::MAX);
        assert_eq!(saturating_add(i64::MIN, -1), i64::MIN);
        assert_eq!(saturating_sub(i64::MIN, 1), i64::MIN);
        assert_eq!(saturating_sub(i64::MAX, -1), i64::MAX);
        assert_eq!(saturating_mul(i64::MAX, 2), i64::MAX);
        assert_eq!(saturating_mul(i64::MIN, -1), i64::MAX);
        assert_eq!(saturating_mul(i64::MAX, -2), i64::MIN);
    }

    #[test]
    fn checked_wrapping_saturating_u64_edge_cases() {
        assert_eq!(checked_add(u64::MAX, 1u64), None);
        assert_eq!(checked_sub(0u64, 1u64), None);
        assert_eq!(checked_mul(u64::MAX, 2u64), None);
        assert_eq!(checked_mul(u64::MAX, 0u64), Some(0u64));

        assert_eq!(wrapping_add(u64::MAX, 1u64), 0u64);
        assert_eq!(wrapping_sub(0u64, 1u64), u64::MAX);
        assert_eq!(wrapping_mul(u64::MAX, 2u64), u64::MAX - 1);

        assert_eq!(saturating_add(u64::MAX, 1u64), u64::MAX);
        assert_eq!(saturating_sub(0u64, 1u64), 0u64);
        assert_eq!(saturating_mul(u64::MAX, 2u64), u64::MAX);
    }
}
