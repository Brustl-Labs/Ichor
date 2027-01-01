use std::collections::HashMap;

use ichor_span::{render_json, Diagnostic};

use crate::cache::LintCacheStats;
use crate::fix::SkippedFix;

/// Renders lint diagnostics in the shared v1 JSON diagnostic schema (`docs/diagnostics-schema-v1.json`).
pub fn render_lint_json(
    sources: &HashMap<String, String>,
    diagnostics: &[Diagnostic],
) -> String {
    render_json(sources, "<input>", diagnostics)
}

/// Formats lint execution statistics (applied/skipped fixes and cache hits/misses)
/// for verbose/stderr logging without polluting the v1 JSON diagnostic payload.
pub fn render_lint_stats_summary(
    applied_fixes: usize,
    skipped_fixes: &[SkippedFix],
    cache_stats: LintCacheStats,
) -> String {
    format!(
        "lint-stats: applied_fixes={} skipped_fixes={} cache_hits={} cache_misses={}",
        applied_fixes,
        skipped_fixes.len(),
        cache_stats.cache_hits,
        cache_stats.cache_misses,
    )
}
