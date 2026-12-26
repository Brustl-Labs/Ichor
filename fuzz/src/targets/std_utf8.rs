//! Raw-byte fuzz target for `ichor_std::utf8` with differential checks against `std::str::from_utf8`.

use crate::FuzzTarget;

pub struct StdUtf8Target;

impl FuzzTarget for StdUtf8Target {
    const NAME: &'static str = "fuzz_std_utf8";

    fn run(data: &[u8]) {
        let ichor_res = ichor_std::utf8::validate_utf8(data);
        let std_res = std::str::from_utf8(data);

        // Differential invariant: `ichor_std::utf8::validate_utf8` must agree with
        // Rust's RFC 3629 `std::str::from_utf8` on validity and error offset.
        match (ichor_res, std_res) {
            (Ok(a), Ok(b)) => {
                assert_eq!(a, b);
                // Exercise floor_char_boundary at several offsets.
                for step in [0, 1, a.len() / 2, a.len(), a.len().saturating_add(5)] {
                    let bnd = ichor_std::utf8::floor_char_boundary(a, step);
                    assert!(a.is_char_boundary(bnd));
                }
            }
            (Err(a), Err(b)) => {
                assert_eq!(a.valid_up_to, b.valid_up_to());
                assert_eq!(a.error_len, b.error_len());
            }
            (Ok(_), Err(e)) => {
                panic!("ichor_std::utf8 accepted invalid UTF-8 at {}", e.valid_up_to());
            }
            (Err(e), Ok(_)) => {
                panic!("ichor_std::utf8 rejected valid UTF-8 at {}", e.valid_up_to);
            }
        }

        // Lossy decoding must always produce valid UTF-8 and match std::String::from_utf8_lossy.
        let lossy = ichor_std::utf8::lossy_from_bytes(data);
        let std_lossy = String::from_utf8_lossy(data);
        assert_eq!(lossy, std_lossy);
    }
}
