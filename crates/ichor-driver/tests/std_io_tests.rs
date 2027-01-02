mod common;

use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{temp_bin_path, temp_path, workspace_root};
use ichor_driver::{
    check_file, compile_file, render_diagnostics, Backend, CompileOptions, EmitKind,
    ExecCommandExt, SanitizerMode,
};

static IO_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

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
        !stderr.contains("AddressSanitizer")
            && !stderr.contains("LeakSanitizer")
            && !stderr.contains("runtime error:"),
        "sanitizer error in `{}`:\n{}",
        rel_path,
        stderr
    );
    (code, stdout, stderr)
}

fn run_ichor_inline_asan_lsan(
    name: &str,
    src: &str,
    envs: &[(&str, &str)],
) -> (i32, String, String) {
    let src_path = temp_path(&format!("io_inline_{}", name), "ichor");
    let bin_path = temp_bin_path(&format!("io_inline_{}", name));
    std::fs::write(&src_path, src).expect("write inline ichor test");

    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 2,
        emit: EmitKind::Binary,
        output_path: Some(bin_path.clone()),
        cache_dir: None,
        sanitizer: SanitizerMode::AddressAndUndefined,
        ..CompileOptions::default()
    };

    let compiled = match compile_file(&src_path, &opts) {
        Ok(res) => res,
        Err(diags) => {
            let _ = std::fs::remove_file(&src_path);
            panic!(
                "failed to compile inline test `{}` under ASan+UBSan:\n{}",
                name,
                render_diagnostics(name, src, &diags)
            );
        }
    };
    let _ = std::fs::remove_file(&src_path);
    assert_eq!(
        compiled.backend_used,
        Some(Backend::C),
        "sanitizer builds must route `{}` through Backend::C",
        name
    );

    let mut cmd = Command::new(&bin_path);
    cmd.env("ASAN_OPTIONS", "detect_leaks=1:abort_on_error=1:symbolize=1")
        .env("UBSAN_OPTIONS", "print_stacktrace=1:halt_on_error=1");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let output = cmd
        .output_retry()
        .expect("failed to run compiled inline std/io test binary");
    let _ = std::fs::remove_file(&bin_path);

    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        !stderr.contains("AddressSanitizer")
            && !stderr.contains("LeakSanitizer")
            && !stderr.contains("runtime error:"),
        "sanitizer/leak error in `{}` (code={}):\nstdout:\n{}\nstderr:\n{}",
        name,
        code,
        stdout,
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
    let src1 = "import std::bytes::bytes;\nimport std::io::traits;\nfn main() -> i64 {\n    let er = io_engine_create(16, io_backend_auto());\n    let mut eng = er.engine;\n    let br = bytes_mut_with_capacity(64);\n    let buf = br.buf;\n    zc_read_submit(&mut eng, 0, buf, 64, 0, 1 as u64);\n    let illegal = bytes_mut_len(&buf);\n    return illegal;\n}\n";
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

#[test]
fn test_cancel_inflight_async_file_and_tcp_ops_uring_and_fallback() {
    let pid = std::process::id();
    let read_path = format!("/tmp/ichor_cancel_read_{}.bin", pid);
    let write_path = format!("/tmp/ichor_cancel_write_{}.bin", pid);
    let src = format!(
        r#"
import std::fs::file;
import std::fs::async_file;
import std::net::tcp;
import std::sync::atomic;
import std::sync::thread;
import std::tasks::cancel;
import std::tasks::executor;
import std::tasks::future;

// State layout for FileReadAllFuture cancel wrapper (11 x 8 = 88 bytes):
// [0] inited, [1] __result, [2] p_ptr, [3] p_len, [4] fd, [5] buf,
// [6] size, [7] total, [8] err, [9] op_handle, [10] started_atom
fn poll_cancel_file_read(state_ptr: u64, waker: u64) -> i64 {{
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let inited = unsafe {{ mem_read_i64(state_ptr, 0) }};
    let mut fut = FileReadAllFuture {{
        fd: -1,
        buf: 0 as u64,
        size: 0,
        total: 0,
        err: 0,
        op_handle: 0 as u64,
        __result: FileBytes {{ ptr: 0 as u64, len: 0, err: 0 }},
    }};
    if inited == 0 {{
        // SAFETY: Test reads an initialized `u64` slot within bounds.
        let p_ptr = unsafe {{ mem_read_u64(state_ptr, 2) }};
        // SAFETY: Test reads an initialized `i64` slot within bounds.
        let p_len = unsafe {{ mem_read_i64(state_ptr, 3) }};
        fut = fs_read_file_async(p_ptr, p_len);
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(state_ptr, 0, 1); }}
    }} else {{
        // SAFETY: Test reads an initialized `i64` slot within bounds.
        fut.fd = unsafe {{ mem_read_i64(state_ptr, 4) }};
        // SAFETY: Test reads an initialized `u64` slot within bounds.
        fut.buf = unsafe {{ mem_read_u64(state_ptr, 5) }};
        // SAFETY: Test reads an initialized `i64` slot within bounds.
        fut.size = unsafe {{ mem_read_i64(state_ptr, 6) }};
        // SAFETY: Test reads an initialized `i64` slot within bounds.
        fut.total = unsafe {{ mem_read_i64(state_ptr, 7) }};
        // SAFETY: Test reads an initialized `i64` slot within bounds.
        fut.err = unsafe {{ mem_read_i64(state_ptr, 8) }};
        // SAFETY: Test reads an initialized `u64` slot within bounds.
        fut.op_handle = unsafe {{ mem_read_u64(state_ptr, 9) }};
    }}
    let st = __poll_FileReadAllFuture(&mut fut, waker);
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe {{ mem_write_i64(state_ptr, 4, fut.fd); }}
    // SAFETY: Test writes a `u64` slot within bounds.
    unsafe {{ mem_write_u64(state_ptr, 5, fut.buf); }}
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe {{ mem_write_i64(state_ptr, 6, fut.size); }}
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe {{ mem_write_i64(state_ptr, 7, fut.total); }}
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe {{ mem_write_i64(state_ptr, 8, fut.err); }}
    // SAFETY: Test writes a `u64` slot within bounds.
    unsafe {{ mem_write_u64(state_ptr, 9, fut.op_handle); }}
    if inited == 0 {{
        // SAFETY: Test reads an initialized `u64` slot within bounds.
        let started_atom = unsafe {{ mem_read_u64(state_ptr, 10) }};
        sync_atomic_store(started_atom, 1, ordering_release());
    }}
    if st == 1 {{
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(state_ptr, 1, fut.__result.err); }}
        fs_free_file_bytes(fut.__result);
        return 1;
    }}
    if st == 2 {{
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(state_ptr, 1, -125); }}
        return 2;
    }}
    return 0;
}}

// State layout for FileWriteAllFuture cancel wrapper (11 x 8 = 88 bytes):
// [0] inited, [1] __result, [2] p_ptr, [3] p_len, [4] fd, [5] data_ptr,
// [6] data_len, [7] written, [8] err, [9] op_handle, [10] started_atom
fn poll_cancel_file_write(state_ptr: u64, waker: u64) -> i64 {{
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let inited = unsafe {{ mem_read_i64(state_ptr, 0) }};
    let mut fut = FileWriteAllFuture {{
        fd: -1,
        data_ptr: 0 as u64,
        data_len: 0,
        written: 0,
        err: 0,
        op_handle: 0 as u64,
        __result: 0,
    }};
    if inited == 0 {{
        // SAFETY: Test reads an initialized `u64` slot within bounds.
        let p_ptr = unsafe {{ mem_read_u64(state_ptr, 2) }};
        // SAFETY: Test reads an initialized `i64` slot within bounds.
        let p_len = unsafe {{ mem_read_i64(state_ptr, 3) }};
        // SAFETY: Test reads an initialized `u64` slot within bounds.
        let d_ptr = unsafe {{ mem_read_u64(state_ptr, 5) }};
        // SAFETY: Test reads an initialized `i64` slot within bounds.
        let d_len = unsafe {{ mem_read_i64(state_ptr, 6) }};
        fut = fs_write_file_async(p_ptr, p_len, d_ptr, d_len);
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(state_ptr, 0, 1); }}
    }} else {{
        // SAFETY: Test reads an initialized `i64` slot within bounds.
        fut.fd = unsafe {{ mem_read_i64(state_ptr, 4) }};
        // SAFETY: Test reads an initialized `u64` slot within bounds.
        fut.data_ptr = unsafe {{ mem_read_u64(state_ptr, 5) }};
        // SAFETY: Test reads an initialized `i64` slot within bounds.
        fut.data_len = unsafe {{ mem_read_i64(state_ptr, 6) }};
        // SAFETY: Test reads an initialized `i64` slot within bounds.
        fut.written = unsafe {{ mem_read_i64(state_ptr, 7) }};
        // SAFETY: Test reads an initialized `i64` slot within bounds.
        fut.err = unsafe {{ mem_read_i64(state_ptr, 8) }};
        // SAFETY: Test reads an initialized `u64` slot within bounds.
        fut.op_handle = unsafe {{ mem_read_u64(state_ptr, 9) }};
    }}
    let st = __poll_FileWriteAllFuture(&mut fut, waker);
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe {{ mem_write_i64(state_ptr, 4, fut.fd); }}
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe {{ mem_write_i64(state_ptr, 7, fut.written); }}
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe {{ mem_write_i64(state_ptr, 8, fut.err); }}
    // SAFETY: Test writes a `u64` slot within bounds.
    unsafe {{ mem_write_u64(state_ptr, 9, fut.op_handle); }}
    if inited == 0 {{
        // SAFETY: Test reads an initialized `u64` slot within bounds.
        let started_atom = unsafe {{ mem_read_u64(state_ptr, 10) }};
        sync_atomic_store(started_atom, 1, ordering_release());
    }}
    if st == 1 {{
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(state_ptr, 1, fut.__result); }}
        return 1;
    }}
    if st == 2 {{
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(state_ptr, 1, -125); }}
        return 2;
    }}
    return 0;
}}

