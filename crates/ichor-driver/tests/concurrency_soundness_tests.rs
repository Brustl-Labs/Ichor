use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use ichor_driver::{
    check_file, check_source, compile_file, render_diagnostics, Backend, CompileOptions, EmitKind,
};

static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

fn compile_and_run_ichor(rel_path: &str) -> (i32, String, String) {
    let path = workspace_root().join(rel_path);
    assert!(path.is_file(), "missing test file: {}", path.display());

    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let bin = std::env::temp_dir().join(format!(
        "ichor_conc_sound_{}_{}",
        std::process::id(),
        id
    ));

    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 2,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        ..CompileOptions::default()
    };

    if let Err(diags) = compile_file(&path, &opts) {
        let src = std::fs::read_to_string(&path).unwrap_or_default();
        panic!(
            "expected `{}` to compile, but got:\n{}",
            rel_path,
            render_diagnostics(rel_path, &src, &diags)
        );
    }

    let output = Command::new(&bin)
        .output()
        .expect("failed to execute compiled concurrency test binary");
    let _ = std::fs::remove_file(&bin);

    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    (code, stdout, stderr)
}

fn compile_and_run_under_tsan(rel_path: &str) -> (i32, String, String) {
    let path = workspace_root().join(rel_path);
    assert!(path.is_file(), "missing test file: {}", path.display());

    let opts = CompileOptions {
        backend: Backend::C,
        opt_level: 1,
        emit: EmitKind::C,
        output_path: None,
        cache_dir: None,
        ..CompileOptions::default()
    };

    let res = compile_file(&path, &opts).unwrap_or_else(|diags| {
        let src = std::fs::read_to_string(&path).unwrap_or_default();
        panic!(
            "failed to emit C for `{}`:\n{}",
            rel_path,
            render_diagnostics(rel_path, &src, &diags)
        );
    });
    let c_code = res.emitted_text.expect("expected emitted C code");

    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let c_file = std::env::temp_dir().join(format!(
        "ichor_tsan_{}_{}.c",
        std::process::id(),
        id
    ));
    let bin = std::env::temp_dir().join(format!(
        "ichor_tsan_{}_{}",
        std::process::id(),
        id
    ));
    std::fs::write(&c_file, &c_code).expect("write emitted C file");

    let cc_out = Command::new("gcc")
        .args([
            "-std=c11",
            "-O1",
            "-g",
            "-fsanitize=thread",
            "-pthread",
            "-lm",
        ])
        .arg(&c_file)
        .arg("-o")
        .arg(&bin)
        .output()
        .expect("failed to invoke gcc with -fsanitize=thread");
    let _ = std::fs::remove_file(&c_file);

    assert!(
        cc_out.status.success(),
        "gcc -fsanitize=thread failed for `{}`:\n{}",
        rel_path,
        String::from_utf8_lossy(&cc_out.stderr)
    );

    let run_out = Command::new(&bin)
        .env("TSAN_OPTIONS", "halt_on_error=1:second_deadlock_stack=1")
        .output()
        .expect("failed to execute TSan binary");
    let _ = std::fs::remove_file(&bin);

    let code = run_out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&run_out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&run_out.stderr).to_string();
    (code, stdout, stderr)
}

#[test]
fn test_concurrency_conformance_pass_suite() {
    let cases = [
        ("tests/conformance/concurrency/pass/conc01_scope_shared_readonly.ichor", "400"),
        ("tests/conformance/concurrency/pass/conc02_mutex_rwlock_atomic_scope.ichor", "12000"),
        ("tests/conformance/concurrency/pass/conc03_detached_send_move.ichor", "742"),
        ("tests/conformance/concurrency/pass/conc04_scope_early_return_joins.ichor", "129"),
        ("tests/conformance/concurrency/pass/conc05_unsafe_impl_send_sync.ichor", "42"),
    ];

    for (rel_path, expected_stdout) in cases {
        let (code, stdout, stderr) = compile_and_run_ichor(rel_path);
        assert_eq!(
            code, 0,
            "`{}` exited with non-zero status {} (stdout={}, stderr={})",
            rel_path, code, stdout, stderr
        );
        assert_eq!(
            stdout.trim(),
            expected_stdout,
            "unexpected stdout for `{}` (stderr={})",
            rel_path,
            stderr
        );
    }
}

