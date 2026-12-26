use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

use ichor_driver::{
    check_source, compile_file, compile_source, render_diagnostics, Backend, CompileOptions,
    EmitKind, ExecCommandExt, SanitizerMode,
};

static CONC_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

fn run_ichor_test_file(rel_path: &str, opt_level: u8) -> (i32, String, String) {
    let path = workspace_root().join(rel_path);
    assert!(path.is_file(), "missing test file: {}", path.display());

    let id = CONC_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let bin = std::env::temp_dir().join(format!(
        "ichor_conc_test_{}_{}",
        std::process::id(),
        id
    ));

    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        sanitizer: SanitizerMode::AddressAndUndefined,
        ..CompileOptions::default()
    };

    let compiled = match compile_file(&path, &opts) {
        Ok(res) => res,
        Err(diags) => {
            let src = std::fs::read_to_string(&path).unwrap_or_default();
            panic!(
                "failed to compile `{}` under ASan+UBSan:\n{}",
                rel_path,
                render_diagnostics(rel_path, &src, &diags)
            );
        }
    };
    assert_eq!(
        compiled.backend_used,
        Some(Backend::C),
        "sanitizer builds must route `{}` through Backend::C",
        rel_path
    );

    let output = Command::new(&bin)
        .env("ASAN_OPTIONS", "detect_leaks=1:abort_on_error=1:symbolize=1")
        .env("UBSAN_OPTIONS", "print_stacktrace=1:halt_on_error=1")
        .output_retry()
        .expect("failed to run compiled concurrency test binary");
    let _ = std::fs::remove_file(&bin);

    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        !stderr.contains("AddressSanitizer") && !stderr.contains("runtime error:"),
        "sanitizer error in `{}`:\n{}",
        rel_path,
        stderr
    );
    (code, stdout, stderr)
}

#[test]
fn test_std_sync_primitives_and_stress() {
    let (code, stdout, stderr) = run_ichor_test_file("std/sync/sync_test.ichor", 2);
    assert_eq!(
        code, 0,
        "sync_test.ichor failed (code={}, stdout={}, stderr={})",
        code, stdout, stderr
    );
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_std_tasks_async_scope_race_timeout_and_w5() {
    let (code, stdout, stderr) = run_ichor_test_file("std/tasks/tasks_test.ichor", 2);
    assert_eq!(
        code, 0,
        "tasks_test.ichor failed (code={}, stdout={}, stderr={})",
        code, stdout, stderr
    );
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_scheduler_eval_all_16_workloads() {
    let (code, stdout, stderr) =
        run_ichor_test_file("benchmarks/scheduler_eval/scheduler_eval.ichor", 2);
    assert_eq!(
        code, 0,
        "scheduler_eval.ichor failed (code={}, stdout={}, stderr={})",
        code, stdout, stderr
    );
    let lines: Vec<i64> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.trim().parse::<i64>().expect("expected integer metric"))
        .collect();
    assert_eq!(
        lines.len(),
        18,
        "expected 18 output lines (w1..w16 ns + steal_count + status), got {:?}",
        lines
    );
    for (idx, &ns) in lines[..16].iter().enumerate() {
        assert!(ns > 0, "workload w{} had non-positive duration {}", idx + 1, ns);
    }
    assert_eq!(lines[17], 0, "scheduler_eval.ichor reported failure on w{}", lines[17]);
}

#[test]
fn test_stackless_async_postfix_await_and_frame_size() {
    let src = r#"
async fn inner(v: i64) -> i64 {
    let x = v * 3;
    yield_now().await;
    return x + 1;
}

async fn outer(n: i64) -> i64 {
    let a = inner(n).await;
    let b = inner(a).await;
    return b;
}

fn main() {
    let sz = async_frame_size(outer);
    let res = block_on(outer(4));
    // inner(4) = 13; inner(13) = 40
    if sz > 0 && sz < 512 && res == 40 {
        println_i64(0);
    } else {
        println_i64(1);
    }
}
"#;
    let id = CONC_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let bin = std::env::temp_dir().join(format!(
        "ichor_async_postfix_{}_{}",
        std::process::id(),
        id
    ));
    let opts = CompileOptions {
        backend: Backend::C,
        opt_level: 1,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        sanitizer: SanitizerMode::AddressAndUndefined,
        ..CompileOptions::default()
    };
    compile_source(src, &opts).expect("async postfix await program should compile");
    let out = Command::new(&bin)
        .env("ASAN_OPTIONS", "detect_leaks=1:abort_on_error=1:symbolize=1")
        .env("UBSAN_OPTIONS", "print_stacktrace=1:halt_on_error=1")
        .output_retry()
        .expect("run binary");
    let _ = std::fs::remove_file(&bin);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "0");
}