// State layout for TcpAcceptFuture cancel wrapper (6 x 8 = 48 bytes):
// [0] inited, [1] __result, [2] listen_fd, [3] op_handle, [4] started_atom, [5] gate_atom
fn poll_cancel_tcp_accept(state_ptr: u64, waker: u64) -> i64 {{
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let inited = unsafe {{ mem_read_i64(state_ptr, 0) }};
    let mut fut = TcpAcceptFuture {{
        // SAFETY: Test reads an initialized `i64` slot within bounds.
        listen_fd: unsafe {{ mem_read_i64(state_ptr, 2) }},
        // SAFETY: Test reads an initialized `u64` slot within bounds.
        op_handle: unsafe {{ mem_read_u64(state_ptr, 3) }},
        __result: TcpStream {{ fd: -1, err: 0 }},
    }};
    if inited == 0 {{
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(state_ptr, 0, 1); }}
    }}
    let st = __poll_TcpAcceptFuture(&mut fut, waker);
    // SAFETY: Test writes a `u64` slot within bounds.
    unsafe {{ mem_write_u64(state_ptr, 3, fut.op_handle); }}
    if inited == 0 {{
        // SAFETY: Test reads an initialized `u64` slot within bounds.
        let started_atom = unsafe {{ mem_read_u64(state_ptr, 4) }};
        sync_atomic_store(started_atom, 1, ordering_release());
    }}
    if st == 1 {{
        if fut.__result.fd >= 0 {{
            let mut s = fut.__result;
            tcp_stream_close(&mut s);
        }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(state_ptr, 1, 1); }}
        return 1;
    }}
    if st == 2 {{
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(state_ptr, 1, -125); }}
        return 2;
    }}
    return 0;
}}

// State layout for TcpConnectFuture cancel wrapper (5 x 8 = 40 bytes):
// [0] inited, [1] __result, [2] port, [3] op_handle, [4] started_atom
fn poll_cancel_tcp_connect(state_ptr: u64, waker: u64) -> i64 {{
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let inited = unsafe {{ mem_read_i64(state_ptr, 0) }};
    let mut fut = TcpConnectFuture {{
        host_ptr: 0 as u64,
        host_len: 0,
        // SAFETY: Test reads an initialized `i64` slot within bounds.
        port: unsafe {{ mem_read_i64(state_ptr, 2) }},
        is_loopback: true,
        // SAFETY: Test reads an initialized `u64` slot within bounds.
        op_handle: unsafe {{ mem_read_u64(state_ptr, 3) }},
        __result: TcpStream {{ fd: -1, err: 0 }},
    }};
    if inited == 0 {{
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(state_ptr, 0, 1); }}
    }}
    let st = __poll_TcpConnectFuture(&mut fut, waker);
    // SAFETY: Test writes a `u64` slot within bounds.
    unsafe {{ mem_write_u64(state_ptr, 3, fut.op_handle); }}
    if inited == 0 {{
        // SAFETY: Test reads an initialized `u64` slot within bounds.
        let started_atom = unsafe {{ mem_read_u64(state_ptr, 4) }};
        sync_atomic_store(started_atom, 1, ordering_release());
    }}
    if st == 1 {{
        if fut.__result.fd >= 0 {{
            let mut s = fut.__result;
            tcp_stream_close(&mut s);
        }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(state_ptr, 1, 1); }}
        return 1;
    }}
    if st == 2 {{
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(state_ptr, 1, -125); }}
        return 2;
    }}
    return 0;
}}

