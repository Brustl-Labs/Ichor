//! Memory-safe RFC 3629 UTF-8 validation and decoding routines.

use core::fmt;

/// Error returned when a byte slice contains invalid UTF-8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Utf8Error {
    pub valid_up_to: usize,
    pub error_len: Option<usize>,
}

impl fmt::Display for Utf8Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.error_len {
            Some(len) => write!(
                f,
                "invalid UTF-8 sequence of {} byte(s) at index {}",
                len, self.valid_up_to
            ),
            None => write!(
                f,
                "incomplete UTF-8 sequence at index {}",
                self.valid_up_to
            ),
        }
    }
}

/// Decodes a single UTF-8 scalar value from the start of `bytes`.
/// Returns `(char, byte_len)` on success.
pub fn decode_next_char(bytes: &[u8]) -> Result<(char, usize), Utf8Error> {
    let Some(&b0) = bytes.first() else {
        return Err(Utf8Error {
            valid_up_to: 0,
            error_len: None,
        });
    };

    if b0 < 0x80 {
        return Ok((b0 as char, 1));
    }

    // 2-byte sequence: 0xC2..=0xDF, 0x80..=0xBF
    if (0xC2..=0xDF).contains(&b0) {
        if bytes.len() < 2 {
            return Err(Utf8Error {
                valid_up_to: 0,
                error_len: None,
            });
        }
        let b1 = bytes[1];
        if (b1 & 0xC0) != 0x80 {
            return Err(Utf8Error {
                valid_up_to: 0,
                error_len: Some(1),
            });
        }
        let cp = (((b0 & 0x1F) as u32) << 6) | ((b1 & 0x3F) as u32);
        let ch = char::from_u32(cp).ok_or(Utf8Error {
            valid_up_to: 0,
            error_len: Some(2),
        })?;
        return Ok((ch, 2));
    }

    // 3-byte sequence: 0xE0..=0xEF
    if (0xE0..=0xEF).contains(&b0) {
        if bytes.len() < 2 {
            return Err(Utf8Error {
                valid_up_to: 0,
                error_len: None,
            });
        }
        let b1 = bytes[1];
        let valid_b1 = match b0 {
            0xE0 => (0xA0..=0xBF).contains(&b1),
            0xED => (0x80..=0x9F).contains(&b1), // reject UTF-16 surrogates U+D800..=U+DFFF
            _ => (0x80..=0xBF).contains(&b1),
        };
        if !valid_b1 {
            return Err(Utf8Error {
                valid_up_to: 0,
                error_len: Some(1),
            });
        }
        if bytes.len() < 3 {
            return Err(Utf8Error {
                valid_up_to: 0,
                error_len: None,
            });
        }
        let b2 = bytes[2];
        if (b2 & 0xC0) != 0x80 {
            return Err(Utf8Error {
                valid_up_to: 0,
                error_len: Some(2),
            });
        }
        let cp = (((b0 & 0x0F) as u32) << 12) | (((b1 & 0x3F) as u32) << 6) | ((b2 & 0x3F) as u32);
        let ch = char::from_u32(cp).ok_or(Utf8Error {
            valid_up_to: 0,
            error_len: Some(3),
        })?;
        return Ok((ch, 3));
    }

    // 4-byte sequence: 0xF0..=0xF4
    if (0xF0..=0xF4).contains(&b0) {
        if bytes.len() < 2 {
            return Err(Utf8Error {
                valid_up_to: 0,
                error_len: None,
            });
        }
        let b1 = bytes[1];
        let valid_b1 = match b0 {
            0xF0 => (0x90..=0xBF).contains(&b1), // reject overlong
            0xF4 => (0x80..=0x8F).contains(&b1), // reject > U+10FFFF
            _ => (0x80..=0xBF).contains(&b1),
        };
        if !valid_b1 {
            return Err(Utf8Error {
                valid_up_to: 0,
                error_len: Some(1),
            });
        }
        if bytes.len() < 3 {
            return Err(Utf8Error {
                valid_up_to: 0,
                error_len: None,
            });
        }
        let b2 = bytes[2];
        if (b2 & 0xC0) != 0x80 {
            return Err(Utf8Error {
                valid_up_to: 0,
                error_len: Some(2),
            });
        }
        if bytes.len() < 4 {
            return Err(Utf8Error {
                valid_up_to: 0,
                error_len: None,
            });
        }
        let b3 = bytes[3];
        if (b3 & 0xC0) != 0x80 {
            return Err(Utf8Error {
                valid_up_to: 0,
                error_len: Some(3),
            });
        }
        let cp = (((b0 & 0x07) as u32) << 18)
            | (((b1 & 0x3F) as u32) << 12)
            | (((b2 & 0x3F) as u32) << 6)
            | ((b3 & 0x3F) as u32);
        let ch = char::from_u32(cp).ok_or(Utf8Error {
            valid_up_to: 0,
            error_len: Some(4),
        })?;
        return Ok((ch, 4));
    }

    Err(Utf8Error {
        valid_up_to: 0,
        error_len: Some(1),
    })
}