#[test]
fn test_compile_time_safety_rejects_await_outside_async_and_data_races() {
    // 1. `await` outside `async fn` -> E0260
    let bad_await = r#"
async fn work() -> i64 {
    await yield_now();
    return 1;
}
fn main() {
    let _ = await work();
}
"#;
    let err1 = check_source(bad_await).expect_err("await outside async fn must fail");
    assert!(
        err1.iter().any(|d| d.code == "E0260"),
        "expected E0260, got {:?}",
        err1
    );

    // 2. Use-after-move of owned Channel / Mutex -> E0301
    let bad_move = r#"
struct Channel { handle: u64 }
fn consume_ch(c: Channel) -> u64 { return c.handle; }
fn main() {
    let ch = Channel { handle: 1 as u64 };
    let _a = consume_ch(ch);
    let _b = consume_ch(ch);
}
"#;
    let err2 = check_source(bad_move).expect_err("use after move of Channel must fail");
    assert!(
        err2.iter().any(|d| d.code == "E0301"),
        "expected E0301, got {:?}",
        err2
    );

    // 3. Aliasing mutable borrows (&mut) -> E0305 (compile-time data-race prevention)
    let bad_alias = r#"
struct Counter { val: i64 }
fn bump_two(a: &mut Counter, b: &mut Counter) {
    a.val = a.val + 1;
    b.val = b.val + 1;
}
fn main() {
    let mut c = Counter { val: 0 };
    bump_two(&mut c, &mut c);
}
"#;
    let err3 = check_source(bad_alias).expect_err("aliasing &mut borrows must fail");
    assert!(
        err3.iter().any(|d| d.code == "E0305"),
        "expected E0305, got {:?}",
        err3
    );
}

fn find_tsan_c_compiler() -> &'static str {
    static TSAN_COMPILER: OnceLock<&'static str> = OnceLock::new();
    *TSAN_COMPILER.get_or_init(|| {
        for driver in ["clang", "gcc"] {
            let probe_id = CONC_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let tmp_bin = std::env::temp_dir().join(format!(
                "ichor_tsan_probe_{}_{}_{}",
                std::process::id(),
                probe_id,
                driver
            ));
            let ok = Command::new(driver)
                .args([
                    "-std=c11",
                    "-fsanitize=thread",
                    "-pthread",
                    "-x",
                    "c",
                    "-",
                    "-o",
                ])
                .arg(&tmp_bin)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .and_then(|mut child| {
                    if let Some(mut stdin) = child.stdin.take() {
                        use std::io::Write;
                        let _ = stdin.write_all(b"int main(void) { return 0; }\n");
                    }
                    child.wait()
                })
                .map(|st| st.success())
                .unwrap_or(false)
                && Command::new(&tmp_bin)
                    .env("TSAN_OPTIONS", "halt_on_error=1")
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status_retry()
                    .map(|st| st.success())
                    .unwrap_or(false);
            let _ = std::fs::remove_file(&tmp_bin);
            if ok {
                return driver;
            }
        }
        panic!("no working C compiler with ThreadSanitizer (-fsanitize=thread) found");
    })
}