fn main() -> i64 {{
    let rp_ptr = cstr_ptr_u64("{read_path}");
    let rp_len = cstr_len("{read_path}");
    let wp_ptr = cstr_ptr_u64("{write_path}");
    let wp_len = cstr_len("{write_path}");

    // Prepare a 1 MiB source file and a 1 MiB write buffer (kept alive until after executor_destroy)
    let buf_sz = 1048576;
    // SAFETY: Test allocates an owned buffer.
    let wbuf = unsafe {{ mem_alloc(buf_sz, 8) }};
    let mut k = 0;
    while k < 1024 {{
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(wbuf, k, k + 17); }}
        k += 1;
    }}
    let init_w = fs_write_file(rp_ptr, rp_len, wbuf, buf_sz);
    if init_w != 0 {{
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(wbuf, buf_sz, 8); }}
        return 1;
    }}

    // Record baseline FD number to detect FD leaks
    let mut probe0 = tcp_listen_loopback(0);
    if !tcp_listener_is_ok(&probe0) {{
        fs_remove(rp_ptr, rp_len);
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(wbuf, buf_sz, 8); }}
        return 2;
    }}
    let fd_before = probe0.fd;
    tcp_listener_close(&mut probe0);

    let exec = executor_new(2);

    // 1. Cancel in-flight async file reads (20 iterations)
    let mut i = 0;
    while i < 20 {{
        let started = atomic_new(0);
        let tok = cancel_token_new();
        // SAFETY: Test allocates an owned buffer.
        let st_mem = unsafe {{ mem_alloc(88, 8) }};
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(st_mem, 0, 0); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(st_mem, 1, 0); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(st_mem, 2, rp_ptr); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(st_mem, 3, rp_len); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(st_mem, 4, -1); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(st_mem, 5, 0 as u64); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(st_mem, 6, 0); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(st_mem, 7, 0); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(st_mem, 8, 0); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(st_mem, 9, 0 as u64); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(st_mem, 10, atomic_raw(&started)); }}

        let fut = future_from_raw(fn_addr(poll_cancel_file_read), st_mem, 88);
        let h = executor_spawn_future(&exec, fut, &tok);
        let mut spins = 0;
        while sync_atomic_load(atomic_raw(&started), ordering_acquire()) == 0 && spins < 100000 {{
            sync_thread_yield();
            spins += 1;
        }}
        cancel_token_cancel(&tok);
        task_cancel(&h);
        let _ = task_join(&h);
        task_handle_free(h);
        cancel_token_free(tok);
        atomic_free(started);
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(st_mem, 88, 8); }}
        i += 1;
    }}

    // 2. Cancel in-flight async file writes (20 iterations)
    i = 0;
    while i < 20 {{
        let started = atomic_new(0);
        let tok = cancel_token_new();
        // SAFETY: Test allocates an owned buffer.
        let st_mem = unsafe {{ mem_alloc(88, 8) }};
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(st_mem, 0, 0); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(st_mem, 1, 0); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(st_mem, 2, wp_ptr); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(st_mem, 3, wp_len); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(st_mem, 4, -1); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(st_mem, 5, wbuf); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(st_mem, 6, buf_sz); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(st_mem, 7, 0); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(st_mem, 8, 0); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(st_mem, 9, 0 as u64); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(st_mem, 10, atomic_raw(&started)); }}

        let fut = future_from_raw(fn_addr(poll_cancel_file_write), st_mem, 88);
        let h = executor_spawn_future(&exec, fut, &tok);
        let mut spins = 0;
        while sync_atomic_load(atomic_raw(&started), ordering_acquire()) == 0 && spins < 100000 {{
            sync_thread_yield();
            spins += 1;
        }}
        cancel_token_cancel(&tok);
        task_cancel(&h);
        let _ = task_join(&h);
        task_handle_free(h);
        cancel_token_free(tok);
        atomic_free(started);
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(st_mem, 88, 8); }}
        i += 1;
    }}

    // 3. Cancel in-flight async TCP accepts (24 iterations: half idle-pending, half racing with a real client)
    let mut listener = tcp_listen_loopback(0);
    if !tcp_listener_is_ok(&listener) {{
        executor_destroy(exec);
        fs_remove(rp_ptr, rp_len);
        fs_remove(wp_ptr, wp_len);
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(wbuf, buf_sz, 8); }}
        return 3;
    }}
    let lport = tcp_listener_port(&listener);
    i = 0;
    while i < 24 {{
        let started = atomic_new(0);
        let tok = cancel_token_new();
        // SAFETY: Test allocates an owned buffer.
        let st_mem = unsafe {{ mem_alloc(48, 8) }};
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(st_mem, 0, 0); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(st_mem, 1, 0); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(st_mem, 2, listener.fd); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(st_mem, 3, 0 as u64); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(st_mem, 4, atomic_raw(&started)); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(st_mem, 5, 0 as u64); }}

        let fut = future_from_raw(fn_addr(poll_cancel_tcp_accept), st_mem, 48);
        let h = executor_spawn_future(&exec, fut, &tok);
        let mut spins = 0;
        while sync_atomic_load(atomic_raw(&started), ordering_acquire()) == 0 && spins < 100000 {{
            sync_thread_yield();
            spins += 1;
        }}
        if (i % 2) == 1 {{
            // Connect a client so accept may transition to READY right as cancellation hits
            let mut client = tcp_connect_loopback(lport);
            cancel_token_cancel(&tok);
            task_cancel(&h);
            let _ = task_join(&h);
            tcp_stream_close(&mut client);
        }} else {{
            cancel_token_cancel(&tok);
            task_cancel(&h);
            let _ = task_join(&h);
        }}
        task_handle_free(h);
        cancel_token_free(tok);
        atomic_free(started);
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(st_mem, 48, 8); }}
        i += 1;
    }}

    // 4. Cancel in-flight async TCP connects (24 iterations)
    i = 0;
    while i < 24 {{
        let started = atomic_new(0);
        let tok = cancel_token_new();
        // SAFETY: Test allocates an owned buffer.
        let st_mem = unsafe {{ mem_alloc(40, 8) }};
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(st_mem, 0, 0); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(st_mem, 1, 0); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(st_mem, 2, lport); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(st_mem, 3, 0 as u64); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(st_mem, 4, atomic_raw(&started)); }}

        let fut = future_from_raw(fn_addr(poll_cancel_tcp_connect), st_mem, 40);
        let h = executor_spawn_future(&exec, fut, &tok);
        let mut spins = 0;
        while sync_atomic_load(atomic_raw(&started), ordering_acquire()) == 0 && spins < 100000 {{
            sync_thread_yield();
            spins += 1;
        }}
        cancel_token_cancel(&tok);
        task_cancel(&h);
        let _ = task_join(&h);
        task_handle_free(h);
        cancel_token_free(tok);
        atomic_free(started);
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(st_mem, 40, 8); }}
        i += 1;
    }}

    tcp_listener_close(&mut listener);
    executor_destroy(exec);
    fs_remove(rp_ptr, rp_len);
    fs_remove(wp_ptr, wp_len);
    // SAFETY: Test frees an allocated buffer with matching layout.
    unsafe {{ mem_dealloc(wbuf, buf_sz, 8); }}

    // Verify no open FD leaks accumulated across 88 cancelled I/O operations
    let mut probe1 = tcp_listen_loopback(0);
    if !tcp_listener_is_ok(&probe1) {{
        return 4;
    }}
    let fd_after = probe1.fd;
    tcp_listener_close(&mut probe1);
    if fd_after > fd_before + 8 {{
        println_i64(fd_before);
        println_i64(fd_after);
        return 5;
    }}

    println_i64(0);
    return 0;
}}
"#
    );

    let (code_u, stdout_u, stderr_u) =
        run_ichor_inline_asan_lsan("cancel_async_io_uring", &src, &[]);
    assert_eq!(
        code_u, 0,
        "cancel_async_io (io_uring) failed (code={}, stdout={}, stderr={})",
        code_u, stdout_u, stderr_u
    );
    assert_eq!(stdout_u.trim(), "0");

    let (code_e, stdout_e, stderr_e) = run_ichor_inline_asan_lsan(
        "cancel_async_io_fallback",
        &src,
        &[("ICHOR_DISABLE_IO_URING", "1")],
    );
    assert_eq!(
        code_e, 0,
        "cancel_async_io (ICHOR_DISABLE_IO_URING=1) failed (code={}, stdout={}, stderr={})",
        code_e, stdout_e, stderr_e
    );
    assert_eq!(stdout_e.trim(), "0");
}

#[test]
fn test_reactor_shutdown_releases_inflight_io_uring_ops_zero_leaks() {
    // Verify that shutting down the executor while io_uring / epoll operations
    // (including retained wakers) are still in-flight releases all tracked ops
    // and waker references with zero LeakSanitizer leaks.
    let src = r#"
import std::net::tcp;
import std::sync::atomic;
import std::sync::thread;
import std::tasks::cancel;
import std::tasks::executor;
import std::tasks::future;

// Poll future that submits a real TCP accept into the worker reactor with a
// retained waker, records the op handle, and completes immediately so
// active_tasks reaches 0 while the accept SQE remains in flight on the reactor.
// Layout: [0] listen_fd, [1] __result, [2] op_handle
fn poll_submit_and_leave_inflight(state_ptr: u64, waker: u64) -> i64 {
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let lfd = unsafe {{ mem_read_i64(state_ptr, 0) }};
    let op = task_rt_io_tcp_accept_start(lfd, waker);
    // SAFETY: Test writes a `u64` slot within bounds.
    unsafe {{ mem_write_u64(state_ptr, 2, op); }}
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe {{ mem_write_i64(state_ptr, 1, 1); }}
    return 1;
}

fn main() -> i64 {
    let mut listener = tcp_listen_loopback(0);
    if !tcp_listener_is_ok(&listener) {
        return 1;
    }

    let exec = executor_new(1);
    let tok = cancel_token_new();
    // SAFETY: Test allocates an owned buffer.
    let st_mem = unsafe {{ mem_alloc(24, 8) }};
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe {{ mem_write_i64(st_mem, 0, listener.fd); }}
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe {{ mem_write_i64(st_mem, 1, 0); }}
    // SAFETY: Test writes a `u64` slot within bounds.
    unsafe {{ mem_write_u64(st_mem, 2, 0 as u64); }}

    let fut = future_from_raw(fn_addr(poll_submit_and_leave_inflight), st_mem, 24);
    let h = executor_spawn_future(&exec, fut, &tok);
    let _ = task_join(&h);
    task_handle_free(h);
    cancel_token_free(tok);

    // Give the worker reactor time to park with the accept SQE in flight on io_uring / epoll.
    sleep_ns(2000000);

    // Shut down the executor while the accept SQE and its retained waker are still in flight.
    // ichor_reactor_destroy must close ring_fd and release the tracked op's reactor reference.
    // SAFETY: Test reads an initialized `u64` slot within bounds.
    let op_h = unsafe {{ mem_read_u64(st_mem, 2) }};
    executor_destroy(exec);
    if op_h != (0 as u64) {
        task_rt_io_op_destroy(op_h);
    }
    // SAFETY: Test frees an allocated buffer with matching layout.
    unsafe {{ mem_dealloc(st_mem, 24, 8); }}
    tcp_listener_close(&mut listener);

    println_i64(0);
    return 0;
}
"#;

    let (code_u, stdout_u, stderr_u) =
        run_ichor_inline_asan_lsan("reactor_shutdown_uring", src, &[]);
    assert_eq!(
        code_u, 0,
        "reactor_shutdown (io_uring) failed (code={}, stdout={}, stderr={})",
        code_u, stdout_u, stderr_u
    );
    assert_eq!(stdout_u.trim(), "0");

    let (code_e, stdout_e, stderr_e) = run_ichor_inline_asan_lsan(
        "reactor_shutdown_fallback",
        src,
        &[("ICHOR_DISABLE_IO_URING", "1")],
    );
    assert_eq!(
        code_e, 0,
        "reactor_shutdown (ICHOR_DISABLE_IO_URING=1) failed (code={}, stdout={}, stderr={})",
        code_e, stdout_e, stderr_e
    );
    assert_eq!(stdout_e.trim(), "0");
}

