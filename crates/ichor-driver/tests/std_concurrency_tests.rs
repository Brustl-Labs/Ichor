use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use ichor_driver::{
    check_source, compile_file, compile_source, render_diagnostics, Backend, CompileOptions,
    EmitKind, SanitizerMode,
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
        .output()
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
        .output()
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