fn compile_and_run_c_runtime_under_tsan(test_name: &str, c_preamble: &str, c_main: &str) {
    let compiler = find_tsan_c_compiler();
    let id = CONC_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let c_path = std::env::temp_dir().join(format!(
        "ichor_rt_tsan_{}_{}_{}.c",
        test_name,
        std::process::id(),
        id
    ));
    let bin_path = std::env::temp_dir().join(format!(
        "ichor_rt_tsan_{}_{}_{}",
        test_name,
        std::process::id(),
        id
    ));

    let mut full_src = String::new();
    full_src.push_str(ichor_codegen::sync_runtime_c::SYNC_RUNTIME_HEADERS);
    full_src.push_str(
        "#include <stdbool.h>\n#include <stdint.h>\n#include <stdio.h>\n#include <stdlib.h>\n#include <string.h>\n#include <pthread.h>\n#include <stdatomic.h>\n#include <errno.h>\n",
    );
    full_src.push_str(c_preamble);
    full_src.push_str(ichor_codegen::sync_runtime_c::SYNC_RUNTIME_BODY);
    full_src.push_str(c_main);

    std::fs::write(&c_path, &full_src).expect("write TSan C harness");

    let compile_out = Command::new(compiler)
        .args([
            "-std=c11",
            "-O1",
            "-fsanitize=thread",
            "-fno-omit-frame-pointer",
            "-g",
            "-pthread",
        ])
        .arg(&c_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("invoke C compiler for TSan harness");
    let _ = std::fs::remove_file(&c_path);

    assert!(
        compile_out.status.success(),
        "failed to compile TSan C harness `{}` with {}:\n{}",
        test_name,
        compiler,
        String::from_utf8_lossy(&compile_out.stderr)
    );

    let run_out = Command::new(&bin_path)
        .env("TSAN_OPTIONS", "halt_on_error=1:second_deadlock_stack=1")
        .output_retry()
        .expect("run TSan C harness");
    let _ = std::fs::remove_file(&bin_path);

    let code = run_out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    let stderr = String::from_utf8_lossy(&run_out.stderr);
    assert!(
        !stderr.contains("ThreadSanitizer") && !stderr.contains("WARNING:"),
        "TSan reported warnings in `{}` (compiler={}):\n{}",
        test_name,
        compiler,
        stderr
    );
    assert_eq!(
        code, 0,
        "TSan harness `{}` failed (code={}, stdout={}, stderr={})",
        test_name, code, stdout, stderr
    );
}

#[test]
fn test_tsan_blocking_spawn_concurrent_with_rt_destroy() {
    let c_main = r#"
static _Atomic int64_t g_leaf_runs = 0;

static int64_t blocking_leaf(uint64_t arg) {
    (void)arg;
    atomic_fetch_add_explicit(&g_leaf_runs, 1, memory_order_relaxed);
    return 1;
}

static int64_t blocking_spawner(uint64_t rt_h) {
    for (int i = 0; i < 8; ++i) {
        uint64_t h = ichor_task_rt_spawn_blocking(
            rt_h, (uint64_t)(uintptr_t)blocking_leaf, 0, 0
        );
        if (h != 0) {
            ichor_task_rt_handle_destroy(h);
        }
    }
    return 0;
}

static int64_t worker_spawner(uint64_t rt_h) {
    for (int i = 0; i < 16; ++i) {
        uint64_t h = ichor_task_rt_spawn_blocking(
            rt_h, (uint64_t)(uintptr_t)blocking_spawner, rt_h, 0
        );
        if (h != 0) {
            ichor_task_rt_handle_destroy(h);
        }
    }
    return 0;
}

int main(void) {
    for (int iter = 0; iter < 16; ++iter) {
        uint64_t rt = ichor_task_rt_create(4);
        if (!rt) return 1;

        uint64_t handles[8];
        for (int i = 0; i < 8; ++i) {
            handles[i] = ichor_task_rt_spawn(
                rt, (uint64_t)(uintptr_t)worker_spawner, rt
            );
        }

        /* Concurrently initiate shutdown while regular and blocking workers spawn blocking tasks */
        ichor_task_rt_destroy(rt);

        for (int i = 0; i < 8; ++i) {
            if (handles[i] != 0) {
                ichor_task_rt_handle_destroy(handles[i]);
            }
        }
    }
    return 0;
}
"#;
    compile_and_run_c_runtime_under_tsan("blocking_spawn_shutdown", "", c_main);
}

#[test]
fn test_tsan_concurrent_sync_scope_spawn() {
    let c_main = r#"
typedef struct {
    uint64_t scope_h;
    _Atomic int64_t* counter;
    int spawns;
} spawner_arg_t;

static void* leaf_task(void* arg) {
    _Atomic int64_t* counter = (_Atomic int64_t*)arg;
    atomic_fetch_add_explicit(counter, 1, memory_order_relaxed);
    return NULL;
}

static void* concurrent_spawner(void* raw) {
    spawner_arg_t* a = (spawner_arg_t*)raw;
    for (int i = 0; i < a->spawns; ++i) {
        ichor_sync_scope_spawn(a->scope_h, leaf_task, a->counter);
    }
    return NULL;
}

int main(void) {
    for (int iter = 0; iter < 12; ++iter) {
        uint64_t sc = ichor_sync_scope_enter();
        if (!sc) return 1;

        _Atomic int64_t counter;
        atomic_init(&counter, 0);

        spawner_arg_t args[4];
        for (int i = 0; i < 4; ++i) {
            args[i].scope_h = sc;
            args[i].counter = &counter;
            args[i].spawns = 16;
            ichor_sync_scope_spawn(sc, concurrent_spawner, &args[i]);
        }

        ichor_sync_scope_join(sc);

        int64_t total = atomic_load_explicit(&counter, memory_order_acquire);
        if (total != 64) {
            fprintf(stderr, "expected 64 leaf tasks, got %lld\n", (long long)total);
            return 2;
        }
    }
    return 0;
}
"#;
    compile_and_run_c_runtime_under_tsan("concurrent_scope_spawn", "", c_main);
}

#[test]
fn test_tsan_pthread_create_failure_cleanup() {
    let c_preamble = r#"
static _Atomic int g_fail_after = 1000000;
static _Atomic int g_create_calls = 0;

static int ichor_test_pthread_create(
    pthread_t* thread,
    const pthread_attr_t* attr,
    void* (*start_routine)(void*),
    void* arg
) {
    int n = atomic_fetch_add_explicit(&g_create_calls, 1, memory_order_acq_rel);
    if (n >= atomic_load_explicit(&g_fail_after, memory_order_acquire)) {
        return EAGAIN;
    }
    return pthread_create(thread, attr, start_routine, arg);
}

#define pthread_create ichor_test_pthread_create
"#;
    let c_main = r#"
#undef pthread_create

static int64_t dummy_blocking(uint64_t arg) {
    return (int64_t)arg + 1;
}

int main(void) {
    /* 1. Partial pthread_create failure during ichor_task_rt_create(4): fail on 3rd worker */
    atomic_store_explicit(&g_create_calls, 0, memory_order_release);
    atomic_store_explicit(&g_fail_after, 2, memory_order_release);
    uint64_t failed_rt = ichor_task_rt_create(4);
    if (failed_rt != 0) {
        fprintf(stderr, "expected ichor_task_rt_create to return 0 on partial failure\n");
        return 1;
    }

    /* 2. Blocking spawn pthread_create failure when blk_threads_count == 0 must return 0 */
    atomic_store_explicit(&g_create_calls, 0, memory_order_release);
    atomic_store_explicit(&g_fail_after, 2, memory_order_release);
    uint64_t rt = ichor_task_rt_create(2);
    if (rt == 0) {
        fprintf(stderr, "expected ichor_task_rt_create(2) to succeed\n");
        return 2;
    }
    uint64_t blk_h = ichor_task_rt_spawn_blocking(
        rt, (uint64_t)(uintptr_t)dummy_blocking, 41, 0
    );
    if (blk_h != 0) {
        fprintf(stderr, "expected ichor_task_rt_spawn_blocking to return 0 when first blocking thread fails\n");
        return 3;
    }
    /* Join on 0 handle must return immediately without hanging */
    if (ichor_task_rt_join(blk_h) != 0) {
        return 4;
    }
    ichor_task_rt_destroy(rt);
    return 0;
}
"#;
    compile_and_run_c_runtime_under_tsan("pthread_create_failure_cleanup", c_preamble, c_main);
}

