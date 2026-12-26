use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use ichor_driver::{
    check_file, compile_file, render_diagnostics, Backend, CompileOptions, EmitKind,
    ExecCommandExt, SanitizerMode,
};

static IO_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

fn run_ichor_test_file_with_env_and_opt(
    rel_path: &str,
    envs: &[(&str, &str)],
    opt_level: u8,
) -> (i32, String, String) {
    let path = workspace_root().join(rel_path);
    assert!(path.is_file(), "missing test file: {}", path.display());

    let id = IO_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let bin = std::env::temp_dir().join(format!(
        "ichor_io_test_{}_{}",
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
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let output = cmd
        .output_retry()
        .expect("failed to run compiled std/io test binary");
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

fn run_ichor_test_file_with_env(rel_path: &str, envs: &[(&str, &str)]) -> (i32, String, String) {
    run_ichor_test_file_with_env_and_opt(rel_path, envs, 2)
}

#[test]
fn test_std_bytes() {
    let (code, stdout, stderr) = run_ichor_test_file_with_env("std/bytes/bytes_test.ichor", &[]);
    assert_eq!(code, 0, "bytes_test.ichor failed (code={}, stdout={}, stderr={})", code, stdout, stderr);
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_std_bytes_unoptimized() {
    let (code, stdout, stderr) =
        run_ichor_test_file_with_env_and_opt("std/bytes/bytes_test.ichor", &[], 0);
    assert_eq!(
        code, 0,
        "bytes_test.ichor (-O0) failed (code={}, stdout={}, stderr={})",
        code, stdout, stderr
    );
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_std_sys_uring() {
    let (code, stdout, stderr) = run_ichor_test_file_with_env("std/sys/uring_test.ichor", &[]);
    assert_eq!(code, 0, "uring_test.ichor failed (code={}, stdout={}, stderr={})", code, stdout, stderr);
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_std_sys_poll() {
    let (code, stdout, stderr) = run_ichor_test_file_with_env("std/sys/poll_test.ichor", &[]);
    assert_eq!(code, 0, "poll_test.ichor failed (code={}, stdout={}, stderr={})", code, stdout, stderr);
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_std_io_with_uring_backend() {
    let (code, stdout, stderr) = run_ichor_test_file_with_env("std/io/io_test.ichor", &[]);
    assert_eq!(code, 0, "io_test.ichor (uring) failed (code={}, stdout={}, stderr={})", code, stdout, stderr);
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_std_io_with_poll_fallback_without_code_changes() {
    let (code, stdout, stderr) = run_ichor_test_file_with_env(
        "std/io/io_test.ichor",
        &[("ICHOR_DISABLE_IO_URING", "1")],
    );
    assert_eq!(
        code, 0,
        "io_test.ichor (poll fallback via ICHOR_DISABLE_IO_URING=1) failed (code={}, stdout={}, stderr={})",
        code, stdout, stderr
    );
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_std_fs_mmap() {
    let (code, stdout, stderr) = run_ichor_test_file_with_env("std/fs/mmap_test.ichor", &[]);
    assert_eq!(code, 0, "mmap_test.ichor failed (code={}, stdout={}, stderr={})", code, stdout, stderr);
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_io_uring_benchmark_runs() {
    let (code, stdout, stderr) =
        run_ichor_test_file_with_env("benchmarks/io_uring_bench.ichor", &[]);
    assert_eq!(
        code, 0,
        "io_uring_bench.ichor failed (code={}, stdout={}, stderr={})",
        code, stdout, stderr
    );
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 6, "expected 6 metric lines, got: {}", stdout);
    for (idx, line) in lines.iter().enumerate() {
        let val: i64 = line
            .trim()
            .parse()
            .unwrap_or_else(|_| panic!("metric line {} not an integer: `{}`", idx, line));
        assert!(val >= 0, "metric line {} was negative: {}", idx, val);
    }
    // poll_file_io_ns, socket_pingpong_ns, splice_4mb_ns, mmap_scan_4mb_ns must all be > 0
    for idx in [2usize, 3, 4, 5] {
        let val: i64 = lines[idx].trim().parse().unwrap();
        assert!(val > 0, "expected positive elapsed ns at metric line {}", idx);
    }
}

#[test]
fn test_unsafe_sys_and_mem_intrinsics_isolated() {
    let root = workspace_root();
    let safe_modules = [
        "std/bytes/slice.ichor",
        "std/bytes/cursor.ichor",
        "std/bytes/bytes.ichor",
        "std/io/traits.ichor",
        "std/io/buffered.ichor",
        "std/io/splice.ichor",
        "std/fs/mmap.ichor",
    ];
    for rel in safe_modules {
        let src = std::fs::read_to_string(root.join(rel)).expect("read std module");
        let code_only: String = src
            .lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !code_only.contains("sys_")
                && !code_only.contains("mem_alloc(")
                && !code_only.contains("mem_realloc(")
                && !code_only.contains("mem_dealloc(")
                && !code_only.contains("mem_read_")
                && !code_only.contains("mem_write_"),
            "module `{}` must not invoke raw `sys_*` or `mem_*` intrinsics directly; isolate unsafe primitives in std/sys/ and std/alloc/allocator.ichor",
            rel
        );
    }
}

#[test]
fn test_compile_time_buffer_ownership_while_in_flight_rejected() {
    let root = workspace_root();
    let tmp = std::env::temp_dir().join(format!("ichor_inflight_err_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);

    // 1. Attempting to use or free a BytesMut after moving it into an in-flight io_uring read -> E0301
    let bad_uring_use = tmp.join("bad_inflight_buf.ichor");
    let src1 = format!(
        "import std::bytes::bytes;\nimport std::io::traits;\nfn main() -> i64 {{\n    let er = io_engine_create(16, io_backend_auto());\n    let mut eng = er.engine;\n    let br = bytes_mut_with_capacity(64);\n    let buf = br.buf;\n    zc_read_submit(&mut eng, 0, buf, 64, 0, 1 as u64);\n    let illegal = bytes_mut_len(&buf);\n    return illegal;\n}}\n"
    );
    std::fs::write(&bad_uring_use, src1).unwrap();
    std::env::set_var("ICHOR_STD_PATH", root.join("std"));
    let err1 = check_file(&bad_uring_use).expect_err("expected compile-time E0301 on in-flight buffer use");
    assert!(
        err1.iter().any(|d| d.code == "E0301"),
        "expected E0301 use-after-move for in-flight buffer, got: {:?}",
        err1
    );

    // 2. Attempting to access an MmapView after mmap_close -> E0301
    let bad_mmap_use = tmp.join("bad_mmap_after_close.ichor");
    let src2 = "import std::fs::mmap;\nfn main() -> i64 {\n    let mr = mmap_open_fd_ro(0, 0, 0);\n    let view = mr.view;\n    mmap_close(view);\n    return mmap_len(&view);\n}\n";
    std::fs::write(&bad_mmap_use, src2).unwrap();
    let err2 = check_file(&bad_mmap_use).expect_err("expected compile-time E0301 after mmap_close");
    assert!(
        err2.iter().any(|d| d.code == "E0301"),
        "expected E0301 use-after-move for closed MmapView, got: {:?}",
        err2
    );

    let _ = std::fs::remove_dir_all(&tmp);
}