fn run_ichor_source_with_env(
    name: &str,
    src: &str,
    envs: &[(&str, &str)],
) -> (i32, String, String) {
    let root = workspace_root();
    let id = IO_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_src = std::env::temp_dir().join(format!(
        "ichor_io_src_{}_{}_{}.ichor",
        name,
        std::process::id(),
        id
    ));
    let bin = std::env::temp_dir().join(format!(
        "ichor_io_bin_{}_{}_{}",
        name,
        std::process::id(),
        id
    ));
    std::fs::write(&tmp_src, src).expect("write temp ichor source");
    std::env::set_var("ICHOR_STD_PATH", root.join("std"));

    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 2,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        sanitizer: SanitizerMode::AddressAndUndefined,
        ..CompileOptions::default()
    };

    let compiled = match compile_file(&tmp_src, &opts) {
        Ok(res) => res,
        Err(diags) => {
            let _ = std::fs::remove_file(&tmp_src);
            panic!(
                "failed to compile `{}` under ASan+UBSan:\n{}",
                name,
                render_diagnostics(name, src, &diags)
            );
        }
    };
    let _ = std::fs::remove_file(&tmp_src);
    assert_eq!(
        compiled.backend_used,
        Some(Backend::C),
        "sanitizer builds must route `{}` through Backend::C",
        name
    );

    let mut cmd = Command::new(&bin);
    cmd.env("ASAN_OPTIONS", "detect_leaks=1:abort_on_error=1:symbolize=1")
        .env("UBSAN_OPTIONS", "print_stacktrace=1:halt_on_error=1");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let output = cmd
        .output_retry()
        .expect("failed to run compiled async cancellation test binary");
    let _ = std::fs::remove_file(&bin);

    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        !stderr.contains("AddressSanitizer")
            && !stderr.contains("LeakSanitizer")
            && !stderr.contains("runtime error:"),
        "sanitizer error in `{}`:\n{}",
        name,
        stderr
    );
    (code, stdout, stderr)
}

const ASYNC_IO_CANCEL_REGRESSION_SRC: &str = r#"
import std::mem;
import std::sys::ffi;
import std::fs::file;
import std::fs::async_file;
import std::net::tcp;
import std::tasks::cancel;
import std::tasks::executor;

fn probe_lowest_fd() -> i64 {
    let p_ptr = cstr_ptr_u64("/dev/null");
    let p_len = cstr_len("/dev/null");
    // SAFETY: Valid constant path `/dev/null` for probing lowest free file descriptor.
    let fd = unsafe {{ ichor_rt_open(p_ptr, p_len, fs_open_rdonly(), 0) }};
    if fd >= 0 {
        // SAFETY: Closing descriptor opened immediately above.
        unsafe {{ ichor_rt_close(fd); }}
    }
    return fd;
}

fn cancel_file_read_worker(arg: u64) -> i64 {
    // SAFETY: Test reads an initialized `u64` slot within bounds.
    let path_ptr = unsafe {{ mem_read_u64(arg, 0) }};
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let path_len = unsafe {{ mem_read_i64(arg, 1) }};
    // SAFETY: Test reads an initialized `u64` slot within bounds.
    let tok_h = unsafe {{ mem_read_u64(arg, 2) }};

    let mut f = fs_read_file_async(path_ptr, path_len);
    let st1 = __poll_FileReadAllFuture(&mut f, 0 as u64);
    if st1 == 0 {
        task_rt_cancel_token_cancel(tok_h);
        let st2 = __poll_FileReadAllFuture(&mut f, 0 as u64);
        if st2 != 2 {
            return -10;
        }
        return 1;
    }
    if st1 == 1 {
        if f.__result.ptr != (0 as u64) {
            fs_free_file_bytes(f.__result);
        }
        return 2;
    }
    return -11;
}

fn cancel_file_write_worker(arg: u64) -> i64 {
    // SAFETY: Test reads an initialized `u64` slot within bounds.
    let path_ptr = unsafe {{ mem_read_u64(arg, 0) }};
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let path_len = unsafe {{ mem_read_i64(arg, 1) }};
    // SAFETY: Test reads an initialized `u64` slot within bounds.
    let wbuf = unsafe {{ mem_read_u64(arg, 2) }};
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let wlen = unsafe {{ mem_read_i64(arg, 3) }};
    // SAFETY: Test reads an initialized `u64` slot within bounds.
    let tok_h = unsafe {{ mem_read_u64(arg, 4) }};

    let mut f = fs_write_file_async(path_ptr, path_len, wbuf, wlen);
    let st1 = __poll_FileWriteAllFuture(&mut f, 0 as u64);
    if st1 == 0 {
        task_rt_cancel_token_cancel(tok_h);
        let st2 = __poll_FileWriteAllFuture(&mut f, 0 as u64);
        if st2 != 2 {
            return -20;
        }
        return 1;
    }
    if st1 == 1 {
        return 2;
    }
    return -21;
}

fn cancel_tcp_accept_pending_worker(arg: u64) -> i64 {
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let listen_fd = unsafe {{ mem_read_i64(arg, 0) }};
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let port = unsafe {{ mem_read_i64(arg, 1) }};
    // SAFETY: Test reads an initialized `u64` slot within bounds.
    let tok_h = unsafe {{ mem_read_u64(arg, 2) }};
    let l = TcpListener { fd: listen_fd, port: port, err: 0 };

    let mut f = tcp_accept_async(&l);
    let st1 = __poll_TcpAcceptFuture(&mut f, 0 as u64);
    if st1 != 0 {
        if f.__result.fd >= 0 {
            tcp_stream_close(&mut f.__result);
        }
        return -30;
    }
    task_rt_cancel_token_cancel(tok_h);
    let st2 = __poll_TcpAcceptFuture(&mut f, 0 as u64);
    if st2 != 2 {
        return -31;
    }
    return 1;
}

fn start_tcp_accept_op_worker(arg: u64) -> i64 {
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let listen_fd = unsafe {{ mem_read_i64(arg, 0) }};
    // SAFETY: Test reads an initialized `u64` slot within bounds.
    let out_op_slot = unsafe {{ mem_read_u64(arg, 1) }};
    let op = task_rt_io_tcp_accept_start(listen_fd, 0 as u64);
    // SAFETY: Test writes a `u64` slot within bounds.
    unsafe {{ mem_write_u64(out_op_slot, 0, op); }}
    return 1;
}

fn cancel_ready_tcp_accept_worker(arg: u64) -> i64 {
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let listen_fd = unsafe {{ mem_read_i64(arg, 0) }};
    // SAFETY: Test reads an initialized `u64` slot within bounds.
    let op_h = unsafe {{ mem_read_u64(arg, 1) }};
    // SAFETY: Test reads an initialized `u64` slot within bounds.
    let tok_h = unsafe {{ mem_read_u64(arg, 2) }};
    task_rt_cancel_token_cancel(tok_h);
    let mut f = TcpAcceptFuture {
        listen_fd: listen_fd,
        op_handle: op_h,
        __result: TcpStream { fd: -1, err: 0 },
    };
    let st = __poll_TcpAcceptFuture(&mut f, 0 as u64);
    if st != 2 {
        return -42;
    }
    return 1;
}

fn start_tcp_connect_op_worker(arg: u64) -> i64 {
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let port = unsafe {{ mem_read_i64(arg, 0) }};
    // SAFETY: Test reads an initialized `u64` slot within bounds.
    let out_op_slot = unsafe {{ mem_read_u64(arg, 1) }};
    let op = task_rt_io_tcp_connect_loopback_start(port, 0 as u64);
    // SAFETY: Test writes a `u64` slot within bounds.
    unsafe {{ mem_write_u64(out_op_slot, 0, op); }}
    return 1;
}

