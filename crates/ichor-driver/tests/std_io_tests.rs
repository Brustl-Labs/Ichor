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
    let fd = unsafe { ichor_rt_open(p_ptr, p_len, fs_open_rdonly(), 0) };
    if fd >= 0 {
        // SAFETY: Closing descriptor opened immediately above.
        unsafe { ichor_rt_close(fd); }
    }
    return fd;
}

fn cancel_file_read_worker(arg: u64) -> i64 {
    let path_ptr = mem_read_u64(arg, 0);
    let path_len = mem_read_i64(arg, 1);
    let tok_h = mem_read_u64(arg, 2);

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
    let path_ptr = mem_read_u64(arg, 0);
    let path_len = mem_read_i64(arg, 1);
    let wbuf = mem_read_u64(arg, 2);
    let wlen = mem_read_i64(arg, 3);
    let tok_h = mem_read_u64(arg, 4);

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
    let listen_fd = mem_read_i64(arg, 0);
    let port = mem_read_i64(arg, 1);
    let tok_h = mem_read_u64(arg, 2);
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
    let listen_fd = mem_read_i64(arg, 0);
    let out_op_slot = mem_read_u64(arg, 1);
    let op = task_rt_io_tcp_accept_start(listen_fd, 0 as u64);
    mem_write_u64(out_op_slot, 0, op);
    return 1;
}

fn cancel_ready_tcp_accept_worker(arg: u64) -> i64 {
    let listen_fd = mem_read_i64(arg, 0);
    let op_h = mem_read_u64(arg, 1);
    let tok_h = mem_read_u64(arg, 2);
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
    let port = mem_read_i64(arg, 0);
    let out_op_slot = mem_read_u64(arg, 1);
    let op = task_rt_io_tcp_connect_loopback_start(port, 0 as u64);
    mem_write_u64(out_op_slot, 0, op);
    return 1;
}

fn cancel_ready_tcp_connect_worker(arg: u64) -> i64 {
    let port = mem_read_i64(arg, 0);
    let op_h = mem_read_u64(arg, 1);
    let tok_h = mem_read_u64(arg, 2);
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
    let listen_fd = mem_read_i64(arg, 0);
    let out_op_slot = mem_read_u64(arg, 1);
    let op = task_rt_io_tcp_accept_start(listen_fd, 0 as u64);
    mem_write_u64(out_op_slot, 0, op);
    return 1;
}

