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

    // 2. `--check --format json` emits structured JSON diagnostic
    let check_json = Command::new(ichor_bin())
        .args(["fmt", "--check", "--format", "json", file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!check_json.status.success());
    let parsed: serde_json::Value =
        serde_json::from_slice(&check_json.stdout).expect("valid JSON");
    assert_eq!(parsed["ok"], false);
    assert_eq!(parsed["diagnostics"][0]["code"], "W0790");
    assert!(parsed["diagnostics"][0]["span"]["start_line"].is_number());
    assert!(parsed["diagnostics"][0]["fix"]["replacement"].is_string());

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
            "--cache-dir",
            cache_dir.to_str().unwrap(),
            dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(run1.status.success(), "stderr: {}", String::from_utf8_lossy(&run1.stderr));
    let j1: serde_json::Value = serde_json::from_slice(&run1.stdout).expect("valid JSON");
    let diags1 = j1["diagnostics"].as_array().unwrap();
    // Ignored file must not appear
    assert!(!diags1.iter().any(|d| d["file"].as_str().unwrap().contains("skip.ichor")));
    // W0714 lexicon rule must fire on `get` calling `.clone()`
    assert!(diags1.iter().any(|d| d["code"] == "W0714"));
    // W0701 disabled via config
    assert!(!diags1.iter().any(|d| d["code"] == "W0701"));
    // Structured fields present
    let w730 = diags1.iter().find(|d| d["code"] == "W0730").unwrap();
    assert_eq!(w730["severity"], "warning");
    assert!(w730["span"]["start_line"].is_number());
    assert!(w730["message"].is_string());
    assert_eq!(w730["fix"]["replacement"], "_unused");
    assert_eq!(j1["cache_stats"]["cache_hits"], 0);
    assert!(j1["cache_stats"]["cache_misses"].as_u64().unwrap() >= 2);

    // 2. Repeat run hits per-definition disk cache
    let run2 = Command::new(ichor_bin())
        .args([
            "lint",
            "--format",
            "json",
            "--cache-dir",
            cache_dir.to_str().unwrap(),
            dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(run2.status.success());
    let j2: serde_json::Value = serde_json::from_slice(&run2.stdout).expect("valid JSON");
    assert!(j2["cache_stats"]["cache_hits"].as_u64().unwrap() >= 2);
    assert_eq!(j2["cache_stats"]["cache_misses"], 0);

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
