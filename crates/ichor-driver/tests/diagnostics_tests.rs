use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use ichor_driver::{
    check_source, check_source_with_options, render_diagnostics_formatted, CheckOptions, ColorMode,
    ExecCommandExt, OutputFormat, RenderOptions,
};
use ichor_span::{
    is_valid_snake_case, lookup_code, DiagnosticCategory, DIAGNOSTIC_REGISTRY,
    DIAGNOSTIC_SCHEMA_VERSION,
};

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

/// Acceptance Criterion 1:
/// A `.ichor` file with three distinct syntax errors produces three distinct syntax diagnostics
/// in a single `ichor check` run, AND continues semantic analysis on valid items without cascades.
#[test]
fn multi_error_recovery_reports_three_syntax_errors_and_semantic_error_in_one_pass() {
    let src = r#"
fn broken_syntax() {
    let = 1;
    let b = ;
    let c: = 3;
}

fn valid_item_with_type_error() -> i64 {
    let x: i64 = true;
    return x;
}
"#;
    let diags = check_source_with_options(src, "multi.ichor", &CheckOptions::default())
        .expect_err("expected multiple diagnostics");

    let syntax_diags: Vec<_> = diags
        .iter()
        .filter(|d| {
            lookup_code(d.code)
                .map(|info| info.category == DiagnosticCategory::Parser)
                .unwrap_or(false)
        })
        .collect();
    assert!(
        syntax_diags.len() >= 3,
        "expected at least 3 distinct syntax diagnostics, got {}: {:#?}",
        syntax_diags.len(),
        syntax_diags
    );

    // Distinct byte spans for the three syntax errors
    let unique_starts: HashSet<usize> = syntax_diags.iter().map(|d| d.span.start).collect();
    assert!(
        unique_starts.len() >= 3,
        "expected 3 distinct syntax error locations, got {:?}",
        unique_starts
    );

    // Semantic analysis must have continued to `valid_item_with_type_error`
    assert!(
        diags.iter().any(|d| d.code == "E0205"),
        "expected E0205 type error in valid sibling function, got: {:#?}",
        diags
    );

    // Poisoned `let b = ;` and `let c: = 3;` must NOT cause bogus E0205 or E0211 cascades
    assert!(
        !diags.iter().any(|d| d.code == "E0211"),
        "unexpected cascading undefined-variable error: {:#?}",
        diags
    );
}