#[test]
fn test_concurrency_conformance_fail_suite_with_exact_diagnostics() {
    struct FailCase {
        rel_path: &'static str,
        expected_code: &'static str,
        expected_line: &'static str,
        must_contain: &'static [&'static str],
    }

    let cases = [
        FailCase {
            rel_path: "tests/conformance/concurrency/fail/fail01_non_send_detached.ichor",
            expected_code: "E0601",
            expected_line: ":17:",
            must_contain: &["UnsafePacket.raw_ptr", "*mut i64", "Send", "spawn_detached"],
        },
        FailCase {
            rel_path: "tests/conformance/concurrency/fail/fail02_non_send_rc_channel.ichor",
            expected_code: "E0601",
            expected_line: ":15:",
            must_contain: &["JobWithRc.shared_rc", "Rc", "Send", "chan_send"],
        },
        FailCase {
            rel_path: "tests/conformance/concurrency/fail/fail03_non_sync_cell_scope.ichor",
            expected_code: "E0602",
            expected_line: ":18:",
            must_contain: &["BadState.counter", "Cell", "Sync", "spawn_scoped"],
        },
        FailCase {
            rel_path: "tests/conformance/concurrency/fail/fail04_non_sync_refcell_scope.ichor",
            expected_code: "E0602",
            expected_line: ":18:",
            must_contain: &["Holder.inner_cell", "RefCell", "Sync", "spawn_scoped"],
        },
        FailCase {
            rel_path: "tests/conformance/concurrency/fail/fail05_mut_ref_concurrent_tasks.ichor",
            expected_code: "E0606",
            expected_line: ":16:",
            must_contain: &["&mut c", "Mutex", "RwLock", "AtomicI64"],
        },
        FailCase {
            rel_path: "tests/conformance/concurrency/fail/fail06_scope_escape_detached.ichor",
            expected_code: "E0604",
            expected_line: ":10:",
            must_contain: &["spawn_detached", "escape"],
        },
        FailCase {
            rel_path: "tests/conformance/concurrency/fail/fail07_scope_escape_global.ichor",
            expected_code: "E0604",
            expected_line: ":9:",
            must_contain: &["ESCAPED_PTR", "global static"],
        },
        FailCase {
            rel_path: "tests/conformance/concurrency/fail/fail08_safe_impl_send_forbidden.ichor",
            expected_code: "E0605",
            expected_line: ":7:",
            must_contain: &["Send", "BadWrapper", "unsafe impl"],
        },
        FailCase {
            rel_path: "tests/conformance/concurrency/fail/fail09_use_after_move_detached.ichor",
            expected_code: "E0301",
            expected_line: ":15:",
            must_contain: &["req"],
        },
    ];

    for case in &cases {
        let path = workspace_root().join(case.rel_path);
        let src = std::fs::read_to_string(&path).expect("read fail fixture");
        let diags = check_file(&path)
            .expect_err(&format!("expected `{}` to fail compilation", case.rel_path));
        assert!(
            diags.iter().any(|d| d.code == case.expected_code),
            "`{}` expected error code `{}`, got:\n{}",
            case.rel_path,
            case.expected_code,
            render_diagnostics(case.rel_path, &src, &diags)
        );
        let rendered = render_diagnostics(case.rel_path, &src, &diags);
        assert!(
            rendered.contains(case.expected_line),
            "`{}` diagnostic must report exact line `{}`, got:\n{}",
            case.rel_path,
            case.expected_line,
            rendered
        );
        for needle in case.must_contain {
            assert!(
                rendered.contains(needle),
                "`{}` diagnostic must mention `{}`, got:\n{}",
                case.rel_path,
                needle,
                rendered
            );
        }
    }
}

#[test]
fn test_spawn_scoped_outside_scope_rejected_e0603() {
    let src = r#"
fn worker(x: i64) -> i64 { return x; }
fn main() {
    spawn_scoped(worker, 42);
}
"#;
    let diags = check_source(src).expect_err("spawn_scoped outside scope must fail");
    assert!(
        diags.iter().any(|d| d.code == "E0603"),
        "expected E0603, got {:?}",
        diags
    );
}

#[test]
fn test_runtime_stress_under_thread_sanitizer() {
    let tsan_cases = [
        ("std/sync/sync_test.ichor", "0"),
        ("tests/conformance/concurrency/pass/conc01_scope_shared_readonly.ichor", "400"),
        ("tests/conformance/concurrency/pass/conc02_mutex_rwlock_atomic_scope.ichor", "12000"),
        ("tests/conformance/concurrency/pass/conc04_scope_early_return_joins.ichor", "129"),
    ];

    for (rel_path, expected_stdout) in tsan_cases {
        let (code, stdout, stderr) = compile_and_run_under_tsan(rel_path);
        assert!(
            !stderr.contains("WARNING: ThreadSanitizer"),
            "ThreadSanitizer detected a race in `{}`:\n{}",
            rel_path,
            stderr
        );
        assert_eq!(
            code, 0,
            "TSan run of `{}` failed (code={}, stdout={}, stderr={})",
            rel_path, code, stdout, stderr
        );
        assert_eq!(
            stdout.trim(),
            expected_stdout,
            "unexpected stdout under TSan for `{}`",
            rel_path
        );
    }
}