fn main() {
    let path_ptr = cstr_ptr_u64("/tmp/ichor_async_cancel_test.bin");
    let path_len = cstr_len("/tmp/ichor_async_cancel_test.bin");
    let wpath_ptr = cstr_ptr_u64("/tmp/ichor_async_cancel_write_test.bin");
    let wpath_len = cstr_len("/tmp/ichor_async_cancel_write_test.bin");

    // Prepare a 256 KiB test payload file for async read/write cancellation tests.
    let buf_len = 262144;
    let payload = mem_alloc(buf_len, 8);
    let mut bi = 0;
    while bi < buf_len {
        mem_write_u8(payload, bi, 65);
        bi += 1;
    }
    let wrc = fs_write_file(path_ptr, path_len, payload, buf_len);
    if wrc != 0 {
        mem_dealloc(payload, buf_len, 8);
        println_i64(-1);
        return;
    }

    let fd_before = probe_lowest_fd();
    let exec = executor_new(2);
    let mut listener = tcp_listen_loopback(0);
    if !tcp_listener_is_ok(&listener) {
        executor_destroy(exec);
        mem_dealloc(payload, buf_len, 8);
        fs_remove(path_ptr, path_len);
        println_i64(-2);
        return;
    }
    let port = tcp_listener_port(&listener);

    // 1. Cancel in-flight async file reads (24 iterations)
    let mut i = 0;
    while i < 24 {
        let tok = cancel_token_new();
        let arg = mem_alloc(3 * 8, 8);
        mem_write_u64(arg, 0, path_ptr);
        mem_write_i64(arg, 1, path_len);
        mem_write_u64(arg, 2, tok.handle);
        let h = executor_spawn_with_cancel(&exec, fn_addr(cancel_file_read_worker), arg, &tok);
        let rc = task_join(&h);
        task_handle_free(h);
        cancel_token_free(tok);
        mem_dealloc(arg, 3 * 8, 8);
        if rc < 0 {
            tcp_listener_close(&mut listener);
            executor_destroy(exec);
            mem_dealloc(payload, buf_len, 8);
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
        let arg = mem_alloc(5 * 8, 8);
        mem_write_u64(arg, 0, wpath_ptr);
        mem_write_i64(arg, 1, wpath_len);
        mem_write_u64(arg, 2, payload);
        mem_write_i64(arg, 3, buf_len);
        mem_write_u64(arg, 4, tok.handle);
        let h = executor_spawn_with_cancel(&exec, fn_addr(cancel_file_write_worker), arg, &tok);
        let rc = task_join(&h);
        task_handle_free(h);
        cancel_token_free(tok);
        mem_dealloc(arg, 5 * 8, 8);
        if rc < 0 {
            tcp_listener_close(&mut listener);
            executor_destroy(exec);
            mem_dealloc(payload, buf_len, 8);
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
        let arg = mem_alloc(3 * 8, 8);
        mem_write_i64(arg, 0, listener.fd);
        mem_write_i64(arg, 1, port);
        mem_write_u64(arg, 2, tok.handle);
        let h = executor_spawn_with_cancel(&exec, fn_addr(cancel_tcp_accept_pending_worker), arg, &tok);
        let rc = task_join(&h);
        task_handle_free(h);
        cancel_token_free(tok);
        mem_dealloc(arg, 3 * 8, 8);
        if rc < 0 {
            tcp_listener_close(&mut listener);
            executor_destroy(exec);
            mem_dealloc(payload, buf_len, 8);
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
        let op_slot = mem_alloc(8, 8);
        mem_write_u64(op_slot, 0, 0 as u64);
        let sarg = mem_alloc(2 * 8, 8);
        mem_write_i64(sarg, 0, listener.fd);
        mem_write_u64(sarg, 1, op_slot);
        let sh = executor_spawn(&exec, fn_addr(start_tcp_accept_op_worker), sarg);
        let _ = task_join(&sh);
        task_handle_free(sh);
        mem_dealloc(sarg, 2 * 8, 8);
        let op_h = mem_read_u64(op_slot, 0);
        mem_dealloc(op_slot, 8, 8);

        let mut cli = tcp_connect_loopback(port);
        let mut spins = 0;
        while task_rt_io_op_poll(op_h, 0 as u64) == 0 && spins < 5000 {
            sync_sleep_ns(100000);
            spins += 1;
        }

        let tok = cancel_token_new();
        let arg = mem_alloc(3 * 8, 8);
        mem_write_i64(arg, 0, listener.fd);
        mem_write_u64(arg, 1, op_h);
        mem_write_u64(arg, 2, tok.handle);
        let h = executor_spawn_with_cancel(&exec, fn_addr(cancel_ready_tcp_accept_worker), arg, &tok);
        let rc = task_join(&h);
        task_handle_free(h);
        cancel_token_free(tok);
        mem_dealloc(arg, 3 * 8, 8);
        tcp_stream_close(&mut cli);
        if rc < 0 {
            tcp_listener_close(&mut listener);
            executor_destroy(exec);
            mem_dealloc(payload, buf_len, 8);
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
        let op_slot = mem_alloc(8, 8);
        mem_write_u64(op_slot, 0, 0 as u64);
        let sarg = mem_alloc(2 * 8, 8);
        mem_write_i64(sarg, 0, port);
        mem_write_u64(sarg, 1, op_slot);
        let sh = executor_spawn(&exec, fn_addr(start_tcp_connect_op_worker), sarg);
        let _ = task_join(&sh);
        task_handle_free(sh);
        mem_dealloc(sarg, 2 * 8, 8);
        let op_h = mem_read_u64(op_slot, 0);
        mem_dealloc(op_slot, 8, 8);

        let mut spins = 0;
        while task_rt_io_op_poll(op_h, 0 as u64) == 0 && spins < 5000 {
            sync_sleep_ns(100000);
            spins += 1;
        }

        let tok = cancel_token_new();
        let arg = mem_alloc(3 * 8, 8);
        mem_write_i64(arg, 0, port);
        mem_write_u64(arg, 1, op_h);
        mem_write_u64(arg, 2, tok.handle);
        let h = executor_spawn_with_cancel(&exec, fn_addr(cancel_ready_tcp_connect_worker), arg, &tok);
        let rc = task_join(&h);
        task_handle_free(h);
        cancel_token_free(tok);
        mem_dealloc(arg, 3 * 8, 8);
        let mut srv_s = tcp_accept(&listener);
        if tcp_stream_is_ok(&srv_s) {
            tcp_stream_close(&mut srv_s);
        }
        if rc < 0 {
            tcp_listener_close(&mut listener);
            executor_destroy(exec);
            mem_dealloc(payload, buf_len, 8);
            fs_remove(path_ptr, path_len);
            fs_remove(wpath_ptr, wpath_len);
            println_i64(rc);
            return;
        }
        i += 1;
    }

    // 5. Leave an in-flight io_uring/epoll accept op active across executor_destroy to verify zero leaks on shutdown
    let op_slot = mem_alloc(8, 8);
    mem_write_u64(op_slot, 0, 0 as u64);
    let sarg = mem_alloc(2 * 8, 8);
    mem_write_i64(sarg, 0, listener.fd);
    mem_write_u64(sarg, 1, op_slot);
    let sh = executor_spawn(&exec, fn_addr(submit_inflight_accept_for_shutdown), sarg);
    let _ = task_join(&sh);
    task_handle_free(sh);
    mem_dealloc(sarg, 2 * 8, 8);
    let inflight_op = mem_read_u64(op_slot, 0);
    mem_dealloc(op_slot, 8, 8);

    // Destroy executor while `inflight_op` is still tracked in io_uring/epoll.
    executor_destroy(exec);
    if inflight_op != (0 as u64) {
        task_rt_io_op_destroy(inflight_op);
    }
    tcp_listener_close(&mut listener);
    mem_dealloc(payload, buf_len, 8);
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
