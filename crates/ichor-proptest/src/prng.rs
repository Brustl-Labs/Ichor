//! Deterministic pseudo-random number generator for reproducible property tests.
//!
//! Never reads wall-clock time or OS entropy; every sequence is a pure function
//! of its 64-bit seed.

/// SplitMix64 mixer used to seed Xoroshiro128++ and derive independent sub-seeds.
#[inline]
pub fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Deterministic 64-bit FNV-1a hash used to derive default per-test base seeds
/// without any wall-clock or OS randomness dependence.
pub fn deterministic_test_seed(test_name: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in test_name.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    splitmix64(hash)
}

/// Parses a 64-bit seed from hexadecimal (`0x...` or 16 hex chars) or decimal.
pub fn parse_seed(raw: &str) -> Result<u64, String> {
    let s = raw.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16)
            .map_err(|e| format!("invalid hex seed `{}`: {}", raw, e))
    } else if s.chars().all(|c| c.is_ascii_digit()) && !s.is_empty() {
        s.parse::<u64>()
            .map_err(|e| format!("invalid decimal seed `{}`: {}", raw, e))
    } else {
        u64::from_str_radix(s, 16)
            .map_err(|e| format!("invalid seed `{}` (expected 0x<hex> or decimal u64): {}", raw, e))
    }
}

/// Formats a seed in canonical lowercase `0x0123456789abcdef` form.
pub fn format_seed(seed: u64) -> String {
    format!("0x{:016x}", seed)
}

/// Deterministic Xoroshiro128++ PRNG.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestRng {
    s0: u64,
    s1: u64,
}

impl TestRng {
    /// Creates a new deterministic PRNG from a 64-bit seed.
    pub fn from_seed(seed: u64) -> Self {
        let s0 = splitmix64(seed);
        let s1 = splitmix64(s0);
        // Guard against the all-zero absorbing state.
        if s0 == 0 && s1 == 0 {
            Self {
                s0: 0x9e37_79b9_7f4a_7c15,
                s1: 0xd1b5_4a32_d192_ed03,
            }
        } else {
            Self { s0, s1 }
        }
    }

    /// Derives an independent child PRNG without advancing the parent by an unbounded amount.
    pub fn fork(&mut self) -> Self {
        Self::from_seed(self.next_u64())
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        let s0 = self.s0;
        let mut s1 = self.s1;
        let result = s0.wrapping_add(s1).rotate_left(17).wrapping_add(s0);

        s1 ^= s0;
        self.s0 = s0.rotate_left(49) ^ s1 ^ (s1 << 21);
        self.s1 = s1.rotate_left(28);
        result
    }

    #[inline]
    pub fn next_bool(&mut self) -> bool {
        (self.next_u64() >> 63) != 0
    }

    /// Returns `true` with approximate probability `numerator / denominator`.
    #[inline]
    pub fn next_ratio(&mut self, numerator: u64, denominator: u64) -> bool {
        if denominator == 0 || numerator == 0 {
            return false;
        }
        if numerator >= denominator {
            return true;
        }
        self.gen_range_u64(0, denominator) < numerator
    }

    /// Unbiased uniform integer in `[low, high)`.
    pub fn gen_range_u64(&mut self, low: u64, high: u64) -> u64 {
        assert!(low < high, "gen_range_u64 requires low < high");
        let span = high - low;
        let zone = u64::MAX - (u64::MAX % span);
        loop {
            let v = self.next_u64();
            if v < zone {
                return low + (v % span);
            }
        }
    }

    /// Uniform `usize` in `[low, high]` (inclusive).
    pub fn gen_inclusive_usize(&mut self, low: usize, high: usize) -> usize {
        assert!(low <= high, "gen_inclusive_usize requires low <= high");
        if low == high {
            return low;
        }
        let span = (high - low) as u64;
        if span == u64::MAX {
            self.next_u64() as usize
        } else {
            low + self.gen_range_u64(0, span + 1) as usize
        }
    }

    /// Uniform `i64` in `[low, high]` (inclusive).
    pub fn gen_inclusive_i64(&mut self, low: i64, high: i64) -> i64 {
        assert!(low <= high, "gen_inclusive_i64 requires low <= high");
        if low == high {
            return low;
        }
        let span = (high as i128 - low as i128) as u128;
        if span >= u64::MAX as u128 {
            // Full range or near-full range fallback
            let v = self.next_u64() as i64;
            if v >= low && v <= high {
                v
            } else {
                low + ((self.next_u64() as u128 % (span + 1)) as i128) as i64
            }
        } else {
            let offset = self.gen_range_u64(0, span as u64 + 1);
            (low as i128 + offset as i128) as i64
        }
    }

    /// Picks a random element from a non-empty slice.
    pub fn choose<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        assert!(!items.is_empty(), "choose requires a non-empty slice");
        let idx = self.gen_inclusive_usize(0, items.len() - 1);
        &items[idx]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prng_is_deterministic_for_same_seed() {
        let mut a = TestRng::from_seed(0x1234_5678_9abc_def0);
        let mut b = TestRng::from_seed(0x1234_5678_9abc_def0);
        for _ in 0..128 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
    }

    #[test]
    fn parse_and_format_seed_roundtrip() {
        let seed = 0xdead_beef_cafe_babe;
        let formatted = format_seed(seed);
        assert_eq!(formatted, "0xdeadbeefcafebabe");
        assert_eq!(parse_seed(&formatted).unwrap(), seed);
        assert_eq!(parse_seed(&seed.to_string()).unwrap(), seed);
    }
}