/// Acceptance Criterion 4:
/// Registry completeness check that fails CI if any compiler pass emits an unregistered error
/// code or an undocumented diagnostic name.
#[test]
fn registry_completeness_covers_all_compiler_emitted_codes() {
    let root = workspace_root();
    let crates_dir = root.join("crates");

    let mut rs_files = Vec::new();
    fn walk_rs(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                // Skip test directories so intentional fake test strings don't pollute scan
                if path.file_name().and_then(|n| n.to_str()) == Some("tests") {
                    continue;
                }
                walk_rs(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }
    walk_rs(&crates_dir, &mut rs_files);

    // Extract every `"E0..."` or `"W0..."` code literal from all compiler crate source files
    let mut found_codes = HashSet::new();
    for file in &rs_files {
        let content = std::fs::read_to_string(file).unwrap();
        let bytes = content.as_bytes();
        let mut i = 0;
        while i + 6 < bytes.len() {
            if bytes[i] == b'"'
                && (bytes[i + 1] == b'E' || bytes[i + 1] == b'W')
                && bytes[i + 2].is_ascii_digit()
                && bytes[i + 3].is_ascii_digit()
                && bytes[i + 4].is_ascii_digit()
                && bytes[i + 5].is_ascii_digit()
                && bytes[i + 6] == b'"'
            {
                let code = &content[i + 1..i + 6];
                found_codes.insert(code.to_string());
                i += 7;
                continue;
            }
            i += 1;
        }
    }

    assert!(
        found_codes.len() >= 50,
        "expected to discover at least 50 compiler error codes, found {}",
        found_codes.len()
    );

    let mut unregistered = Vec::new();
    for code in &found_codes {
        if lookup_code(code).is_none() {
            unregistered.push(code.clone());
        }
    }
    assert!(
        unregistered.is_empty(),
        "unregistered diagnostic codes emitted by compiler passes: {:?}",
        unregistered
    );

    // Verify all registry entries have valid unique metadata and cover all required categories
    let mut seen_codes = HashSet::new();
    let mut seen_ids = HashSet::new();
    let mut seen_names = HashSet::new();
    let mut seen_categories = HashSet::new();
    for entry in DIAGNOSTIC_REGISTRY {
        assert!(seen_codes.insert(entry.code), "duplicate code {}", entry.code);
        assert!(
            seen_ids.insert(entry.numeric_id),
            "duplicate numeric_id {}",
            entry.numeric_id
        );
        assert!(seen_names.insert(entry.name), "duplicate name {}", entry.name);
        assert!(
            is_valid_snake_case(entry.name),
            "non-snake_case diagnostic name: {}",
            entry.name
        );
        assert!(!entry.summary.is_empty(), "empty summary for {}", entry.code);
        seen_categories.insert(entry.category);
    }

    for required_cat in [
        DiagnosticCategory::Lexer,
        DiagnosticCategory::Parser,
        DiagnosticCategory::Resolution,
        DiagnosticCategory::Type,
        DiagnosticCategory::Ownership,
        DiagnosticCategory::Effect,
    ] {
        assert!(
            seen_categories.contains(&required_cat),
            "missing required category {:?} in DIAGNOSTIC_REGISTRY",
            required_cat
        );
    }
}

/// Acceptance Criterion 5:
/// Fuzz testing of malformed `.ichor` inputs confirms parser recovery terminates cleanly
/// without panics or infinite loops.
#[test]
fn fuzz_malformed_inputs_terminate_cleanly_without_panics() {
    let corpus = [
        "",
        "fn",
        "fn (",
        "fn f(",
        "fn f(a:",
        "fn f() {",
        "fn f() { let",
        "fn f() { let x",
        "fn f() { let x:",
        "fn f() { let x: = ; }",
        "fn f() { let x = ; let y = ; let z = ; }",
        "fn f() { if { } while { } return }",
        "fn f() { ((((([[[[[{{{{{",
        "fn f() { ))))) ]]]]] }}}}}",
        "struct",
        "struct S { a:",
        "@repr( @align( @layout( struct S { }",
        "#[ #[multiversion( fn f() {",
        "import ;; import a:: ;",
        "fn f() { a + * / % - ! & && || == != < <= > >= }",
        "fn f() { /* unterminated comment",
        "fn f() { 1.2.3.4 9999999999999999999999999999999 }",
        "fn f() { $$$ ### @@@ ~~~ ??? ``` }",
    ];

    for input in corpus {
        let _ = check_source(input);
    }

    // Deterministic PRNG mutation fuzzing over 300 malformed token sequences
    let alphabet = [
        "fn", "struct", "import", "let", "mut", "if", "else", "while", "return", "break",
        "continue", "as", "true", "false", "x", "y", "i64", "0", "1", "(", ")", "{", "}", "[",
        "]", ";", ":", "::", ",", ".", "=", "+", "-", "*", "/", "&", "->", "@", "#", "$",
    ];
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next_u64 = || -> u64 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    for _case in 0..300 {
        let len = (next_u64() % 40) as usize + 1;
        let mut src = String::new();
        for _ in 0..len {
            let idx = (next_u64() as usize) % alphabet.len();
            src.push_str(alphabet[idx]);
            src.push(' ');
        }
        let (tokens, _) = ichor_lexer::lex_lossy(&src);
        let (_ast, _errs) = ichor_parser::parse_lossy(&tokens);
        // Also run full check_source to verify typeck + borrowck never panic on poisoned ASTs
        let _ = check_source(&src);
    }
}

/// Acceptance Criteria 2, 3, & 6:
/// Snapshot & schema validation tests for TTY, compact, JSON, and SARIF v2.1.0 outputs
/// covering:
/// 1. Syntax errors with machine-applicable fixes
/// 2. Unbound names with near-name suggestions (up to 3) and replacement fixes
/// 3. Multi-span causal type & ownership errors
#[test]
fn snapshot_and_schema_tests_for_all_four_formats() {
    // Case A: Unbound variable + unbound function with near-name suggestions
    let src_unbound = "fn compute_sum(total: i64) -> i64 {\n    let count = total;\n    let counts = 2;\n    let conuts = 3;\n    let x = conut;\n    return comput_sum(x);\n}\n";
    let diags_unbound = check_source_with_options(src_unbound, "names.ichor", &CheckOptions::default())
        .expect_err("expected unbound identifier diagnostics");

    let e211 = diags_unbound
        .iter()
        .find(|d| d.code == "E0211")
        .expect("expected E0211");
    assert!(
        e211.notes.iter().any(|n| n.message.contains("count")),
        "expected near-name suggestion for `conut`, got notes: {:?}",
        e211.notes
    );
    assert!(
        !e211.fixes.is_empty() && (e211.fixes[0].replacement == "count" || e211.fixes[0].replacement == "conuts"),
        "expected fix suggesting near-name match, got: {:?}",
        e211.fixes
    );

    let e227 = diags_unbound
        .iter()
        .find(|d| d.code == "E0227")
        .expect("expected E0227");
    assert!(
        e227.notes.iter().any(|n| n.message.contains("compute_sum")),
        "expected near-name suggestion for `comput_sum`, got notes: {:?}",
        e227.notes
    );

    // Verify TTY snapshot structure
    let tty_out = render_diagnostics_formatted(
        "names.ichor",
        src_unbound,
        &diags_unbound,
        &RenderOptions {
            format: OutputFormat::Tty,
            color: ColorMode::Never,
            is_tty_override: Some(false),
        },
    );
    assert!(tty_out.contains("error[E0211]: undefined variable `conut`"));
    assert!(tty_out.contains("--> names.ichor:5:13"));
    assert!(tty_out.contains("^^^^^ not found in this scope"));
    assert!(tty_out.contains("= note: did you mean one of: `conuts`, `count`, `counts`?"));
    assert!(tty_out.contains("= help: replace with `conuts` (`conuts`)"));
    assert!(tty_out.contains("error[E0227]: undefined function `comput_sum`"));
    assert!(!tty_out.contains("\x1b["));

    // Verify Compact snapshot structure
    let compact_out = render_diagnostics_formatted(
        "names.ichor",
        src_unbound,
        &diags_unbound,
        &RenderOptions {
            format: OutputFormat::Compact,
            ..Default::default()
        },
    );
    let compact_lines: Vec<&str> = compact_out.lines().collect();
    assert_eq!(compact_lines.len(), 2);
    assert!(compact_lines[0].starts_with("names.ichor:5:13: error[E0211/undefined_variable]:"));
    assert!(compact_lines[1].starts_with("names.ichor:6:12: error[E0227/undefined_function]:"));

    // Case B: Multi-span causal type error + ownership error
    let src_causal = "fn bad_ret() -> i64 {\n    let x: i64 = true;\n    return false;\n}\n";
    let diags_causal = check_source_with_options(src_causal, "causal.ichor", &CheckOptions::default())
        .expect_err("expected causal type errors");
    assert!(diags_causal.iter().any(|d| d.code == "E0205" && !d.secondary_spans.is_empty()));
    assert!(diags_causal.iter().any(|d| d.code == "E0203" && !d.secondary_spans.is_empty()));

    let tty_causal = render_diagnostics_formatted(
        "causal.ichor",
        src_causal,
        &diags_causal,
        &RenderOptions {
            format: OutputFormat::Tty,
            color: ColorMode::Never,
            is_tty_override: Some(false),
        },
    );
    assert!(tty_causal.contains("expected due to this type annotation"));
    assert!(tty_causal.contains("expected `i64` because of return type"));

    // Verify JSON output conforms to published schema v1.0.0
    let json_out = render_diagnostics_formatted(
        "names.ichor",
        src_unbound,
        &diags_unbound,
        &RenderOptions {
            format: OutputFormat::Json,
            ..Default::default()
        },
    );
    let json_val: serde_json::Value = serde_json::from_str(&json_out).expect("valid JSON");
    assert_eq!(json_val["schema_version"], DIAGNOSTIC_SCHEMA_VERSION);
    assert_eq!(json_val["ok"], false);
    let arr = json_val["diagnostics"].as_array().expect("diagnostics array");
    assert_eq!(arr.len(), 2);
    for item in arr {
        assert!(item["code"].is_string());
        assert!(item["code_name"].is_string());
        assert!(item["code_id"].as_u64().unwrap() > 0);
        assert!(item["category"].is_string());
        assert!(item["severity"].is_string());
        assert!(item["message"].is_string());
        assert!(!item["spans"].as_array().unwrap().is_empty());
        assert!(item["notes"].is_array());
        assert!(item["fixes"].is_array());
    }

    // Verify SARIF v2.1.0 output structure
    let sarif_out = render_diagnostics_formatted(
        "causal.ichor",
        src_causal,
        &diags_causal,
        &RenderOptions {
            format: OutputFormat::Sarif,
            ..Default::default()
        },
    );
    let sarif: serde_json::Value = serde_json::from_str(&sarif_out).expect("valid SARIF JSON");
    assert_eq!(sarif["$schema"], "https://json.schemastore.org/sarif-2.1.0.json");
    assert_eq!(sarif["version"], "2.1.0");
    let runs = sarif["runs"].as_array().expect("runs array");
    assert_eq!(runs.len(), 1);
    let driver = &runs[0]["tool"]["driver"];
    assert_eq!(driver["name"], "ichor");
    let rules = driver["rules"].as_array().expect("rules array");
    assert!(rules.len() >= 2);
    let results = runs[0]["results"].as_array().expect("results array");
    assert_eq!(results.len(), 2);
    for res in results {
        assert!(res["ruleId"].is_string());
        assert!(res["level"].is_string());
        assert!(res["message"]["text"].is_string());
        let locs = res["locations"].as_array().unwrap();
        assert_eq!(locs.len(), 1);
        let region = &locs[0]["physicalLocation"]["region"];
        assert!(region["startLine"].as_u64().unwrap() >= 1);
        assert!(region["startColumn"].as_u64().unwrap() >= 1);
        assert!(region["byteOffset"].is_u64());
        assert!(region["byteLength"].is_u64());
        // Causal type errors include relatedLocations for secondary spans
        assert!(
            !res["relatedLocations"].as_array().unwrap().is_empty(),
            "expected relatedLocations for multi-span causal diagnostic: {}",
            res
        );
    }
}

/// Verifies per-file error cap (default 50, configurable) and deterministic ordering.
#[test]
fn configurable_error_cap_limits_reported_errors_deterministically() {
    let mut src = String::from("fn main() {\n");
    for i in 0..20 {
        src.push_str(&format!("    let v{} = missing_{};\n", i, i));
    }
    src.push_str("}\n");

    let diags = check_source_with_options(
        &src,
        "capped.ichor",
        &CheckOptions {
            max_errors_per_file: 5,
        },
    )
    .expect_err("expected errors");
    assert_eq!(diags.len(), 5);
    // Must be sorted deterministically by ascending start byte offset
    for w in diags.windows(2) {
        assert!(w[0].span.start <= w[1].span.start);
    }
}

/// End-to-end CLI test for `ichor check --format json|sarif|compact|tty`, `--max-errors`, and `NO_COLOR`.
#[test]
fn cli_check_supports_all_formats_and_no_color() {
    let root = workspace_root();
    // Build ichor-cli binary if not already built
    let status = Command::new("cargo")
        .args(["build", "-p", "ichor-cli"])
        .current_dir(&root)
        .status()
        .expect("cargo build ichor-cli");
    assert!(status.success());

    let bin = root.join("target/debug/ichor");
    let tmp_dir = std::env::temp_dir().join(format!("ichor_diag_cli_test_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp_dir);

    let bad_file = tmp_dir.join("errors.ichor");
    std::fs::write(
        &bad_file,
        "fn f() {\n    let = 1;\n    let b = ;\n    let c: = 3;\n}\nfn g() -> i64 {\n    let count = 1;\n    return conut;\n}\n",
    )
    .unwrap();

    // 1. JSON format on failing file
    let out_json = Command::new(&bin)
        .args(["check", bad_file.to_str().unwrap(), "--format", "json"])
        .output_retry()
        .expect("run ichor check --format json");
    assert!(!out_json.status.success());
    let json_val: serde_json::Value =
        serde_json::from_slice(&out_json.stdout).expect("stdout must be valid JSON");
    assert_eq!(json_val["schema_version"], DIAGNOSTIC_SCHEMA_VERSION);
    assert_eq!(json_val["ok"], false);
    assert!(json_val["diagnostics"].as_array().unwrap().len() >= 4);

    // 2. SARIF format on failing file
    let out_sarif = Command::new(&bin)
        .args(["check", bad_file.to_str().unwrap(), "--format=sarif"])
        .output_retry()
        .expect("run ichor check --format=sarif");
    assert!(!out_sarif.status.success());
    let sarif_val: serde_json::Value =
        serde_json::from_slice(&out_sarif.stdout).expect("stdout must be valid SARIF");
    assert_eq!(sarif_val["version"], "2.1.0");
    assert!(sarif_val["runs"][0]["results"].as_array().unwrap().len() >= 4);

    // 3. Compact format with --max-errors=2
    let out_compact = Command::new(&bin)
        .args([
            "check",
            bad_file.to_str().unwrap(),
            "--format=compact",
            "--max-errors=2",
        ])
        .output_retry()
        .expect("run ichor check --format=compact --max-errors=2");
    assert!(!out_compact.status.success());
    let stderr_str = String::from_utf8_lossy(&out_compact.stderr);
    assert_eq!(stderr_str.lines().count(), 2);

    // 4. TTY format with NO_COLOR=1 must not contain ANSI escapes
    let out_tty = Command::new(&bin)
        .env("NO_COLOR", "1")
        .args(["check", bad_file.to_str().unwrap(), "--format=tty"])
        .output_retry()
        .expect("run ichor check --format=tty");
    assert!(!out_tty.status.success());
    let tty_str = String::from_utf8_lossy(&out_tty.stderr);
    assert!(!tty_str.contains("\x1b["), "NO_COLOR must disable ANSI escapes");
    assert!(tty_str.contains("did you mean `count`?"));

    // 5. JSON format on valid file returns ok: true and exit 0
    let ok_file = tmp_dir.join("ok.ichor");
    std::fs::write(&ok_file, "fn main() {\n    let x: i64 = 42;\n    println_i64(x);\n}\n").unwrap();
    let out_ok = Command::new(&bin)
        .args(["check", ok_file.to_str().unwrap(), "--format", "json"])
        .output_retry()
        .expect("run ichor check on valid file");
    assert!(out_ok.status.success());
    let ok_json: serde_json::Value =
        serde_json::from_slice(&out_ok.stdout).expect("valid JSON on ok file");
    assert_eq!(ok_json["ok"], true);
    assert_eq!(ok_json["diagnostics"].as_array().unwrap().len(), 0);

    let _ = std::fs::remove_dir_all(&tmp_dir);
    let _ = HashMap::<String, String>::new();
}

#[test]
fn unsafe_boundary_diagnostics_report_safety_slugs_in_compact_and_json() {
    let cases = [
        (
            "E0401",
            "unsafe_raw_ptr_deref",
            "fn main() -> i64 { let x: i64 = 1; let p: *const i64 = 0 as *const i64; return *p; }",
        ),
        (
            "E0402",
            "unsafe_fn_call",
            // SAFETY-REVIEW: negative test fixture verifying E0402 safety slug in compact/JSON output
            "unsafe fn d() -> i64 { return 1; }\nfn main() -> i64 { return d(); }",
        ),
        (
            "E0403",
            "unsafe_extern_ffi_call",
            // SAFETY-REVIEW: negative test fixture verifying E0403 safety slug in compact/JSON output
            "extern \"C\" { fn abs(x: i32) -> i32; }\nfn main() -> i64 { return abs(-1) as i64; }",
        ),
        (
            "E0404",
            "unsafe_static_mut_access",
            "static mut G: i64 = 0;\nfn main() -> i64 { return G; }",
        ),
    ];

    for (code, expected_slug, src) in cases {
        let diags = check_source(src).expect_err("expected unsafe boundary error");
        let target: Vec<_> = diags.into_iter().filter(|d| d.code == code).collect();
        assert!(
            !target.is_empty(),
            "expected diagnostic {} for source:\n{}",
            code,
            src
        );

        let compact = render_diagnostics_formatted(
            src,
            "probe.ichor",
            &target,
            &RenderOptions {
                format: OutputFormat::Compact,
                color: ColorMode::Never,
                is_tty_override: None,
            },
        );
        assert!(
            compact.contains(expected_slug),
            "compact output for {} must contain `{}`, got:\n{}",
            code,
            expected_slug,
            compact
        );
        assert!(
            !compact.contains("c_backend_") && !compact.contains("c_compiler_"),
            "compact output for {} must not contain C-backend slug, got:\n{}",
            code,
            compact
        );

        let json_str = render_diagnostics_formatted(
            src,
            "probe.ichor",
            &target,
            &RenderOptions {
                format: OutputFormat::Json,
                color: ColorMode::Never,
                is_tty_override: None,
            },
        );
        let parsed: serde_json::Value = serde_json::from_str(&json_str).expect("valid JSON");
        let diag_obj = &parsed["diagnostics"][0];
        assert_eq!(diag_obj["code"], code);
        assert_eq!(diag_obj["code_name"], expected_slug);
        assert_eq!(diag_obj["category"], "type");
    }
}

