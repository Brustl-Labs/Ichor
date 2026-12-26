//! Raw-byte fuzz target for `ichor_std::num` numeric parsers.

use crate::FuzzTarget;

pub struct StdNumericTarget;

impl FuzzTarget for StdNumericTarget {
    const NAME: &'static str = "fuzz_std_numeric";

    fn run(data: &[u8]) {
        if data.is_empty() {
            let _ = ichor_std::num::parse_i64("");
            let _ = ichor_std::num::parse_u64("");
            let _ = ichor_std::num::parse_f64("");
            return;
        }

        let radix = (data[0] % 40) as u32;
        let text = String::from_utf8_lossy(&data[1..]);

        if let Ok(v) = ichor_std::num::parse_i64(&text) {
            // Round-trip sanity check for decimal formatting.
            let formatted = ichor_std::fmt::format_i64(v);
            assert_eq!(ichor_std::num::parse_i64(&formatted), Ok(v));
        }

        let _ = ichor_std::num::parse_i64_radix(&text, radix);

        if let Ok(v) = ichor_std::num::parse_u64(&text) {
            let formatted = ichor_std::fmt::format_u64_radix(v, 10, false);
            assert_eq!(ichor_std::num::parse_u64(&formatted), Ok(v));
        }

        if let Ok(v) = ichor_std::num::parse_f64(&text) {
            assert!(!v.is_nan(), "parse_f64 must never return NaN");
        }
    }
}
