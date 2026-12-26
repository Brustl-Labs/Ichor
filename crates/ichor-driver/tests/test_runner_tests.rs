use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use ichor_driver::{compile_file, Backend, CompileOptions, EmitKind, ExecCommandExt};

static DIR_SEQ: AtomicUsize = AtomicUsize::new(0);

fn fresh_dir(name: &str) -> PathBuf {
    let seq = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "ichor_test_runner_it_{}_{}_{}",
        std::process::id(),
        seq,
        name
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn ichor_bin() -> PathBuf {
    // Prefer the binary built in the same target profile directory as this test binary.
    let exe = std::env::current_exe().unwrap();
    let deps_dir = exe.parent().unwrap();
    let target_dir = deps_dir.parent().unwrap();
    let candidate = target_dir.join("ichor");
    if candidate.is_file() {
        return candidate;
    }
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    for rel in &["target/debug/ichor", "target/release/ichor"] {
        let p = repo_root.join(rel);
        if p.is_file() {
            return p;
        }
    }
    panic!("ichor binary not found; build with `cargo build --bin ichor`");
}

fn run_ichor(cwd: &Path, args: &[&str]) -> Output {
    Command::new(ichor_bin())
        .current_dir(cwd)
        .args(args)
        .output_retry()
        .expect("failed to run ichor CLI")
}

#[test]
fn ichor_test_handles_pass_fail_ignored_and_should_panic_with_json_and_filters() {
    let dir = fresh_dir("mixed_suite");
    let test_file = dir.join("suite.ichor");
    fs::write(
        &test_file,
        r#"
fn add(a: i64, b: i64) -> i64 {
    return a + b;
}

#[test]
fn test_passing() {
    println_i64(777);
    assert_eq(add(20, 22), 42);
}

#[test]
#[should_panic]
fn test_expected_panic() {
    assert(1 == 2);
}

#[test]
#[should_panic]
fn test_expected_explicit_panic() {
    panic();
}

#[test]
// SAFETY-REVIEW: inline Ichor fixture exercising `ichor test --ignored`, not a skipped Rust test
#[ignore]
fn test_ignored_case() {
    assert_eq(add(1, 1), 2);
}

#[test]
fn test_failing() {
    assert_eq(add(2, 2), 5);
}
"#,
    )
    .unwrap();

    // 1. Full run (pretty): 3 passed, 1 failed, 1 ignored -> exit code 1
    let out = run_ichor(&dir, &["test", test_file.to_str().unwrap(), "--jobs", "2"]);
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("test suite::test_passing ... ok"), "stdout: {}", stdout);
    assert!(
        stdout.contains("test suite::test_expected_panic ... ok (should panic)"),
        "stdout: {}",
        stdout
    );
    assert!(
        stdout.contains("test suite::test_ignored_case ... ignored"),
        "stdout: {}",
        stdout
    );
    assert!(stdout.contains("test suite::test_failing ... FAILED"), "stdout: {}", stdout);
    assert!(
        stdout.contains("3 passed; 1 failed; 1 ignored; 0 filtered out"),
        "stdout: {}",
        stdout
    );
    // Without --nocapture, passing test stdout (777) should NOT appear in pretty output.
    assert!(!stdout.contains("777"), "passing test stdout should be captured by default");

    // 2. --filter test_passing --nocapture -> exit code 0, prints 777
    let out_pass = run_ichor(
        &dir,
        &[
            "test",
            test_file.to_str().unwrap(),
            "--filter",
            "test_passing",
            "--nocapture",
        ],
    );
    assert_eq!(out_pass.status.code(), Some(0));
    let stdout_pass = String::from_utf8_lossy(&out_pass.stdout);
    assert!(stdout_pass.contains("1 passed; 0 failed; 0 ignored; 4 filtered out"));
    assert!(stdout_pass.contains("777"), "--nocapture must show passing test stdout");

    // 3. --ignored -> runs only test_ignored_case -> exit code 0
    let out_ign = run_ichor(&dir, &["test", test_file.to_str().unwrap(), "--ignored"]);
    assert_eq!(out_ign.status.code(), Some(0));
    let stdout_ign = String::from_utf8_lossy(&out_ign.stdout);
    assert!(stdout_ign.contains("test suite::test_ignored_case ... ok"));
    assert!(stdout_ign.contains("1 passed; 0 failed; 0 ignored; 4 filtered out"));

    // 4. --format json -> valid JSON with accurate pass/fail/ignored records
    let out_json = run_ichor(
        &dir,
        &["test", test_file.to_str().unwrap(), "--format", "json"],
    );
    assert_eq!(out_json.status.code(), Some(1));
    let parsed: serde_json::Value =
        serde_json::from_slice(&out_json.stdout).expect("valid JSON test report");
    assert_eq!(parsed["status"], "failed");
    assert_eq!(parsed["summary"]["passed"], 3);
    assert_eq!(parsed["summary"]["failed"], 1);
    assert_eq!(parsed["summary"]["ignored"], 1);
    assert_eq!(parsed["summary"]["total"], 5);

    // 5. --list -> lists all 5 tests without running them, exits 0
    let out_list = run_ichor(&dir, &["test", test_file.to_str().unwrap(), "--list"]);
    assert_eq!(out_list.status.code(), Some(0));
    let list_stdout = String::from_utf8_lossy(&out_list.stdout);
    assert!(list_stdout.contains("suite::test_passing: test"));
    assert!(list_stdout.contains("5 test(s)"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ichor_test_should_panic_fails_when_test_does_not_panic() {
    let dir = fresh_dir("should_panic_miss");
    let test_file = dir.join("no_panic.ichor");
    fs::write(
        &test_file,
        r#"
#[test]
#[should_panic]
fn forgets_to_panic() {
    assert(true);
}
"#,
    )
    .unwrap();

    let out = run_ichor(&dir, &["test", test_file.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("did not panic as expected"), "stdout: {}", stdout);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ichor_build_strips_test_functions_and_test_only_imports() {
    let dir = fresh_dir("strip_tests");
    let helper_file = dir.join("test_only_helper.ichor");
    fs::write(
        &helper_file,
        r#"
fn secret_test_helper_symbol() -> i64 {
    return 9999;
}
"#,
    )
    .unwrap();

    let main_file = dir.join("app.ichor");
    fs::write(
        &main_file,
        r#"
#[cfg(test)]
import test_only_helper;

fn prod_add(a: i64, b: i64) -> i64 {
    return a + b;
}

#[test]
fn unit_test_only_symbol() {
    let v = secret_test_helper_symbol();
    assert_eq(v, 9999);
    assert_eq(prod_add(1, 2), 3);
}

fn main() {
    println_i64(prod_add(20, 22));
}
"#,
    )
    .unwrap();

    // 1. `ichor test` includes the #[cfg(test)] import and runs the #[test] function
    let test_out = run_ichor(&dir, &["test", main_file.to_str().unwrap()]);
    assert_eq!(
        test_out.status.code(),
        Some(0),
        "ichor test failed: {}\n{}",
        String::from_utf8_lossy(&test_out.stdout),
        String::from_utf8_lossy(&test_out.stderr)
    );

    // 2. Standard `ichor build` (--emit=c and --emit=mir) strips both the #[test] function and #[cfg(test)] import
    let c_res = compile_file(
        &main_file,
        &CompileOptions {
            backend: Backend::C,
            emit: EmitKind::C,
            ..Default::default()
        },
    )
    .expect("compile_file --emit=c should succeed");
    let c_src = c_res.emitted_text.unwrap();
    assert!(c_src.contains("prod_add"), "production function must be present");
    assert!(
        !c_src.contains("unit_test_only_symbol"),
        "#[test] function must be stripped from standard build"
    );
    assert!(
        !c_src.contains("secret_test_helper_symbol"),
        "#[cfg(test)] import must be stripped from standard build"
    );

    let mir_res = compile_file(
        &main_file,
        &CompileOptions {
            emit: EmitKind::Mir,
            ..Default::default()
        },
    )
    .expect("compile_file --emit=mir should succeed");
    let mir_src = mir_res.emitted_text.unwrap();
    assert!(!mir_src.contains("unit_test_only_symbol"));
    assert!(!mir_src.contains("secret_test_helper_symbol"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ichor_test_returns_exit_code_2_on_invalid_cli_args_or_missing_target() {
    let dir = fresh_dir("exit_code_2");

    for bad_args in &[
        vec!["test", "--jobs", "0"],
        vec!["test", "--jobs=abc"],
        vec!["test", "--format", "xml"],
        vec!["test", "--unknown-flag"],
        vec!["test", "--filter"],
        vec!["test", "does_not_exist.ichor"],
    ] {
        let out = run_ichor(&dir, bad_args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected exit code 2 for {:?}, got {:?} (stderr: {})",
            bad_args,
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn assert_and_panic_work_across_native_cranelift_and_c_backends() {
    let dir = fresh_dir("backends");
    let file = dir.join("check_backends.ichor");
    fs::write(
        &file,
        r#"
#[test]
fn ok_case() {
    assert(true);
    assert_eq(6 * 7, 42);
}

#[test]
#[should_panic]
fn fail_case() {
    assert_eq(1, 2);
}
"#,
    )
    .unwrap();

    for backend in &["--backend=native", "--backend=cranelift", "--backend=c"] {
        let out = run_ichor(&dir, &["test", file.to_str().unwrap(), backend]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "ichor test failed on {}: {}\n{}",
            backend,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let _ = fs::remove_dir_all(&dir);
}
