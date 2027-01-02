mod common;

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use common::{temp_bin_path, temp_path, workspace_root};
use ichor_driver::{
    check_source, compile_file, compile_source, render_diagnostics, Backend, CompileOptions,
    EmitKind, ExecCommandExt, SanitizerMode,
};

static CONC_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);
const DEFAULT_SUBPROCESS_TIMEOUT: Duration = Duration::from_secs(60);
const STRICT_STRESS_TIMEOUT: Duration = Duration::from_secs(20);

fn run_command_with_timeout(cmd: &mut Command, timeout: Duration, label: &str) -> Output {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn_retry()
        .unwrap_or_else(|e| panic!("failed to spawn `{}`: {}", label, e));

    let mut child_stdout = child.stdout.take().expect("piped stdout");
    let mut child_stderr = child.stderr.take().expect("piped stderr");

    let stdout_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = child_stdout.read_to_end(&mut buf);
        buf
    });
    let stderr_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = child_stderr.read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("failed while waiting for `{}`: {}", label, e);
            }
        }
    };

    let stdout = stdout_thread.join().unwrap_or_default();
    let stderr = stderr_thread.join().unwrap_or_default();

    match status {
        Some(status) => Output {
            status,
            stdout,
            stderr,
        },
        None => panic!(
            "subprocess `{}` timed out after {:?}\nstdout:\n{}\nstderr:\n{}",
            label,
            timeout,
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr),
        ),
    }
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

    let mut cmd = Command::new(&bin);
    cmd.env("ASAN_OPTIONS", "detect_leaks=1:abort_on_error=1:symbolize=1")
        .env("UBSAN_OPTIONS", "print_stacktrace=1:halt_on_error=1");
    let output = run_command_with_timeout(&mut cmd, DEFAULT_SUBPROCESS_TIMEOUT, rel_path);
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
    let mut cmd = Command::new(&bin);
    cmd.env("ASAN_OPTIONS", "detect_leaks=1:abort_on_error=1:symbolize=1")
        .env("UBSAN_OPTIONS", "print_stacktrace=1:halt_on_error=1");
    let out = run_command_with_timeout(
        &mut cmd,
        DEFAULT_SUBPROCESS_TIMEOUT,
        "stackless_async_postfix_await",
    );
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
    TSAN_COMPILER.get_or_init(|| {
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

    let mut cmd = Command::new(&bin_path);
    cmd.env("TSAN_OPTIONS", "halt_on_error=1:second_deadlock_stack=1");
    let run_out = run_command_with_timeout(&mut cmd, DEFAULT_SUBPROCESS_TIMEOUT, test_name);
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

#[test]
fn test_tsan_and_asan_cancel_token_parent_dropped_before_child() {
    let c_main = r#"
typedef struct {
    uint64_t child_tok;
    _Atomic int64_t* observed_cancel;
} child_arg_t;

static int64_t child_worker(uint64_t raw) {
    child_arg_t* a = (child_arg_t*)(uintptr_t)raw;
    for (int i = 0; i < 64; ++i) {
        if (ichor_task_rt_cancel_token_is_cancelled(a->child_tok)) {
            atomic_fetch_add_explicit(a->observed_cancel, 1, memory_order_relaxed);
            break;
        }
        sched_yield();
    }
    return 0;
}

int main(void) {
    uint64_t rt = ichor_task_rt_create(4);
    if (!rt) return 1;

    for (int iter = 0; iter < 64; ++iter) {
        uint64_t parent = ichor_task_rt_cancel_token_create(0);
        uint64_t child = ichor_task_rt_cancel_token_create(parent);

        _Atomic int64_t observed;
        atomic_init(&observed, 0);
        child_arg_t arg = { child, &observed };

        uint64_t h = ichor_task_rt_spawn(rt, (uint64_t)(uintptr_t)child_worker, (uint64_t)(uintptr_t)&arg);

        /* Cancel and immediately destroy parent while child token and worker are still active */
        ichor_task_rt_cancel_token_cancel(parent);
        ichor_task_rt_cancel_token_destroy(parent);

        ichor_task_rt_join(h);
        ichor_task_rt_handle_destroy(h);

        /* Child token must still safely see cancellation after parent handle was destroyed */
        if (!ichor_task_rt_cancel_token_is_cancelled(child)) {
            fprintf(stderr, "child token did not observe parent cancellation\n");
            return 2;
        }
        ichor_task_rt_cancel_token_destroy(child);
    }

    ichor_task_rt_destroy(rt);
    return 0;
}
"#;
    compile_and_run_c_runtime_under_tsan("cancel_token_parent_dropped_before_child", "", c_main);

    // Also run under AddressSanitizer + UBSan with leak detection enabled
    let id = CONC_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let c_path = std::env::temp_dir().join(format!(
        "ichor_rt_asan_cancel_{}_{}.c",
        std::process::id(),
        id
    ));
    let bin_path = std::env::temp_dir().join(format!(
        "ichor_rt_asan_cancel_{}_{}",
        std::process::id(),
        id
    ));
    let mut full_src = String::new();
    full_src.push_str(ichor_codegen::sync_runtime_c::SYNC_RUNTIME_HEADERS);
    full_src.push_str(
        "#include <stdbool.h>\n#include <stdint.h>\n#include <stdio.h>\n#include <stdlib.h>\n#include <string.h>\n#include <pthread.h>\n#include <stdatomic.h>\n#include <errno.h>\n",
    );
    full_src.push_str(ichor_codegen::sync_runtime_c::SYNC_RUNTIME_BODY);
    full_src.push_str(c_main);
    std::fs::write(&c_path, &full_src).expect("write ASan C harness");
    let compile_out = Command::new("gcc")
        .args([
            "-std=c11",
            "-O2",
            "-fsanitize=address,undefined",
            "-fno-omit-frame-pointer",
            "-g",
            "-pthread",
        ])
        .arg(&c_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("invoke gcc for ASan CancelToken harness");
    let _ = std::fs::remove_file(&c_path);
    assert!(
        compile_out.status.success(),
        "failed to compile ASan CancelToken harness:\n{}",
        String::from_utf8_lossy(&compile_out.stderr)
    );
    let mut cmd = Command::new(&bin_path);
    cmd.env("ASAN_OPTIONS", "detect_leaks=1:abort_on_error=1")
        .env("UBSAN_OPTIONS", "halt_on_error=1");
    let run_out = run_command_with_timeout(
        &mut cmd,
        DEFAULT_SUBPROCESS_TIMEOUT,
        "asan_cancel_token_harness",
    );
    let _ = std::fs::remove_file(&bin_path);
    assert_eq!(
        run_out.status.code(),
        Some(0),
        "ASan CancelToken harness failed:\n{}",
        String::from_utf8_lossy(&run_out.stderr)
    );
}

#[test]
fn test_tsan_scope_1000_tasks_bounded_worker_pool_and_ready_zero() {
    let c_preamble = r#"
static _Atomic int g_total_pthreads_created = 0;

static int ichor_counting_pthread_create(
    pthread_t* thread,
    const pthread_attr_t* attr,
    void* (*start_routine)(void*),
    void* arg
) {
    atomic_fetch_add_explicit(&g_total_pthreads_created, 1, memory_order_acq_rel);
    return pthread_create(thread, attr, start_routine, arg);
}

#define pthread_create ichor_counting_pthread_create
"#;
    let c_main = r#"
#undef pthread_create

typedef struct {
    int64_t state;
    int64_t result;
    _Atomic int64_t* counter;
} poll_zero_frame_t;

static int64_t poll_ready_zero(uint64_t frame_ptr, uint64_t waker_h) {
    poll_zero_frame_t* f = (poll_zero_frame_t*)(uintptr_t)frame_ptr;
    if (f->state < 2) {
        f->state += 1;
        ichor_task_rt_waker_wake(waker_h);
        return ICHOR_POLL_PENDING;
    }
    f->result = 0;
    if (f->counter) {
        atomic_fetch_add_explicit(f->counter, 1, memory_order_relaxed);
    }
    return ICHOR_POLL_READY;
}

static void* sync_counter_worker(void* raw) {
    _Atomic int64_t* counter = (_Atomic int64_t*)raw;
    atomic_fetch_add_explicit(counter, 1, memory_order_relaxed);
    return NULL;
}

int main(void) {
    /* 1. block_on_poll with Ready(0) must complete cleanly without looping */
    _Atomic int64_t poll_done;
    atomic_init(&poll_done, 0);
    poll_zero_frame_t bf = { 0, 999, &poll_done };
    int64_t ret = ichor_task_rt_block_on_poll(
        (uint64_t)(uintptr_t)poll_ready_zero,
        (uint64_t)(uintptr_t)&bf
    );
    if (ret != 0 || bf.result != 0 ||
        atomic_load_explicit(&poll_done, memory_order_acquire) != 1) {
        fprintf(stderr, "block_on_poll Ready(0) failed: ret=%lld res=%lld\n",
                (long long)ret, (long long)bf.result);
        return 1;
    }

    /* 2. 1,000 concurrent scoped tasks (500 sync + 500 async poll) on bounded worker pool */
    _Atomic int64_t counter;
    atomic_init(&counter, 0);
    uint64_t sc = ichor_sync_scope_enter();
    for (int i = 0; i < 500; ++i) {
        ichor_sync_scope_spawn(sc, sync_counter_worker, &counter);
    }
    for (int i = 0; i < 500; ++i) {
        poll_zero_frame_t* pf = (poll_zero_frame_t*)calloc(1, sizeof(poll_zero_frame_t));
        pf->counter = &counter;
        ichor_sync_scope_spawn_poll(
            sc,
            (uint64_t)(uintptr_t)poll_ready_zero,
            (void*)pf
        );
    }
    ichor_sync_scope_join(sc);

    int64_t total = atomic_load_explicit(&counter, memory_order_acquire);
    int pthreads = atomic_load_explicit(&g_total_pthreads_created, memory_order_acquire);
    if (total != 1000) {
        fprintf(stderr, "expected 1000 scoped tasks, got %lld\n", (long long)total);
        return 2;
    }
    if (pthreads > 64) {
        fprintf(stderr, "expected bounded worker pool (<= 64 pthreads), created %d\n", pthreads);
        return 3;
    }
    return 0;
}
"#;
    compile_and_run_c_runtime_under_tsan("scope_1000_tasks_bounded_pool", c_preamble, c_main);
}

fn compile_ichor_c_bin(src: &str, label: &str) -> PathBuf {
    let tmp_src = temp_path(&format!("conc_src_{}", label), "ichor");
    std::fs::write(&tmp_src, src).expect("write temp ichor test source");
    let bin = temp_bin_path(&format!("conc_{}", label));
    let opts = CompileOptions {
        backend: Backend::C,
        opt_level: 2,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        ..CompileOptions::default()
    };
    let res = compile_file(&tmp_src, &opts);
    let _ = std::fs::remove_file(&tmp_src);
    if let Err(diags) = res {
        panic!(
            "failed to compile `{}`:\n{}",
            label,
            render_diagnostics(label, src, &diags)
        );
    }
    bin
}

#[test]
fn test_pending_future_parks_zero_push_global_and_block_on_wakes() {
    let c_main = r#"
typedef struct {
    int64_t state;
    int64_t result;
    _Atomic int64_t poll_count;
    _Atomic uint64_t saved_waker;
    _Atomic int32_t armed;
} park_frame_t;

static int64_t poll_park_once(uint64_t frame_ptr, uint64_t waker_h) {
    park_frame_t* f = (park_frame_t*)(uintptr_t)frame_ptr;
    int64_t n = atomic_fetch_add_explicit(&f->poll_count, 1, memory_order_acq_rel) + 1;
    if (n == 1) {
        atomic_store_explicit(&f->saved_waker, waker_h, memory_order_release);
        atomic_store_explicit(&f->armed, 1, memory_order_release);
        return ICHOR_POLL_PENDING;
    }
    f->result = 42;
    return ICHOR_POLL_READY;
}

static void* delayed_waker_thread(void* raw) {
    park_frame_t* f = (park_frame_t*)raw;
    while (atomic_load_explicit(&f->armed, memory_order_acquire) == 0) {
        ichor_sync_sleep_ns(1000000LL);
    }
    ichor_sync_sleep_ns(15000000LL);
    uint64_t wh = atomic_load_explicit(&f->saved_waker, memory_order_acquire);
    ichor_task_rt_waker_wake(wh);
    return NULL;
}

int main(void) {
    /* 1. Verify Pending future parks with zero re-enqueue loops until Waker is invoked */
    uint64_t rt = ichor_task_rt_create(2);
    if (!rt) return 1;

    park_frame_t pf;
    memset(&pf, 0, sizeof(pf));
    atomic_init(&pf.poll_count, 0);
    atomic_init(&pf.saved_waker, 0);
    atomic_init(&pf.armed, 0);

    uint64_t th = ichor_task_rt_spawn_poll_result(rt, (uint64_t)(uintptr_t)poll_park_once, (uint64_t)(uintptr_t)&pf, 0);
    while (atomic_load_explicit(&pf.armed, memory_order_acquire) == 0) {
        ichor_sync_sleep_ns(1000000LL);
    }
    /* Sleep 20ms while parked: poll_count MUST stay 1 (zero push_global re-enqueue!) */
    ichor_sync_sleep_ns(20000000LL);
    int64_t polls_while_parked = atomic_load_explicit(&pf.poll_count, memory_order_acquire);
    if (polls_while_parked != 1) {
        fprintf(stderr, "expected poll_count == 1 while parked, got %lld\n", (long long)polls_while_parked);
        ichor_task_rt_destroy(rt);
        return 2;
    }
    uint64_t wh = atomic_load_explicit(&pf.saved_waker, memory_order_acquire);
    ichor_task_rt_waker_wake(wh);
    int64_t res = ichor_task_rt_join(th);
    ichor_task_rt_handle_destroy(th);
    ichor_task_rt_destroy(rt);
    if (res != 42 || atomic_load_explicit(&pf.poll_count, memory_order_acquire) != 2) {
        fprintf(stderr, "expected res=42, poll_count=2, got res=%lld polls=%lld\n",
                (long long)res, (long long)atomic_load_explicit(&pf.poll_count, memory_order_acquire));
        return 3;
    }

    /* 2. Verify block_on_poll parks calling thread and resumes immediately on wake */
    park_frame_t bf;
    memset(&bf, 0, sizeof(bf));
    atomic_init(&bf.poll_count, 0);
    atomic_init(&bf.saved_waker, 0);
    atomic_init(&bf.armed, 0);

    pthread_t waker_tid;
    if (pthread_create(&waker_tid, NULL, delayed_waker_thread, &bf) != 0) return 4;
    (void)ichor_task_rt_block_on_poll((uint64_t)(uintptr_t)poll_park_once, (uint64_t)(uintptr_t)&bf);
    pthread_join(waker_tid, NULL);

    if (bf.result != 42 || atomic_load_explicit(&bf.poll_count, memory_order_acquire) != 2) {
        fprintf(stderr, "block_on_poll failed: res=%lld polls=%lld\n",
                (long long)bf.result, (long long)atomic_load_explicit(&bf.poll_count, memory_order_acquire));
        return 5;
    }
    return 0;
}
"#;
    compile_and_run_c_runtime_under_tsan("pending_parks_and_block_on_wakes", "", c_main);
}

#[test]
fn test_async_tcp_echo_and_file_io_uring_and_epoll_fallback() {
    let src = r#"
import std::sync;
import std::tasks;
import std::net::tcp;
import std::fs::file;
import std::fs::async_file;

async fn async_timer_check() -> i64 {
    let t0 = monotonic_ns();
    await sleep_async(5000000);
    let dt = monotonic_ns() - t0;
    if dt < 3000000 {
        return -1;
    }
    return 77;
}

async fn async_echo_server(listen_fd: i64, port: i64, n_conns: i64) -> i64 {
    let l = TcpListener { fd: listen_fd, port: port, err: 0 };
    let mut i = 0;
    let mut handled = 0;
    while i < n_conns {
        let mut s = await tcp_accept_async(&l);
        if !tcp_stream_is_ok(&s) {
            return -10 - i;
        }
        // SAFETY: Test allocates an owned buffer.
        let buf = unsafe { mem_alloc(16, 8) };
        let nr = await tcp_read_async(&s, buf, 8);
        if nr != 8 {
            // SAFETY: Test frees an allocated buffer with matching layout.
            unsafe { mem_dealloc(buf, 16, 8); }
            tcp_stream_close(&mut s);
            return -20 - i;
        }
        // SAFETY: Test reads an initialized `i64` slot within bounds.
        let v = unsafe { mem_read_i64(buf, 0) };
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe { mem_write_i64(buf, 0, v + 1000); }
        let nw = await tcp_write_async(&s, buf, 8);
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe { mem_dealloc(buf, 16, 8); }
        tcp_stream_close(&mut s);
        if nw != 8 {
            return -30 - i;
        }
        handled += 1;
        i += 1;
    }
    return handled;
}

async fn async_echo_client(port: i64, id: i64) -> i64 {
    let mut s = await tcp_connect_loopback_async(port);
    if !tcp_stream_is_ok(&s) {
        return -100 - id;
    }
    // SAFETY: Test allocates an owned buffer.
    let buf = unsafe { mem_alloc(16, 8) };
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe { mem_write_i64(buf, 0, id); }
    let nw = await tcp_write_async(&s, buf, 8);
    if nw != 8 {
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe { mem_dealloc(buf, 16, 8); }
        tcp_stream_close(&mut s);
        return -200 - id;
    }
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe { mem_write_i64(buf, 0, 0); }
    let nr = await tcp_read_async(&s, buf, 8);
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let echoed = unsafe { mem_read_i64(buf, 0) };
    // SAFETY: Test frees an allocated buffer with matching layout.
    unsafe { mem_dealloc(buf, 16, 8); }
    tcp_stream_close(&mut s);
    if nr != 8 || echoed != (id + 1000) {
        return -300 - id;
    }
    return 1;
}

async fn async_file_roundtrip() -> i64 {
    let p_ptr = cstr_ptr_u64("/tmp/ichor_async_file_io_test.bin");
    let p_len = cstr_len("/tmp/ichor_async_file_io_test.bin");

    // SAFETY: Test allocates an owned buffer.
    let wbuf = unsafe { mem_alloc(32, 8) };
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe { mem_write_i64(wbuf, 0, 123456789); }
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe { mem_write_i64(wbuf, 1, 987654321); }

    let wrc = await fs_write_file_async(p_ptr, p_len, wbuf, 16);
    // SAFETY: Test frees an allocated buffer with matching layout.
    unsafe { mem_dealloc(wbuf, 32, 8); }
    if wrc != 0 {
        return -1;
    }

    let fb = await fs_read_file_async(p_ptr, p_len);
    if fb.err != 0 || fb.len != 16 {
        fs_free_file_bytes(fb);
        fs_remove(p_ptr, p_len);
        return -2;
    }
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let v0 = unsafe { mem_read_i64(fb.ptr, 0) };
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let v1 = unsafe { mem_read_i64(fb.ptr, 1) };
    fs_free_file_bytes(fb);
    fs_remove(p_ptr, p_len);
    if v0 != 123456789 || v1 != 987654321 {
        return -3;
    }
    return 1;
}

fn server_task_entry(arg: u64) -> i64 {
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let lfd = unsafe { mem_read_i64(arg, 0) };
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let port = unsafe { mem_read_i64(arg, 1) };
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let n_conns = unsafe { mem_read_i64(arg, 2) };
    // SAFETY: Test reads an initialized `u64` slot within bounds.
    let out_atom = unsafe { mem_read_u64(arg, 3) };
    let h = block_on(async_echo_server(lfd, port, n_conns));
    sync_atomic_store(out_atom, h, ordering_release());
    return h;
}

fn client_task_entry(arg: u64) -> i64 {
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let port = unsafe { mem_read_i64(arg, 0) };
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let cid = unsafe { mem_read_i64(arg, 1) };
    // SAFETY: Test reads an initialized `u64` slot within bounds.
    let ok_atom = unsafe { mem_read_u64(arg, 2) };
    let ok = block_on(async_echo_client(port, cid));
    if ok == 1 {
        sync_atomic_fetch_add(ok_atom, 1, ordering_acq_rel());
    }
    return ok;
}

fn main() {
    // 1. Timer future via block_on
    let tres = block_on(async_timer_check());
    println_i64(tres);

    // 2. Async file I/O roundtrip (uses io_uring on Linux, blocking pool on fallback)
    let fres = block_on(async_file_roundtrip());
    println_i64(fres);

    // 3. Concurrent async TCP loopback echo stress test (24 simultaneous clients)
    let mut listener = tcp_listen_loopback(0);
    if !tcp_listener_is_ok(&listener) {
        println_i64(-999);
        return;
    }
    let port = tcp_listener_port(&listener);
    let n_clients = 24;

    let server_out = sync_atomic_create(0);
    let client_ok = sync_atomic_create(0);
    let exec = executor_new(4);
    let mut sc = scope_new(&exec);

    // SAFETY: Test allocates an owned buffer.
    let srv_arg = unsafe { mem_alloc(4 * 8, 8) };
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe { mem_write_i64(srv_arg, 0, listener.fd); }
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe { mem_write_i64(srv_arg, 1, port); }
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe { mem_write_i64(srv_arg, 2, n_clients); }
    // SAFETY: Test writes a `u64` slot within bounds.
    unsafe { mem_write_u64(srv_arg, 3, server_out); }
    scope_spawn(&mut sc, fn_addr(server_task_entry), srv_arg);

    // SAFETY: Test allocates an owned buffer.
    let cli_args = unsafe { mem_alloc(n_clients * 3 * 8, 8) };
    let mut i = 0;
    while i < n_clients {
        let a = cli_args + ((i * 3 * 8) as u64);
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe { mem_write_i64(a, 0, port); }
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe { mem_write_i64(a, 1, i); }
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe { mem_write_u64(a, 2, client_ok); }
        scope_spawn(&mut sc, fn_addr(client_task_entry), a);
        i += 1;
    }

    let _ = scope_join_all(sc);
    // SAFETY: Test frees an allocated buffer with matching layout.
    unsafe { mem_dealloc(cli_args, n_clients * 3 * 8, 8); }
    // SAFETY: Test frees an allocated buffer with matching layout.
    unsafe { mem_dealloc(srv_arg, 4 * 8, 8); }
    let backend = executor_reactor_backend(&exec);
    executor_destroy(exec);
    tcp_listener_close(&mut listener);

    let sh = sync_atomic_load(server_out, ordering_acquire());
    let cok = sync_atomic_load(client_ok, ordering_acquire());
    sync_atomic_destroy(server_out);
    sync_atomic_destroy(client_ok);

    println_i64(sh);
    println_i64(cok);
    println_i64(backend);
}
"#;
    let bin = compile_ichor_c_bin(src, "async_tcp_echo_file_io");

    // Run 1: Default Linux reactor (io_uring if available, else epoll)
    let mut cmd1 = Command::new(&bin);
    let out1 = run_command_with_timeout(
        &mut cmd1,
        DEFAULT_SUBPROCESS_TIMEOUT,
        "async_tcp_echo_file_io (default)",
    );
    assert!(
        out1.status.success(),
        "default run failed: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let lines1: Vec<i64> = String::from_utf8_lossy(&out1.stdout)
        .lines()
        .map(|l| l.trim().parse::<i64>().expect("int line"))
        .collect();
    assert_eq!(lines1.len(), 5, "unexpected stdout: {:?}", lines1);
    assert_eq!(lines1[0], 77, "async_timer_check failed");
    assert_eq!(lines1[1], 1, "async_file_roundtrip failed (default)");
    assert_eq!(lines1[2], 24, "async_echo_server handled count mismatch (default)");
    assert_eq!(lines1[3], 24, "async_echo_client ok count mismatch (default)");
    assert!(lines1[4] >= 1, "expected active reactor backend, got {}", lines1[4]);

    // Run 2: Forced epoll + blocking-pool fallback via ICHOR_DISABLE_IO_URING=1
    let mut cmd2 = Command::new(&bin);
    cmd2.env("ICHOR_DISABLE_IO_URING", "1");
    let out2 = run_command_with_timeout(
        &mut cmd2,
        DEFAULT_SUBPROCESS_TIMEOUT,
        "async_tcp_echo_file_io (epoll fallback)",
    );
    let _ = std::fs::remove_file(&bin);
    assert!(
        out2.status.success(),
        "epoll fallback run failed: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    let lines2: Vec<i64> = String::from_utf8_lossy(&out2.stdout)
        .lines()
        .map(|l| l.trim().parse::<i64>().expect("int line"))
        .collect();
    assert_eq!(lines2.len(), 5, "unexpected stdout: {:?}", lines2);
    assert_eq!(lines2[0], 77, "async_timer_check failed (fallback)");
    assert_eq!(lines2[1], 1, "async_file_roundtrip failed (blocking pool fallback)");
    assert_eq!(lines2[2], 24, "async_echo_server handled count mismatch (epoll fallback)");
    assert_eq!(lines2[3], 24, "async_echo_client ok count mismatch (epoll fallback)");
    #[cfg(target_os = "linux")]
    assert_eq!(lines2[4], 2, "expected epoll backend (2) when ICHOR_DISABLE_IO_URING=1");
}

#[cfg(target_os = "linux")]
#[test]
fn test_scope_race_timeout_zero_sched_yield_and_reactor_syscalls() {
    let has_strace = Command::new("which")
        .arg("strace")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !common::require_external_tool(
        "strace",
        has_strace,
        "install strace to run reactor syscall verification",
    ) {
        return;
    }

    let src = r#"
import std::sync;
import std::tasks;

fn fast_branch(arg: u64) -> i64 {
    let _ = arg;
    sleep_ns(2000000);
    return 11;
}

fn slow_branch(arg: u64) -> i64 {
    let _ = arg;
    let mut i = 0;
    while i < 200 {
        if task_is_current_cancelled() {
            return -125;
        }
        sleep_ns(1000000);
        i += 1;
    }
    return 22;
}

fn main() {
    let exec = executor_new(4);

    // Scope join_all
    let mut sc = scope_new(&exec);
    scope_spawn(&mut sc, fn_addr(fast_branch), 0 as u64);
    scope_spawn(&mut sc, fn_addr(fast_branch), 0 as u64);
    let sr = scope_join_all(sc);

    // Race two
    let rr = race_two(&exec, fn_addr(fast_branch), 0 as u64, fn_addr(slow_branch), 0 as u64);

    // Timeout
    let tr = with_timeout(&exec, fn_addr(slow_branch), 0 as u64, 5000000);

    executor_destroy(exec);
    if sr.ok && rr.winner_idx == 0 && rr.loser_cancelled && tr.timed_out {
        println_i64(0);
    } else {
        println_i64(1);
    }
}
"#;
    let bin = compile_ichor_c_bin(src, "scope_race_timeout_strace");

    // 1. Default mode: expect zero sched_yield and reactor syscalls (io_uring_enter or epoll_wait/epoll_pwait)
    let mut cmd1 = Command::new("strace");
    cmd1.args(["-f", "-c"]).arg(&bin);
    let out1 = run_command_with_timeout(&mut cmd1, DEFAULT_SUBPROCESS_TIMEOUT, "strace default");
    let stderr1 = String::from_utf8_lossy(&out1.stderr);
    if !out1.status.success() && stderr1.contains("Operation not permitted") {
        let _ = std::fs::remove_file(&bin);
        return;
    }
    assert!(out1.status.success(), "strace default failed:\n{}", stderr1);
    assert_eq!(String::from_utf8_lossy(&out1.stdout).trim(), "0");
    assert!(
        !stderr1.contains("sched_yield"),
        "expected zero sched_yield in scope/race/timeout, got:\n{}",
        stderr1
    );
    assert!(
        stderr1.contains("io_uring_enter")
            || stderr1.contains("epoll_wait")
            || stderr1.contains("epoll_pwait"),
        "expected reactor syscalls (io_uring_enter or epoll_wait/epoll_pwait), got:\n{}",
        stderr1
    );

    // 2. Fallback mode (ICHOR_DISABLE_IO_URING=1): expect zero sched_yield and epoll_wait/epoll_pwait
    let mut cmd2 = Command::new("strace");
    cmd2.env("ICHOR_DISABLE_IO_URING", "1")
        .args(["-f", "-c"])
        .arg(&bin);
    let out2 = run_command_with_timeout(
        &mut cmd2,
        DEFAULT_SUBPROCESS_TIMEOUT,
        "strace epoll fallback",
    );
    let _ = std::fs::remove_file(&bin);
    let stderr2 = String::from_utf8_lossy(&out2.stderr);
    assert!(out2.status.success(), "strace epoll fallback failed:\n{}", stderr2);
    assert_eq!(String::from_utf8_lossy(&out2.stdout).trim(), "0");
    assert!(
        !stderr2.contains("sched_yield"),
        "expected zero sched_yield in epoll fallback, got:\n{}",
        stderr2
    );
    assert!(
        stderr2.contains("epoll_wait") || stderr2.contains("epoll_pwait"),
        "expected epoll_wait/epoll_pwait in fallback mode, got:\n{}",
        stderr2
    );
}

#[test]
fn test_reactor_wake_drain_repeated_scheduler_eval_uring_and_epoll() {
    let path = workspace_root().join("benchmarks/scheduler_eval/scheduler_eval.ichor");
    assert!(path.is_file(), "missing benchmark file: {}", path.display());

    let id = CONC_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let bin = std::env::temp_dir().join(format!(
        "ichor_sched_eval_stress_{}_{}",
        std::process::id(),
        id
    ));
    let opts = CompileOptions {
        backend: Backend::C,
        opt_level: 2,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        ..CompileOptions::default()
    };
    if let Err(diags) = compile_file(&path, &opts) {
        let src = std::fs::read_to_string(&path).unwrap_or_default();
        panic!(
            "failed to compile scheduler_eval.ichor:\n{}",
            render_diagnostics("scheduler_eval.ichor", &src, &diags)
        );
    }

    for (mode_name, disable_uring) in [("default_uring", false), ("epoll_fallback", true)] {
        for iter in 0..5 {
            let mut cmd = Command::new(&bin);
            if disable_uring {
                cmd.env("ICHOR_DISABLE_IO_URING", "1");
            }
            let label = format!("scheduler_eval ({} iter {})", mode_name, iter);
            let out = run_command_with_timeout(&mut cmd, STRICT_STRESS_TIMEOUT, &label);
            assert!(
                out.status.success(),
                "{} failed (code={:?}):\nstdout:\n{}\nstderr:\n{}",
                label,
                out.status.code(),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
            let lines: Vec<i64> = String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| l.trim().parse::<i64>().expect("expected integer metric"))
                .collect();
            assert_eq!(lines.len(), 18, "{}: expected 18 output lines, got {:?}", label, lines);
            assert_eq!(lines[17], 0, "{}: reported failure on w{}", label, lines[17]);
        }
    }

    let _ = std::fs::remove_file(&bin);
}

#[test]
fn test_reactor_wake_drain_high_frequency_park_unpark_uring_and_epoll() {
    let src = r#"
import std::sync;
import std::tasks;

fn tiny_leaf(arg: u64) -> i64 {
    return (arg as i64) + 1;
}

fn burst_driver(exec_h: u64) -> i64 {
    let mut sum = 0;
    let mut round = 0;
    while round < 400 {
        let h1 = task_rt_spawn(exec_h, fn_addr(tiny_leaf), round as u64);
        let h2 = task_rt_spawn(exec_h, fn_addr(tiny_leaf), (round + 1) as u64);
        let h3 = task_rt_spawn(exec_h, fn_addr(tiny_leaf), (round + 2) as u64);
        let h4 = task_rt_spawn(exec_h, fn_addr(tiny_leaf), (round + 3) as u64);
        let r1 = task_rt_join(h1);
        let r2 = task_rt_join(h2);
        let r3 = task_rt_join(h3);
        let r4 = task_rt_join(h4);
        task_rt_handle_destroy(h1);
        task_rt_handle_destroy(h2);
        task_rt_handle_destroy(h3);
        task_rt_handle_destroy(h4);
        sum = sum + r1 + r2 + r3 + r4;
        if (round % 16) == 0 {
            sleep_ns(100000);
        }
        round += 1;
    }
    return sum;
}

fn main() {
    let exec = executor_new(4);
    let mut outer = 0;
    let mut total = 0;
    while outer < 4 {
        let mut sc = scope_new(&exec);
        scope_spawn(&mut sc, fn_addr(burst_driver), exec.handle);
        scope_spawn(&mut sc, fn_addr(burst_driver), exec.handle);
        scope_spawn(&mut sc, fn_addr(burst_driver), exec.handle);
        let sr = scope_join_all(sc);
        if !sr.ok {
            executor_destroy(exec);
            println_i64(1);
            return;
        }
        total += 1;
        outer += 1;
    }
    executor_destroy(exec);
    if total == 4 {
        println_i64(0);
    } else {
        println_i64(2);
    }
}
"#;
    let bin = compile_ichor_c_bin(src, "reactor_park_unpark_stress");

    for (mode_name, disable_uring) in [("default_uring", false), ("epoll_fallback", true)] {
        for iter in 0..3 {
            let mut cmd = Command::new(&bin);
            if disable_uring {
                cmd.env("ICHOR_DISABLE_IO_URING", "1");
            }
            let label = format!("park_unpark_stress ({} iter {})", mode_name, iter);
            let out = run_command_with_timeout(&mut cmd, STRICT_STRESS_TIMEOUT, &label);
            assert!(
                out.status.success(),
                "{} failed (code={:?}):\nstdout:\n{}\nstderr:\n{}",
                label,
                out.status.code(),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
            assert_eq!(
                String::from_utf8_lossy(&out.stdout).trim(),
                "0",
                "{}: unexpected stdout",
                label
            );
        }
    }

    let _ = std::fs::remove_file(&bin);
}

#[test]
fn test_subprocess_timeout_helper_kills_hanging_child_with_stderr() {
    let res = std::panic::catch_unwind(|| {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "echo simulated_hang_stderr >&2; exec sleep 10"]);
        let _ = run_command_with_timeout(
            &mut cmd,
            Duration::from_millis(150),
            "simulated_hang",
        );
    });
    let err = res.expect_err("hanging subprocess must trigger timeout panic");
    let msg = err
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| err.downcast_ref::<&str>().copied())
        .unwrap_or("");
    assert!(
        msg.contains("timed out") && msg.contains("simulated_hang_stderr"),
        "expected timeout panic with stderr output, got: {}",
        msg
    );
}

fn compile_and_run_c_runtime_under_asan(test_name: &str, c_main: &str) {
    let id = CONC_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let c_path = std::env::temp_dir().join(format!(
        "ichor_rt_asan_{}_{}_{}.c",
        test_name,
        std::process::id(),
        id
    ));
    let bin_path = std::env::temp_dir().join(format!(
        "ichor_rt_asan_{}_{}_{}",
        test_name,
        std::process::id(),
        id
    ));

    let mut full_src = String::new();
    full_src.push_str(ichor_codegen::sync_runtime_c::SYNC_RUNTIME_HEADERS);
    full_src.push_str(
        "#include <stdbool.h>\n#include <stdint.h>\n#include <stdio.h>\n#include <stdlib.h>\n#include <string.h>\n#include <pthread.h>\n#include <stdatomic.h>\n#include <errno.h>\n",
    );
    full_src.push_str(ichor_codegen::sync_runtime_c::SYNC_RUNTIME_BODY);
    full_src.push_str(c_main);

    std::fs::write(&c_path, &full_src).expect("write ASan C harness");

    let compile_out = Command::new("gcc")
        .args([
            "-std=c11",
            "-O1",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=all",
            "-fno-omit-frame-pointer",
            "-g",
            "-pthread",
        ])
        .arg(&c_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("invoke gcc for ASan harness");
    let _ = std::fs::remove_file(&c_path);

    assert!(
        compile_out.status.success(),
        "failed to compile ASan C harness `{}`:\n{}",
        test_name,
        String::from_utf8_lossy(&compile_out.stderr)
    );

    let mut cmd = Command::new(&bin_path);
    cmd.env("ASAN_OPTIONS", "detect_leaks=1:abort_on_error=1")
        .env("UBSAN_OPTIONS", "halt_on_error=1");
    let run_out = run_command_with_timeout(&mut cmd, DEFAULT_SUBPROCESS_TIMEOUT, test_name);
    let _ = std::fs::remove_file(&bin_path);

    let code = run_out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    let stderr = String::from_utf8_lossy(&run_out.stderr);
    assert_eq!(
        code, 0,
        "ASan harness `{}` failed (code={}, stdout={}, stderr={})",
        test_name, code, stdout, stderr
    );
}

#[test]
fn test_tsan_worker_race_two_win_val_synchronization() {
    let c_main = r#"
static int64_t race_branch_a(uint64_t arg) {
    return (int64_t)(10000ULL + arg);
}

static int64_t race_branch_b(uint64_t arg) {
    return (int64_t)(20000ULL + arg);
}

static int64_t worker_race_driver(uint64_t rt_h) {
    int64_t bad = 0;
    for (uint64_t i = 0; i < 250; ++i) {
        int64_t out[3] = { -1, 0, 0 };
        ichor_task_rt_race_two(
            rt_h,
            (uint64_t)(uintptr_t)race_branch_a,
            i,
            (uint64_t)(uintptr_t)race_branch_b,
            i,
            (uint64_t)(uintptr_t)out
        );
        int64_t expected = (out[0] == 0) ? (int64_t)(10000ULL + i)
                         : (out[0] == 1) ? (int64_t)(20000ULL + i)
                         : -999;
        if (out[1] != expected) {
            bad += 1;
        }
    }
    return bad;
}

int main(void) {
    uint64_t rt = ichor_task_rt_create(4);
    if (!rt) return 1;
    uint64_t h1 = ichor_task_rt_spawn(rt, (uint64_t)(uintptr_t)worker_race_driver, rt);
    uint64_t h2 = ichor_task_rt_spawn(rt, (uint64_t)(uintptr_t)worker_race_driver, rt);
    int64_t b1 = ichor_task_rt_join(h1);
    int64_t b2 = ichor_task_rt_join(h2);
    ichor_task_rt_handle_destroy(h1);
    ichor_task_rt_handle_destroy(h2);
    ichor_task_rt_destroy(rt);
    if (b1 != 0 || b2 != 0) {
        fprintf(stderr, "worker race_two mismatch: b1=%lld b2=%lld\n", (long long)b1, (long long)b2);
        return 2;
    }
    return 0;
}
"#;
    compile_and_run_c_runtime_under_tsan("worker_race_two_win_val", "", c_main);
}

#[test]
fn test_tsan_and_asan_waker_clone_post_completion_wake_and_drop() {
    let c_main = r#"
typedef struct {
    int64_t state;
    int64_t result;
    _Atomic uint64_t cloned_waker;
} clone_waker_frame_t;

static int64_t poll_clone_and_complete(uint64_t frame_ptr, uint64_t waker_h) {
    clone_waker_frame_t* f = (clone_waker_frame_t*)(uintptr_t)frame_ptr;
    uint64_t cloned = ichor_task_rt_waker_clone(waker_h);
    atomic_store_explicit(&f->cloned_waker, cloned, memory_order_release);
    f->result = 77;
    return ICHOR_POLL_READY;
}

static int64_t dummy_sync_task(uint64_t arg) {
    return (int64_t)arg + 1;
}

static void* wake_after_done_thread(void* raw) {
    uint64_t wh = (uint64_t)(uintptr_t)raw;
    for (int i = 0; i < 16; ++i) {
        ichor_task_rt_waker_wake(wh);
    }
    return NULL;
}

int main(void) {
    uint64_t rt = ichor_task_rt_create(2);
    if (!rt) return 1;

    uint64_t saved[64];
    for (int i = 0; i < 64; ++i) {
        clone_waker_frame_t frame;
        memset(&frame, 0, sizeof(frame));
        atomic_init(&frame.cloned_waker, 0);

        uint64_t th = ichor_task_rt_spawn_poll_result(
            rt,
            (uint64_t)(uintptr_t)poll_clone_and_complete,
            (uint64_t)(uintptr_t)&frame,
            0
        );
        int64_t res = ichor_task_rt_join(th);
        ichor_task_rt_handle_destroy(th);
        if (res != 77) {
            ichor_task_rt_destroy(rt);
            return 2;
        }
        saved[i] = atomic_load_explicit(&frame.cloned_waker, memory_order_acquire);
        if (!saved[i]) {
            ichor_task_rt_destroy(rt);
            return 3;
        }
    }

    /* Churn the task pool before waking and dropping post-completion wakers. */
    for (int i = 0; i < 128; ++i) {
        uint64_t dh = ichor_task_rt_spawn(rt, (uint64_t)(uintptr_t)dummy_sync_task, (uint64_t)i);
        (void)ichor_task_rt_join(dh);
        ichor_task_rt_handle_destroy(dh);
    }

    for (int i = 0; i < 64; ++i) {
        pthread_t t1, t2;
        if (pthread_create(&t1, NULL, wake_after_done_thread, (void*)(uintptr_t)saved[i]) != 0) return 4;
        if (pthread_create(&t2, NULL, wake_after_done_thread, (void*)(uintptr_t)saved[i]) != 0) return 5;
        pthread_join(t1, NULL);
        pthread_join(t2, NULL);
        ichor_task_rt_waker_drop(saved[i]);
    }

    ichor_task_rt_destroy(rt);
    return 0;
}
"#;
    compile_and_run_c_runtime_under_tsan("waker_clone_post_completion", "", c_main);
    compile_and_run_c_runtime_under_asan("waker_clone_post_completion", c_main);
}

#[test]
fn test_tsan_and_asan_scope_spawn_blocking_fast_complete_and_cancellation() {
    let c_main = r#"
static int64_t fast_blocking_ok(uint64_t arg) {
    return (int64_t)arg + 1;
}

static int64_t fast_blocking_fail(uint64_t arg) {
    (void)arg;
    return -7;
}

int main(void) {
    uint64_t rt = ichor_task_rt_create(4);
    if (!rt) return 1;

    /* 1. Fast-completing blocking tasks + concurrent scope cancellation */
    for (int iter = 0; iter < 60; ++iter) {
        uint64_t sc = ichor_task_rt_scope_create(rt, 0);
        if (!sc) {
            ichor_task_rt_destroy(rt);
            return 2;
        }
        for (int j = 0; j < 8; ++j) {
            ichor_task_rt_scope_spawn_blocking(
                sc,
                (uint64_t)(uintptr_t)((j == 3 && (iter % 2 == 0)) ? fast_blocking_fail : fast_blocking_ok),
                (uint64_t)j
            );
        }
        if (iter % 3 == 0) {
            ichor_task_rt_scope_cancel(sc);
        }
        int64_t stats[5] = { 0, 0, 0, 0, 0 };
        ichor_task_rt_scope_join_all(sc, (uint64_t)(uintptr_t)stats);
        if (iter % 2 == 1 && iter % 3 != 0 && stats[0] != 1) {
            fprintf(stderr, "expected ok scope on iter %d, got ok=%lld err=%lld\n",
                    iter, (long long)stats[0], (long long)stats[1]);
            ichor_task_rt_destroy(rt);
            return 3;
        }
    }

    /* 2. Enqueue failure rollback when runtime is shutting down */
    ichor_rt_t* raw_rt = (ichor_rt_t*)(uintptr_t)rt;
    uint64_t sc_sd = ichor_task_rt_scope_create(rt, 0);
    if (!sc_sd) {
        ichor_task_rt_destroy(rt);
        return 4;
    }
    atomic_store_explicit(&raw_rt->shutdown, 1, memory_order_release);
    ichor_task_rt_scope_spawn_blocking(sc_sd, (uint64_t)(uintptr_t)fast_blocking_ok, 1);
    int64_t sd_stats[5] = { 0, 0, 0, 0, 0 };
    ichor_task_rt_scope_join_all(sc_sd, (uint64_t)(uintptr_t)sd_stats);
    atomic_store_explicit(&raw_rt->shutdown, 0, memory_order_release);
    if (sd_stats[0] != 1 || sd_stats[2] != 0) {
        fprintf(stderr, "unexpected shutdown rollback stats: ok=%lld completed=%lld\n",
                (long long)sd_stats[0], (long long)sd_stats[2]);
        ichor_task_rt_destroy(rt);
        return 5;
    }

    ichor_task_rt_destroy(rt);
    return 0;
}
"#;
    compile_and_run_c_runtime_under_tsan("scope_spawn_blocking_fast_cancel", "", c_main);
    compile_and_run_c_runtime_under_asan("scope_spawn_blocking_fast_cancel", c_main);
}

#[test]
fn test_asan_channel_capacity_overflow_and_boxed_cleanup() {
    let c_main = r#"
int main(void) {
    /* 1. Overflow capacity must be rejected cleanly */
    if (ichor_sync_chan_bounded_create((1LL << 61) + 1) != 0) {
        fprintf(stderr, "expected bounded channel overflow cap (2^61+1) to fail\n");
        return 1;
    }
    if (ichor_sync_chan_bounded_create(INT64_MAX) != 0) {
        fprintf(stderr, "expected bounded channel INT64_MAX cap to fail\n");
        return 2;
    }

    /* 2. ichor_chan_grow_locked overflow guard */
    ichor_chan_t fake;
    memset(&fake, 0, sizeof(fake));
    fake.cap = 0;
    if (ichor_chan_grow_locked(&fake)) return 3;
    fake.cap = (INT64_MAX / 2) + 1;
    if (ichor_chan_grow_locked(&fake)) return 4;
    fake.cap = (int64_t)(SIZE_MAX / sizeof(int64_t));
    if (ichor_chan_grow_locked(&fake)) return 5;

    /* 3. Unread boxed pointers are reclaimed on destroy (LSan verifies zero leaks) */
    uint64_t bch = ichor_sync_chan_bounded_create(4);
    if (!bch) return 6;
    for (int i = 0; i < 3; ++i) {
        int64_t* p = (int64_t*)malloc(sizeof(int64_t));
        if (!p) return 7;
        *p = 100 + i;
        if (ichor_sync_chan_send_boxed(bch, (int64_t)(uintptr_t)p) != 0) {
            free(p);
            ichor_sync_chan_destroy(bch);
            return 8;
        }
    }
    /* Closed boxed channel returns -1 and caller frees */
    ichor_sync_chan_close(bch);
    int64_t* rejected = (int64_t*)malloc(sizeof(int64_t));
    if (!rejected) return 9;
    *rejected = 999;
    if (ichor_sync_chan_send_boxed(bch, (int64_t)(uintptr_t)rejected) != -1) {
        ichor_sync_chan_destroy(bch);
        return 10;
    }
    free(rejected);
    ichor_sync_chan_destroy(bch);

    /* 4. Unboxed integer channels must never pass raw integer payloads to free() */
    uint64_t ich = ichor_sync_chan_bounded_create(4);
    if (!ich) return 11;
    if (ichor_sync_chan_send(ich, 0x12345678LL) != 0) return 12;
    if (ichor_sync_chan_send(ich, 42LL) != 0) return 13;
    ichor_sync_chan_destroy(ich);

    return 0;
}
"#;
    compile_and_run_c_runtime_under_asan("channel_overflow_and_boxed_cleanup", c_main);
}

#[test]
fn test_asan_ichor_boxed_channel_closed_and_unread_destroy() {
    let src = r#"
import std::sync;

struct Payload {
    a: i64,
    b: i64,
}

fn main() {
    let ch = channel_bounded(4);
    let rc1 = chan_send(&ch, Payload { a: 10, b: 20 });
    let rc2 = chan_send(&ch, Payload { a: 30, b: 40 });
    channel_close(&ch);
    let rc3 = chan_send(&ch, Payload { a: 50, b: 60 });
    channel_free(ch);

    if rc1 == 0 && rc2 == 0 && rc3 == -1 {
        println_i64(0);
    } else {
        println_i64(1);
    }
}
"#;
    let tmp_src = temp_path("boxed_chan_asan", "ichor");
    std::fs::write(&tmp_src, src).expect("write boxed channel test source");

    let bin = temp_bin_path("boxed_chan_asan");
    let opts = CompileOptions {
        backend: Backend::C,
        opt_level: 1,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        sanitizer: SanitizerMode::AddressAndUndefined,
        ..CompileOptions::default()
    };
    let compiled = compile_file(&tmp_src, &opts);
    if let Err(diags) = compiled {
        let _ = std::fs::remove_file(&tmp_src);
        panic!(
            "failed to compile boxed channel ASan test:\n{}",
            render_diagnostics("boxed_chan_asan", src, &diags)
        );
    }

    let mut cmd = Command::new(&bin);
    cmd.env("ASAN_OPTIONS", "detect_leaks=1:abort_on_error=1")
        .env("UBSAN_OPTIONS", "halt_on_error=1");
    let out = run_command_with_timeout(&mut cmd, DEFAULT_SUBPROCESS_TIMEOUT, "boxed_chan_asan");
    let _ = std::fs::remove_file(&bin);
    assert!(
        out.status.success(),
        "boxed channel ASan+LSan test failed (code={:?}):\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "0");

    /* Also verify LLVM IR lowering emits NULL check, ichor_sync_chan_send_boxed, and free-on-error */
    let llvm_opts = CompileOptions {
        backend: Backend::Llvm,
        opt_level: 1,
        emit: EmitKind::LlvmIr,
        output_path: None,
        cache_dir: None,
        ..CompileOptions::default()
    };
    let llvm_res = compile_file(&tmp_src, &llvm_opts);
    let _ = std::fs::remove_file(&tmp_src);
    let ll_ir = match llvm_res {
        Ok(res) => res
            .emitted_text
            .expect("EmitKind::LlvmIr must populate emitted_text"),
        Err(diags) => panic!(
            "failed to emit LLVM IR for boxed channel test:\n{}",
            render_diagnostics("boxed_chan_llvm", src, &diags)
        ),
    };
    assert!(
        ll_ir.contains("ichor_sync_chan_send_boxed"),
        "expected LLVM IR to call ichor_sync_chan_send_boxed"
    );
    assert!(
        ll_ir.contains("icmp eq ptr") && ll_ir.contains("null"),
        "expected LLVM IR to check malloc for NULL"
    );
    assert!(
        ll_ir.contains("call void @free(ptr noundef"),
        "expected LLVM IR to free boxed allocation on send error"
    );
    if Command::new("clang").arg("--version").output().is_ok() {
        let ll_path = temp_path("boxed_chan_llvm", "ll");
        let obj_path = ll_path.with_extension("o");
        std::fs::write(&ll_path, &ll_ir).expect("write temp LLVM IR");
        let clang_out = Command::new("clang")
            .args(["-O1", "-c"])
            .arg(&ll_path)
            .arg("-o")
            .arg(&obj_path)
            .output()
            .expect("invoke clang to verify LLVM IR");
        let _ = std::fs::remove_file(&ll_path);
        let _ = std::fs::remove_file(&obj_path);
        assert!(
            clang_out.status.success(),
            "clang rejected emitted boxed-channel LLVM IR:\n{}",
            String::from_utf8_lossy(&clang_out.stderr)
        );
    }
}

#[test]
fn test_tsan_and_asan_lock_free_channel_task_alignment_and_nonworker_tls_cleanup() {
    let c_main = r#"
static int64_t noop_task(uint64_t arg) {
    return (int64_t)arg + 1;
}

typedef struct {
    uint64_t rt;
    int id;
} ext_thread_arg_t;

static void* short_lived_external_thread(void* arg) {
    ext_thread_arg_t* a = (ext_thread_arg_t*)arg;
    for (int iter = 0; iter < 4; ++iter) {
        uint64_t sc = ichor_task_rt_scope_create(a->rt, 0);
        if (!sc) return (void*)1;
        for (int j = 0; j < 40; ++j) {
            ichor_task_rt_scope_spawn(sc, (uint64_t)(uintptr_t)noop_task, (uint64_t)j);
        }
        int64_t stats[5] = { 0, 0, 0, 0, 0 };
        ichor_task_rt_scope_join_all(sc, (uint64_t)(uintptr_t)stats);
        if (stats[0] != 1 || stats[2] != 40) return (void*)2;
    }
    return NULL;
}

typedef struct {
    uint64_t ch;
    int count;
} chan_worker_arg_t;

static void* chan_producer_thread(void* arg) {
    chan_worker_arg_t* a = (chan_worker_arg_t*)arg;
    for (int i = 0; i < a->count; ++i) {
        if (ichor_sync_chan_send(a->ch, (int64_t)(i + 1)) != 0) return (void*)1;
    }
    return NULL;
}

static void* chan_consumer_thread(void* arg) {
    chan_worker_arg_t* a = (chan_worker_arg_t*)arg;
    int64_t sum = 0;
    for (int i = 0; i < a->count; ++i) {
        int64_t val = 0;
        if (ichor_sync_chan_recv(a->ch, (uint64_t)(uintptr_t)&val) != 0) return (void*)1;
        sum += val;
    }
    return (void*)(intptr_t)sum;
}

int main(void) {
    /* 1. Verify 64-byte cache-line alignment and size multiple of ichor_task_t */
    if (_Alignof(ichor_task_t) < 64 || (sizeof(ichor_task_t) % 64) != 0) return 10;

    /* 2. Short-lived external non-worker threads must flush TLS task caches on exit */
    uint64_t rt = ichor_task_rt_create(4);
    if (!rt) return 11;
    for (int batch = 0; batch < 4; ++batch) {
        pthread_t tids[4];
        ext_thread_arg_t args[4];
        for (int i = 0; i < 4; ++i) {
            args[i].rt = rt;
            args[i].id = batch * 4 + i;
            if (pthread_create(&tids[i], NULL, short_lived_external_thread, &args[i]) != 0) return 12;
        }
        for (int i = 0; i < 4; ++i) {
            void* r = NULL;
            pthread_join(tids[i], &r);
            if (r != NULL) return 13;
        }
    }
    if (ichor_g_task_pool.slab_count > 16) return 14;
    ichor_task_rt_destroy(rt);

    /* 3. Exact capacity enforcement for cap=1 and non-power-of-two cap=3 */
    int64_t caps[3] = { 1, 3, 64 };
    for (int ci = 0; ci < 3; ++ci) {
        int64_t cap = caps[ci];
        uint64_t ch = ichor_sync_chan_bounded_create(cap);
        if (!ch) return 20 + ci;
        for (int64_t k = 0; k < cap; ++k) {
            if (ichor_sync_chan_try_send(ch, k + 10) != 0) return 30 + ci;
        }
        if (ichor_sync_chan_try_send(ch, 999) != 1) return 40 + ci;
        if (ichor_sync_chan_len(ch) != cap) return 50 + ci;
        for (int64_t k = 0; k < cap; ++k) {
            int64_t v = 0;
            if (ichor_sync_chan_try_recv(ch, (uint64_t)(uintptr_t)&v) != 0 || v != k + 10) return 60 + ci;
        }
        int64_t empty_v = 0;
        if (ichor_sync_chan_try_recv(ch, (uint64_t)(uintptr_t)&empty_v) != 1) return 70 + ci;

        /* Multi-producer multi-consumer stress */
        pthread_t pt[2], ct[2];
        chan_worker_arg_t carg = { ch, 250 };
        for (int i = 0; i < 2; ++i) {
            pthread_create(&pt[i], NULL, chan_producer_thread, &carg);
            pthread_create(&ct[i], NULL, chan_consumer_thread, &carg);
        }
        int64_t total = 0;
        for (int i = 0; i < 2; ++i) {
            void* pr = NULL;
            void* cr = NULL;
            pthread_join(pt[i], &pr);
            pthread_join(ct[i], &cr);
            if (pr != NULL) return 80 + ci;
            total += (int64_t)(intptr_t)cr;
        }
        int64_t expected = 2LL * (250LL * 251LL / 2LL);
        if (total != expected) return 90 + ci;

        ichor_sync_chan_close(ch);
        if (!ichor_sync_chan_is_closed(ch)) return 100 + ci;
        if (ichor_sync_chan_try_send(ch, 1) != -1) return 105 + ci;
        if (ichor_sync_chan_try_recv(ch, (uint64_t)(uintptr_t)&empty_v) != -1) return 110 + ci;
        ichor_sync_chan_destroy(ch);
    }
    return 0;
}
"#;
    compile_and_run_c_runtime_under_tsan("lock_free_chan_and_tls_pool", "", c_main);
    compile_and_run_c_runtime_under_asan("lock_free_chan_and_tls_pool", c_main);
}

#[test]
fn test_llvm_inline_atomics_and_zero_alloc_channel_recv() {
    let src = r#"
import std::sync::atomic;
import std::sync::channel;

fn dyn_fetch_add(a: &AtomicI64, d: i64, ord: i64) -> i64 {
    return atomic_fetch_add(a, d, ord);
}

fn main() {
    let a = atomic_new(10);
    atomic_store(&a, 20, ordering_release());
    let v1 = atomic_load(&a, ordering_acquire());
    assert_eq(v1, 20);
    assert_eq(atomic_fetch_add(&a, 5, ordering_acq_rel()), 20);
    assert_eq(atomic_fetch_sub(&a, 3, ordering_acq_rel()), 25);
    assert_eq(atomic_swap(&a, 100, ordering_seq_cst()), 22);
    assert(atomic_compare_exchange(&a, 100, 12, ordering_acq_rel(), ordering_acquire()));
    assert(!atomic_compare_exchange(&a, 100, 99, ordering_seq_cst(), ordering_relaxed()));
    assert_eq(atomic_fetch_or(&a, 3, ordering_relaxed()), 12);
    assert_eq(atomic_fetch_and(&a, 14, ordering_acquire()), 15);
    assert_eq(atomic_fetch_xor(&a, 6, ordering_release()), 14);
    assert_eq(atomic_load(&a, ordering_seq_cst()), 8);
    atomic_fence(ordering_relaxed());
    atomic_fence(ordering_acquire());
    atomic_fence(ordering_release());
    atomic_fence(ordering_acq_rel());
    atomic_fence(ordering_seq_cst());

    let mut dyn_ord = 3;
    if v1 == 999 { dyn_ord = 4; }
    assert_eq(dyn_fetch_add(&a, 2, dyn_ord), 8);
    assert_eq(atomic_load(&a, ordering_seq_cst()), 10);

    let null_a = atomic_from_raw(0 as u64);
    assert_eq(atomic_load(&null_a, ordering_acquire()), 0);
    atomic_store(&null_a, 42, ordering_release());
    assert_eq(atomic_fetch_add(&null_a, 1, ordering_acq_rel()), 0);
    assert(!atomic_compare_exchange(&null_a, 0, 1, ordering_seq_cst(), ordering_acquire()));
    atomic_free(a);

    let ch = channel_bounded(2);
    assert_eq(channel_send(&ch, 77), 0);
    let r1 = channel_recv(&ch);
    assert(r1.ok && !r1.closed && r1.value == 77);
    let r2 = channel_try_recv(&ch);
    assert(!r2.ok && !r2.closed);
    channel_free(ch);
    println_i64(0);
}
"#;
    let tmp_src = temp_path("inline_atomics_and_chan", "ichor");
    std::fs::write(&tmp_src, src).expect("write temp source");

    let llvm_opts = CompileOptions {
        backend: Backend::Llvm,
        opt_level: 2,
        emit: EmitKind::LlvmIr,
        output_path: None,
        cache_dir: None,
        ..CompileOptions::default()
    };
    let ll_ir = match compile_file(&tmp_src, &llvm_opts) {
        Ok(res) => res.emitted_text.expect("EmitKind::LlvmIr must populate emitted_text"),
        Err(diags) => {
            let _ = std::fs::remove_file(&tmp_src);
            panic!(
                "failed to emit LLVM IR:\n{}",
                render_diagnostics("inline_atomics_llvm", src, &diags)
            );
        }
    };

    let main_start = ll_ir.find("define internal void @ichor_fn_main(").expect("main in LLVM IR");
    let main_end = ll_ir[main_start..].find("\n}\n").expect("end of main") + main_start;
    let main_ir = &ll_ir[main_start..main_end];
    for pat in [
        "load atomic i64",
        "store atomic i64",
        "atomicrmw add",
        "atomicrmw sub",
        "atomicrmw xchg",
        "atomicrmw and",
        "atomicrmw or",
        "atomicrmw xor",
        "cmpxchg ptr",
        "fence acquire",
        "fence release",
        "fence acq_rel",
        "fence seq_cst",
    ] {
        assert!(
            main_ir.contains(pat),
            "expected native LLVM instruction `{}` in @ichor_fn_main",
            pat
        );
    }
    for forbidden in [
        "@ichor_sync_atomic_load",
        "@ichor_sync_atomic_store",
        "@ichor_sync_atomic_fetch_add",
        "@ichor_sync_atomic_fetch_sub",
        "@ichor_sync_atomic_swap",
        "@ichor_sync_atomic_cas",
        "@ichor_sync_atomic_fetch_and",
        "@ichor_sync_atomic_fetch_or",
        "@ichor_sync_atomic_fetch_xor",
        "@ichor_sync_atomic_fence",
    ] {
        assert!(
            !main_ir.contains(forbidden),
            "unexpected external call `{}` in @ichor_fn_main",
            forbidden
        );
    }

    // Dynamic ordering wrapper must still fall back to @ichor_sync_atomic_fetch_add
    let wrap_start = ll_ir
        .find("define internal noundef i64 @ichor_fn_atomic_fetch_add(")
        .expect("atomic_fetch_add wrapper in LLVM IR");
    let wrap_end = ll_ir[wrap_start..].find("\n}\n").expect("end of wrapper") + wrap_start;
    assert!(
        ll_ir[wrap_start..wrap_end].contains("@ichor_sync_atomic_fetch_add"),
        "expected dynamic ordering fallback to @ichor_sync_atomic_fetch_add"
    );

    // channel_recv and channel_try_recv must execute zero heap allocations
    for fn_name in ["ichor_fn_channel_recv", "ichor_fn_channel_try_recv"] {
        let f_start = ll_ir
            .find(&format!("define internal void @{}(", fn_name))
            .unwrap_or_else(|| panic!("{} in LLVM IR", fn_name));
        let f_end = ll_ir[f_start..].find("\n}\n").expect("end of fn") + f_start;
        let body = &ll_ir[f_start..f_end];
        assert!(
            !body.contains("@malloc") && !body.contains("@aligned_alloc") && !body.contains("mem_alloc"),
            "expected zero heap allocations in {}",
            fn_name
        );
    }

    // Build and execute with LLVM backend
    let bin_path = temp_bin_path("inline_atomics_and_chan");
    let build_opts = CompileOptions {
        backend: Backend::Llvm,
        opt_level: 2,
        emit: EmitKind::Binary,
        output_path: Some(bin_path.clone()),
        cache_dir: None,
        ..CompileOptions::default()
    };
    let build_res = compile_file(&tmp_src, &build_opts);
    let _ = std::fs::remove_file(&tmp_src);
    if let Err(diags) = build_res {
        panic!(
            "failed to build inline_atomics_and_chan:\n{}",
            render_diagnostics("inline_atomics_llvm", src, &diags)
        );
    }
    let mut cmd = Command::new(&bin_path);
    let out = run_command_with_timeout(&mut cmd, DEFAULT_SUBPROCESS_TIMEOUT, "inline_atomics_and_chan");
    let _ = std::fs::remove_file(&bin_path);
    assert!(
        out.status.success(),
        "inline_atomics_and_chan failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "0");
}

#[test]
fn test_tsan_reactor_owner_worker_cancel_teardown_and_epoll_close_race() {
    let c_main = r#"
#include <assert.h>
#include <signal.h>

static void test_tcp_connect_cancel_race(void) {
    int lfd = socket(AF_INET, SOCK_STREAM, 0);
    assert(lfd >= 0);
    int opt = 1;
    setsockopt(lfd, SOL_SOCKET, SO_REUSEADDR, &opt, sizeof(opt));
    struct sockaddr_in sa;
    memset(&sa, 0, sizeof(sa));
    sa.sin_family = AF_INET;
    sa.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    sa.sin_port = 0;
    assert(bind(lfd, (struct sockaddr*)&sa, sizeof(sa)) == 0);
    socklen_t slen = sizeof(sa);
    assert(getsockname(lfd, (struct sockaddr*)&sa, &slen) == 0);
    int port = ntohs(sa.sin_port);
    assert(listen(lfd, 128) == 0);

    const char* host = "localhost";
    for (int i = 0; i < 48; ++i) {
        uint64_t op_h = ichor_task_rt_io_tcp_connect_start(
            (uint64_t)(uintptr_t)host, (int64_t)strlen(host), port, 0);
        assert(op_h != 0);
        if ((i % 3) == 0) {
            usleep(100);
        }
        ichor_task_rt_io_op_destroy_owned(op_h, -1, 0);
    }
    close(lfd);
}

static void test_epoll_complete_close_race(void) {
    for (int i = 0; i < 80; ++i) {
        int sv[2];
        assert(socketpair(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK, 0, sv) == 0);
        char buf[16];
        uint64_t op_h = ichor_task_rt_io_tcp_read_start(
            sv[0], (uint64_t)(uintptr_t)buf, sizeof(buf), 0);
        assert(op_h != 0);
        const char msg[] = "hi";
        assert(send(sv[1], msg, 2, 0) == 2);
        int64_t out = 0;
        while (ichor_task_rt_io_op_poll(op_h, (uint64_t)(uintptr_t)&out) == 0) {
            sched_yield();
        }
        assert(out == 2);
        close(sv[0]);
        close(sv[1]);
        ichor_task_rt_io_op_destroy_owned(op_h, -1, 0);
    }
}

typedef struct {
    uint64_t op_h;
    _Atomic int go;
} cancel_teardown_arg_t;

static void* cancel_teardown_thread(void* arg) {
    cancel_teardown_arg_t* ca = (cancel_teardown_arg_t*)arg;
    while (atomic_load_explicit(&ca->go, memory_order_acquire) == 0) {
        sched_yield();
    }
    ichor_task_rt_io_op_destroy_owned(ca->op_h, -1, 0);
    return NULL;
}

static void test_cancel_vs_reactor_destroy(void) {
    for (int i = 0; i < 16; ++i) {
        uint64_t rt_h = ichor_task_rt_create(2);
        assert(rt_h != 0);
        ichor_rt_t* rt = (ichor_rt_t*)(uintptr_t)rt_h;
        int sv[2];
        assert(socketpair(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK, 0, sv) == 0);
        char buf[16];
        ichor_io_op_t* op = ichor_io_op_alloc(ICHOR_IO_OP_TCP_READ, 0);
        assert(op != NULL);
        op->fd = sv[0];
        op->buf_ptr = (uint64_t)(uintptr_t)buf;
        op->len = sizeof(buf);
        ichor_reactor_submit_op(&rt->workers[0], op);

        cancel_teardown_arg_t ca;
        ca.op_h = (uint64_t)(uintptr_t)op;
        atomic_init(&ca.go, 0);
        pthread_t th;
        assert(pthread_create(&th, NULL, cancel_teardown_thread, &ca) == 0);
        atomic_store_explicit(&ca.go, 1, memory_order_release);
        if ((i & 1) == 0) sched_yield();
        ichor_task_rt_destroy(rt_h);
        pthread_join(th, NULL);
        close(sv[0]);
        close(sv[1]);
    }
}

int main(void) {
    signal(SIGPIPE, SIG_IGN);
    test_tcp_connect_cancel_race();
    test_epoll_complete_close_race();
    test_cancel_vs_reactor_destroy();
    ichor_task_rt_shutdown_default();
    return 0;
}
"#;
    compile_and_run_c_runtime_under_tsan("reactor_owner_worker_and_epoll_close", "", c_main);
}

#[cfg(target_os = "linux")]
#[test]
fn test_asan_epoll_fd_reuse_and_nonblock_reset() {
    let c_main = r#"
#include <assert.h>
#include <signal.h>

static void test_epoll_fd_reuse_after_cancel(void) {
    assert(ichor_task_rt_reactor_backend(0) == ICHOR_REACTOR_EPOLL);
    for (int iter = 0; iter < 40; ++iter) {
        int sv1[2];
        assert(socketpair(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK, 0, sv1) == 0);
        int target_fd = sv1[0];
        char buf1[16];
        uint64_t op1 = ichor_task_rt_io_tcp_read_start(
            target_fd, (uint64_t)(uintptr_t)buf1, sizeof(buf1), 0);
        assert(op1 != 0);
        usleep(1000);

        ichor_task_rt_io_op_destroy_owned(op1, -1, 0);
        close(sv1[0]);
        close(sv1[1]);

        int sv2[2];
        assert(socketpair(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK, 0, sv2) == 0);
        assert(sv2[0] == target_fd);

        char buf2[16];
        memset(buf2, 0, sizeof(buf2));
        uint64_t op2 = ichor_task_rt_io_tcp_read_start(
            sv2[0], (uint64_t)(uintptr_t)buf2, sizeof(buf2), 0);
        assert(op2 != 0);
        usleep(1000);

        assert(send(sv2[1], "ok42", 4, 0) == 4);
        int64_t res = 0;
        int64_t start = ichor_task_rt_monotonic_ns();
        while (ichor_task_rt_io_op_poll(op2, (uint64_t)(uintptr_t)&res) == 0) {
            if (ichor_task_rt_monotonic_ns() - start > 2000000000LL) {
                fprintf(stderr, "HANG on reused FD %d at iter %d\n", target_fd, iter);
                abort();
            }
            usleep(100);
        }
        assert(res == 4);
        assert(memcmp(buf2, "ok42", 4) == 0);
        ichor_task_rt_io_op_destroy_owned(op2, -1, 0);
        close(sv2[0]);
        close(sv2[1]);
    }
}

static void test_epoll_nonblock_reset_on_reuse(void) {
    int lfd1 = socket(AF_INET, SOCK_STREAM, 0);
    assert(lfd1 >= 0);
    struct sockaddr_in sa;
    memset(&sa, 0, sizeof(sa));
    sa.sin_family = AF_INET;
    sa.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    sa.sin_port = 0;
    assert(bind(lfd1, (struct sockaddr*)&sa, sizeof(sa)) == 0);
    assert(listen(lfd1, 4) == 0);

    uint64_t op1 = ichor_task_rt_io_tcp_accept_start(lfd1, 0);
    assert(op1 != 0);
    usleep(2000);
    assert((fcntl(lfd1, F_GETFL, 0) & O_NONBLOCK) != 0);

    ichor_task_rt_io_op_destroy_owned(op1, -1, 0);
    close(lfd1);

    int lfd2 = socket(AF_INET, SOCK_STREAM, 0);
    assert(lfd2 == lfd1);
    assert((fcntl(lfd2, F_GETFL, 0) & O_NONBLOCK) == 0);
    memset(&sa, 0, sizeof(sa));
    sa.sin_family = AF_INET;
    sa.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    sa.sin_port = 0;
    assert(bind(lfd2, (struct sockaddr*)&sa, sizeof(sa)) == 0);
    assert(listen(lfd2, 4) == 0);

    uint64_t op2 = ichor_task_rt_io_tcp_accept_start(lfd2, 0);
    assert(op2 != 0);
    usleep(5000);
    assert((fcntl(lfd2, F_GETFL, 0) & O_NONBLOCK) != 0);

    ichor_task_rt_io_op_destroy_owned(op2, -1, 0);
    close(lfd2);
}

int main(void) {
    signal(SIGPIPE, SIG_IGN);
    setenv("ICHOR_DISABLE_IO_URING", "1", 1);
    test_epoll_fd_reuse_after_cancel();
    test_epoll_nonblock_reset_on_reuse();
    ichor_task_rt_shutdown_default();
    return 0;
}
"#;
    compile_and_run_c_runtime_under_asan("epoll_fd_reuse_and_nonblock_reset", c_main);
}

#[test]
fn test_ubsan_saturating_deadline_and_semaphore_math() {
    let c_main = r#"
#include <assert.h>
#include <limits.h>

static int64_t fast_task_fn(uint64_t arg) {
    return (int64_t)arg + 42;
}

int main(void) {
    uint64_t sem = ichor_sync_sem_create(INT64_MAX - 10);
    assert(sem != 0);
    ichor_sync_sem_release(sem, 100);
    assert(ichor_sync_sem_available(sem) == INT64_MAX);
    ichor_sync_sem_release(sem, INT64_MAX);
    assert(ichor_sync_sem_available(sem) == INT64_MAX);
    ichor_sync_sem_destroy(sem);

    setenv("ICHOR_DISABLE_IO_URING", "1", 1);
    uint64_t timer_op = ichor_task_rt_io_timer_start(INT64_MAX, 0);
    assert(timer_op != 0);
    ichor_io_op_t* op = (ichor_io_op_t*)(uintptr_t)timer_op;
    assert(op->deadline_ns == INT64_MAX);
    usleep(5000);
    int64_t out = 0;
    assert(ichor_task_rt_io_op_poll(timer_op, (uint64_t)(uintptr_t)&out) == 0);
    ichor_task_rt_io_op_destroy_owned(timer_op, -1, 0);

    int64_t res[2] = { -1, -1 };
    ichor_task_rt_with_timeout(
        0, (uint64_t)(uintptr_t)fast_task_fn, 7, INT64_MAX, (uint64_t)(uintptr_t)res);
    assert(res[0] == 0);
    assert(res[1] == 49);

    ichor_task_rt_shutdown_default();
    return 0;
}
"#;
    compile_and_run_c_runtime_under_asan("ubsan_saturating_deadline_and_sem", c_main);
}

#[cfg(target_os = "linux")]
#[test]
fn test_io_uring_partial_submit_eintr_cq_overflow_and_timeout_remove() {
    let c_main = r#"
#include <assert.h>
#include <signal.h>

static _Atomic int g_sig_count = 0;
static void sigusr1_handler(int sig) {
    (void)sig;
    atomic_fetch_add_explicit(&g_sig_count, 1, memory_order_relaxed);
}

static void* signal_bomber(void* arg) {
    pthread_t target = *(pthread_t*)arg;
    for (int i = 0; i < 40; ++i) {
        pthread_kill(target, SIGUSR1);
        usleep(500);
    }
    return NULL;
}

int main(void) {
    signal(SIGPIPE, SIG_IGN);
    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sa.sa_handler = sigusr1_handler;
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = 0;
    assert(sigaction(SIGUSR1, &sa, NULL) == 0);

    ichor_reactor_t r;
    ichor_reactor_init(&r);
    if (r.backend != ICHOR_REACTOR_URING) {
        ichor_reactor_destroy(&r);
        return 0;
    }

    pthread_t self = pthread_self();
    pthread_t bomber;
    assert(pthread_create(&bomber, NULL, signal_bomber, &self) == 0);

    const int N = 300;
    int sv[300][2];
    ichor_io_op_t* ops[300];
    char bufs[300][8];
    for (int i = 0; i < N; ++i) {
        assert(socketpair(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK, 0, sv[i]) == 0);
        ops[i] = ichor_io_op_alloc(ICHOR_IO_OP_TCP_READ, 0);
        assert(ops[i] != NULL);
        ops[i]->fd = sv[i][0];
        ops[i]->buf_ptr = (uint64_t)(uintptr_t)bufs[i];
        ops[i]->len = 4;
        atomic_store_explicit(&ops[i]->state, ICHOR_IO_STATE_PENDING, memory_order_release);
        ichor_io_op_retain(ops[i]);
        atomic_fetch_add_explicit(&r.active_ops, 1, memory_order_acq_rel);
        ops[i]->next = NULL;
        if (r.local_submit_tail) {
            r.local_submit_tail->next = ops[i];
            r.local_submit_tail = ops[i];
        } else {
            r.local_submit_head = ops[i];
            r.local_submit_tail = ops[i];
        }
        r.local_submit_count += 1;
    }

    ichor_reactor_poll(&r, 0);
    assert(r.unsubmitted_sqes == 0);

    for (int i = 0; i < N; ++i) {
        assert(send(sv[i][1], "test", 4, 0) == 4);
    }

    int64_t start = ichor_task_rt_monotonic_ns();
    int done = 0;
    while (done < N) {
        ichor_reactor_poll(&r, 1000000LL);
        done = 0;
        for (int i = 0; i < N; ++i) {
            if (atomic_load_explicit(&ops[i]->state, memory_order_acquire) == ICHOR_IO_STATE_READY) {
                done += 1;
            }
        }
        if (ichor_task_rt_monotonic_ns() - start > 5000000000LL) {
            fprintf(stderr, "IO_URING burst timed out: %d/%d\n", done, N);
            abort();
        }
    }
    pthread_join(bomber, NULL);
    assert(r.unsubmitted_sqes == 0);
    for (int i = 0; i < N; ++i) {
        assert(ops[i]->result == 4);
        assert(memcmp(bufs[i], "test", 4) == 0);
        ichor_io_op_release(ops[i]);
        close(sv[i][0]);
        close(sv[i][1]);
    }

    /* IORING_OP_TIMEOUT_REMOVE non-collision with ICHOR_REACTOR_TIMER_TAG */
    ichor_reactor_signal_wake(&r);
    ichor_reactor_poll(&r, 200000000LL);
    int64_t t0 = ichor_task_rt_monotonic_ns();
    ichor_reactor_poll(&r, 15000000LL);
    int64_t dt = ichor_task_rt_monotonic_ns() - t0;
    assert(dt >= 10000000LL);
    assert(r.unsubmitted_sqes == 0);

    /* Real kernel IORING_SQ_CQ_OVERFLOW draining via non-blocking poll */
    uint32_t cq_size = r.cq_mask + 1;
    uint32_t overflow_total = cq_size + 64;
    for (uint32_t i = 0; i < overflow_total; ++i) {
        struct io_uring_sqe* sqe = ichor_reactor_uring_get_sqe(&r);
        if (!sqe) {
            long rc = ichor_reactor_uring_enter(&r, 0U, 0U);
            assert(rc >= 0);
            sqe = ichor_reactor_uring_get_sqe(&r);
        }
        assert(sqe != NULL);
        sqe->opcode = IORING_OP_NOP;
        sqe->user_data = 0;
    }
    while (r.unsubmitted_sqes > 0) {
        long rc = ichor_reactor_uring_enter(&r, 0U, 0U);
        assert(rc >= 0);
    }
    if (r.defer_taskrun) {
        (void)ichor_reactor_uring_enter(&r, 0U, IORING_ENTER_GETEVENTS);
    }
    assert((atomic_load_explicit(r.sq_flags, memory_order_acquire) & IORING_SQ_CQ_OVERFLOW) != 0U);
    ichor_reactor_poll(&r, 0);
    ichor_reactor_poll(&r, 0);
    assert((atomic_load_explicit(r.sq_flags, memory_order_acquire) & IORING_SQ_CQ_OVERFLOW) == 0U);

    ichor_reactor_destroy(&r);
    return 0;
}
"#;
    let id = CONC_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let c_path = std::env::temp_dir().join(format!(
        "ichor_rt_uring_stress_{}_{}.c",
        std::process::id(),
        id
    ));
    let bin_path = std::env::temp_dir().join(format!(
        "ichor_rt_uring_stress_{}_{}",
        std::process::id(),
        id
    ));
    let mut full_src = String::new();
    full_src.push_str(ichor_codegen::sync_runtime_c::SYNC_RUNTIME_HEADERS);
    full_src.push_str(
        "#include <stdbool.h>\n#include <stdint.h>\n#include <stdio.h>\n#include <stdlib.h>\n#include <string.h>\n#include <pthread.h>\n#include <stdatomic.h>\n#include <errno.h>\n",
    );
    full_src.push_str(ichor_codegen::sync_runtime_c::SYNC_RUNTIME_BODY);
    full_src.push_str(c_main);
    std::fs::write(&c_path, &full_src).expect("write io_uring stress harness");

    let compile_out = Command::new("gcc")
        .args(["-std=c11", "-O1", "-g", "-pthread"])
        .arg(&c_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("invoke gcc for io_uring stress harness");
    let _ = std::fs::remove_file(&c_path);
    assert!(
        compile_out.status.success(),
        "failed to compile io_uring stress harness:\n{}",
        String::from_utf8_lossy(&compile_out.stderr)
    );

    let mut cmd = Command::new(&bin_path);
    let run_out = run_command_with_timeout(
        &mut cmd,
        DEFAULT_SUBPROCESS_TIMEOUT,
        "io_uring_stress_harness",
    );
    let _ = std::fs::remove_file(&bin_path);
    assert_eq!(
        run_out.status.code(),
        Some(0),
        "io_uring stress harness failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr)
    );
}

#[test]
fn test_tsan_and_asan_multi_waiter_worker_join() {
    let c_main = r#"
typedef struct {
    _Atomic uint64_t target_handle;
    _Atomic int64_t waiters_entered;
    _Atomic int64_t release_target;
} multi_join_ctx_t;

static int64_t slow_target_task(uint64_t raw) {
    multi_join_ctx_t* ctx = (multi_join_ctx_t*)(uintptr_t)raw;
    while (atomic_load_explicit(&ctx->release_target, memory_order_acquire) == 0) {
        ichor_sync_sleep_ns(1000000LL);
    }
    return 123456;
}

static int64_t joining_worker_task(uint64_t raw) {
    multi_join_ctx_t* ctx = (multi_join_ctx_t*)(uintptr_t)raw;
    uint64_t h = 0;
    while ((h = atomic_load_explicit(&ctx->target_handle, memory_order_acquire)) == 0) {
        sched_yield();
    }
    atomic_fetch_add_explicit(&ctx->waiters_entered, 1, memory_order_acq_rel);
    return ichor_task_rt_join(h);
}

int main(void) {
    /* 1. Dual-worker join on a shared handle (reproduces the original exit-124 deadlock) */
    {
        uint64_t rt = ichor_task_rt_create(4);
        if (!rt) return 1;
        for (int iter = 0; iter < 16; ++iter) {
            multi_join_ctx_t ctx;
            atomic_init(&ctx.target_handle, 0);
            atomic_init(&ctx.waiters_entered, 0);
            atomic_init(&ctx.release_target, 0);

            uint64_t target = ichor_task_rt_spawn(rt, (uint64_t)(uintptr_t)slow_target_task, (uint64_t)(uintptr_t)&ctx);
            atomic_store_explicit(&ctx.target_handle, target, memory_order_release);

            uint64_t w1 = ichor_task_rt_spawn(rt, (uint64_t)(uintptr_t)joining_worker_task, (uint64_t)(uintptr_t)&ctx);
            uint64_t w2 = ichor_task_rt_spawn(rt, (uint64_t)(uintptr_t)joining_worker_task, (uint64_t)(uintptr_t)&ctx);

            while (atomic_load_explicit(&ctx.waiters_entered, memory_order_acquire) < 2) {
                ichor_sync_sleep_ns(500000LL);
            }
            /* Let both workers park in their reactors before completing target */
            ichor_sync_sleep_ns(5000000LL);
            atomic_store_explicit(&ctx.release_target, 1, memory_order_release);

            int64_t r1 = ichor_task_rt_join(w1);
            int64_t r2 = ichor_task_rt_join(w2);
            int64_t rtgt = ichor_task_rt_join(target);
            ichor_task_rt_handle_destroy(w1);
            ichor_task_rt_handle_destroy(w2);
            ichor_task_rt_handle_destroy(target);

            if (r1 != 123456 || r2 != 123456 || rtgt != 123456) {
                fprintf(stderr, "dual-worker join mismatch: r1=%lld r2=%lld rtgt=%lld\n",
                        (long long)r1, (long long)r2, (long long)rtgt);
                ichor_task_rt_destroy(rt);
                return 2;
            }
        }
        ichor_task_rt_destroy(rt);
    }

    /* 2. Four concurrent workers joining one shared handle simultaneously */
    {
        uint64_t rt = ichor_task_rt_create(6);
        if (!rt) return 3;
        multi_join_ctx_t ctx;
        atomic_init(&ctx.target_handle, 0);
        atomic_init(&ctx.waiters_entered, 0);
        atomic_init(&ctx.release_target, 0);

        uint64_t target = ichor_task_rt_spawn(rt, (uint64_t)(uintptr_t)slow_target_task, (uint64_t)(uintptr_t)&ctx);
        atomic_store_explicit(&ctx.target_handle, target, memory_order_release);

        uint64_t waiters[4];
        for (int i = 0; i < 4; ++i) {
            waiters[i] = ichor_task_rt_spawn(rt, (uint64_t)(uintptr_t)joining_worker_task, (uint64_t)(uintptr_t)&ctx);
        }
        while (atomic_load_explicit(&ctx.waiters_entered, memory_order_acquire) < 4) {
            ichor_sync_sleep_ns(500000LL);
        }
        ichor_sync_sleep_ns(5000000LL);
        atomic_store_explicit(&ctx.release_target, 1, memory_order_release);

        for (int i = 0; i < 4; ++i) {
            int64_t r = ichor_task_rt_join(waiters[i]);
            ichor_task_rt_handle_destroy(waiters[i]);
            if (r != 123456) {
                fprintf(stderr, "4-worker join mismatch at %d: %lld\n", i, (long long)r);
                ichor_task_rt_handle_destroy(target);
                ichor_task_rt_destroy(rt);
                return 4;
            }
        }
        ichor_task_rt_handle_destroy(target);
        ichor_task_rt_destroy(rt);
    }
    return 0;
}
"#;
    compile_and_run_c_runtime_under_tsan("multi_waiter_worker_join", "", c_main);
    compile_and_run_c_runtime_under_asan("multi_waiter_worker_join", c_main);
}

#[test]
fn test_asan_custom_poll_8byte_state_buffer() {
    let c_main = r#"
typedef struct {
    int64_t counter;
} compact_state_t;

_Static_assert(sizeof(compact_state_t) == 8, "compact state must be exactly 8 bytes");

static int64_t poll_compact(uint64_t state_ptr, uint64_t waker_h) {
    compact_state_t* s = (compact_state_t*)(uintptr_t)state_ptr;
    s->counter += 1;
    if (s->counter < 3) {
        ichor_task_rt_waker_wake(waker_h);
        return ICHOR_POLL_PENDING;
    }
    return ICHOR_POLL_READY;
}

typedef struct {
    int64_t step;
    int64_t result;
} result_state_t;

static int64_t poll_with_result(uint64_t state_ptr, uint64_t waker_h) {
    (void)waker_h;
    result_state_t* s = (result_state_t*)(uintptr_t)state_ptr;
    s->step = 1;
    s->result = 99;
    return ICHOR_POLL_READY;
}

int main(void) {
    uint64_t rt = ichor_task_rt_create(2);
    if (!rt) return 1;

    /* 1. Raw spawn_poll with an exact 8-byte heap buffer must NOT read out of bounds */
    for (int i = 0; i < 16; ++i) {
        compact_state_t* st = (compact_state_t*)malloc(sizeof(compact_state_t));
        if (!st) return 2;
        st->counter = 0;
        uint64_t h = ichor_task_rt_spawn_poll(
            rt, (uint64_t)(uintptr_t)poll_compact, (uint64_t)(uintptr_t)st, 0
        );
        int64_t res = ichor_task_rt_join(h);
        ichor_task_rt_handle_destroy(h);
        if (res != 0 || st->counter != 3) {
            fprintf(stderr, "compact spawn_poll failed: res=%lld counter=%lld\n",
                    (long long)res, (long long)st->counter);
            free(st);
            ichor_task_rt_destroy(rt);
            return 3;
        }
        free(st);
    }

    /* 2. Raw scope_spawn_poll with an exact 8-byte heap buffer must NOT read out of bounds */
    uint64_t sc = ichor_task_rt_scope_create(rt, 0);
    compact_state_t* sc_states[8];
    for (int i = 0; i < 8; ++i) {
        sc_states[i] = (compact_state_t*)malloc(sizeof(compact_state_t));
        if (!sc_states[i]) return 4;
        sc_states[i]->counter = 0;
        ichor_task_rt_scope_spawn_poll(
            sc, (uint64_t)(uintptr_t)poll_compact, (uint64_t)(uintptr_t)sc_states[i]
        );
    }
    int64_t stats[5] = { 0 };
    ichor_task_rt_scope_join_all(sc, (uint64_t)(uintptr_t)stats);
    for (int i = 0; i < 8; ++i) {
        if (sc_states[i]->counter != 3) {
            fprintf(stderr, "compact scope_spawn_poll failed at %d: counter=%lld\n",
                    i, (long long)sc_states[i]->counter);
            ichor_task_rt_destroy(rt);
            return 5;
        }
        free(sc_states[i]);
    }
    if (stats[0] != 1 || stats[2] != 8 || stats[4] != 0) {
        fprintf(stderr, "compact scope stats mismatch: ok=%lld comp=%lld sum=%lld\n",
                (long long)stats[0], (long long)stats[2], (long long)stats[4]);
        ichor_task_rt_destroy(rt);
        return 6;
    }

    /* 3. Explicit opt-in spawn_poll_result reads slot 1 safely on a 16-byte buffer */
    result_state_t* rs = (result_state_t*)calloc(1, sizeof(result_state_t));
    if (!rs) return 7;
    uint64_t rh = ichor_task_rt_spawn_poll_result(
        rt, (uint64_t)(uintptr_t)poll_with_result, (uint64_t)(uintptr_t)rs, 0
    );
    int64_t rval = ichor_task_rt_join(rh);
    ichor_task_rt_handle_destroy(rh);
    free(rs);
    ichor_task_rt_destroy(rt);
    if (rval != 99) {
        fprintf(stderr, "opt-in spawn_poll_result mismatch: %lld\n", (long long)rval);
        return 8;
    }
    return 0;
}
"#;
    compile_and_run_c_runtime_under_asan("custom_poll_8byte_state", c_main);
}

#[test]
fn test_tsan_waker_and_scope_seq_cst_stress() {
    let c_main = r#"
typedef struct {
    _Atomic int64_t ready_flag;
    _Atomic uint64_t waker_slot;
} waker_race_t;

static int64_t poll_waker_race(uint64_t raw, uint64_t waker_h) {
    waker_race_t* st = (waker_race_t*)(uintptr_t)raw;
    if (atomic_load_explicit(&st->waker_slot, memory_order_relaxed) == 0) {
        uint64_t cloned = ichor_task_rt_waker_clone(waker_h);
        uint64_t exp = 0;
        if (!atomic_compare_exchange_strong_explicit(
                &st->waker_slot, &exp, cloned, memory_order_release, memory_order_relaxed)) {
            ichor_task_rt_waker_drop(cloned);
        }
    }
    if (atomic_load_explicit(&st->ready_flag, memory_order_acquire) != 0) {
        return ICHOR_POLL_READY;
    }
    return ICHOR_POLL_PENDING;
}

static int64_t waker_signaler_task(uint64_t raw) {
    waker_race_t* st = (waker_race_t*)(uintptr_t)raw;
    uint64_t wh = 0;
    while ((wh = atomic_load_explicit(&st->waker_slot, memory_order_acquire)) == 0) {
        ichor_sync_cpu_relax();
    }
    atomic_store_explicit(&st->ready_flag, 1, memory_order_release);
    ichor_task_rt_waker_wake(wh);
    return 0;
}

static int64_t tiny_scope_child(uint64_t arg) {
    return (int64_t)arg + 1;
}

static int64_t worker_scope_driver(uint64_t rt_h) {
    for (int iter = 0; iter < 64; ++iter) {
        uint64_t sc = ichor_task_rt_scope_create(rt_h, 0);
        for (int j = 0; j < 4; ++j) {
            ichor_task_rt_scope_spawn(sc, (uint64_t)(uintptr_t)tiny_scope_child, (uint64_t)j);
        }
        int64_t stats[5] = { 0 };
        ichor_task_rt_scope_join_all(sc, (uint64_t)(uintptr_t)stats);
        if (stats[0] != 1 || stats[2] != 4) {
            return 1;
        }
    }
    return 0;
}

int main(void) {
    uint64_t rt = ichor_task_rt_create(4);
    if (!rt) return 1;

    /* 1. High-contention waker wakeups racing with POLL_PENDING transitions */
    for (int iter = 0; iter < 128; ++iter) {
        waker_race_t st;
        atomic_init(&st.ready_flag, 0);
        atomic_init(&st.waker_slot, 0);
        uint64_t ph = ichor_task_rt_spawn_poll(
            rt, (uint64_t)(uintptr_t)poll_waker_race, (uint64_t)(uintptr_t)&st, 0
        );
        uint64_t sh = ichor_task_rt_spawn(
            rt, (uint64_t)(uintptr_t)waker_signaler_task, (uint64_t)(uintptr_t)&st
        );
        (void)ichor_task_rt_join(ph);
        (void)ichor_task_rt_join(sh);
        ichor_task_rt_handle_destroy(ph);
        ichor_task_rt_handle_destroy(sh);
        uint64_t wh = atomic_load_explicit(&st.waker_slot, memory_order_acquire);
        if (wh) ichor_task_rt_waker_drop(wh);
    }

    /* 2. Concurrent worker-assisted scope group completions */
    uint64_t drivers[4];
    for (int i = 0; i < 4; ++i) {
        drivers[i] = ichor_task_rt_spawn(rt, (uint64_t)(uintptr_t)worker_scope_driver, rt);
    }
    for (int i = 0; i < 4; ++i) {
        int64_t rc = ichor_task_rt_join(drivers[i]);
        ichor_task_rt_handle_destroy(drivers[i]);
        if (rc != 0) {
            ichor_task_rt_destroy(rt);
            return 2;
        }
    }

    ichor_task_rt_destroy(rt);
    return 0;
}
"#;
    compile_and_run_c_runtime_under_tsan("waker_and_scope_seq_cst_stress", "", c_main);
}

#[test]
fn test_ubsan_and_c_backend_atomic_cas_fail_ordering_clamping() {
    let c_main = r#"
int main(void) {
    uint64_t a = ichor_sync_atomic_create(10);
    if (!a) return 1;

    /* Exercise all 25 (succ, fail) ordering combinations on both failing and succeeding CAS */
    for (int64_t succ = 0; succ <= 4; ++succ) {
        for (int64_t fail = 0; fail <= 4; ++fail) {
            int64_t cur = ichor_sync_atomic_load(a, 4);
            /* Failing CAS (expected != current): directly exercises fail_ord clamping */
            if (ichor_sync_atomic_cas(a, cur + 999, cur + 1, succ, fail)) {
                fprintf(stderr, "unexpected CAS success for succ=%lld fail=%lld\n",
                        (long long)succ, (long long)fail);
                ichor_sync_atomic_destroy(a);
                return 2;
            }
            /* Succeeding CAS */
            if (!ichor_sync_atomic_cas(a, cur, cur + 1, succ, fail)) {
                fprintf(stderr, "unexpected CAS failure for succ=%lld fail=%lld\n",
                        (long long)succ, (long long)fail);
                ichor_sync_atomic_destroy(a);
                return 3;
            }
        }
    }
    int64_t final_v = ichor_sync_atomic_load(a, 4);
    ichor_sync_atomic_destroy(a);
    if (final_v != 10 + 25) {
        fprintf(stderr, "unexpected final atomic value: %lld\n", (long long)final_v);
        return 4;
    }
    return 0;
}
"#;
    compile_and_run_c_runtime_under_asan("atomic_cas_fail_ordering_clamping", c_main);

    // Also verify end-to-end via the C backend with Ichor's std::sync::atomic API
    let ichor_src = r#"
import std::sync::atomic;

fn main() -> i64 {
    let a = atomic_new(7);
    let ok1 = atomic_compare_exchange(&a, 99, 8, ordering_relaxed(), ordering_seq_cst());
    let ok2 = atomic_compare_exchange(&a, 7, 8, ordering_relaxed(), ordering_seq_cst());
    let ok3 = atomic_compare_exchange(&a, 99, 9, ordering_release(), ordering_seq_cst());
    let ok4 = atomic_compare_exchange(&a, 8, 9, ordering_release(), ordering_seq_cst());
    let v = atomic_load(&a, ordering_seq_cst());
    atomic_free(a);
    if ok1 || !ok2 || ok3 || !ok4 || v != 9 {
        return 1;
    }
    println_i64(0);
    return 0;
}
"#;
    let bin = compile_ichor_c_bin(ichor_src, "atomic_cas_clamping_c");
    let mut cmd = Command::new(&bin);
    let out = run_command_with_timeout(&mut cmd, DEFAULT_SUBPROCESS_TIMEOUT, "atomic_cas_clamping_c");
    let _ = std::fs::remove_file(&bin);
    assert!(
        out.status.success(),
        "atomic_cas_clamping_c failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "0");
}



