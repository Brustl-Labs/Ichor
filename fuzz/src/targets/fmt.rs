//! In-process fuzz target for `ichor-fmt` CST parsing and canonical source formatting.

use crate::FuzzTarget;

pub struct FmtTarget;

impl FuzzTarget for FmtTarget {
    const NAME: &'static str = "fuzz_fmt";

    fn run(data: &[u8]) {
        let src = String::from_utf8_lossy(data);
        let _ = ichor_fmt::parse_cst_lossy(&src);
        let _ = ichor_fmt::format_source(&src);
        let _ = ichor_fmt::check_source("fuzz.ichor", &src);
    }
}
