use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use ichor_driver::{
    check_file, check_source, compile_file, render_diagnostics, Backend, CompileOptions, EmitKind,
    ExecCommandExt, SanitizerMode,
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
        .output_retry()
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

    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let bin = std::env::temp_dir().join(format!(
        "ichor_tsan_{}_{}",
        std::process::id(),
        id
    ));

    let opts = CompileOptions {
        backend: Backend::C,
        opt_level: 1,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        sanitizer: SanitizerMode::Thread,
        ..CompileOptions::default()
    };

    let compiled = compile_file(&path, &opts).unwrap_or_else(|diags| {
        let src = std::fs::read_to_string(&path).unwrap_or_default();
        panic!(
            "failed to compile `{}` under TSan:\n{}",
            rel_path,
            render_diagnostics(rel_path, &src, &diags)
        );
    });
    assert_eq!(compiled.backend_used, Some(Backend::C));

    let run_out = Command::new(&bin)
        .env("TSAN_OPTIONS", "halt_on_error=1:second_deadlock_stack=1")
        .output_retry()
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
        ("std/tasks/tasks_test.ichor", "0"),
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
        .output_retry()
        .expect("failed to execute RAII guard test binary");
    let _ = std::fs::remove_file(&bin);
    assert_eq!(output.status.code(), Some(0));
    // r1=10, r2=30, mf=30 -> 70; w1=5, w2=20, rf=20 -> 45; total = 115
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "115");
}

fn check_source_with_std(src: &str) -> Result<(), Vec<ichor_span::Diagnostic>> {
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let ichor_file = workspace_root()
        .join("target")
        .join(format!("ichor_check_std_{}_{}.ichor", std::process::id(), id));
    std::fs::write(&ichor_file, src).expect("write temp ichor file");
    let res = check_file(&ichor_file).map(|_| ());
    let _ = std::fs::remove_file(&ichor_file);
    res
}

#[test]
fn test_async_fn_spawn_on_scope_and_ready_zero() {
    let src = r#"
import std::sync;

async fn async_add_worker(acc: &AtomicI64) -> i64 {
    await yield_now();
    atomic_fetch_add(acc, 7, ordering_acq_rel());
    await yield_now();
    return 0;
}

async fn returns_zero() -> i64 {
    await yield_now();
    return 0;
}

async fn returns_nonzero(x: i64) -> i64 {
    await yield_now();
    return x + 1;
}

fn main() {
    // 1. Ready(0) on block_on must complete cleanly without looping
    let z = block_on(returns_zero());
    let nz = block_on(returns_nonzero(41));

    // 2. Baseline probe 11_async_fn_spawn_on_scope: spawn async fn workers in scope
    let acc = atomic_new(0);
    scope {
        let mut i = 0;
        while i < 10 {
            spawn_scoped(async_add_worker, &acc);
            i += 1;
        }
    }
    let total = atomic_load(&acc, ordering_acquire());
    atomic_free(acc);

    // z == 0, nz == 42, total == 70 -> 112
    println_i64(z + nz + total);
}
"#;
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let ichor_file = workspace_root()
        .join("target")
        .join(format!("ichor_async_scope_test_{}_{}.ichor", std::process::id(), id));
    let bin = std::env::temp_dir().join(format!(
        "ichor_async_scope_bin_{}_{}",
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
            "async fn spawn_scoped + Ready(0) test failed to compile:\n{}",
            render_diagnostics("async_scope_test.ichor", src, &diags)
        );
    }

    let output = Command::new(&bin)
        .output()
        .expect("failed to execute async scope test binary");
    let _ = std::fs::remove_file(&bin);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "112");
}