fn cancel_ready_tcp_connect_worker(arg: u64) -> i64 {
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let port = unsafe {{ mem_read_i64(arg, 0) }};
    // SAFETY: Test reads an initialized `u64` slot within bounds.
    let op_h = unsafe {{ mem_read_u64(arg, 1) }};
    // SAFETY: Test reads an initialized `u64` slot within bounds.
    let tok_h = unsafe {{ mem_read_u64(arg, 2) }};
    task_rt_cancel_token_cancel(tok_h);
    let mut f = TcpConnectFuture {
        host_ptr: 0 as u64,
        host_len: 0,
        port: port,
        is_loopback: true,
        op_handle: op_h,
        __result: TcpStream { fd: -1, err: 0 },
    };
    let st = __poll_TcpConnectFuture(&mut f, 0 as u64);
    if st != 2 {
        return -50;
    }
    return 1;
}

fn submit_inflight_accept_for_shutdown(arg: u64) -> i64 {
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let listen_fd = unsafe {{ mem_read_i64(arg, 0) }};
    // SAFETY: Test reads an initialized `u64` slot within bounds.
    let out_op_slot = unsafe {{ mem_read_u64(arg, 1) }};
    let op = task_rt_io_tcp_accept_start(listen_fd, 0 as u64);
    // SAFETY: Test writes a `u64` slot within bounds.
    unsafe {{ mem_write_u64(out_op_slot, 0, op); }}
    return 1;
}

fn main() {
    let path_ptr = cstr_ptr_u64("/tmp/ichor_async_cancel_test.bin");
    let path_len = cstr_len("/tmp/ichor_async_cancel_test.bin");
    let wpath_ptr = cstr_ptr_u64("/tmp/ichor_async_cancel_write_test.bin");
    let wpath_len = cstr_len("/tmp/ichor_async_cancel_write_test.bin");

    // Prepare a 256 KiB test payload file for async read/write cancellation tests.
    let buf_len = 262144;
    // SAFETY: Test allocates an owned buffer.
    let payload = unsafe {{ mem_alloc(buf_len, 8) }};
    let mut bi = 0;
    while bi < buf_len {
        // SAFETY: Test writes a byte within bounds.
        unsafe {{ mem_write_u8(payload, bi, 65); }}
        bi += 1;
    }
    let wrc = fs_write_file(path_ptr, path_len, payload, buf_len);
    if wrc != 0 {
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(payload, buf_len, 8); }}
        println_i64(-1);
        return;
    }

    let fd_before = probe_lowest_fd();
    let exec = executor_new(2);
    let mut listener = tcp_listen_loopback(0);
    if !tcp_listener_is_ok(&listener) {
        executor_destroy(exec);
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(payload, buf_len, 8); }}
        fs_remove(path_ptr, path_len);
        println_i64(-2);
        return;
    }
    let port = tcp_listener_port(&listener);

    // 1. Cancel in-flight async file reads (24 iterations)
    let mut i = 0;
    while i < 24 {
        let tok = cancel_token_new();
        // SAFETY: Test allocates an owned buffer.
        let arg = unsafe {{ mem_alloc(3 * 8, 8) }};
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(arg, 0, path_ptr); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(arg, 1, path_len); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(arg, 2, tok.handle); }}
        let h = executor_spawn_with_cancel(&exec, fn_addr(cancel_file_read_worker), arg, &tok);
        let rc = task_join(&h);
        task_handle_free(h);
        cancel_token_free(tok);
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(arg, 3 * 8, 8); }}
        if rc < 0 {
            tcp_listener_close(&mut listener);
            executor_destroy(exec);
            // SAFETY: Test frees an allocated buffer with matching layout.
            unsafe {{ mem_dealloc(payload, buf_len, 8); }}
            fs_remove(path_ptr, path_len);
            println_i64(rc);
            return;
        }
        i += 1;
    }

    // 2. Cancel in-flight async file writes (24 iterations)
    i = 0;
    while i < 24 {
        let tok = cancel_token_new();
        // SAFETY: Test allocates an owned buffer.
        let arg = unsafe {{ mem_alloc(5 * 8, 8) }};
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(arg, 0, wpath_ptr); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(arg, 1, wpath_len); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(arg, 2, payload); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(arg, 3, buf_len); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(arg, 4, tok.handle); }}
        let h = executor_spawn_with_cancel(&exec, fn_addr(cancel_file_write_worker), arg, &tok);
        let rc = task_join(&h);
        task_handle_free(h);
        cancel_token_free(tok);
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(arg, 5 * 8, 8); }}
        if rc < 0 {
            tcp_listener_close(&mut listener);
            executor_destroy(exec);
            // SAFETY: Test frees an allocated buffer with matching layout.
            unsafe {{ mem_dealloc(payload, buf_len, 8); }}
            fs_remove(path_ptr, path_len);
            fs_remove(wpath_ptr, wpath_len);
            println_i64(rc);
            return;
        }
        i += 1;
    }

    // 3a. Cancel pending async TCP accepts (24 iterations)
    i = 0;
    while i < 24 {
        let tok = cancel_token_new();
        // SAFETY: Test allocates an owned buffer.
        let arg = unsafe {{ mem_alloc(3 * 8, 8) }};
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(arg, 0, listener.fd); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(arg, 1, port); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(arg, 2, tok.handle); }}
        let h = executor_spawn_with_cancel(&exec, fn_addr(cancel_tcp_accept_pending_worker), arg, &tok);
        let rc = task_join(&h);
        task_handle_free(h);
        cancel_token_free(tok);
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(arg, 3 * 8, 8); }}
        if rc < 0 {
            tcp_listener_close(&mut listener);
            executor_destroy(exec);
            // SAFETY: Test frees an allocated buffer with matching layout.
            unsafe {{ mem_dealloc(payload, buf_len, 8); }}
            fs_remove(path_ptr, path_len);
            fs_remove(wpath_ptr, wpath_len);
            println_i64(rc);
            return;
        }
        i += 1;
    }

    // 3b. Cancel ready-before-cancel async TCP accepts (16 iterations)
    i = 0;
    while i < 16 {
        // SAFETY: Test allocates an owned buffer.
        let op_slot = unsafe {{ mem_alloc(8, 8) }};
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(op_slot, 0, 0 as u64); }}
        // SAFETY: Test allocates an owned buffer.
        let sarg = unsafe {{ mem_alloc(2 * 8, 8) }};
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(sarg, 0, listener.fd); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(sarg, 1, op_slot); }}
        let sh = executor_spawn(&exec, fn_addr(start_tcp_accept_op_worker), sarg);
        let _ = task_join(&sh);
        task_handle_free(sh);
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(sarg, 2 * 8, 8); }}
        // SAFETY: Test reads an initialized `u64` slot within bounds.
        let op_h = unsafe {{ mem_read_u64(op_slot, 0) }};
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(op_slot, 8, 8); }}

        let mut cli = tcp_connect_loopback(port);
        let mut spins = 0;
        while task_rt_io_op_poll(op_h, 0 as u64) == 0 && spins < 5000 {
            sync_sleep_ns(100000);
            spins += 1;
        }

        let tok = cancel_token_new();
        // SAFETY: Test allocates an owned buffer.
        let arg = unsafe {{ mem_alloc(3 * 8, 8) }};
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(arg, 0, listener.fd); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(arg, 1, op_h); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(arg, 2, tok.handle); }}
        let h = executor_spawn_with_cancel(&exec, fn_addr(cancel_ready_tcp_accept_worker), arg, &tok);
        let rc = task_join(&h);
        task_handle_free(h);
        cancel_token_free(tok);
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(arg, 3 * 8, 8); }}
        tcp_stream_close(&mut cli);
        if rc < 0 {
            tcp_listener_close(&mut listener);
            executor_destroy(exec);
            // SAFETY: Test frees an allocated buffer with matching layout.
            unsafe {{ mem_dealloc(payload, buf_len, 8); }}
            fs_remove(path_ptr, path_len);
            fs_remove(wpath_ptr, wpath_len);
            println_i64(rc);
            return;
        }
        i += 1;
    }

    // 4. Cancel async TCP connects (16 iterations) and drain accepted server sockets
    i = 0;
    while i < 16 {
        // SAFETY: Test allocates an owned buffer.
        let op_slot = unsafe {{ mem_alloc(8, 8) }};
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(op_slot, 0, 0 as u64); }}
        // SAFETY: Test allocates an owned buffer.
        let sarg = unsafe {{ mem_alloc(2 * 8, 8) }};
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(sarg, 0, port); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(sarg, 1, op_slot); }}
        let sh = executor_spawn(&exec, fn_addr(start_tcp_connect_op_worker), sarg);
        let _ = task_join(&sh);
        task_handle_free(sh);
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(sarg, 2 * 8, 8); }}
        // SAFETY: Test reads an initialized `u64` slot within bounds.
        let op_h = unsafe {{ mem_read_u64(op_slot, 0) }};
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(op_slot, 8, 8); }}

        let mut spins = 0;
        while task_rt_io_op_poll(op_h, 0 as u64) == 0 && spins < 5000 {
            sync_sleep_ns(100000);
            spins += 1;
        }

        let tok = cancel_token_new();
        // SAFETY: Test allocates an owned buffer.
        let arg = unsafe {{ mem_alloc(3 * 8, 8) }};
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(arg, 0, port); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(arg, 1, op_h); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(arg, 2, tok.handle); }}
        let h = executor_spawn_with_cancel(&exec, fn_addr(cancel_ready_tcp_connect_worker), arg, &tok);
        let rc = task_join(&h);
        task_handle_free(h);
        cancel_token_free(tok);
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(arg, 3 * 8, 8); }}
        let mut srv_s = tcp_accept(&listener);
        if tcp_stream_is_ok(&srv_s) {
            tcp_stream_close(&mut srv_s);
        }
        if rc < 0 {
            tcp_listener_close(&mut listener);
            executor_destroy(exec);
            // SAFETY: Test frees an allocated buffer with matching layout.
            unsafe {{ mem_dealloc(payload, buf_len, 8); }}
            fs_remove(path_ptr, path_len);
            fs_remove(wpath_ptr, wpath_len);
            println_i64(rc);
            return;
        }
        i += 1;
    }

    // 5. Leave an in-flight io_uring/epoll accept op active across executor_destroy to verify zero leaks on shutdown
    // SAFETY: Test allocates an owned buffer.
    let op_slot = unsafe {{ mem_alloc(8, 8) }};
    // SAFETY: Test writes a `u64` slot within bounds.
    unsafe {{ mem_write_u64(op_slot, 0, 0 as u64); }}
    // SAFETY: Test allocates an owned buffer.
    let sarg = unsafe {{ mem_alloc(2 * 8, 8) }};
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe {{ mem_write_i64(sarg, 0, listener.fd); }}
    // SAFETY: Test writes a `u64` slot within bounds.
    unsafe {{ mem_write_u64(sarg, 1, op_slot); }}
    let sh = executor_spawn(&exec, fn_addr(submit_inflight_accept_for_shutdown), sarg);
    let _ = task_join(&sh);
    task_handle_free(sh);
    // SAFETY: Test frees an allocated buffer with matching layout.
    unsafe {{ mem_dealloc(sarg, 2 * 8, 8); }}
    // SAFETY: Test reads an initialized `u64` slot within bounds.
    let inflight_op = unsafe {{ mem_read_u64(op_slot, 0) }};
    // SAFETY: Test frees an allocated buffer with matching layout.
    unsafe {{ mem_dealloc(op_slot, 8, 8); }}

    // Destroy executor while `inflight_op` is still tracked in io_uring/epoll.
    executor_destroy(exec);
    if inflight_op != (0 as u64) {
        task_rt_io_op_destroy(inflight_op);
    }
    tcp_listener_close(&mut listener);
    // SAFETY: Test frees an allocated buffer with matching layout.
    unsafe {{ mem_dealloc(payload, buf_len, 8); }}
    fs_remove(path_ptr, path_len);
    fs_remove(wpath_ptr, wpath_len);

    // Verify no file descriptors or sockets were leaked.
    let fd_after = probe_lowest_fd();
    if fd_after > fd_before {
        println_i64(-(1000 + (fd_after - fd_before)));
        return;
    }
    println_i64(0);
}
"#;

