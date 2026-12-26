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

#[test]
fn test_async_frame_non_send_and_non_sync_rejected() {
    // 1. Capturing a raw pointer in an async fn fails E0601 in spawn_detached, spawn_scoped, and chan_send
    let src_raw_ptr = r#"
async fn bad_ptr_task(p: *mut i64) -> i64 {
    await yield_now();
    return 1;
}
fn worker(x: i64) -> i64 { return x; }
fn main() {
    let ch = sync_chan_unbounded_create();
    // SAFETY: test fixture constructs a null raw pointer to verify E0601 rejection.
    let p: *mut i64 = unsafe { 0 as *mut i64 };
    let f1 = bad_ptr_task(p);
    spawn_detached(worker, f1);
    let f2 = bad_ptr_task(p);
    chan_send(ch, f2);
    scope {
        let f3 = bad_ptr_task(p);
        spawn_scoped(worker, f3);
    }
    sync_chan_destroy(ch);
}
"#;
    let diags = check_source(src_raw_ptr).expect_err("async fn capturing raw pointer must fail");
    let e0601_count = diags.iter().filter(|d| d.code == "E0601").count();
    assert!(
        e0601_count >= 3,
        "expected at least 3 E0601 diagnostics for spawn_detached, chan_send, and spawn_scoped, got:\n{:?}",
        diags
    );

    // 2. Capturing a !Sync struct in an async fn fails E0602 when shared via &future in spawn_scoped
    let src_non_sync = r#"
struct LocalCell { v: i64 }
impl !Sync for LocalCell {}

async fn cell_task() -> i64 {
    let c = LocalCell { v: 7 };
    await yield_now();
    return c.v;
}
fn reader(x: i64) -> i64 { return x; }
fn main() {
    let f = cell_task();
    scope {
        spawn_scoped(reader, &f);
    }
}
"#;
    let diags = check_source(src_non_sync).expect_err("sharing !Sync async future must fail");
    assert!(
        diags.iter().any(|d| d.code == "E0602"),
        "expected E0602 for !Sync async future, got:\n{:?}",
        diags
    );
}

#[test]
fn test_static_non_sync_rejected_e0602() {
    let src_ptr = r#"
static BAD_PTR: *const i64 = 0 as *const i64;
fn main() {}
"#;
    let diags = check_source(src_ptr).expect_err("static raw pointer must fail E0602");
    assert!(
        diags.iter().any(|d| d.code == "E0602"),
        "expected E0602 for static raw pointer, got:\n{:?}",
        diags
    );

    let src_struct = r#"
struct NonSync { x: i64 }
impl !Sync for NonSync {}
static BAD_STATIC: NonSync = NonSync { x: 1 };
fn main() {}
"#;
    let diags = check_source(src_struct).expect_err("static !Sync struct must fail E0602");
    assert!(
        diags.iter().any(|d| d.code == "E0602"),
        "expected E0602 for static !Sync struct, got:\n{:?}",
        diags
    );
}

#[test]
fn test_spawn_detached_nested_ref_in_struct_and_array_rejected_e0604() {
    let src_struct = r#"
struct Inner { r: &i64 }
struct Outer { inner: Inner }
fn worker(o: Outer) -> i64 { return *o.inner.r; }
fn main() {
    let v: i64 = 10;
    let o = Outer { inner: Inner { r: &v } };
    spawn_detached(worker, o);
}
"#;
    let diags = check_source(src_struct).expect_err("nested struct ref in spawn_detached must fail");
    assert!(
        diags.iter().any(|d| d.code == "E0604"),
        "expected E0604 for struct-wrapped ref in spawn_detached, got:\n{:?}",
        diags
    );

    let src_array = r#"
fn worker(arr: [&mut i64; 1]) -> i64 { return *arr[0]; }
fn main() {
    let mut v: i64 = 10;
    let arr: [&mut i64; 1] = [&mut v];
    spawn_detached(worker, arr);
}
"#;
    let diags = check_source(src_array).expect_err("array-wrapped &mut in spawn_detached must fail");
    assert!(
        diags.iter().any(|d| d.code == "E0604"),
        "expected E0604 for array-wrapped &mut ref in spawn_detached, got:\n{:?}",
        diags
    );
}