/// Validates an entire byte slice as RFC 3629 UTF-8 and returns a `&str`.
pub fn validate_utf8(bytes: &[u8]) -> Result<&str, Utf8Error> {
    let mut pos = 0usize;
    while pos < bytes.len() {
        match decode_next_char(&bytes[pos..]) {
            Ok((_, width)) => pos += width,
            Err(err) => {
                return Err(Utf8Error {
                    valid_up_to: pos,
                    error_len: err.error_len,
                });
            }
        }
    }
    // Every byte was validated above according to RFC 3629; use std::str::from_utf8
    // to keep the implementation 100% safe Rust.
    std::str::from_utf8(bytes).map_err(|e| Utf8Error {
        valid_up_to: e.valid_up_to(),
        error_len: e.error_len(),
    })
}

/// Decodes an arbitrary byte slice into a `String`, replacing invalid sequences
/// with U+FFFD (`\u{FFFD}`).
pub fn lossy_from_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut pos = 0usize;
    while pos < bytes.len() {
        match decode_next_char(&bytes[pos..]) {
            Ok((ch, width)) => {
                out.push(ch);
                pos += width;
            }
            Err(err) => {
                out.push('\u{FFFD}');
                let step = err.error_len.unwrap_or(bytes.len() - pos).max(1);
                pos += step;
            }
        }
    }
    out
}

/// Returns the largest valid UTF-8 character boundary `<= index`.
pub fn floor_char_boundary(s: &str, index: usize) -> usize {
    let mut idx = index.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_ascii_and_multibyte() {
        let sample = "hello 世界 🦀!";
        assert_eq!(validate_utf8(sample.as_bytes()), Ok(sample));
    }

    #[test]
    fn rejects_overlong_and_surrogates() {
        // Overlong NUL: 0xC0 0x80
        assert!(validate_utf8(&[0xC0, 0x80]).is_err());
        // UTF-16 surrogate U+D800: 0xED 0xA0 0x80
        assert!(validate_utf8(&[0xED, 0xA0, 0x80]).is_err());
        // Out of range U+110000: 0xF4 0x90 0x80 0x80
        assert!(validate_utf8(&[0xF4, 0x90, 0x80, 0x80]).is_err());
    }

    #[test]
    fn lossy_replaces_invalid_sequences() {
        let bytes = b"ok\xFF\xFEend";
        assert_eq!(lossy_from_bytes(bytes), "ok\u{FFFD}\u{FFFD}end");
    }

    #[test]
    fn floor_boundary_clamps_safely() {
        let s = "a🦀b";
        assert_eq!(floor_char_boundary(s, 0), 0);
        assert_eq!(floor_char_boundary(s, 1), 1);
        assert_eq!(floor_char_boundary(s, 2), 1);
        assert_eq!(floor_char_boundary(s, 5), 5);
        assert_eq!(floor_char_boundary(s, 99), s.len());
    }
}