#[test]
fn test_s6_spawn_worker_effects_unsafe_and_fails_rejected() {
    // 1. S6_spawn_scoped_bypasses_needs_effect
    let src_needs = r#"
effect Logger {
    fn log(msg: i64);
}
fn worker_needs(x: i64) -> i64 needs Logger {
    Logger::log(x);
    return x;
}
fn main() {
    scope {
        spawn_scoped(worker_needs, 1);
    }
}
"#;
    let diags = check_source(src_needs).expect_err("spawn_scoped bypassing needs must fail");
    assert!(
        diags.iter().any(|d| d.code == "E0500"),
        "expected E0500 for unhandled needs effect in spawn_scoped, got:\n{:?}",
        diags
    );

    // 2. unsafe worker in spawn_scoped / spawn_detached
    let src_unsafe = r#"
// SAFETY: test fixture verifies E0402 rejection when spawning an unsafe worker.
unsafe fn bad_unsafe_worker(x: i64) -> i64 { return x; }
fn main() {
    scope {
        spawn_scoped(bad_unsafe_worker, 1);
    }
    spawn_detached(bad_unsafe_worker, 2);
}
"#;
    let diags = check_source(src_unsafe).expect_err("unsafe worker in spawn must fail");
    assert!(
        diags.iter().filter(|d| d.code == "E0402").count() >= 2,
        "expected at least 2 E0402 diagnostics for unsafe workers, got:\n{:?}",
        diags
    );

    // 3. fails worker in spawn_scoped / spawn_detached
    let src_fails = r#"
enum MyErr { Boom }
fn bad_fails_worker(x: i64) -> i64 fails MyErr { return x; }
fn main() {
    scope {
        spawn_scoped(bad_fails_worker, 1);
    }
    spawn_detached(bad_fails_worker, 2);
}
"#;
    let diags = check_source(src_fails).expect_err("fails worker in spawn must fail");
    assert!(
        diags.iter().filter(|d| d.code == "E0226").count() >= 2,
        "expected at least 2 E0226 diagnostics for fails workers, got:\n{:?}",
        diags
    );
}

#[test]
fn test_s7_non_send_enum_type_param_and_generic_struct_rejected() {
    // 1. S7_non_send_enum_payload_in_spawn_detached
    let src_enum = r#"
enum Msg {
    Num(i64),
    Raw(*mut i64),
}
fn worker(m: Msg) -> i64 {
    let _ = m;
    return 0;
}
fn main() {
    let m = Msg::Num(42);
    spawn_detached(worker, m);
}
"#;
    let diags = check_source(src_enum).expect_err("non-Send enum in spawn_detached must fail");
    assert!(
        diags.iter().any(|d| d.code == "E0601"),
        "expected E0601 for non-Send enum payload, got:\n{:?}",
        diags
    );

    // 2. Unbounded generic TypeParam rejected when sent across threads; bounded <T: Send> accepted
    let src_unbounded = r#"
fn bad_send<T>(v: T) {
    let ch = sync_chan_unbounded_create();
    chan_send(ch, v);
    sync_chan_destroy(ch);
}
fn main() {
    bad_send(1);
}
"#;
    let diags = check_source(src_unbounded).expect_err("unbounded T in chan_send must fail");
    assert!(
        diags.iter().any(|d| d.code == "E0601"),
        "expected E0601 for unbounded TypeParam T, got:\n{:?}",
        diags
    );

    let src_bounded = r#"
fn ok_send<T: Send>(v: T) {
    let ch = sync_chan_unbounded_create();
    chan_send(ch, v);
    sync_chan_destroy(ch);
}
fn main() {
    ok_send(1);
}
"#;
    if let Err(diags) = check_source(src_bounded) {
        panic!(
            "bounded <T: Send> in chan_send must succeed, got:\n{}",
            render_diagnostics("bounded_send.ichor", src_bounded, &diags)
        );
    }

    // 3. Generic struct with negative !Send impl or non-Send base field rejected
    let src_generic_neg = r#"
struct Handle<T> {
    val: T,
    raw: *mut i64,
}
fn worker(h: Handle<i64>) -> i64 {
    return h.val;
}
fn main() {
    // SAFETY: test fixture constructs a null raw pointer to verify E0601 rejection.
    let p: *mut i64 = unsafe { 0 as *mut i64 };
    let h: Handle<i64> = Handle { val: 1, raw: p };
    spawn_detached(worker, h);
}
"#;
    let diags = check_source(src_generic_neg)
        .expect_err("generic struct with non-Send base field must fail");
    assert!(
        diags.iter().any(|d| d.code == "E0601"),
        "expected E0601 for generic struct with non-Send base field, got:\n{:?}",
        diags
    );
}

