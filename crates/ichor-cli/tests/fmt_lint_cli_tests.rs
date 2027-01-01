use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_ID: AtomicU64 = AtomicU64::new(0);

fn ichor_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ichor"))
}

fn temp_dir(prefix: &str) -> PathBuf {
    let n = TEST_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "ichor_fmt_lint_cli_{}_{}_{}",
        prefix,
        std::process::id(),
        n
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn cli_fmt_in_place_check_diff_stdin_and_json() {
    let dir = temp_dir("fmt");
    let file = dir.join("sample.ichor");
    let messy = r#"// Top comment
struct  Pair{
    /* block /* nested */ comment */
    a :i64,  // trailing comment



    b:  i64,
}

fn   main(){
    let  p = Pair{ a:1,b:2 };
    let msg = "keep  exact  spaces!";
    println_i64(p.a+p.b);
}
"#;
    std::fs::write(&file, messy).unwrap();

    // 1. `--check` exits non-zero on unformatted file and prints its path
    let check1 = Command::new(ichor_bin())
        .args(["fmt", "--check", file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!check1.status.success(), "expected non-zero exit on unformatted file");
    let stdout1 = String::from_utf8_lossy(&check1.stdout);
    assert!(stdout1.contains("sample.ichor"), "stdout: {}", stdout1);

    // 2. `--check --format json` emits structured v1 JSON diagnostic
    let check_json = Command::new(ichor_bin())
        .args(["fmt", "--check", "--format", "json", file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!check_json.status.success());
    let parsed: serde_json::Value =
        serde_json::from_slice(&check_json.stdout).expect("valid JSON");
    assert_eq!(parsed["schema_version"], "1.0.0");
    assert_eq!(parsed["ok"], false);
    assert_eq!(parsed["diagnostics"][0]["code"], "W0790");
    assert_eq!(parsed["diagnostics"][0]["code_name"], "unformatted_file");
    assert_eq!(parsed["diagnostics"][0]["code_id"], 790);
    assert_eq!(parsed["diagnostics"][0]["category"], "lint");
    assert!(parsed["diagnostics"][0]["spans"][0]["start_line"].is_number());
    assert!(parsed["diagnostics"][0]["fixes"][0]["replacement"].is_string());

    // 3. `--diff` prints unified diff without modifying the file
    let diff_out = Command::new(ichor_bin())
        .args(["fmt", "--diff", file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(diff_out.status.success());
    let diff_str = String::from_utf8_lossy(&diff_out.stdout);
    assert!(diff_str.contains("--- a/"), "diff: {}", diff_str);
    assert!(diff_str.contains("+++ b/"), "diff: {}", diff_str);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), messy);

    // 4. `ichor fmt` formats in place and preserves all comments and strings
    let fmt1 = Command::new(ichor_bin())
        .args(["fmt", file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(fmt1.status.success(), "stderr: {}", String::from_utf8_lossy(&fmt1.stderr));
    let formatted1 = std::fs::read_to_string(&file).unwrap();
    assert!(formatted1.contains("// Top comment"));
    assert!(formatted1.contains("/* block /* nested */ comment */"));
    assert!(formatted1.contains("// trailing comment"));
    assert!(formatted1.contains("\"keep  exact  spaces!\""));
    assert!(formatted1.contains("struct Pair {"));
    assert!(formatted1.contains("fn main() {"));
    assert!(!formatted1.contains("\n\n\n"));

    // 5. Running `ichor fmt` a second time produces identical bytes (idempotency)
    let fmt2 = Command::new(ichor_bin())
        .args(["fmt", file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(fmt2.status.success());
    let formatted2 = std::fs::read_to_string(&file).unwrap();
    assert_eq!(formatted1, formatted2);

    // 6. `--check` now exits 0
    let check2 = Command::new(ichor_bin())
        .args(["fmt", "--check", file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(check2.status.success());

    // 7. `--stdin` formats from stdin to stdout
    let mut child = Command::new(ichor_bin())
        .args(["fmt", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"fn  hi( x:i64 )->i64{\nreturn x+1;\n}\n")
        .unwrap();
    let stdin_out = child.wait_with_output().unwrap();
    assert!(stdin_out.status.success());
    let stdin_str = String::from_utf8_lossy(&stdin_out.stdout);
    assert_eq!(stdin_str, "fn hi(x: i64) -> i64 {\n    return x + 1;\n}\n");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_fmt_idempotent_across_workspace_examples() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    for name in ["hello.ichor", "ownership.ichor", "sieve.ichor"] {
        let p = repo_root.join("examples").join(name);
        let src = std::fs::read_to_string(&p).unwrap();
        let once = ichor_fmt::format_source(&src).expect("format once");
        let twice = ichor_fmt::format_source(&once).expect("format twice");
        assert_eq!(once, twice, "examples/{} must format idempotently", name);
    }
}

#[test]
fn cli_lint_fix_dry_run_apply_json_config_and_cache() {
    let dir = temp_dir("lint");
    let config_path = dir.join("ichor-lint.json");
    let cache_dir = dir.join(".ichor-cache");
    let src_dir = dir.join("src");
    let ignored_dir = dir.join("ignored");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&ignored_dir).unwrap();

    std::fs::write(
        &config_path,
        r#"{
            "lexicon": true,
            "rules": {
                "W0701": "off"
            },
            "exclude": ["ignored/**"]
        }"#,
    )
    .unwrap();

    let main_file = src_dir.join("main.ichor");
    let initial_src = r#"fn get(v: i64) -> i64 {
    let c = v.clone();
    return c;
}

fn main() {
    let mut x = 10;
    let unused = 5;
    let flag = true;
    if (flag) {
        println_i64(get(x));
    }
    let y = !!flag;
    let _ = y;
}
"#;
    std::fs::write(&main_file, initial_src).unwrap();
    std::fs::write(
        ignored_dir.join("skip.ichor"),
        "fn BadIgnoredName() {\n    let unused = 1;\n}\n",
    )
    .unwrap();

    // 1. `--format json` run 1: populates cache, respects lexicon & exclude & rule override
    let run1 = Command::new(ichor_bin())
        .args([
            "lint",
            "--format",
            "json",
            "--verbose",
            "--cache-dir",
            cache_dir.to_str().unwrap(),
            dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(run1.status.success(), "stderr: {}", String::from_utf8_lossy(&run1.stderr));
    let j1: serde_json::Value = serde_json::from_slice(&run1.stdout).expect("valid JSON");
    assert_eq!(j1["schema_version"], "1.0.0");
    assert_eq!(j1["ok"], true);
    let diags1 = j1["diagnostics"].as_array().unwrap();
    // Ignored file must not appear
    assert!(!diags1
        .iter()
        .any(|d| d["spans"][0]["file"].as_str().unwrap().contains("skip.ichor")));
    // W0714 lexicon rule must fire on `get` calling `.clone()`
    assert!(diags1.iter().any(|d| d["code"] == "W0714"));
    // W0701 disabled via config
    assert!(!diags1.iter().any(|d| d["code"] == "W0701"));
    // Structured v1 fields present
    let w730 = diags1.iter().find(|d| d["code"] == "W0730").unwrap();
    assert_eq!(w730["code_name"], "unused_variable");
    assert_eq!(w730["code_id"], 730);
    assert_eq!(w730["category"], "lint");
    assert_eq!(w730["severity"], "warning");
    assert!(w730["spans"][0]["start_line"].is_number());
    assert!(w730["message"].is_string());
    assert!(w730["notes"].is_array());
    assert_eq!(w730["fixes"][0]["replacement"], "_unused");
    let stderr1 = String::from_utf8_lossy(&run1.stderr);
    assert!(
        stderr1.contains("cache_hits=0"),
        "expected cache_hits=0 in verbose stderr, got: {}",
        stderr1
    );
    assert!(
        !stderr1.contains("cache_misses=0"),
        "expected cache_misses >= 1 in verbose stderr, got: {}",
        stderr1
    );

    // 2. Repeat run hits per-definition disk cache
    let run2 = Command::new(ichor_bin())
        .args([
            "lint",
            "--format",
            "json",
            "--verbose",
            "--cache-dir",
            cache_dir.to_str().unwrap(),
            dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(run2.status.success());
    let _j2: serde_json::Value = serde_json::from_slice(&run2.stdout).expect("valid JSON");
    let stderr2 = String::from_utf8_lossy(&run2.stderr);
    assert!(
        stderr2.contains("cache_misses=0"),
        "expected cache_misses=0 in verbose stderr on warm run, got: {}",
        stderr2
    );
    assert!(
        !stderr2.contains("cache_hits=0"),
        "expected cache_hits >= 1 in verbose stderr on warm run, got: {}",
        stderr2
    );

    // 3. `--fix --dry-run` prints proposed diff without modifying file
    let dry = Command::new(ichor_bin())
        .args([
            "lint",
            "--fix",
            "--dry-run",
            "--cache-dir",
            cache_dir.to_str().unwrap(),
            main_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(dry.status.success());
    let dry_stdout = String::from_utf8_lossy(&dry.stdout);
    assert!(dry_stdout.contains("--- a/"), "dry stdout: {}", dry_stdout);
    assert_eq!(std::fs::read_to_string(&main_file).unwrap(), initial_src);

    // 4. `--fix` validates in memory and updates file cleanly
    let apply = Command::new(ichor_bin())
        .args([
            "lint",
            "--fix",
            "--cache-dir",
            cache_dir.to_str().unwrap(),
            main_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(apply.status.success());
    let updated = std::fs::read_to_string(&main_file).unwrap();
    assert!(updated.contains("let x = 10;"));
    assert!(updated.contains("let _unused = 5;"));
    assert!(updated.contains("if flag {"));
    assert!(updated.contains("let y = flag;"));
    assert!(ichor_lint::validate_source_in_memory(&updated).is_ok());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_fmt_multi_path_check_diff_config_stdin_raw_strings_and_parse_errors() {
    let dir = temp_dir("fmt_config");
    let dir_a = dir.join("dir_a");
    let dir_b = dir.join("dir_b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();

    let raw_literal = "r\"line 1\n      keep indent\n\n  keep backslash \\\"";
    let src_a = format!(
        "/* block\n   comment */\nfn alpha(x:i64,y:i64,z:i64)->i64{{\n    let s = {};\n    let ch = '{{';\n    return x+y+z;\n}}\n",
        raw_literal
    );
    let src_b = "fn beta() {\n  let q = '\"';\n  let x=1+2;\n}\n";
    let file_a = dir_a.join("a.ichor");
    let file_b = dir_b.join("b.ichor");
    std::fs::write(&file_a, &src_a).unwrap();
    std::fs::write(&file_b, src_b).unwrap();

    // 1. Multiple paths with `--check --diff` exits non-zero, prints unified diffs, leaves files untouched
    let multi_check = Command::new(ichor_bin())
        .args([
            "fmt",
            dir_a.to_str().unwrap(),
            dir_b.to_str().unwrap(),
            "--check",
            "--diff",
        ])
        .output()
        .unwrap();
    assert!(!multi_check.status.success());
    let diff_out = String::from_utf8_lossy(&multi_check.stdout);
    assert!(diff_out.contains("--- a/") && diff_out.contains("a.ichor"), "diff: {}", diff_out);
    assert!(diff_out.contains("b.ichor"), "diff: {}", diff_out);
    assert_eq!(std::fs::read_to_string(&file_a).unwrap(), src_a);
    assert_eq!(std::fs::read_to_string(&file_b).unwrap(), src_b);

    // 2. Explicit `--config <path>` applies indent_width and max_width and preserves raw string bytes
    let cfg_path = dir.join("custom_fmt.toml");
    std::fs::write(&cfg_path, "indent_width = 2\nmax_width = 28\n").unwrap();
    let fmt_cfg = Command::new(ichor_bin())
        .args([
            "fmt",
            "--config",
            cfg_path.to_str().unwrap(),
            dir_a.to_str().unwrap(),
            dir_b.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(fmt_cfg.status.success(), "stderr: {}", String::from_utf8_lossy(&fmt_cfg.stderr));

    let formatted_a = std::fs::read_to_string(&file_a).unwrap();
    assert!(formatted_a.contains(raw_literal), "raw string mutated:\n{}", formatted_a);
    assert!(formatted_a.contains("let ch = '{';"), "char literal mutated:\n{}", formatted_a);
    assert!(formatted_a.contains("/* block\n   comment */"), "block comment mutated:\n{}", formatted_a);
    assert!(
        formatted_a.contains("fn alpha(\n  x: i64,\n  y: i64,\n  z: i64\n) -> i64 {"),
        "expected wrapped 2-space params:\n{}",
        formatted_a
    );

    let formatted_b = std::fs::read_to_string(&file_b).unwrap();
    assert_eq!(formatted_b, "fn beta() {\n  let q = '\"';\n  let x = 1 + 2;\n}\n");

    // 3. Re-running `--check` with `--config=<path>` now exits 0
    let recheck = Command::new(ichor_bin())
        .args([
            "fmt",
            &format!("--config={}", cfg_path.display()),
            "--check",
            dir_a.to_str().unwrap(),
            dir_b.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(recheck.status.success(), "stderr: {}", String::from_utf8_lossy(&recheck.stderr));

    // 4. `--stdin` auto-discovers `ichorfmt.toml` from working directory
    let stdin_dir = dir.join("stdin_proj");
    std::fs::create_dir_all(&stdin_dir).unwrap();
    std::fs::write(stdin_dir.join("ichorfmt.toml"), "indent_width = 2\nmax_width = 100\n").unwrap();
    let mut child = Command::new(ichor_bin())
        .args(["fmt", "--stdin"])
        .current_dir(&stdin_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"fn hi() {\n    let x=1;\n}\n")
        .unwrap();
    let stdin_out = child.wait_with_output().unwrap();
    assert!(stdin_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&stdin_out.stdout),
        "fn hi() {\n  let x = 1;\n}\n"
    );

    // 5. Files with parse errors are rejected with non-zero exit and diagnostics
    let bad_file = dir.join("bad_syntax.ichor");
    std::fs::write(&bad_file, "fn broken( {\n}\n").unwrap();
    let bad_out = Command::new(ichor_bin())
        .args(["fmt", "--check", bad_file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!bad_out.status.success(), "invalid syntax must fail");
    let bad_err = String::from_utf8_lossy(&bad_out.stderr);
    assert!(bad_err.contains("error"), "expected compiler diagnostic, got: {}", bad_err);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_fmt_check_passes_cleanly_on_examples_and_std() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    let examples_check = Command::new(ichor_bin())
        .args(["fmt", "examples", "--check"])
        .current_dir(&repo_root)
        .output()
        .unwrap();
    assert!(
        examples_check.status.success(),
        "ichor fmt examples --check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&examples_check.stdout),
        String::from_utf8_lossy(&examples_check.stderr)
    );

    let std_check = Command::new(ichor_bin())
        .args(["fmt", "std", "--check"])
        .current_dir(&repo_root)
        .output()
        .unwrap();
    assert!(
        std_check.status.success(),
        "ichor fmt std --check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&std_check.stdout),
        String::from_utf8_lossy(&std_check.stderr)
    );
}

fn assert_valid_v1_report(val: &serde_json::Value, schema: &serde_json::Value, label: &str) {
    let allowed_categories: Vec<&str> = schema["$defs"]["Diagnostic"]["properties"]["category"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    let allowed_severities: Vec<&str> = schema["$defs"]["Diagnostic"]["properties"]["severity"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    let allowed_applicabilities: Vec<&str> = schema["$defs"]["Fix"]["properties"]["applicability"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();

    let obj = val.as_object().unwrap_or_else(|| panic!("{label}: root must be object"));
    assert_eq!(
        obj.len(),
        3,
        "{label}: root must have exactly 3 keys (additionalProperties: false), got {:?}",
        obj.keys().collect::<Vec<_>>()
    );
    assert_eq!(obj.get("schema_version").and_then(|v| v.as_str()), Some("1.0.0"), "{label}");
    assert!(obj.get("ok").and_then(|v| v.as_bool()).is_some(), "{label}");
    let diags = obj.get("diagnostics").and_then(|v| v.as_array()).expect("diagnostics array");

    for (i, d) in diags.iter().enumerate() {
        let dobj = d.as_object().unwrap_or_else(|| panic!("{label}: diag[{i}] not object"));
        assert_eq!(
            dobj.len(),
            9,
            "{label}: diag[{i}] must have exactly 9 keys, got {:?}",
            dobj.keys().collect::<Vec<_>>()
        );
        let code = dobj["code"].as_str().unwrap();
        assert_eq!(code.len(), 5, "{label}: diag[{i}] bad code {code}");
        assert!(code.starts_with('E') || code.starts_with('W'), "{label}: diag[{i}] bad code {code}");
        assert!(code[1..].chars().all(|c| c.is_ascii_digit()), "{label}: diag[{i}] bad code {code}");
        let code_name = dobj["code_name"].as_str().unwrap();
        assert!(!code_name.is_empty(), "{label}: diag[{i}] empty code_name");
        assert!(dobj["code_id"].as_u64().unwrap() >= 1, "{label}: diag[{i}] code_id must be >= 1");
        let cat = dobj["category"].as_str().unwrap();
        assert!(
            allowed_categories.contains(&cat),
            "{label}: diag[{i}] category `{cat}` not in schema enum {:?}",
            allowed_categories
        );
        let sev = dobj["severity"].as_str().unwrap();
        assert!(allowed_severities.contains(&sev), "{label}: diag[{i}] invalid severity `{sev}`");
        assert!(dobj["message"].as_str().is_some(), "{label}: diag[{i}] missing message");

        let spans = dobj["spans"].as_array().unwrap();
        assert!(!spans.is_empty(), "{label}: diag[{i}] spans must have minItems 1");
        for sp in spans {
            let sobj = sp.as_object().unwrap();
            assert_eq!(sobj.len(), 9, "{label}: diag[{i}] span keys: {:?}", sobj.keys().collect::<Vec<_>>());
            assert!(sobj["file"].as_str().is_some());
            assert!(sobj["start_byte"].as_u64().is_some());
            assert!(sobj["end_byte"].as_u64().is_some());
            assert!(sobj["start_line"].as_u64().unwrap() >= 1);
            assert!(sobj["start_col"].as_u64().unwrap() >= 1);
            assert!(sobj["end_line"].as_u64().unwrap() >= 1);
            assert!(sobj["end_col"].as_u64().unwrap() >= 1);
            assert!(sobj["is_primary"].as_bool().is_some());
            assert!(sobj["label"].is_string() || sobj["label"].is_null());
        }

        let notes = dobj["notes"].as_array().unwrap();
        for note in notes {
            let nobj = note.as_object().unwrap();
            assert_eq!(nobj.len(), 2, "{label}: diag[{i}] note keys");
            assert!(nobj["message"].as_str().is_some());
            assert!(nobj["span"].is_object() || nobj["span"].is_null());
        }

        let fixes = dobj["fixes"].as_array().unwrap();
        for fix in fixes {
            let fobj = fix.as_object().unwrap();
            assert_eq!(fobj.len(), 10, "{label}: diag[{i}] fix keys: {:?}", fobj.keys().collect::<Vec<_>>());
            assert!(fobj["message"].as_str().is_some());
            assert!(fobj["file"].as_str().is_some());
            assert!(fobj["start_byte"].as_u64().is_some());
            assert!(fobj["end_byte"].as_u64().is_some());
            assert!(fobj["start_line"].as_u64().unwrap() >= 1);
            assert!(fobj["start_col"].as_u64().unwrap() >= 1);
            assert!(fobj["end_line"].as_u64().unwrap() >= 1);
            assert!(fobj["end_col"].as_u64().unwrap() >= 1);
            assert!(fobj["replacement"].as_str().is_some());
            let app = fobj["applicability"].as_str().unwrap();
            assert!(allowed_applicabilities.contains(&app));
        }
    }
}

#[test]
fn cli_check_lint_and_fmt_json_all_conform_to_diagnostics_schema_v1() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let schema_text =
        std::fs::read_to_string(repo_root.join("docs/diagnostics-schema-v1.json")).unwrap();
    let schema: serde_json::Value = serde_json::from_str(&schema_text).unwrap();

    let dir = temp_dir("schema_v1");

    // 1. `ichor check --format json` on a file with a type error
    let bad_type = dir.join("bad_type.ichor");
    std::fs::write(&bad_type, "fn main() {\n    let x: i64 = true;\n}\n").unwrap();
    let check_out = Command::new(ichor_bin())
        .args(["check", "--format", "json", bad_type.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!check_out.status.success());
    let check_json: serde_json::Value =
        serde_json::from_slice(&check_out.stdout).expect("check valid JSON");
    assert_valid_v1_report(&check_json, &schema, "ichor check --format json");

    // 2. `ichor lint --format json` on a file with lint warnings + autofixes
    let lint_file = dir.join("lint_me.ichor");
    std::fs::write(&lint_file, "fn main() {\n    let unused = 1;\n    let mut y = 2;\n    let _ = y;\n}\n").unwrap();
    let lint_out = Command::new(ichor_bin())
        .args(["lint", "--no-cache", "--format", "json", lint_file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(lint_out.status.success(), "stderr: {}", String::from_utf8_lossy(&lint_out.stderr));
    let lint_json: serde_json::Value =
        serde_json::from_slice(&lint_out.stdout).expect("lint valid JSON");
    assert!(!lint_json["diagnostics"].as_array().unwrap().is_empty());
    assert_valid_v1_report(&lint_json, &schema, "ichor lint --format json");

    // 3. `ichor fmt --check --format json` on an unformatted file
    let fmt_file = dir.join("unformatted.ichor");
    std::fs::write(&fmt_file, "fn main(){\nlet x=1;\n}\n").unwrap();
    let fmt_out = Command::new(ichor_bin())
        .args(["fmt", "--check", "--format", "json", fmt_file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!fmt_out.status.success());
    let fmt_json: serde_json::Value =
        serde_json::from_slice(&fmt_out.stdout).expect("fmt valid JSON");
    assert!(!fmt_json["diagnostics"].as_array().unwrap().is_empty());
    assert_valid_v1_report(&fmt_json, &schema, "ichor fmt --check --format json");

    let _ = std::fs::remove_dir_all(&dir);
}
