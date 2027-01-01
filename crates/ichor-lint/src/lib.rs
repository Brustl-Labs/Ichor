pub mod cache;
pub mod config;
pub mod fix;
pub mod report;
pub mod rules;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ichor_ast::Item;
use ichor_span::{collect_and_sort, Diagnostic, Span, DEFAULT_MAX_ERRORS_PER_FILE};

pub use cache::{LintCache, LintCacheStats, LINT_CACHE_FILENAME};
pub use config::{LintConfig, LintGroup, RuleLevel, LINT_CONFIG_FILENAME};
pub use fix::{apply_fixes_validated, validate_source_in_memory, FixOutcome, SkippedFix};
pub use report::{render_lint_json, render_lint_stats_summary};
pub use rules::{lookup_rule, LintRuleMeta, BUILTIN_LINT_RULES};

/// Options controlling a lint run.
#[derive(Debug, Clone, Default)]
pub struct LintOptions {
    pub fix: bool,
    pub dry_run: bool,
    pub use_cache: bool,
    pub cache_dir: Option<PathBuf>,
}

/// Complete output of linting a single source buffer.
#[derive(Debug, Clone)]
pub struct LintFileResult {
    pub file: String,
    pub diagnostics: Vec<Diagnostic>,
    pub fix_outcome: Option<FixOutcome>,
    pub cache_stats: LintCacheStats,
}

/// Lints a single `.ichor` source buffer with optional per-definition caching and autofix.
pub fn lint_source(
    file: &str,
    source: &str,
    config: &LintConfig,
    cache: Option<&mut LintCache>,
    opts: &LintOptions,
) -> LintFileResult {
    let (mut diagnostics, cache_stats) = run_lint_pass(file, source, config, cache);

    let mut fix_outcome = None;
    if opts.fix {
        let outcome = apply_fixes_validated(file, source, &diagnostics);
        if outcome.changed && !opts.dry_run {
            // Re-lint the updated buffer so reported diagnostics reflect remaining issues.
            let (remaining, _) = run_lint_pass(file, &outcome.updated, config, None);
            diagnostics = remaining;
        }
        fix_outcome = Some(outcome);
    }

    LintFileResult {
        file: file.to_string(),
        diagnostics,
        fix_outcome,
        cache_stats,
    }
}

/// Lints a single file on disk, optionally writing validated fixes back to disk (unless `dry_run`).
pub fn lint_file(
    path: &Path,
    config: &LintConfig,
    cache: Option<&mut LintCache>,
    opts: &LintOptions,
) -> Result<LintFileResult, String> {
    let source = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read `{}`: {}", path.display(), e))?;
    let file_str = path.display().to_string();
    let res = lint_source(&file_str, &source, config, cache, opts);

    if opts.fix && !opts.dry_run {
        if let Some(outcome) = &res.fix_outcome {
            if outcome.changed {
                std::fs::write(path, &outcome.updated)
                    .map_err(|e| format!("failed to write `{}`: {}", path.display(), e))?;
            }
        }
    }

    Ok(res)
}

fn run_lint_pass(
    file: &str,
    source: &str,
    config: &LintConfig,
    mut cache: Option<&mut LintCache>,
) -> (Vec<Diagnostic>, LintCacheStats) {
    let mut stats = LintCacheStats::default();

    let tokens = match ichor_lexer::lex(source) {
        Ok(toks) => toks,
        Err(errs) => {
            let diags = errs
                .into_iter()
                .map(|d| d.with_file(file.to_string()))
                .collect();
            return (collect_and_sort(diags, DEFAULT_MAX_ERRORS_PER_FILE), stats);
        }
    };

    let (program, parse_errs) = ichor_parser::parse_lossy(&tokens);
    let mut all_diags: Vec<Diagnostic> = parse_errs
        .into_iter()
        .map(|d| d.with_file(file.to_string()))
        .collect();

    let cfg_fp = config.config_fingerprint();

    // Per-definition cached lint checks (inspired by `blood/compiler/lint/ask.blood`).
    for (idx, item) in program.items.iter().enumerate() {
        let (def_kind, def_name, def_span) = item_cache_identity(item, idx);
        let slice = slice_span(source, def_span);
        let body_fp = LintCache::fingerprint_def(slice);

        if let Some(c) = cache.as_deref() {
            if let Some(cached) = c.get(file, def_kind, &def_name, &body_fp, &cfg_fp, def_span) {
                stats.cache_hits += 1;
                all_diags.extend(cached);
                continue;
            }
        }

        stats.cache_misses += 1;
        let item_diags = rules::lint_item(file, source, item, config);
        if let Some(c) = cache.as_deref_mut() {
            c.insert(file, def_kind, &def_name, body_fp, cfg_fp.clone(), def_span, &item_diags);
        }
        all_diags.extend(item_diags);
    }

    // Module-level cross-definition lint checks (unused_function, unused_import).
    all_diags.extend(rules::lint_module_level(file, source, &program, config));

    let sorted = collect_and_sort(all_diags, DEFAULT_MAX_ERRORS_PER_FILE);
    (sorted, stats)
}