#[test]
fn test_await_suspension_rejects_lock_guards_and_local_borrows() {
    // 1. Holding MutexGuard across await -> E0601
    let src_mutex_guard = r#"
import std::sync;

async fn bad_mutex_await(m: &Mutex) -> i64 {
    let g = mutex_lock(m);
    await yield_now();
    let v = mutex_guard_get(&g);
    mutex_guard_unlock(g);
    return v;
}
fn main() {
    let m = mutex_new(5);
    let _ = block_on(bad_mutex_await(&m));
    mutex_free(m);
}
"#;
    let diags =
        check_source_with_std(src_mutex_guard).expect_err("MutexGuard across await must fail");
    assert!(
        diags.iter().any(|d| d.code == "E0601"),
        "expected E0601 for MutexGuard held across await, got:\n{:?}",
        diags
    );

    // 2. Holding RwLockReadGuard and RwLockWriteGuard across await -> E0601
    let src_rwlock_guard = r#"
import std::sync;

async fn bad_rw_read(rw: &RwLock) -> i64 {
    let rg = rwlock_read_lock(rw);
    await yield_now();
    let v = rwlock_read_guard_get(&rg);
    rwlock_read_guard_unlock(rg);
    return v;
}
async fn bad_rw_write(rw: &RwLock) -> i64 {
    let mut wg = rwlock_write_lock(rw);
    await yield_now();
    rwlock_write_guard_set(&mut wg, 1);
    rwlock_write_guard_unlock(wg);
    return 1;
}
fn main() {
    let rw = rwlock_new(0);
    let _ = block_on(bad_rw_read(&rw));
    let _ = block_on(bad_rw_write(&rw));
    rwlock_free(rw);
}
"#;
    let diags =
        check_source_with_std(src_rwlock_guard).expect_err("RwLock guards across await must fail");
    assert!(
        diags.iter().filter(|d| d.code == "E0601").count() >= 2,
        "expected at least 2 E0601 diagnostics for RwLockReadGuard/RwLockWriteGuard across await, got:\n{:?}",
        diags
    );

    // 3. Unlocking MutexGuard BEFORE await -> must succeed
    let src_mutex_ok = r#"
import std::sync;

async fn ok_mutex_await(m: &Mutex) -> i64 {
    let g = mutex_lock(m);
    let v = mutex_guard_get(&g);
    mutex_guard_unlock(g);
    await yield_now();
    return v;
}
fn main() {
    let m = mutex_new(5);
    let _ = block_on(ok_mutex_await(&m));
    mutex_free(m);
}
"#;
    if let Err(diags) = check_source_with_std(src_mutex_ok) {
        panic!(
            "unlocking MutexGuard before await must succeed, got:\n{}",
            render_diagnostics("ok_mutex_await.ichor", src_mutex_ok, &diags)
        );
    }

    // 4. Holding local borrow across await -> E0604
    let src_local_ref = r#"
async fn bad_local_borrow() -> i64 {
    let x: i64 = 10;
    let r = &x;
    await yield_now();
    return *r;
}
fn main() {
    let _ = block_on(bad_local_borrow());
}
"#;
    let diags = check_source(src_local_ref).expect_err("local borrow across await must fail");
    assert!(
        diags.iter().any(|d| d.code == "E0604"),
        "expected E0604 for local borrow held across await, got:\n{:?}",
        diags
    );
}

