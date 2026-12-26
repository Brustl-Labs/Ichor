//! Raw-byte fuzz target for `ichor_std::fmt` template and numeric formatters.

use ichor_std::fmt::{format_f64, format_i64, format_template, format_u64_radix, FormatArg};

use crate::mutator::ByteCursor;
use crate::FuzzTarget;

pub struct StdFormatTarget;

impl FuzzTarget for StdFormatTarget {
    const NAME: &'static str = "fuzz_std_format";

    fn run(data: &[u8]) {
        let mut cur = ByteCursor::new(data);
        let i_val = cur.next_i64();
        let u_val = cur.next_i64() as u64;
        let f_val = (cur.next_i64() as f64) / 100.0;
        let b_val = cur.next_bool();
        let radix = (cur.next_u8() % 40) as u32;
        let prec = (cur.next_u8() % 20) as usize;
        let upper = cur.next_bool();

        let _ = format_i64(i_val);
        let _ = format_u64_radix(u_val, radix, upper);
        let _ = format_f64(f_val, prec);

        let template_bytes = if data.len() > 24 { &data[24..] } else { data };
        let template = String::from_utf8_lossy(template_bytes);
        let args = [
            FormatArg::I64(i_val),
            FormatArg::U64(u_val),
            FormatArg::F64(f_val),
            FormatArg::Bool(b_val),
            FormatArg::Str("ichor"),
        ];

        // Strictly cap output size to 4 KiB to guarantee bounded memory allocation.
        if let Ok(rendered) = format_template(&template, &args, 4096) {
            assert!(rendered.len() <= 4096);
        }
    }
}