fn item_cache_identity(item: &Item, idx: usize) -> (&'static str, String, Span) {
    match item {
        Item::Function(f) => ("fn", f.name.clone(), f.span),
        Item::Struct(s) => ("struct", s.name.clone(), s.span),
        Item::Enum(e) => ("enum", e.name.clone(), e.span),
        Item::Trait(t) => ("trait", t.name.clone(), t.span),
        Item::Impl(i) => ("impl", format!("impl_{}", idx), i.span),
        Item::TraitImpl(ti) => ("trait_impl", format!("{}_{}", ti.trait_kind, ti.target_type), ti.span),
        Item::Effect(e) => ("effect", e.name.clone(), e.span),
        Item::TypeAlias(ta) => ("type", ta.name.clone(), ta.span),
        Item::Const(c) => ("const", c.name.clone(), c.span),
        Item::Static(s) => ("static", s.name.clone(), s.span),
        Item::Mod(m) => ("mod", m.name.clone(), m.span),
        Item::ExternFn(e) => ("extern_fn", e.name.clone(), e.span),
        Item::Import(i) => ("import", format!("{}_{}", i.path.join("::"), idx), i.span),
    }
}

fn slice_span(source: &str, span: Span) -> &str {
    let s = span.start.min(source.len());
    let e = span.end.min(source.len()).max(s);
    if source.is_char_boundary(s) && source.is_char_boundary(e) {
        &source[s..e]
    } else {
        ""
    }
}

/// Convenience helper for building a `sources` map for `render_lint_json`.
pub fn build_source_map(results: &[(String, String)]) -> HashMap<String, String> {
    results.iter().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ichor_span::{DiagnosticFix, FixApplicability, Severity};

    #[test]
    fn lint_rules_cover_idiom_naming_performance_and_dead_code() {
        let src = r#"
struct bad_struct {
    BadField: i64,
}

const bad_const: i64 = 10;

fn BadFunc() -> i64 {
    let mut unused_var = 42;
    let mut never_mutated = 1;
    let flag = true;
    if (flag == true) {
    }
    let dbl = !!flag;
    let mut i = 0;
    while i < 3 {
        let c = never_mutated.clone();
        i = i + 1;
        let _ = c;
    }
    let lit_clone = 5.clone();
    let _ = lit_clone;
    let _ = dbl;
    return 0;
    let dead_after_ret = 99;
}

fn unused_helper() -> i64 {
    return 1;
}

fn main() {
    let _ = BadFunc();
}
"#;
        let res = lint_source("test.ichor", src, &LintConfig::default(), None, &LintOptions::default());
        let codes: Vec<&str> = res.diagnostics.iter().map(|d| d.code).collect();

        assert!(codes.contains(&"W0712"), "expected non_pascal_case_type, got {:?}", codes);
        assert!(codes.contains(&"W0713"), "expected non_screaming_snake_const, got {:?}", codes);
        assert!(codes.contains(&"W0710"), "expected non_snake_case_fn, got {:?}", codes);
        assert!(codes.contains(&"W0711"), "expected non_snake_case_var, got {:?}", codes);
        assert!(codes.contains(&"W0702"), "expected redundant_parens, got {:?}", codes);
        assert!(codes.contains(&"W0703"), "expected empty_block, got {:?}", codes);
        assert!(codes.contains(&"W0704"), "expected bool_comparison, got {:?}", codes);
        assert!(codes.contains(&"W0706"), "expected double_negation, got {:?}", codes);
        assert!(codes.contains(&"W0720"), "expected clone_in_loop, got {:?}", codes);
        assert!(codes.contains(&"W0721"), "expected redundant_clone, got {:?}", codes);
        assert!(codes.contains(&"W0730"), "expected unused_variable, got {:?}", codes);
        assert!(codes.contains(&"W0731"), "expected unused_mut, got {:?}", codes);
        assert!(codes.contains(&"W0732"), "expected unreachable_code, got {:?}", codes);
        assert!(codes.contains(&"W0733"), "expected unused_function, got {:?}", codes);
    }

    #[test]
    fn autofix_dry_run_and_apply_preserve_syntax_validity() {
        let src = r#"fn main() {
    let mut x = 1;
    let unused = 2;
    let flag = true;
    if (flag) {
        println_i64(x);
    }
    let cmp = flag == true;
    let y = !!cmp;
    let z = 7.clone();
    let _ = y;
    let _ = z;
}
"#;
        let dry = lint_source(
            "demo.ichor",
            src,
            &LintConfig::default(),
            None,
            &LintOptions {
                fix: true,
                dry_run: true,
                ..Default::default()
            },
        );
        let outcome = dry.fix_outcome.expect("fix outcome");
        assert!(outcome.changed);
        assert!(outcome.applied_count >= 5);
        assert!(outcome.skipped.is_empty(), "skipped: {:?}", outcome.skipped);
        assert!(outcome.updated.contains("let x = 1;"));
        assert!(outcome.updated.contains("let _unused = 2;"));
        assert!(outcome.updated.contains("if flag {"));
        assert!(outcome.updated.contains("let cmp = flag;"));
        assert!(outcome.updated.contains("let y = cmp;"));
        assert!(outcome.updated.contains("let z = 7;"));
        assert!(validate_source_in_memory(&outcome.updated).is_ok());
    }

    #[test]
    fn autofix_rolls_back_invalid_edit_in_memory() {
        let src = "fn main() {\n    let x = 1;\n    println_i64(x);\n}\n";
        let start = src.find("let x = 1;").unwrap();
        let bad_diag = Diagnostic::warning("W0704", "synthetic bad fix", Span::new(start, start + 10))
            .with_file("bad.ichor")
            .with_fix(DiagnosticFix::new(
                "corrupt syntax",
                Span::new(start, start + 10),
                "let = ;;; {{{",
                FixApplicability::MachineApplicable,
            ));

        let outcome = apply_fixes_validated("bad.ichor", src, &[bad_diag]);
        assert!(!outcome.changed, "invalid fix must be rolled back");
        assert_eq!(outcome.applied_count, 0);
        assert_eq!(outcome.skipped.len(), 1);
        assert_eq!(outcome.updated, src);
    }

    #[test]
    fn per_definition_cache_hits_unchanged_fn_and_rebases_spans() {
        let mut cache = LintCache::default();
        let cfg = LintConfig::default();

        let v1 = r#"fn first_fn() {
    let a = 1;
    println_i64(a);
}