#[test]
fn test_async_io_cancel_and_reactor_shutdown_uring_asan_lsan() {
    let (code, stdout, stderr) = run_ichor_source_with_env(
        "async_io_cancel_uring",
        ASYNC_IO_CANCEL_REGRESSION_SRC,
        &[],
    );
    assert_eq!(
        code, 0,
        "async_io_cancel_uring failed (code={}, stdout={}, stderr={})",
        code, stdout, stderr
    );
    assert_eq!(
        stdout.trim(),
        "0",
        "expected 0 from async_io_cancel_uring, got stdout=`{}` stderr=`{}`",
        stdout,
        stderr
    );
}

#[test]
fn test_async_io_cancel_and_reactor_shutdown_fallback_asan_lsan() {
    let (code, stdout, stderr) = run_ichor_source_with_env(
        "async_io_cancel_fallback",
        ASYNC_IO_CANCEL_REGRESSION_SRC,
        &[("ICHOR_DISABLE_IO_URING", "1")],
    );
    assert_eq!(
        code, 0,
        "async_io_cancel_fallback failed (code={}, stdout={}, stderr={})",
        code, stdout, stderr
    );
    assert_eq!(
        stdout.trim(),
        "0",
        "expected 0 from async_io_cancel_fallback, got stdout=`{}` stderr=`{}`",
        stdout,
        stderr
    );
}

const REACTOR_BATCHING_AND_OVERHEAD_REGRESSION_SRC: &str = r#"
import std::mem;
import std::bytes::slice;
import std::fs::file;
import std::fs::async_file;
import std::net::tcp;
import std::tasks::executor;
import std::tasks::future;
import std::tasks::cancel;

// 1. Burst of async file write + read (exercises batched local SQEs, offloaded open/fstat,
//    worker-local op free list, and task_rt_io_op_result without per-completion mem_alloc).
fn file_roundtrip_task(arg: u64) -> i64 {
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let idx = unsafe {{ mem_read_i64(arg, 0) }};
    // SAFETY: Test reads an initialized `u64` slot within bounds.
    let path_ptr = unsafe {{ mem_read_u64(arg, 1) }};
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let path_len = unsafe {{ mem_read_i64(arg, 2) }};
    // SAFETY: Test allocates an owned buffer.
    let payload = unsafe {{ mem_alloc(128, 8) }};
    let mut i = 0;
    while i < 128 {
        // SAFETY: Test writes a byte within bounds.
        unsafe {{ mem_write_u8(payload, i, ((idx * 13 + i) & 255) as i64); }}
        i += 1;
    }

    let mut wf = fs_write_file_async(path_ptr, path_len, payload, 128);
    let mut wres = -1;
    while true {
        let st = __poll_FileWriteAllFuture(&mut wf, 0 as u64);
        if st == 1 {
            wres = wf.__result;
            break;
        }
        if st == 2 {
            // SAFETY: Test frees an allocated buffer with matching layout.
            unsafe {{ mem_dealloc(payload, 128, 8); }}
            return -10;
        }
        task_rt_yield_now();
    }
    if wres != 0 {
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(payload, 128, 8); }}
        return -11;
    }

    let mut rf = fs_read_file_async(path_ptr, path_len);
    let mut ok = 0;
    while true {
        let st = __poll_FileReadAllFuture(&mut rf, 0 as u64);
        if st == 1 {
            if rf.__result.err != 0 || rf.__result.len != 128 {
                if rf.__result.ptr != (0 as u64) {
                    fs_free_file_bytes(rf.__result);
                }
                // SAFETY: Test frees an allocated buffer with matching layout.
                unsafe {{ mem_dealloc(payload, 128, 8); }}
                return -12;
            }
            let mut j = 0;
            while j < 128 {
                // SAFETY: Test reads an initialized byte within bounds.
                let got = unsafe {{ mem_read_u8(rf.__result.ptr, j) }};
                let exp = ((idx * 13 + j) & 255);
                if got != exp {
                    fs_free_file_bytes(rf.__result);
                    // SAFETY: Test frees an allocated buffer with matching layout.
                    unsafe {{ mem_dealloc(payload, 128, 8); }}
                    return -13;
                }
                j += 1;
            }
            fs_free_file_bytes(rf.__result);
            ok = 1;
            break;
        }
        if st == 2 {
            // SAFETY: Test frees an allocated buffer with matching layout.
            unsafe {{ mem_dealloc(payload, 128, 8); }}
            return -14;
        }
        task_rt_yield_now();
    }
    // SAFETY: Test frees an allocated buffer with matching layout.
    unsafe {{ mem_dealloc(payload, 128, 8); }}
    return ok;
}