#[test]
fn test_spawn_scoped_inner_block_local_borrow_and_nested_struct_rejected() {
    // 1. Direct borrow of inner-block local passed to outer scope -> E0604
    let src_direct = r#"
fn reader(r: &i64) -> i64 { return *r; }
fn main() {
    scope {
        {
            let inner: i64 = 42;
            spawn_scoped(reader, &inner);
        }
    }
}
"#;
    let diags = check_source(src_direct).expect_err("inner-block local borrow in scope must fail");
    assert!(
        diags.iter().any(|d| d.code == "E0604"),
        "expected E0604 for inner-block local borrow in spawn_scoped, got:\n{:?}",
        diags
    );

    // 2. Struct-wrapped borrow of inner-block local passed to outer scope -> E0604
    let src_nested = r#"
struct RefBox { r: &i64 }
fn reader(b: RefBox) -> i64 { return *b.r; }
fn main() {
    scope {
        {
            let inner: i64 = 99;
            let b = RefBox { r: &inner };
            spawn_scoped(reader, b);
        }
    }
}
"#;
    let diags =
        check_source(src_nested).expect_err("struct-wrapped inner-block borrow in scope must fail");
    assert!(
        diags.iter().any(|d| d.code == "E0604"),
        "expected E0604 for struct-wrapped inner-block borrow in spawn_scoped, got:\n{:?}",
        diags
    );

    // 3. Outer local outliving scope -> must succeed
    let src_ok = r#"
struct RefBox { r: &i64 }
fn reader(b: RefBox) -> i64 { return *b.r; }
fn main() {
    let outer: i64 = 99;
    scope {
        let b = RefBox { r: &outer };
        spawn_scoped(reader, b);
    }
}
"#;
    if let Err(diags) = check_source(src_ok) {
        panic!(
            "outer local outliving scope must succeed, got:\n{}",
            render_diagnostics("outer_ok.ichor", src_ok, &diags)
        );
    }
}

#[test]
fn test_lock_guard_lifetime_and_unsafe_raw_unlock() {
    // 1. Raw mutex_unlock / rwlock_unlock require unsafe (E0402)
    let src_raw_unlock = r#"
import std::sync;

fn main() {
    let m = mutex_new(0);
    mutex_unlock(&m);
    mutex_free(m);

    let rw = rwlock_new(0);
    rwlock_unlock(&rw);
    rwlock_free(rw);
}
"#;
    let diags =
        check_source_with_std(src_raw_unlock).expect_err("raw unlock without unsafe must fail");
    assert!(
        diags.iter().filter(|d| d.code == "E0402").count() >= 2,
        "expected at least 2 E0402 diagnostics for raw mutex_unlock/rwlock_unlock, got:\n{:?}",
        diags
    );

    // 2. Freeing Mutex while MutexGuard is still live must be rejected by borrowck
    let src_uaf_guard = r#"
import std::sync;

fn main() {
    let m = mutex_new(10);
    let g = mutex_lock(&m);
    mutex_free(m);
    let _ = mutex_guard_get(&g);
    mutex_guard_unlock(g);
}
"#;
    let diags = check_source_with_std(src_uaf_guard)
        .expect_err("mutex_free while MutexGuard borrows Mutex must fail");
    assert!(
        !diags.is_empty(),
        "expected borrowck error when freeing Mutex while MutexGuard is live"
    );
}

#[test]
fn test_closure_captures_and_fnptr_contravariance_soundness() {
    let write_and_check = |name: &str, src: &str| {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "ichor_closure_sound_{}_{}_{}.ichor",
            name,
            std::process::id(),
            id
        ));
        std::fs::write(&path, src).expect("write temp probe");
        let res = check_file(&path);
        let _ = std::fs::remove_file(&path);
        res
    };

    // C1: closure capturing *mut i64 fails E0601 in chan_send, spawn_detached, and spawn_scoped
    let c1_chan = r#"
fn main() {
    let mut x: i64 = 10;
    // SAFETY-REVIEW: negative test verifying raw pointer closure capture is rejected by E0601
    let p: *mut i64 = unsafe { &mut x as *mut i64 };
    let ch = sync_chan_unbounded_create();
    chan_send(ch, || -> i64 { let _ = p; 1 });
}
"#;
    let diags = write_and_check("c1_chan", c1_chan)
        .expect_err("closure capturing *mut i64 in chan_send must fail check_file");
    assert!(
        diags.iter().any(|d| d.code == "E0601" && d.message.contains("p")),
        "expected E0601 naming captured variable `p`, got:\n{:?}",
        diags
    );

    let c1_detached = r#"