fn second_fn() {
    let unused_in_second = 10;
}
"#;
        let r1 = lint_source("cached.ichor", v1, &cfg, Some(&mut cache), &LintOptions::default());
        assert_eq!(r1.cache_stats.cache_hits, 0);
        assert_eq!(r1.cache_stats.cache_misses, 2);

        // Edit ONLY `first_fn` (adding extra lines to shift `second_fn`'s byte offsets!)
        let v2 = r#"fn first_fn() {
    let a = 1;
    let b = 2;
    println_i64(a + b);
}

fn second_fn() {
    let unused_in_second = 10;
}
"#;
        let r2 = lint_source("cached.ichor", v2, &cfg, Some(&mut cache), &LintOptions::default());
        assert_eq!(r2.cache_stats.cache_hits, 1, "second_fn should hit cache");
        assert_eq!(r2.cache_stats.cache_misses, 1, "only first_fn should miss");

        let unused_diag = r2.diagnostics.iter().find(|d| d.code == "W0730").expect("W0730");
        assert_eq!(&v2[unused_diag.span.start..unused_diag.span.end], "unused_in_second");
    }

    #[test]
    fn config_loading_supports_json_lexicon_overrides_and_exclusions() {
        let json = r#"{
            "lexicon": true,
            "performance": false,
            "rules": {
                "unused_variable": "error",
                "W0701": "off"
            },
            "exclude": ["tests/**", "generated/*.ichor"]
        }"#;
        let cfg = LintConfig::parse_json(json).expect("valid config");
        assert!(cfg.lexicon);
        assert!(!cfg.performance);
        assert!(cfg.is_excluded(Path::new("tests/foo/bar.ichor")));
        assert!(cfg.is_excluded(Path::new("generated/out.ichor")));
        assert!(!cfg.is_excluded(Path::new("src/main.ichor")));

        let src = r#"fn get(x: i64) -> i64 {
    let unused = 1;
    let y = x.clone();
    return y;
}
"#;
        let res = lint_source("src/main.ichor", src, &cfg, None, &LintOptions::default());
        // W0714 enabled via lexicon: true
        assert!(res.diagnostics.iter().any(|d| d.code == "W0714"));
        // W0701 disabled via rules override
        assert!(!res.diagnostics.iter().any(|d| d.code == "W0701"));
        // W0730 upgraded to Error via rules override
        let unused = res.diagnostics.iter().find(|d| d.code == "W0730").unwrap();
        assert_eq!(unused.severity, Severity::Error);
    }

    #[test]
    fn json_output_contains_code_span_severity_message_and_fix() {
        let src = "fn main() {\n    let unused = 1;\n}\n";
        let res = lint_source("demo.ichor", src, &LintConfig::default(), None, &LintOptions::default());
        let mut sources = HashMap::new();
        sources.insert("demo.ichor".to_string(), src.to_string());
        let json_str = render_lint_json(&sources, &res.diagnostics);
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed["schema_version"], ichor_span::DIAGNOSTIC_SCHEMA_VERSION);
        assert_eq!(parsed["ok"], true);
        let d = &parsed["diagnostics"][0];
        assert_eq!(d["code"], "W0730");
        assert_eq!(d["code_name"], "unused_variable");
        assert_eq!(d["code_id"], 730);
        assert_eq!(d["category"], "lint");
        assert_eq!(d["severity"], "warning");
        assert_eq!(d["spans"][0]["file"], "demo.ichor");
        assert_eq!(d["spans"][0]["is_primary"], true);
        assert!(d["message"].as_str().unwrap().contains("unused"));
        assert_eq!(d["spans"][0]["start_line"].as_u64().unwrap(), 2);
        assert!(d["notes"].is_array());
        assert_eq!(d["fixes"][0]["replacement"], "_unused");
    }
}