#[test]
fn test_raw_lockless_sync_intrinsics_require_unsafe_e0402() {
    let src = r#"
fn main() {
    let m = sync_mutex_create(0);
    let _v1 = sync_mutex_get(m);
    sync_mutex_set(m, 1);
    sync_mutex_destroy(m);

    let rw = sync_rwlock_create(0);
    let _v2 = sync_rwlock_get(rw);
    sync_rwlock_set(rw, 2);
    sync_rwlock_destroy(rw);
}
"#;
    let diags = check_source(src).expect_err("raw lockless intrinsics outside unsafe must fail");
    let e0402_count = diags.iter().filter(|d| d.code == "E0402").count();
    assert_eq!(
        e0402_count, 4,
        "expected 4 E0402 diagnostics for sync_mutex_get/set and sync_rwlock_get/set, got:\n{:?}",
        diags
    );
}

#[test]
fn test_raii_lock_guard_auto_unlock_on_normal_and_early_return() {
    let src = r#"
import std::sync;

fn early_return_mutex(m: &Mutex, early: bool) -> i64 {
    let mut g = mutex_lock(m);
    let v = mutex_guard_get(&g);
    mutex_guard_set(&mut g, v + 10);
    if early {
        return mutex_guard_get(&g);
    }
    mutex_guard_set(&mut g, v + 20);
    return mutex_guard_get(&g);
}

fn early_return_rwlock(rw: &RwLock, early: bool) -> i64 {
    let mut wg = rwlock_write_lock(rw);
    let v = rwlock_write_guard_get(&wg);
    rwlock_write_guard_set(&mut wg, v + 5);
    if early {
        return rwlock_write_guard_get(&wg);
    }
    rwlock_write_guard_set(&mut wg, v + 15);
    return rwlock_write_guard_get(&wg);
}

fn main() {
    let m = mutex_new(0);
    let r1 = early_return_mutex(&m, true);
    let r2 = early_return_mutex(&m, false);
    // If either call failed to unlock on scope exit / early return, this re-lock would deadlock.
    let g = mutex_lock(&m);
    let mf = mutex_guard_get(&g);
    mutex_guard_unlock(g);
    mutex_free(m);

    let rw = rwlock_new(0);
    let w1 = early_return_rwlock(&rw, true);
    let w2 = early_return_rwlock(&rw, false);
    let rg = rwlock_read_lock(&rw);
    let rf = rwlock_read_guard_get(&rg);
    rwlock_read_guard_unlock(rg);
    rwlock_free(rw);

    println_i64(r1 + r2 + mf + w1 + w2 + rf);
}
"#;
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let ichor_file = workspace_root()
        .join("target")
        .join(format!("ichor_raii_guard_test_{}_{}.ichor", std::process::id(), id));
    let bin = std::env::temp_dir().join(format!(
        "ichor_raii_guard_bin_{}_{}",
        std::process::id(),
        id
    ));
    std::fs::write(&ichor_file, src).expect("write temp ichor file");

    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 1,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        ..CompileOptions::default()
    };
    let compile_res = compile_file(&ichor_file, &opts);
    let _ = std::fs::remove_file(&ichor_file);
    if let Err(diags) = compile_res {
        panic!(
            "RAII guard early-return test failed to compile:\n{}",
            render_diagnostics("raii_guard_test.ichor", src, &diags)
        );
    }

    let output = Command::new(&bin)
        .output()
        .expect("failed to execute RAII guard test binary");
    let _ = std::fs::remove_file(&bin);
    assert_eq!(output.status.code(), Some(0));
    // r1=10, r2=30, mf=30 -> 70; w1=5, w2=20, rf=20 -> 45; total = 115
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "115");
}