// 2. Async TCP connect by hostname ("localhost") + accept + read/write across repeated
//    open/close cycles to exercise offloaded getaddrinfo and epoll fd reuse after close(2).
fn tcp_client_task(arg: u64) -> i64 {
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let port = unsafe {{ mem_read_i64(arg, 0) }};
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let rounds = unsafe {{ mem_read_i64(arg, 1) }};
    let host_ptr = cstr_ptr_u64("localhost");
    let host_len = cstr_len("localhost");
    let host_slice = Slice { ptr: host_ptr, len: host_len };
    // SAFETY: Test allocates an owned buffer.
    let wbuf = unsafe {{ mem_alloc(32, 8) }};
    // SAFETY: Test allocates an owned buffer.
    let rbuf = unsafe {{ mem_alloc(32, 8) }};

    let mut r = 0;
    while r < rounds {
        let mut cf = tcp_connect_async(&host_slice, port);
        let mut stream = TcpStream { fd: -1, err: 1 };
        while true {
            let st = __poll_TcpConnectFuture(&mut cf, 0 as u64);
            if st == 1 {
                stream = cf.__result;
                break;
            }
            task_rt_yield_now();
        }
        if !tcp_stream_is_ok(&stream) {
            // SAFETY: Test frees an allocated buffer with matching layout.
            unsafe {{ mem_dealloc(wbuf, 32, 8); }}
            // SAFETY: Test frees an allocated buffer with matching layout.
            unsafe {{ mem_dealloc(rbuf, 32, 8); }}
            return -20;
        }

        // SAFETY: Test writes a byte within bounds.
        unsafe {{ mem_write_u8(wbuf, 0, (r + 1) & 255); }}
        // SAFETY: Test writes a byte within bounds.
        unsafe {{ mem_write_u8(wbuf, 1, 42); }}
        let mut wf = tcp_write_async(&stream, wbuf, 2);
        while true {
            let st = __poll_TcpWriteFuture(&mut wf, 0 as u64);
            if st == 1 {
                if wf.__result != 2 {
                    tcp_stream_close(&mut stream);
                    // SAFETY: Test frees an allocated buffer with matching layout.
                    unsafe {{ mem_dealloc(wbuf, 32, 8); }}
                    // SAFETY: Test frees an allocated buffer with matching layout.
                    unsafe {{ mem_dealloc(rbuf, 32, 8); }}
                    return -21;
                }
                break;
            }
            task_rt_yield_now();
        }

        let mut rf = tcp_read_async(&stream, rbuf, 2);
        while true {
            let st = __poll_TcpReadFuture(&mut rf, 0 as u64);
            if st == 1 {
                if rf.__result != 2 {
                    tcp_stream_close(&mut stream);
                    // SAFETY: Test frees an allocated buffer with matching layout.
                    unsafe {{ mem_dealloc(wbuf, 32, 8); }}
                    // SAFETY: Test frees an allocated buffer with matching layout.
                    unsafe {{ mem_dealloc(rbuf, 32, 8); }}
                    return -22;
                }
                break;
            }
            task_rt_yield_now();
        }
        // SAFETY: Test reads initialized bytes 0 and 1 from `rbuf`.
        if unsafe { mem_read_u8(rbuf, 0) } != ((r + 1) & 255) || unsafe { mem_read_u8(rbuf, 1) } != 99 {
            tcp_stream_close(&mut stream);
            // SAFETY: Test frees an allocated buffer with matching layout.
            unsafe {{ mem_dealloc(wbuf, 32, 8); }}
            // SAFETY: Test frees an allocated buffer with matching layout.
            unsafe {{ mem_dealloc(rbuf, 32, 8); }}
            return -23;
        }
        tcp_stream_close(&mut stream);
        r += 1;
    }

    // SAFETY: Test frees an allocated buffer with matching layout.
    unsafe {{ mem_dealloc(wbuf, 32, 8); }}
    // SAFETY: Test frees an allocated buffer with matching layout.
    unsafe {{ mem_dealloc(rbuf, 32, 8); }}
    return 1;
}

fn tcp_server_task(arg: u64) -> i64 {
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let listen_fd = unsafe {{ mem_read_i64(arg, 0) }};
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let port = unsafe {{ mem_read_i64(arg, 1) }};
    // SAFETY: Test reads an initialized `i64` slot within bounds.
    let rounds = unsafe {{ mem_read_i64(arg, 2) }};
    let listener = TcpListener { fd: listen_fd, port: port, err: 0 };
    // SAFETY: Test allocates an owned buffer.
    let buf = unsafe {{ mem_alloc(32, 8) }};

    let mut r = 0;
    while r < rounds {
        let mut af = tcp_accept_async(&listener);
        let mut conn = TcpStream { fd: -1, err: 1 };
        while true {
            let st = __poll_TcpAcceptFuture(&mut af, 0 as u64);
            if st == 1 {
                conn = af.__result;
                break;
            }
            task_rt_yield_now();
        }
        if !tcp_stream_is_ok(&conn) {
            // SAFETY: Test frees an allocated buffer with matching layout.
            unsafe {{ mem_dealloc(buf, 32, 8); }}
            return -30;
        }
        let mut rf = tcp_read_async(&conn, buf, 2);
        while true {
            let st = __poll_TcpReadFuture(&mut rf, 0 as u64);
            if st == 1 {
                if rf.__result != 2 {
                    tcp_stream_close(&mut conn);
                    // SAFETY: Test frees an allocated buffer with matching layout.
                    unsafe {{ mem_dealloc(buf, 32, 8); }}
                    return -31;
                }
                break;
            }
            task_rt_yield_now();
        }
        // SAFETY: Test writes a byte within bounds.
        unsafe {{ mem_write_u8(buf, 1, 99); }}
        let mut wf = tcp_write_async(&conn, buf, 2);
        while true {
            let st = __poll_TcpWriteFuture(&mut wf, 0 as u64);
            if st == 1 {
                if wf.__result != 2 {
                    tcp_stream_close(&mut conn);
                    // SAFETY: Test frees an allocated buffer with matching layout.
                    unsafe {{ mem_dealloc(buf, 32, 8); }}
                    return -32;
                }
                break;
            }
            task_rt_yield_now();
        }
        tcp_stream_close(&mut conn);
        r += 1;
    }

    // SAFETY: Test frees an allocated buffer with matching layout.
    unsafe {{ mem_dealloc(buf, 32, 8); }}
    return 1;
}

// 3. Timer min-heap ordering and cancellation test:
//    Submit out-of-order timers (40ms, 5ms [cancelled], 10ms, 25ms) and verify
//    10ms fires first, 25ms second, 40ms third, and cancelled 5ms returns cancelled.
fn timer_heap_task(_arg: u64) -> i64 {
    let t_slow = task_rt_io_timer_start(40000000, 0 as u64);
    let t_cancel = task_rt_io_timer_start(5000000, 0 as u64);
    let t_fast = task_rt_io_timer_start(10000000, 0 as u64);
    let t_mid = task_rt_io_timer_start(25000000, 0 as u64);

    task_rt_io_op_destroy(t_cancel);

    let mut fast_done = 0;
    let mut mid_done = 0;
    let mut slow_done = 0;
    let mut order_ok = 1;

    while slow_done == 0 || mid_done == 0 || fast_done == 0 {
        if fast_done == 0 && task_rt_io_op_poll(t_fast, 0 as u64) != 0 {
            fast_done = 1;
            let _ = task_rt_io_op_result(t_fast);
        }
        if mid_done == 0 && task_rt_io_op_poll(t_mid, 0 as u64) != 0 {
            if fast_done == 0 {
                order_ok = 0;
            }
            mid_done = 1;
            let _ = task_rt_io_op_result(t_mid);
        }
        if slow_done == 0 && task_rt_io_op_poll(t_slow, 0 as u64) != 0 {
            if fast_done == 0 || mid_done == 0 {
                order_ok = 0;
            }
            slow_done = 1;
            let _ = task_rt_io_op_result(t_slow);
        }
        task_rt_yield_now();
    }

    task_rt_io_op_destroy(t_fast);
    task_rt_io_op_destroy(t_mid);
    task_rt_io_op_destroy(t_slow);
    return order_ok;
}

