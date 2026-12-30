//! In-process fuzz target for `ichor-lint` diagnostics and dry-run autofix validation.

use ichor_lint::{lint_source, LintConfig, LintOptions};

use crate::FuzzTarget;

pub struct LintTarget;

impl FuzzTarget for LintTarget {
    const NAME: &'static str = "fuzz_lint";

    fn run(data: &[u8]) {
        let src = String::from_utf8_lossy(data);
        let config = LintConfig::default();

        let opts_check = LintOptions::default();
        let _ = lint_source("fuzz.ichor", &src, &config, None, &opts_check);

        let opts_fix_dry = LintOptions {
            fix: true,
            dry_run: true,
            use_cache: false,
            cache_dir: None,
        };
        let _ = lint_source("fuzz.ichor", &src, &config, None, &opts_fix_dry);
    }
}