fn worker(f: fn(i64) -> i64) {
    let _ = f(1);
}
fn main() {
    let mut x: i64 = 10;
    // SAFETY-REVIEW: negative test verifying raw pointer closure capture is rejected in spawn_detached
    let p: *mut i64 = unsafe { &mut x as *mut i64 };
    let c = |n: i64| -> i64 { let _ = p; n + 1 };
    spawn_detached(worker, c);
}
"#;
    let diags = write_and_check("c1_detached", c1_detached)
        .expect_err("closure capturing *mut i64 in spawn_detached must fail check_file");
    assert!(
        diags.iter().any(|d| d.code == "E0601" && d.message.contains("p")),
        "expected E0601 naming captured variable `p` in spawn_detached, got:\n{:?}",
        diags
    );

    let c1_scoped = r#"
fn worker(f: fn(i64) -> i64) {
    let _ = f(1);
}
fn main() {
    let mut x: i64 = 10;
    // SAFETY-REVIEW: negative test verifying raw pointer closure capture is rejected in spawn_scoped
    let p: *mut i64 = unsafe { &mut x as *mut i64 };
    let c = |n: i64| -> i64 { let _ = p; n + 1 };
    scope {
        spawn_scoped(worker, c);
    }
}
"#;
    let diags = write_and_check("c1_scoped", c1_scoped)
        .expect_err("closure capturing *mut i64 in spawn_scoped must fail check_file");
    assert!(
        diags.iter().any(|d| d.code == "E0601" && d.message.contains("p")),
        "expected E0601 naming captured variable `p` in spawn_scoped, got:\n{:?}",
        diags
    );

    // C5: closure capturing impl !Send struct fails E0601
    let c5 = r#"
struct NotSend { val: i64 }
impl !Send for NotSend {}
fn main() {
    let ns = NotSend { val: 1 };
    let ch = sync_chan_unbounded_create();
    chan_send(ch, || -> i64 { ns.val });
}
"#;
    let diags = write_and_check("c5", c5)
        .expect_err("closure capturing !Send struct must fail check_file");
    assert!(
        diags
            .iter()
            .any(|d| d.code == "E0601" && d.message.contains("ns")),
        "expected E0601 naming captured variable `ns`, got:\n{:?}",
        diags
    );

    // Positive: non-capturing closure coerces to fn(i64) -> i64 and is Send
    let non_capturing_ok = r#"
fn worker(f: fn(i64) -> i64) {
    let _ = f(1);
}
fn main() {
    let c = |n: i64| -> i64 { n + 1 };
    spawn_detached(worker, c);
}
"#;
    if let Err(diags) = write_and_check("non_capturing_ok", non_capturing_ok) {
        panic!(
            "non-capturing closure passed to spawn_detached must succeed, got:\n{}",
            render_diagnostics("non_capturing_ok.ichor", non_capturing_ok, &diags)
        );
    }

    // C2: FnPtr parameter contravariance rejects fn(&mut i64) where fn(&i64) is expected
    let c2_bad = r#"
fn mutate(r: &mut i64) {
    *r = 999;
}
fn call_readonly(f: fn(&i64), r: &i64) {
    f(r);
}
fn main() {
    let x: i64 = 42;
    call_readonly(mutate, &x);
}
"#;
    let diags = write_and_check("c2_bad", c2_bad)
        .expect_err("passing fn(&mut i64) where fn(&i64) is expected must fail");
    assert!(
        diags.iter().any(|d| d.code == "E0226"),
        "expected E0226 type mismatch for contravariant FnPtr param, got:\n{:?}",
        diags
    );

    // Control: direct &mut i64 -> &i64 argument coercion and fn(&i64) -> fn(&mut i64) still work
    let c2_ok = r#"
fn read_only(r: &i64) -> i64 {
    *r
}
fn call_with_mut(f: fn(&mut i64) -> i64, r: &mut i64) -> i64 {
    f(r)
}
fn main() {
    let mut x: i64 = 42;
    let _ = read_only(&mut x);
    let _ = call_with_mut(read_only, &mut x);
}
"#;
    if let Err(diags) = write_and_check("c2_ok", c2_ok) {
        panic!(
            "direct &mut -> & coercion and contravariant fn(&i64) -> fn(&mut i64) must succeed, got:\n{}",
            render_diagnostics("c2_ok.ichor", c2_ok, &diags)
        );
    }
}