fn main() {
    let exec = executor_new(2);

    // Burst of 16 async file roundtrips using unique paths.
    let p0 = "/tmp/ichor_batch_test_0.bin";
    let p1 = "/tmp/ichor_batch_test_1.bin";
    let p2 = "/tmp/ichor_batch_test_2.bin";
    let p3 = "/tmp/ichor_batch_test_3.bin";
    // SAFETY: Test allocates an owned buffer.
    let paths = unsafe {{ mem_alloc(4 * 2 * 8, 8) }};
    // SAFETY: Test writes a `u64` slot within bounds.
    unsafe {{ mem_write_u64(paths, 0, cstr_ptr_u64(p0)); }}
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe {{ mem_write_i64(paths, 1, cstr_len(p0)); }}
    // SAFETY: Test writes a `u64` slot within bounds.
    unsafe {{ mem_write_u64(paths, 2, cstr_ptr_u64(p1)); }}
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe {{ mem_write_i64(paths, 3, cstr_len(p1)); }}
    // SAFETY: Test writes a `u64` slot within bounds.
    unsafe {{ mem_write_u64(paths, 4, cstr_ptr_u64(p2)); }}
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe {{ mem_write_i64(paths, 5, cstr_len(p2)); }}
    // SAFETY: Test writes a `u64` slot within bounds.
    unsafe {{ mem_write_u64(paths, 6, cstr_ptr_u64(p3)); }}
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe {{ mem_write_i64(paths, 7, cstr_len(p3)); }}

    let mut round = 0;
    while round < 4 {
        // SAFETY: Test allocates an owned buffer.
        let a0 = unsafe {{ mem_alloc(3 * 8, 8) }};
        // SAFETY: Test allocates an owned buffer.
        let a1 = unsafe {{ mem_alloc(3 * 8, 8) }};
        // SAFETY: Test allocates an owned buffer.
        let a2 = unsafe {{ mem_alloc(3 * 8, 8) }};
        // SAFETY: Test allocates an owned buffer.
        let a3 = unsafe {{ mem_alloc(3 * 8, 8) }};
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(a0, 0, round * 4 + 0); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(a0, 1, mem_read_u64(paths, 0)); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(a0, 2, mem_read_i64(paths, 1)); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(a1, 0, round * 4 + 1); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(a1, 1, mem_read_u64(paths, 2)); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(a1, 2, mem_read_i64(paths, 3)); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(a2, 0, round * 4 + 2); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(a2, 1, mem_read_u64(paths, 4)); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(a2, 2, mem_read_i64(paths, 5)); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(a3, 0, round * 4 + 3); }}
        // SAFETY: Test writes a `u64` slot within bounds.
        unsafe {{ mem_write_u64(a3, 1, mem_read_u64(paths, 6)); }}
        // SAFETY: Test writes an `i64` slot within bounds.
        unsafe {{ mem_write_i64(a3, 2, mem_read_i64(paths, 7)); }}

        let h0 = executor_spawn(&exec, fn_addr(file_roundtrip_task), a0);
        let h1 = executor_spawn(&exec, fn_addr(file_roundtrip_task), a1);
        let h2 = executor_spawn(&exec, fn_addr(file_roundtrip_task), a2);
        let h3 = executor_spawn(&exec, fn_addr(file_roundtrip_task), a3);

        let r0 = task_join(&h0);
        let r1 = task_join(&h1);
        let r2 = task_join(&h2);
        let r3 = task_join(&h3);
        task_handle_free(h0);
        task_handle_free(h1);
        task_handle_free(h2);
        task_handle_free(h3);
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(a0, 3 * 8, 8); }}
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(a1, 3 * 8, 8); }}
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(a2, 3 * 8, 8); }}
        // SAFETY: Test frees an allocated buffer with matching layout.
        unsafe {{ mem_dealloc(a3, 3 * 8, 8); }}
        if r0 != 1 || r1 != 1 || r2 != 1 || r3 != 1 {
            executor_destroy(exec);
            // SAFETY: Test frees an allocated buffer with matching layout.
            unsafe {{ mem_dealloc(paths, 4 * 2 * 8, 8); }}
            println_i64(-100);
            return;
        }
        round += 1;
    }

    fs_remove(cstr_ptr_u64(p0), cstr_len(p0));
    fs_remove(cstr_ptr_u64(p1), cstr_len(p1));
    fs_remove(cstr_ptr_u64(p2), cstr_len(p2));
    fs_remove(cstr_ptr_u64(p3), cstr_len(p3));
    // SAFETY: Test frees an allocated buffer with matching layout.
    unsafe {{ mem_dealloc(paths, 4 * 2 * 8, 8); }}

    // TCP hostname connect ("localhost") + 8 accept/read/write/close rounds (fd reuse).
    let mut listener = tcp_listen_loopback(0);
    if !tcp_listener_is_ok(&listener) {
        executor_destroy(exec);
        println_i64(-200);
        return;
    }
    // SAFETY: Test allocates an owned buffer.
    let sarg = unsafe {{ mem_alloc(3 * 8, 8) }};
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe {{ mem_write_i64(sarg, 0, listener.fd); }}
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe {{ mem_write_i64(sarg, 1, listener.port); }}
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe {{ mem_write_i64(sarg, 2, 8); }}
    // SAFETY: Test allocates an owned buffer.
    let carg = unsafe {{ mem_alloc(2 * 8, 8) }};
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe {{ mem_write_i64(carg, 0, listener.port); }}
    // SAFETY: Test writes an `i64` slot within bounds.
    unsafe {{ mem_write_i64(carg, 1, 8); }}

    let sh = executor_spawn(&exec, fn_addr(tcp_server_task), sarg);
    let ch = executor_spawn(&exec, fn_addr(tcp_client_task), carg);
    let sr = task_join(&sh);
    let cr = task_join(&ch);
    task_handle_free(sh);
    task_handle_free(ch);
    // SAFETY: Test frees an allocated buffer with matching layout.
    unsafe {{ mem_dealloc(sarg, 3 * 8, 8); }}
    // SAFETY: Test frees an allocated buffer with matching layout.
    unsafe {{ mem_dealloc(carg, 2 * 8, 8); }}
    tcp_listener_close(&mut listener);
    if sr != 1 || cr != 1 {
        executor_destroy(exec);
        println_i64(-300);
        return;
    }

    // Timer min-heap ordering & cancellation.
    let th = executor_spawn(&exec, fn_addr(timer_heap_task), 0 as u64);
    let tr = task_join(&th);
    task_handle_free(th);
    executor_destroy(exec);
    if tr != 1 {
        println_i64(-400);
        return;
    }

    println_i64(0);
}
"#;

#[test]
fn test_reactor_batching_async_open_tcp_reuse_and_timer_heap_uring_and_fallback() {
    let (code_u, stdout_u, stderr_u) = run_ichor_source_with_env(
        "reactor_batching_uring",
        REACTOR_BATCHING_AND_OVERHEAD_REGRESSION_SRC,
        &[("ICHOR_REACTOR_BATCH_SIZE", "8")],
    );
    assert_eq!(
        code_u, 0,
        "reactor_batching_uring failed (code={}, stdout={}, stderr={})",
        code_u, stdout_u, stderr_u
    );
    assert_eq!(stdout_u.trim(), "0");

    let (code_e, stdout_e, stderr_e) = run_ichor_source_with_env(
        "reactor_batching_fallback",
        REACTOR_BATCHING_AND_OVERHEAD_REGRESSION_SRC,
        &[
            ("ICHOR_DISABLE_IO_URING", "1"),
            ("ICHOR_REACTOR_BATCH_SIZE", "8"),
        ],
    );
    assert_eq!(
        code_e, 0,
        "reactor_batching_fallback failed (code={}, stdout={}, stderr={})",
        code_e, stdout_e, stderr_e
    );
    assert_eq!(stdout_e.trim(), "0");
}

#[test]
fn test_no_per_op_fcntl_or_completion_slot_alloc_in_async_io_paths() {
    let root = workspace_root();
    let sync_rt = std::fs::read_to_string(
        root.join("runtime/ichor_sync_rt.c"),
    )
    .expect("read runtime/ichor_sync_rt.c");

    for fn_name in [
        "ichor_task_rt_io_tcp_accept_start",
        "ichor_task_rt_io_tcp_read_start",
        "ichor_task_rt_io_tcp_write_start",
    ] {
        let start = sync_rt
            .find(&format!("{}(", fn_name))
            .unwrap_or_else(|| panic!("missing {}", fn_name));
        let body_end = sync_rt[start..]
            .find("\n}\n")
            .unwrap_or_else(|| panic!("missing end of {}", fn_name));
        let fn_body = &sync_rt[start..start + body_end];
        assert!(
            !fn_body.contains("ichor_fd_set_nonblock"),
            "{} must not call ichor_fd_set_nonblock per operation",
            fn_name
        );
    }

    for rel in ["std/fs/async_file.ichor", "std/net/tcp.ichor"] {
        let src = std::fs::read_to_string(root.join(rel)).expect("read std async file");
        assert!(
            !src.contains("mem_alloc(8, 8)"),
            "{} must use task_rt_io_op_result instead of per-completion mem_alloc(8, 8)",
            rel
        );
    }
}

