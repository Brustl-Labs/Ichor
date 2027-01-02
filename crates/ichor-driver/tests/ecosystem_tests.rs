mod common;

use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{temp_bin_path, temp_path, workspace_root};
use ichor_driver::{
    compile_file, render_diagnostics, Backend, CompileOptions, EmitKind, ExecCommandExt,
    SanitizerMode,
};

static ECO_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn run_ichor_file(rel_path: &str, opt_level: u8) -> (i32, String, String) {
    let path = workspace_root().join(rel_path);
    assert!(path.is_file(), "missing ecosystem file: {}", path.display());

    let id = ECO_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let bin = std::env::temp_dir().join(format!(
        "ichor_eco_test_{}_{}",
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

    if let Err(diags) = compile_file(&path, &opts) {
        let src = std::fs::read_to_string(&path).unwrap_or_default();
        panic!(
            "failed to compile `{}` under ASan+UBSan:\n{}",
            rel_path,
            render_diagnostics(rel_path, &src, &diags)
        );
    }

    let output = Command::new(&bin)
        .env("ASAN_OPTIONS", "detect_leaks=1:abort_on_error=1:symbolize=1")
        .env("UBSAN_OPTIONS", "print_stacktrace=1:halt_on_error=1")
        .output_retry()
        .expect("failed to execute compiled ecosystem test binary");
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
fn test_ecosystem_encoding_json_and_protobuf() {
    for opt_level in [0u8, 2u8] {
        let (code, stdout, stderr) = run_ichor_file("std/encoding/encoding_test.ichor", opt_level);
        assert_eq!(
            code, 0,
            "encoding_test.ichor failed at opt={} (code={}, stdout={}, stderr={})",
            opt_level, code, stdout, stderr
        );
        assert_eq!(
            stdout.trim(),
            "0",
            "encoding_test.ichor returned non-zero test code at opt={}: {}",
            opt_level,
            stdout
        );
    }
}

#[test]
fn test_mir_short_circuit_and_or_runtime() {
    let src = r#"
fn bump_true(counter: &mut i64) -> bool {
    *counter = *counter + 1;
    return true;
}

fn bump_false(counter: &mut i64) -> bool {
    *counter = *counter + 1;
    return false;
}

fn main() {
    let mut calls = 0;

    // false && rhs must NOT evaluate rhs
    if false && bump_true(&mut calls) {
        println_i64(1);
        return;
    }
    if calls != 0 {
        println_i64(2);
        return;
    }

    // true || rhs must NOT evaluate rhs
    if !(true || bump_false(&mut calls)) {
        println_i64(3);
        return;
    }
    if calls != 0 {
        println_i64(4);
        return;
    }

    // true && rhs MUST evaluate rhs once
    if !(true && bump_true(&mut calls)) {
        println_i64(5);
        return;
    }
    if calls != 1 {
        println_i64(6);
        return;
    }

    // false || rhs MUST evaluate rhs once
    if !(false || bump_true(&mut calls)) {
        println_i64(7);
        return;
    }
    if calls != 2 {
        println_i64(8);
        return;
    }

    // Short-circuit guards division by zero
    let denom = 0;
    if denom != 0 && (10 / denom) > 1 {
        println_i64(9);
        return;
    }
    if !(denom == 0 || (10 / denom) > 1) {
        println_i64(10);
        return;
    }

    println_i64(0);
}
"#;

    for opt_level in [0u8, 2u8] {
        let src_path = temp_path("short_circuit", "ichor");
        let bin_path = temp_bin_path("short_circuit");
        std::fs::write(&src_path, src).expect("write short-circuit test source");

        let opts = CompileOptions {
            backend: Backend::Auto,
            opt_level,
            emit: EmitKind::Binary,
            output_path: Some(bin_path.clone()),
            cache_dir: None,
            ..CompileOptions::default()
        };
        if let Err(diags) = compile_file(&src_path, &opts) {
            let _ = std::fs::remove_file(&src_path);
            panic!(
                "failed to compile short-circuit test at opt={}:\n{}",
                opt_level,
                render_diagnostics("short_circuit.ichor", src, &diags)
            );
        }
        let _ = std::fs::remove_file(&src_path);

        let output = Command::new(&bin_path)
            .output_retry()
            .expect("failed to execute short-circuit test binary");
        let _ = std::fs::remove_file(&bin_path);

        assert_eq!(
            output.status.code().unwrap_or(-1),
            0,
            "short-circuit test failed at opt={} (stdout={}, stderr={})",
            opt_level,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "0");
    }
}

#[test]
fn test_ecosystem_sqlite_memory_db_and_transactions() {
    let (code, stdout, stderr) = run_ichor_file("std/db/sqlite_test.ichor", 2);
    assert_eq!(
        code, 0,
        "sqlite_test.ichor failed (code={}, stdout={}, stderr={})",
        code, stdout, stderr
    );
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_ecosystem_gpu_ui_headless_pipeline() {
    let (code, stdout, stderr) = run_ichor_file("std/ui/gpu_test.ichor", 2);
    assert_eq!(
        code, 0,
        "gpu_test.ichor failed (code={}, stdout={}, stderr={})",
        code, stdout, stderr
    );
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_ecosystem_tcp_ipv4_ipv6_dns() {
    let (code, stdout, stderr) = run_ichor_file("std/net/tcp_test.ichor", 2);
    assert_eq!(
        code, 0,
        "tcp_test.ichor failed (code={}, stdout={}, stderr={})",
        code, stdout, stderr
    );
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_ecosystem_tls_handshake_alpn_and_verification() {
    let (code, stdout, stderr) = run_ichor_file("std/net/tls_test.ichor", 2);
    assert_eq!(
        code, 0,
        "tls_test.ichor failed (code={}, stdout={}, stderr={})",
        code, stdout, stderr
    );
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_ecosystem_http_loopback_client_server() {
    let (code, stdout, stderr) = run_ichor_file("std/net/http_test.ichor", 2);
    assert_eq!(
        code, 0,
        "http_test.ichor failed (code={}, stdout={}, stderr={})",
        code, stdout, stderr
    );
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_ecosystem_grpc_unary_and_streaming() {
    let (code, stdout, stderr) = run_ichor_file("std/net/grpc_test.ichor", 2);
    assert_eq!(
        code, 0,
        "grpc_test.ichor failed (code={}, stdout={}, stderr={})",
        code, stdout, stderr
    );
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_ecosystem_grpc_h2c_external_interop() {
    // Verify curl with HTTP/2 (nghttp2) is available before running external h2c interop.
    let curl_ver = Command::new("curl").arg("--version").output();
    let has_h2_curl = curl_ver
        .as_ref()
        .map(|o| {
            let s = String::from_utf8_lossy(&o.stdout);
            s.contains("HTTP2") || s.contains("nghttp2")
        })
        .unwrap_or(false);
    if !common::require_external_tool(
        "curl (HTTP/2 / nghttp2)",
        has_h2_curl,
        "install curl built with nghttp2/HTTP2 support for gRPC h2c interop tests",
    ) {
        return;
    }

    // Compile a standalone Ichor h2c gRPC server that speaks RFC 9113 + RFC 7541 HPACK
    let server_src = r#"
import std::alloc::allocator;
import std::bytes::slice;
import std::bytes::cursor;
import std::bytes::bytes;
import std::encoding::json;
import std::encoding::protobuf;
import std::net::tcp;
import std::net::grpc;

fn main() {
    let mut host = bytes_mut_with_capacity(16);
    buf_put_ascii4(&mut host.buf, 49, 50, 55, 46);
    buf_put_ascii4(&mut host.buf, 48, 46, 48, 46);
    bytes_mut_put_u8(&mut host.buf, 49);
    let mut listener = tcp_listen(&bytes_mut_as_slice(&host.buf), 0);
    if !tcp_listener_is_ok(&listener) { return; }
    let port = tcp_listener_port(&listener);
    let mut pbuf = bytes_mut_with_capacity(16);
    buf_put_i64_dec(&mut pbuf.buf, port);
    bytes_mut_put_u8(&mut pbuf.buf, 10);
    let ps = bytes_mut_as_slice(&pbuf.buf);
    eco_io_write_stdout(ps.ptr, ps.len);
    bytes_mut_free(pbuf.buf);

    let mut conn_stream = tcp_accept(&listener);
    if !tcp_stream_is_ok(&conn_stream) { return; }
    tcp_set_timeout_ms(&conn_stream, 5000);

    let mut srv = h2_conn_new();
    if h2_server_handshake(&mut srv, &conn_stream) != 0 { return; }

    let mut scratch = bytes_mut_with_capacity(1024);
    let mut arena = bytes_mut_with_capacity(512);
    let f_hdr = h2_conn_next_app_frame(&mut srv, &conn_stream, &mut scratch.buf);
    if !f_hdr.valid || f_hdr.frame_type != h2_frame_headers() { return; }
    let sid = f_hdr.stream_id;
    let hdr_v = grpc_decode_headers_hpack(&h2_headers_frame_block(&f_hdr), &mut srv.decode_tbl, &mut arena.buf);
    if !hdr_v.valid { return; }

    // Read request DATA frames until END_STREAM is received
    let mut req_ended = (f_hdr.flags & h2_flag_end_stream()) != 0;
    while !req_ended {
        let f_data = h2_conn_next_app_frame(&mut srv, &conn_stream, &mut scratch.buf);
        if !f_data.valid { return; }
        if (f_data.flags & h2_flag_end_stream()) != 0 {
            req_ended = true;
        }
    }

    // Send standard gRPC HTTP/2 response: HEADERS (:status 200, content-type: application/grpc) + DATA (LPM) + TRAILERS (grpc-status: 0)
    let mut resp_pb = bytes_mut_with_capacity(16);
    pb_put_i64_field(&mut resp_pb.buf, 1, 99);
    let empty = slice_empty();
    grpc_server_send_response_headers(&conn_stream, sid);
    grpc_server_send_message(&conn_stream, sid, &bytes_mut_as_slice(&resp_pb.buf));
    grpc_server_send_trailers(&conn_stream, sid, grpc_status_ok(), &empty);

    // Gracefully shut down HTTP/2 connection (GOAWAY NO_ERROR) and drain until client EOF
    // so unread client frames (e.g., SETTINGS ACK) do not trigger a TCP RST on close().
    h2_send_goaway(&conn_stream, sid, 0);
    let mut drain_guard = 0;
    while drain_guard < 32 {
        bytes_mut_clear(&mut scratch.buf);
        let n = tcp_read_chunk(&conn_stream, &mut scratch.buf, 256);
        if n <= 0 {
            break;
        }
        drain_guard += 1;
    }

    bytes_mut_free(resp_pb.buf);
    bytes_mut_free(arena.buf);
    bytes_mut_free(scratch.buf);
    h2_conn_free(srv);
    tcp_stream_close(&mut conn_stream);
    tcp_listener_close(&mut listener);
    bytes_mut_free(host.buf);
}
"#;

    let src_path = temp_path("h2c_interop_srv", "ichor");
    let bin_path = temp_bin_path("h2c_interop_srv");
    std::fs::write(&src_path, server_src).expect("write h2c interop server source");

    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 2,
        emit: EmitKind::Binary,
        output_path: Some(bin_path.clone()),
        cache_dir: None,
        ..CompileOptions::default()
    };
    if let Err(diags) = compile_file(&src_path, &opts) {
        let _ = std::fs::remove_file(&src_path);
        panic!(
            "failed to compile h2c interop server:\n{}",
            render_diagnostics("h2c_interop_srv.ichor", server_src, &diags)
        );
    }

    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    let mut child = Command::new(&bin_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_retry()
        .expect("spawn h2c interop server");

    let mut port_line = String::new();
    {
        let stdout = child.stdout.as_mut().expect("server stdout");
        let mut reader = BufReader::new(stdout);
        reader.read_line(&mut port_line).expect("read bound port");
    }
    let port: u16 = port_line.trim().parse().expect("valid bound port");

    // Invoke real external RFC 9113 HTTP/2 + HPACK client (curl --http2-prior-knowledge / nghttp2)
    use std::io::Write;
    let mut curl_child = Command::new("curl")
        .args([
            "-sS",
            "-i",
            "--max-time",
            "5",
            "--http2-prior-knowledge",
            "-X",
            "POST",
            "-H",
            "content-type: application/grpc",
            "-H",
            "te: trailers",
            "--data-binary",
            "@-",
            &format!("http://127.0.0.1:{}/pkg.Echo/Unary", port),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn curl --http2-prior-knowledge");
    {
        let stdin = curl_child.stdin.as_mut().expect("curl stdin");
        stdin
            .write_all(&[0u8, 0, 0, 0, 0])
            .expect("write LPM payload to curl stdin");
    }
    let curl_out = curl_child
        .wait_with_output()
        .expect("wait for curl --http2-prior-knowledge");

    let _ = child.wait();
    let _ = std::fs::remove_file(&bin_path);
    let _ = std::fs::remove_file(&src_path);

    let out_str = String::from_utf8_lossy(&curl_out.stdout);
    let err_str = String::from_utf8_lossy(&curl_out.stderr);
    assert!(
        curl_out.status.success(),
        "curl h2c failed (code={:?}, stdout={}, stderr={})",
        curl_out.status.code(),
        out_str,
        err_str
    );
    assert!(
        out_str.contains("HTTP/2 200"),
        "expected HTTP/2 200 response from Ichor h2c gRPC server, got:\n{}",
        out_str
    );
    assert!(
        out_str.to_ascii_lowercase().contains("content-type: application/grpc"),
        "expected content-type: application/grpc header, got:\n{}",
        out_str
    );
}

#[test]
fn test_ecosystem_examples_run_cleanly() {
    let (code, stdout, stderr) = run_ichor_file("examples/ecosystem/sqlite_demo.ichor", 2);
    assert_eq!(code, 0, "sqlite_demo failed: {}", stderr);
    assert_eq!(stdout.trim(), "150");

    let (code, stdout, stderr) =
        run_ichor_file("examples/ecosystem/http_server_client_demo.ichor", 2);
    assert_eq!(code, 0, "http_server_client_demo failed: {}", stderr);
    assert_eq!(stdout.trim(), "200");

    let (code, stdout, stderr) = run_ichor_file("examples/ecosystem/grpc_demo.ichor", 2);
    assert_eq!(code, 0, "grpc_demo failed: {}", stderr);
    assert_eq!(stdout.trim(), "42");

    let (code, stdout, stderr) = run_ichor_file("examples/ecosystem/gpu_ui_demo.ichor", 2);
    assert_eq!(code, 0, "gpu_ui_demo failed: {}", stderr);
    assert_eq!(stdout.trim(), "0");
    assert!(
        Path::new("/tmp/ichor_gpu_ui_demo.ppm").is_file(),
        "expected gpu_ui_demo.ichor to export /tmp/ichor_gpu_ui_demo.ppm"
    );
}

#[test]
fn test_eco_intrinsics_all_backends_without_c_fallback() {
    let src = r#"
fn test_eco_tcp_sqlite_gpu() -> i64 {
    // 1. TCP loopback listen -> local_port -> connect -> accept -> timeout -> close
    let lfd = eco_tcp_listen_loopback(0);
    if lfd < 0 { return 1; }
    let port = eco_tcp_local_port(lfd);
    if port <= 0 {
        eco_tcp_close(lfd);
        return 2;
    }
    let cfd = eco_tcp_connect_loopback(port);
    if cfd < 0 {
        eco_tcp_close(lfd);
        return 3;
    }
    let sfd = eco_tcp_accept(lfd);
    if sfd < 0 {
        eco_tcp_close(cfd);
        eco_tcp_close(lfd);
        return 4;
    }
    if eco_tcp_set_timeout_ms(cfd, 1000) != 0 { return 5; }
    if eco_tcp_close(sfd) != 0 { return 6; }
    if eco_tcp_close(cfd) != 0 { return 7; }
    if eco_tcp_close(lfd) != 0 { return 8; }

    // 2. SQLite dynamic bridge (availability + empty-path rejection + invalid-handle protection)
    if eco_sqlite_is_available() {
        if eco_sqlite_open(0 as u64, 0) != (0 as u64) { return 9; }
        if eco_sqlite_open_v2(0 as u64, 0, 0) != (0 as u64) { return 10; }
        if eco_sqlite_busy_timeout(0 as u64, 1000) >= 0 { return 91; }
        if eco_sqlite_close(0 as u64) >= 0 { return 92; }
    }

    // 3. GPU headless rasterizer (including 7-arg eco_gpu_stroke_rect for stack arg ABI)
    if eco_gpu_backend_kind() != 0 { return 11; }
    let surf = eco_gpu_surface_create(64, 48);
    if surf == (0 as u64) { return 12; }
    if eco_gpu_surface_width(surf) != 64 || eco_gpu_surface_height(surf) != 48 { return 13; }
    if eco_gpu_clear(surf, 0x112233FF) != 0 { return 14; }
    if eco_gpu_fill_rect(surf, 4, 4, 20, 20, 0x445566FF) != 0 { return 15; }
    if eco_gpu_stroke_rect(surf, 2, 2, 30, 30, 2, 0x778899FF) != 0 { return 16; }
    if eco_gpu_read_pixel(surf, 0, 0) != 0x112233FF { return 17; }
    if eco_gpu_read_pixel(surf, 10, 10) != 0x445566FF { return 18; }
    if eco_gpu_read_pixel(surf, 2, 2) != 0x778899FF { return 19; }
    if eco_gpu_present(surf) != 1 { return 20; }
    if eco_gpu_surface_destroy(surf) != 0 { return 21; }

    return 0;
}

fn main() {
    println_i64(test_eco_tcp_sqlite_gpu());
}
"#;

    let id = ECO_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let src_path = std::env::temp_dir().join(format!(
        "ichor_eco_all_backends_{}_{}.ichor",
        std::process::id(),
        id
    ));
    std::fs::write(&src_path, src).expect("write eco multi-backend source");

    let cases = [
        (Backend::Native, 0u8, Some(Backend::Native)),
        (Backend::Cranelift, 0u8, Some(Backend::Cranelift)),
        (Backend::Llvm, 2u8, Some(Backend::Llvm)),
        (Backend::C, 2u8, Some(Backend::C)),
        (Backend::Auto, 0u8, None),
    ];

    for (requested, opt_level, expected_exact) in cases {
        let bin_id = ECO_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let bin = std::env::temp_dir().join(format!(
            "ichor_eco_all_backends_bin_{}_{}",
            std::process::id(),
            bin_id
        ));
        let opts = CompileOptions {
            backend: requested,
            opt_level,
            emit: EmitKind::Binary,
            output_path: Some(bin.clone()),
            cache_dir: None,
            ..CompileOptions::default()
        };
        let res = compile_file(&src_path, &opts).unwrap_or_else(|diags| {
            panic!(
                "failed to compile eco test on {:?}:\n{}",
                requested,
                render_diagnostics("eco_all_backends.ichor", src, &diags)
            );
        });
        if let Some(expected) = expected_exact {
            assert_eq!(
                res.backend_used,
                Some(expected),
                "requested {:?} must not silently fall back (got {:?})",
                requested,
                res.backend_used
            );
        } else {
            assert_ne!(
                res.backend_used,
                Some(Backend::C),
                "Backend::Auto at -O0 must not silently fall back to Backend::C for eco_*"
            );
        }

        let output = Command::new(&bin)
            .output_retry()
            .expect("failed to execute compiled eco test binary");
        let _ = std::fs::remove_file(&bin);
        assert_eq!(
            output.status.code(),
            Some(0),
            "eco test failed on {:?}: stdout={}, stderr={}",
            requested,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "0",
            "eco test returned non-zero result on {:?}",
            requested
        );
    }

    let _ = std::fs::remove_file(&src_path);
}

#[test]
fn test_eco_stdlib_suites_on_c_llvm_and_cranelift() {
    let suites = [
        "std/net/http_test.ichor",
        "std/db/sqlite_test.ichor",
        "std/ui/gpu_test.ichor",
    ];
    let backends = [
        (Backend::C, 2u8),
        (Backend::Llvm, 2u8),
        (Backend::Cranelift, 0u8),
    ];

    for suite in suites {
        let path = workspace_root().join(suite);
        for (backend, opt_level) in backends {
            let id = ECO_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let bin = std::env::temp_dir().join(format!(
                "ichor_eco_suite_{:?}_{}_{}",
                backend,
                std::process::id(),
                id
            ));
            let opts = CompileOptions {
                backend,
                opt_level,
                emit: EmitKind::Binary,
                output_path: Some(bin.clone()),
                cache_dir: None,
                ..CompileOptions::default()
            };
            let res = compile_file(&path, &opts).unwrap_or_else(|diags| {
                let src = std::fs::read_to_string(&path).unwrap_or_default();
                panic!(
                    "failed to compile `{}` on {:?}:\n{}",
                    suite,
                    backend,
                    render_diagnostics(suite, &src, &diags)
                );
            });
            if matches!(backend, Backend::Llvm | Backend::C) {
                assert_eq!(
                    res.backend_used,
                    Some(backend),
                    "`{}` must stay on {:?}",
                    suite,
                    backend
                );
            }
            let output = Command::new(&bin)
                .output_retry()
                .expect("failed to execute suite binary");
            let _ = std::fs::remove_file(&bin);
            assert_eq!(
                output.status.code(),
                Some(0),
                "`{}` failed on {:?}: stderr={}",
                suite,
                backend,
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&output.stdout).trim(),
                "0",
                "`{}` unexpected stdout on {:?}",
                suite,
                backend
            );
        }
    }
}

#[test]
fn test_non_eco_native_program_keeps_zero_external_linker_fast_path() {
    let src = r#"
fn main() {
    let mut s = 0;
    let mut i = 1;
    while i <= 10 {
        s = s + i;
        i = i + 1;
    }
    println_i64(s);
}
"#;
    let id = ECO_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let src_path = std::env::temp_dir().join(format!(
        "ichor_pure_native_{}_{}.ichor",
        std::process::id(),
        id
    ));
    let bin = std::env::temp_dir().join(format!(
        "ichor_pure_native_bin_{}_{}",
        std::process::id(),
        id
    ));
    std::fs::write(&src_path, src).expect("write pure native source");

    let opts = CompileOptions {
        backend: Backend::Native,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        ..CompileOptions::default()
    };
    let res = compile_file(&src_path, &opts).expect("compile pure native program");
    assert_eq!(res.backend_used, Some(Backend::Native));
    assert_eq!(res.timings.linker_used.as_deref(), Some("native-elf64"));
    assert_eq!(res.timings.link_us, 0);

    let output = Command::new(&bin)
        .output_retry()
        .expect("execute pure native binary");
    let _ = std::fs::remove_file(&bin);
    let _ = std::fs::remove_file(&src_path);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "55");
}

#[cfg(unix)]
#[test]
fn test_ecosystem_tls_alpn_lifetime_cert_chains_and_thread_state() {
    let root = workspace_root();
    let runtime_dir = root.join("runtime");
    let eco_c = runtime_dir.join("ichor_eco_rt.c");
    assert!(eco_c.is_file(), "missing {}", eco_c.display());

    let id = ECO_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let work_dir = std::env::temp_dir().join(format!(
        "ichor_tls_rt_test_{}_{}",
        std::process::id(),
        id
    ));
    std::fs::create_dir_all(&work_dir).expect("create temp dir for TLS C test");

    let c_harness = r####"
#define _POSIX_C_SOURCE 200809L
#include "ichor_eco_rt.h"
#include <dlfcn.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

extern void ichor_tls_thread_stop(void);

static const char ROOT_CA_PEM[] =
"-----BEGIN CERTIFICATE-----\n"
"MIIBbjCCARSgAwIBAgICEAAwCgYIKoZIzj0EAwIwHTEbMBkGA1UEAwwSSWNob3Ig\n"
"VGVzdCBSb290IENBMCAXDTI1MDEwMTAwMDAwMFoYDzIxMjUwMTAxMDAwMDAwWjAd\n"
"MRswGQYDVQQDDBJJY2hvciBUZXN0IFJvb3QgQ0EwWTATBgcqhkjOPQIBBggqhkjO\n"
"PQMBBwNCAAToCFgqV1TwmRfqkt0dRT/ZNSfCRp9MnNHPNToOmPHFU8Od5L8Ds5KT\n"
"ePmg6DdC8CUjH8Zaee6sXoGVfP2j8qV4o0IwQDAPBgNVHRMBAf8EBTADAQH/MA4G\n"
"A1UdDwEB/wQEAwIBBjAdBgNVHQ4EFgQURA9cuQsylYS2CjvBJs5uRJqQAqUwCgYI\n"
"KoZIzj0EAwIDSAAwRQIhAMO7deWdNoNgWgXXadClONQIZu62+LiYzFrXfssdSymY\n"
"AiBdknEQIPAuueg9OmpPl35u9GXDwghd1qQNLJL1zTnLwg==\n"
"-----END CERTIFICATE-----\n";

static const char INTER_CA_PEM[] =
"-----BEGIN CERTIFICATE-----\n"
"MIIBmjCCAUCgAwIBAgICEAEwCgYIKoZIzj0EAwIwHTEbMBkGA1UEAwwSSWNob3Ig\n"
"VGVzdCBSb290IENBMCAXDTI1MDEwMTAwMDAwMFoYDzIxMjUwMTAxMDAwMDAwWjAl\n"
"MSMwIQYDVQQDDBpJY2hvciBUZXN0IEludGVybWVkaWF0ZSBDQTBZMBMGByqGSM49\n"
"AgEGCCqGSM49AwEHA0IABIRCwmew3r7m4mYfnL37+tL77O+fWQwhpNDHx9c2yLEt\n"
"MpFtA2K508O2pBvQI/0OD8jv8v3UgO8/Md0SYu8+XGKjZjBkMBIGA1UdEwEB/wQI\n"
"MAYBAf8CAQAwDgYDVR0PAQH/BAQDAgEGMB0GA1UdDgQWBBRY7YYLLcNnAlfRIpwA\n"
"knZ2HMnZSTAfBgNVHSMEGDAWgBRED1y5CzKVhLYKO8Emzm5EmpACpTAKBggqhkjO\n"
"PQQDAgNIADBFAiBmynMO0TniqPgUkV67plb6GZ2jzilWYPso8BCSwXi5MgIhAOG6\n"
"IvKe1H48swMsDLSqbpRBsmxZpNfTDcJTs0IDW+dw\n"
"-----END CERTIFICATE-----\n";

static const char LEAF_CERT_PEM[] =
"-----BEGIN CERTIFICATE-----\n"
"MIIBvjCCAWSgAwIBAgICEAIwCgYIKoZIzj0EAwIwJTEjMCEGA1UEAwwaSWNob3Ig\n"
"VGVzdCBJbnRlcm1lZGlhdGUgQ0EwIBcNMjUwMTAxMDAwMDAwWhgPMjEyNTAxMDEw\n"
"MDAwMDBaMBQxEjAQBgNVBAMMCWxvY2FsaG9zdDBZMBMGByqGSM49AgEGCCqGSM49\n"
"AwEHA0IABAsC3FUD6rOrCzm7CuKdlfgrCGfStb+sSxzZGYkJR9UKy8+qbYRe6gPL\n"
"H+OCxFfZWjOEvtdnQ//K0GHN89ZgqESjgZIwgY8wDAYDVR0TAQH/BAIwADAOBgNV\n"
"HQ8BAf8EBAMCB4AwEwYDVR0lBAwwCgYIKwYBBQUHAwEwGgYDVR0RBBMwEYIJbG9j\n"
"YWxob3N0hwR/AAABMB0GA1UdDgQWBBT6M/h/ToG4eYQorBk8B7zgDeIzEzAfBgNV\n"
"HSMEGDAWgBRY7YYLLcNnAlfRIpwAknZ2HMnZSTAKBggqhkjOPQQDAgNIADBFAiBt\n"
"kqBqXKWAWyjKt16u3/W3hX9WlkMuvFSSuCfbZUm/mAIhANtsyrpssYCV6FbVTPK3\n"
"roKLseiCV1BoA7I4rI99oLTQ\n"
"-----END CERTIFICATE-----\n";

static const char LEAF_KEY_PEM[] =
"-----BEGIN EC PRIVATE KEY-----\n"
"MHcCAQEEIGuE517WALTaCr37X2UDtnjkZU9KiGMt+ROwnekxqjJLoAoGCCqGSM49\n"
"AwEHoUQDQgAECwLcVQPqs6sLObsK4p2V+CsIZ9K1v6xLHNkZiQlH1QrLz6pthF7q\n"
"A8sf44LEV9laM4S+12dD/8rQYc3z1mCoRA==\n"
"-----END EC PRIVATE KEY-----\n";

static const char IP_SAN_CERT_PEM[] =
"-----BEGIN CERTIFICATE-----\n"
"MIIBdTCCARygAwIBAgIBATAKBggqhkjOPQQDAjAUMRIwEAYDVQQDDAlsb2NhbGhv\n"
"c3QwIBcNMjUwMTAxMDAwMDAwWhgPMjEyNTAxMDEwMDAwMDBaMBQxEjAQBgNVBAMM\n"
"CWxvY2FsaG9zdDBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABFDZiWvyad20pkd4\n"
"W8WPjoYvIlx5HqqHotCeQbk21RcZDtmMXxf4B5NKQ2HRnrqA0FIKZpRB3qTaBzla\n"
"mB+BcVqjXTBbMAwGA1UdEwQFMAMBAf8wLAYDVR0RBCUwI4IJbG9jYWxob3N0hwR/\n"
"AAABhxAAAAAAAAAAAAAAAAAAAAABMB0GA1UdDgQWBBQFEaH24qySECjzUETFAdhi\n"
"FSEKZDAKBggqhkjOPQQDAgNHADBEAiB5dBbwfHggdWDQ1Znn3LKQGD76FyO51TP/\n"
"H3ygrB58mgIgRLTvCuUbBxUtxZhieeHHYEv8qvAiHOmiUTetDFNVHmQ=\n"
"-----END CERTIFICATE-----\n";

static const char IP_SAN_KEY_PEM[] =
"-----BEGIN EC PRIVATE KEY-----\n"
"MHcCAQEEIAc6+AmoF2HvFQei//hFvjo61ICbfgFgqiGmuHTLh83soAoGCCqGSM49\n"
"AwEHoUQDQgAEUNmJa/Jp3bSmR3hbxY+Ohi8iXHkeqoei0J5BuTbVFxkO2YxfF/gH\n"
"k0pDYdGeuoDQUgpmlEHepNoHOVqYH4FxWg==\n"
"-----END EC PRIVATE KEY-----\n";

static int pump_bio(uint64_t from, uint64_t to) {
    unsigned char buf[4096];
    int moved = 0;
    while (1) {
        int64_t n = ichor_eco_tls_drain_cipher(from, (uint64_t)(uintptr_t)buf, (int64_t)sizeof(buf));
        if (n <= 0) break;
        int64_t w = ichor_eco_tls_feed_cipher(to, (uint64_t)(uintptr_t)buf, n);
        if (w != n) return -1;
        moved += (int)n;
    }
    return moved;
}

static int drive_handshake(uint64_t cli_sess, uint64_t srv_sess, int64_t* out_cli_rc, int64_t* out_srv_rc) {
    int cli_done = 0;
    int srv_done = 0;
    int64_t crc = 1, src = 1;
    for (int iter = 0; iter < 64 && (!cli_done || !srv_done); iter++) {
        if (!cli_done) {
            crc = ichor_eco_tls_handshake(cli_sess);
            if (crc == 0) cli_done = 1;
            else if (crc < 0) { *out_cli_rc = crc; *out_srv_rc = src; return -1; }
        }
        if (pump_bio(cli_sess, srv_sess) < 0) return -2;
        if (!srv_done) {
            src = ichor_eco_tls_handshake(srv_sess);
            if (src == 0) srv_done = 1;
            else if (src < 0) { *out_cli_rc = crc; *out_srv_rc = src; return -1; }
        }
        if (pump_bio(srv_sess, cli_sess) < 0) return -2;
    }
    *out_cli_rc = crc;
    *out_srv_rc = src;
    return (cli_done && srv_done) ? 0 : -3;
}

/* Test 1: Free server TLS context BEFORE driving accepted session ALPN handshake. */
static int test_alpn_ctx_free_before_handshake(const char* fullchain_pem, size_t fullchain_len) {
    uint64_t srv_ctx = ichor_eco_tls_ctx_new(1);
    uint64_t cli_ctx = ichor_eco_tls_ctx_new(0);
    if (!srv_ctx || !cli_ctx) return 10;

    if (ichor_eco_tls_ctx_load_cert_key_pem(
            srv_ctx,
            (uint64_t)(uintptr_t)fullchain_pem, (int64_t)fullchain_len,
            (uint64_t)(uintptr_t)LEAF_KEY_PEM, (int64_t)strlen(LEAF_KEY_PEM)) != 0) {
        return 11;
    }
    if (ichor_eco_tls_ctx_load_ca_pem(
            cli_ctx, (uint64_t)(uintptr_t)ROOT_CA_PEM, (int64_t)strlen(ROOT_CA_PEM)) != 0) {
        return 12;
    }

    const char* protos = "h2,http/1.1";
    if (ichor_eco_tls_ctx_set_alpn(srv_ctx, (uint64_t)(uintptr_t)protos, (int64_t)strlen(protos)) != 0) return 13;
    if (ichor_eco_tls_ctx_set_alpn(cli_ctx, (uint64_t)(uintptr_t)protos, (int64_t)strlen(protos)) != 0) return 14;

    uint64_t srv_sess = ichor_eco_tls_session_new(srv_ctx, 1, 0, 0);
    const char* sni = "localhost";
    uint64_t cli_sess = ichor_eco_tls_session_new(cli_ctx, 0, (uint64_t)(uintptr_t)sni, (int64_t)strlen(sni));
    if (!srv_sess || !cli_sess) return 15;

    /* Free both contexts BEFORE handshake executes ALPN callback. */
    if (ichor_eco_tls_ctx_free(srv_ctx) != 0) return 16;
    if (ichor_eco_tls_ctx_free(cli_ctx) != 0) return 17;

    int64_t crc = 0, src = 0;
    if (drive_handshake(cli_sess, srv_sess, &crc, &src) != 0) {
        fprintf(stderr, "alpn ctx-free handshake failed: cli=%lld srv=%lld\n", (long long)crc, (long long)src);
        return 18;
    }

    char alpn[32];
    memset(alpn, 0, sizeof(alpn));
    int64_t alpn_len = ichor_eco_tls_alpn_selected(cli_sess, (uint64_t)(uintptr_t)alpn, (int64_t)sizeof(alpn));
    if (alpn_len != 2 || memcmp(alpn, "h2", 2) != 0) {
        fprintf(stderr, "unexpected ALPN: len=%lld val=%.*s\n", (long long)alpn_len, (int)alpn_len, alpn);
        return 19;
    }

    ichor_eco_tls_session_free(cli_sess);
    ichor_eco_tls_session_free(srv_sess);
    return 0;
}

typedef struct {
    uint64_t srv_ctx;
    uint64_t cli_ctx;
    _Atomic int stop;
    _Atomic int errors;
} concurrent_alpn_arg_t;

static void* alpn_writer_thread(void* arg) {
    concurrent_alpn_arg_t* a = (concurrent_alpn_arg_t*)arg;
    const char* p1 = "h2,http/1.1";
    const char* p2 = "http/1.1,h2";
    int i = 0;
    while (!atomic_load_explicit(&a->stop, memory_order_acquire)) {
        const char* p = (i++ & 1) ? p1 : p2;
        if (ichor_eco_tls_ctx_set_alpn(a->srv_ctx, (uint64_t)(uintptr_t)p, (int64_t)strlen(p)) != 0) {
            atomic_fetch_add(&a->errors, 1);
            break;
        }
    }
    ichor_tls_thread_stop();
    return NULL;
}

static void* alpn_handshake_thread(void* arg) {
    concurrent_alpn_arg_t* a = (concurrent_alpn_arg_t*)arg;
    const char* sni = "localhost";
    for (int i = 0; i < 40; i++) {
        uint64_t srv_sess = ichor_eco_tls_session_new(a->srv_ctx, 1, 0, 0);
        uint64_t cli_sess = ichor_eco_tls_session_new(a->cli_ctx, 0, (uint64_t)(uintptr_t)sni, (int64_t)strlen(sni));
        if (!srv_sess || !cli_sess) {
            atomic_fetch_add(&a->errors, 1);
            if (cli_sess) ichor_eco_tls_session_free(cli_sess);
            if (srv_sess) ichor_eco_tls_session_free(srv_sess);
            break;
        }
        int64_t crc = 0, src = 0;
        if (drive_handshake(cli_sess, srv_sess, &crc, &src) != 0) {
            atomic_fetch_add(&a->errors, 1);
            ichor_eco_tls_session_free(cli_sess);
            ichor_eco_tls_session_free(srv_sess);
            break;
        }
        char alpn[32];
        int64_t alpn_len = ichor_eco_tls_alpn_selected(cli_sess, (uint64_t)(uintptr_t)alpn, (int64_t)sizeof(alpn));
        int ok = (alpn_len == 2 && memcmp(alpn, "h2", 2) == 0) ||
                 (alpn_len == 8 && memcmp(alpn, "http/1.1", 8) == 0);
        ichor_eco_tls_session_free(cli_sess);
        ichor_eco_tls_session_free(srv_sess);
        if (!ok) {
            atomic_fetch_add(&a->errors, 1);
            break;
        }
    }
    ichor_tls_thread_stop();
    return NULL;
}

/* Test 2: Concurrent ALPN updates while multiple threads perform handshakes. */
static int test_concurrent_alpn_reload(const char* fullchain_pem, size_t fullchain_len) {
    uint64_t srv_ctx = ichor_eco_tls_ctx_new(1);
    uint64_t cli_ctx = ichor_eco_tls_ctx_new(0);
    if (!srv_ctx || !cli_ctx) return 20;

    if (ichor_eco_tls_ctx_load_cert_key_pem(
            srv_ctx,
            (uint64_t)(uintptr_t)fullchain_pem, (int64_t)fullchain_len,
            (uint64_t)(uintptr_t)LEAF_KEY_PEM, (int64_t)strlen(LEAF_KEY_PEM)) != 0) return 21;
    if (ichor_eco_tls_ctx_load_ca_pem(
            cli_ctx, (uint64_t)(uintptr_t)ROOT_CA_PEM, (int64_t)strlen(ROOT_CA_PEM)) != 0) return 22;

    const char* protos = "h2,http/1.1";
    if (ichor_eco_tls_ctx_set_alpn(srv_ctx, (uint64_t)(uintptr_t)protos, (int64_t)strlen(protos)) != 0) return 23;
    if (ichor_eco_tls_ctx_set_alpn(cli_ctx, (uint64_t)(uintptr_t)protos, (int64_t)strlen(protos)) != 0) return 24;

    concurrent_alpn_arg_t arg;
    arg.srv_ctx = srv_ctx;
    arg.cli_ctx = cli_ctx;
    atomic_init(&arg.stop, 0);
    atomic_init(&arg.errors, 0);

    pthread_t writer;
    pthread_t readers[2];
    if (pthread_create(&writer, NULL, alpn_writer_thread, &arg) != 0) return 25;
    for (int i = 0; i < 2; i++) {
        if (pthread_create(&readers[i], NULL, alpn_handshake_thread, &arg) != 0) return 26;
    }
    for (int i = 0; i < 2; i++) {
        pthread_join(readers[i], NULL);
    }
    atomic_store_explicit(&arg.stop, 1, memory_order_release);
    pthread_join(writer, NULL);

    ichor_eco_tls_ctx_free(cli_ctx);
    ichor_eco_tls_ctx_free(srv_ctx);
    return atomic_load(&arg.errors) == 0 ? 0 : 27;
}

/* Test 3: Verify leaf-only fails against Root CA, while fullchain PEM and file succeed. */
static int test_cert_chains(const char* fullchain_pem, size_t fullchain_len, const char* chain_path, const char* key_path) {
    const char* sni = "localhost";

    /* 3a: Leaf-only without intermediate must fail verification against Root CA. */
    {
        uint64_t srv_ctx = ichor_eco_tls_ctx_new(1);
        uint64_t cli_ctx = ichor_eco_tls_ctx_new(0);
        if (!srv_ctx || !cli_ctx) return 30;
        if (ichor_eco_tls_ctx_load_cert_key_pem(
                srv_ctx,
                (uint64_t)(uintptr_t)LEAF_CERT_PEM, (int64_t)strlen(LEAF_CERT_PEM),
                (uint64_t)(uintptr_t)LEAF_KEY_PEM, (int64_t)strlen(LEAF_KEY_PEM)) != 0) return 31;
        if (ichor_eco_tls_ctx_load_ca_pem(
                cli_ctx, (uint64_t)(uintptr_t)ROOT_CA_PEM, (int64_t)strlen(ROOT_CA_PEM)) != 0) return 32;
        uint64_t srv_sess = ichor_eco_tls_session_new(srv_ctx, 1, 0, 0);
        uint64_t cli_sess = ichor_eco_tls_session_new(cli_ctx, 0, (uint64_t)(uintptr_t)sni, (int64_t)strlen(sni));
        int64_t crc = 0, src = 0;
        int hrc = drive_handshake(cli_sess, srv_sess, &crc, &src);
        ichor_eco_tls_session_free(cli_sess);
        ichor_eco_tls_session_free(srv_sess);
        ichor_eco_tls_ctx_free(cli_ctx);
        ichor_eco_tls_ctx_free(srv_ctx);
        if (hrc == 0 || crc != -2) {
            fprintf(stderr, "expected leaf-only cert to fail verification (-2), got hrc=%d crc=%lld\n", hrc, (long long)crc);
            return 33;
        }
    }

    /* 3b: Full chain via PEM buffer must succeed against Root CA. */
    {
        uint64_t srv_ctx = ichor_eco_tls_ctx_new(1);
        uint64_t cli_ctx = ichor_eco_tls_ctx_new(0);
        if (!srv_ctx || !cli_ctx) return 34;
        if (ichor_eco_tls_ctx_load_cert_key_pem(
                srv_ctx,
                (uint64_t)(uintptr_t)fullchain_pem, (int64_t)fullchain_len,
                (uint64_t)(uintptr_t)LEAF_KEY_PEM, (int64_t)strlen(LEAF_KEY_PEM)) != 0) return 35;
        if (ichor_eco_tls_ctx_load_ca_pem(
                cli_ctx, (uint64_t)(uintptr_t)ROOT_CA_PEM, (int64_t)strlen(ROOT_CA_PEM)) != 0) return 36;
        uint64_t srv_sess = ichor_eco_tls_session_new(srv_ctx, 1, 0, 0);
        uint64_t cli_sess = ichor_eco_tls_session_new(cli_ctx, 0, (uint64_t)(uintptr_t)sni, (int64_t)strlen(sni));
        int64_t crc = 0, src = 0;
        int hrc = drive_handshake(cli_sess, srv_sess, &crc, &src);
        ichor_eco_tls_session_free(cli_sess);
        ichor_eco_tls_session_free(srv_sess);
        ichor_eco_tls_ctx_free(cli_ctx);
        ichor_eco_tls_ctx_free(srv_ctx);
        if (hrc != 0) {
            fprintf(stderr, "fullchain PEM handshake failed: hrc=%d cli=%lld srv=%lld\n", hrc, (long long)crc, (long long)src);
            return 37;
        }
    }

    /* 3c: Full chain via file path must succeed against Root CA. */
    {
        uint64_t srv_ctx = ichor_eco_tls_ctx_new(1);
        uint64_t cli_ctx = ichor_eco_tls_ctx_new(0);
        if (!srv_ctx || !cli_ctx) return 38;
        if (ichor_eco_tls_ctx_load_cert_key_file(
                srv_ctx,
                (uint64_t)(uintptr_t)chain_path, (int64_t)strlen(chain_path),
                (uint64_t)(uintptr_t)key_path, (int64_t)strlen(key_path)) != 0) return 39;
        if (ichor_eco_tls_ctx_load_ca_pem(
                cli_ctx, (uint64_t)(uintptr_t)ROOT_CA_PEM, (int64_t)strlen(ROOT_CA_PEM)) != 0) return 40;
        uint64_t srv_sess = ichor_eco_tls_session_new(srv_ctx, 1, 0, 0);
        uint64_t cli_sess = ichor_eco_tls_session_new(cli_ctx, 0, (uint64_t)(uintptr_t)sni, (int64_t)strlen(sni));
        int64_t crc = 0, src = 0;
        int hrc = drive_handshake(cli_sess, srv_sess, &crc, &src);
        ichor_eco_tls_session_free(cli_sess);
        ichor_eco_tls_session_free(srv_sess);
        ichor_eco_tls_ctx_free(cli_ctx);
        ichor_eco_tls_ctx_free(srv_ctx);
        if (hrc != 0) {
            fprintf(stderr, "fullchain file handshake failed: hrc=%d cli=%lld srv=%lld\n", hrc, (long long)crc, (long long)src);
            return 41;
        }
    }
    return 0;
}

/* Test 4: Session close must NOT tear down OpenSSL thread state; ichor_tls_thread_stop() must. */
static int test_session_free_preserves_thread_state(void) {
    typedef unsigned long (*err_peek_error_fn)(void);
    const char* crypto_names[] = {
        "libcrypto.so.3", "libcrypto.so.1.1", "libcrypto.so",
        "libcrypto.3.dylib", "libcrypto.1.1.dylib", "libcrypto.dylib",
        "/opt/homebrew/opt/openssl@3/lib/libcrypto.3.dylib",
        "/usr/local/opt/openssl@3/lib/libcrypto.3.dylib",
        NULL
    };
    err_peek_error_fn err_peek = NULL;
    void* h = NULL;
    for (int i = 0; crypto_names[i] != NULL; i++) {
        h = dlopen(crypto_names[i], RTLD_NOW | RTLD_LOCAL);
        if (h) {
            err_peek = (err_peek_error_fn)(uintptr_t)dlsym(h, "ERR_peek_error");
            if (err_peek) break;
        }
    }
    if (!err_peek) return 50;

    uint64_t ctx = ichor_eco_tls_ctx_new(0);
    if (!ctx) return 51;
    const char* sni = "localhost";
    uint64_t sess = ichor_eco_tls_session_new(ctx, 0, (uint64_t)(uintptr_t)sni, (int64_t)strlen(sni));
    if (!sess) return 52;

    /* Push an OpenSSL thread-local error via an invalid PEM parse. */
    const char* bad_pem = "not-a-valid-pem";
    (void)ichor_eco_tls_ctx_load_cert_key_pem(
        ctx,
        (uint64_t)(uintptr_t)bad_pem, (int64_t)strlen(bad_pem),
        (uint64_t)(uintptr_t)bad_pem, (int64_t)strlen(bad_pem)
    );
    unsigned long before = err_peek();
    if (before == 0) {
        ichor_eco_tls_session_free(sess);
        ichor_eco_tls_ctx_free(ctx);
        return 53;
    }

    /* Closing a session must NOT call OPENSSL_thread_stop(), so thread error state survives. */
    ichor_eco_tls_session_free(sess);
    unsigned long after_session_free = err_peek();
    if (after_session_free != before) {
        fprintf(stderr, "session_free unexpectedly tore down OpenSSL thread state (before=%lu after=%lu)\n",
                before, after_session_free);
        ichor_eco_tls_ctx_free(ctx);
        return 54;
    }

    /* Explicit worker-exit hook ichor_tls_thread_stop() MUST tear down thread state. */
    ichor_tls_thread_stop();
    unsigned long after_thread_stop = err_peek();
    ichor_eco_tls_ctx_free(ctx);
    if (after_thread_stop != 0) {
        fprintf(stderr, "ichor_tls_thread_stop did not clear OpenSSL thread state (after=%lu)\n",
                after_thread_stop);
        return 55;
    }
    return 0;
}

/* Test 5: Generational handle table rejects stale handles, double-free, and cross-type handles. */
static int test_generational_handles(void) {
    uint64_t ctx1 = ichor_eco_tls_ctx_new(1);
    if (!ctx1) return 60;
    uint64_t sess1 = ichor_eco_tls_session_new(ctx1, 1, 0, 0);
    if (!sess1) return 61;

    /* Cross-type handle checks */
    if (ichor_eco_tls_ctx_free(sess1) >= 0) return 62;
    if (ichor_eco_tls_ctx_set_verify(sess1, 0) >= 0) return 63;
    if (ichor_eco_tls_session_free(ctx1) >= 0) return 64;
    if (ichor_eco_tls_handshake(ctx1) >= 0) return 65;

    /* Free ctx1; double-free and stale use must fail, even after slot reuse. */
    if (ichor_eco_tls_ctx_free(ctx1) != 0) return 66;
    if (ichor_eco_tls_ctx_free(ctx1) >= 0) return 67;
    if (ichor_eco_tls_ctx_set_verify(ctx1, 0) >= 0) return 68;
    if (ichor_eco_tls_session_new(ctx1, 1, 0, 0) != 0) return 69;

    uint64_t ctx2 = ichor_eco_tls_ctx_new(1);
    if (!ctx2 || ctx2 == ctx1) return 70;
    if (ichor_eco_tls_ctx_free(ctx1) >= 0) return 71;

    /* Free sess1; double-free and stale use must fail, even after slot reuse. */
    if (ichor_eco_tls_session_free(sess1) != 0) return 72;
    if (ichor_eco_tls_session_free(sess1) >= 0) return 73;
    if (ichor_eco_tls_handshake(sess1) >= 0) return 74;
    if (ichor_eco_tls_shutdown(sess1) >= 0) return 75;
    if (ichor_eco_tls_pending_cipher(sess1) != 0) return 76;

    uint64_t sess2 = ichor_eco_tls_session_new(ctx2, 1, 0, 0);
    if (!sess2 || sess2 == sess1) return 77;
    if (ichor_eco_tls_session_free(sess1) >= 0) return 78;

    if (ichor_eco_tls_session_free(sess2) != 0) return 79;
    if (ichor_eco_tls_ctx_free(ctx2) != 0) return 80;
    return 0;
}

/* Test 6: Strict SNI validation (empty / >255 / NUL rejected) and IPv4/IPv6 IP SAN without SNI. */
static int test_strict_sni_and_ip_san(void) {
    uint64_t srv_ctx = ichor_eco_tls_ctx_new(1);
    uint64_t cli_ctx = ichor_eco_tls_ctx_new(0);
    if (!srv_ctx || !cli_ctx) return 81;

    if (ichor_eco_tls_ctx_load_cert_key_pem(
            srv_ctx,
            (uint64_t)(uintptr_t)IP_SAN_CERT_PEM, (int64_t)strlen(IP_SAN_CERT_PEM),
            (uint64_t)(uintptr_t)IP_SAN_KEY_PEM, (int64_t)strlen(IP_SAN_KEY_PEM)) != 0) return 82;
    if (ichor_eco_tls_ctx_load_ca_pem(
            cli_ctx, (uint64_t)(uintptr_t)IP_SAN_CERT_PEM, (int64_t)strlen(IP_SAN_CERT_PEM)) != 0) return 83;

    /* Empty SNI must be rejected when verify_peer == 1 */
    if (ichor_eco_tls_session_new(cli_ctx, 0, 0, 0) != 0) return 84;
    const char* empty_s = "";
    if (ichor_eco_tls_session_new(cli_ctx, 0, (uint64_t)(uintptr_t)empty_s, 0) != 0) return 85;

    /* 256-byte SNI must be rejected */
    char long_sni[257];
    memset(long_sni, 'a', 256);
    long_sni[256] = '\0';
    if (ichor_eco_tls_session_new(cli_ctx, 0, (uint64_t)(uintptr_t)long_sni, 256) != 0) return 86;

    /* Embedded NUL must be rejected */
    const char nul_sni[10] = { 'l', 'o', 'c', 'a', '\0', 'h', 'o', 's', 't', '\0' };
    if (ichor_eco_tls_session_new(cli_ctx, 0, (uint64_t)(uintptr_t)nul_sni, 9) != 0) return 87;

    /* IPv4 ("127.0.0.1"), IPv6 ("::1"), and bracketed IPv6 ("[::1]") must verify via IP SAN with NO SNI */
    const char* valid_ips[] = { "127.0.0.1", "::1", "[::1]" };
    for (int i = 0; i < 3; i++) {
        uint64_t srv_sess = ichor_eco_tls_session_new(srv_ctx, 1, 0, 0);
        uint64_t cli_sess = ichor_eco_tls_session_new(
            cli_ctx, 0, (uint64_t)(uintptr_t)valid_ips[i], (int64_t)strlen(valid_ips[i]));
        if (!srv_sess || !cli_sess) return 88;
        int64_t crc = 0, src = 0;
        int hrc = drive_handshake(cli_sess, srv_sess, &crc, &src);
        char peer_sni[64];
        memset(peer_sni, 0, sizeof(peer_sni));
        int64_t peer_sni_len = ichor_eco_tls_peer_sni(srv_sess, (uint64_t)(uintptr_t)peer_sni, (int64_t)sizeof(peer_sni));
        ichor_eco_tls_session_free(cli_sess);
        ichor_eco_tls_session_free(srv_sess);
        if (hrc != 0) {
            fprintf(stderr, "IP SAN handshake failed for %s: hrc=%d cli=%lld srv=%lld\n",
                    valid_ips[i], hrc, (long long)crc, (long long)src);
            return 89;
        }
        if (peer_sni_len != 0) {
            fprintf(stderr, "expected no SNI for IP literal %s, got len=%lld\n",
                    valid_ips[i], (long long)peer_sni_len);
            return 90;
        }
    }

    /* Mismatched IPv4 and IPv6 literals must fail verification (-2) */
    const char* bad_ips[] = { "127.0.0.2", "::2" };
    for (int i = 0; i < 2; i++) {
        uint64_t srv_sess = ichor_eco_tls_session_new(srv_ctx, 1, 0, 0);
        uint64_t cli_sess = ichor_eco_tls_session_new(
            cli_ctx, 0, (uint64_t)(uintptr_t)bad_ips[i], (int64_t)strlen(bad_ips[i]));
        if (!srv_sess || !cli_sess) return 91;
        int64_t crc = 0, src = 0;
        int hrc = drive_handshake(cli_sess, srv_sess, &crc, &src);
        ichor_eco_tls_session_free(cli_sess);
        ichor_eco_tls_session_free(srv_sess);
        if (hrc == 0 || crc != -2) {
            fprintf(stderr, "expected IP SAN mismatch for %s to fail (-2), got hrc=%d crc=%lld\n",
                    bad_ips[i], hrc, (long long)crc);
            return 92;
        }
    }

    ichor_eco_tls_ctx_free(cli_ctx);
    ichor_eco_tls_ctx_free(srv_ctx);
    return 0;
}

/* Test 7: Closing one TLS session on a thread must not disrupt another active session on the same thread. */
static int test_multi_session_same_thread(const char* fullchain_pem, size_t fullchain_len) {
    uint64_t srv_ctx = ichor_eco_tls_ctx_new(1);
    uint64_t cli_ctx = ichor_eco_tls_ctx_new(0);
    if (!srv_ctx || !cli_ctx) return 93;
    if (ichor_eco_tls_ctx_load_cert_key_pem(
            srv_ctx,
            (uint64_t)(uintptr_t)fullchain_pem, (int64_t)fullchain_len,
            (uint64_t)(uintptr_t)LEAF_KEY_PEM, (int64_t)strlen(LEAF_KEY_PEM)) != 0) return 94;
    if (ichor_eco_tls_ctx_load_ca_pem(
            cli_ctx, (uint64_t)(uintptr_t)ROOT_CA_PEM, (int64_t)strlen(ROOT_CA_PEM)) != 0) return 95;

    const char* sni = "localhost";
    uint64_t s1_srv = ichor_eco_tls_session_new(srv_ctx, 1, 0, 0);
    uint64_t s1_cli = ichor_eco_tls_session_new(cli_ctx, 0, (uint64_t)(uintptr_t)sni, (int64_t)strlen(sni));
    uint64_t s2_srv = ichor_eco_tls_session_new(srv_ctx, 1, 0, 0);
    uint64_t s2_cli = ichor_eco_tls_session_new(cli_ctx, 0, (uint64_t)(uintptr_t)sni, (int64_t)strlen(sni));
    if (!s1_srv || !s1_cli || !s2_srv || !s2_cli) return 96;

    int64_t crc = 0, src = 0;
    if (drive_handshake(s1_cli, s1_srv, &crc, &src) != 0) return 97;

    /* Close session 1 while session 2 has not yet completed handshake/IO. */
    ichor_eco_tls_session_free(s1_cli);
    ichor_eco_tls_session_free(s1_srv);

    if (drive_handshake(s2_cli, s2_srv, &crc, &src) != 0) return 98;
    const char* msg = "session-2-alive";
    if (ichor_eco_tls_write(s2_cli, (uint64_t)(uintptr_t)msg, (int64_t)strlen(msg)) != (int64_t)strlen(msg)) return 99;
    if (pump_bio(s2_cli, s2_srv) <= 0) return 100;
    char rx[32];
    memset(rx, 0, sizeof(rx));
    if (ichor_eco_tls_read(s2_srv, (uint64_t)(uintptr_t)rx, (int64_t)sizeof(rx)) != (int64_t)strlen(msg)) return 101;
    if (memcmp(rx, msg, strlen(msg)) != 0) return 102;

    ichor_eco_tls_session_free(s2_cli);
    ichor_eco_tls_session_free(s2_srv);
    ichor_eco_tls_ctx_free(cli_ctx);
    ichor_eco_tls_ctx_free(srv_ctx);
    return 0;
}

int main(int argc, char** argv) {
    if (argc != 3) return 1;
    if (!ichor_eco_tls_is_available()) return 2;

    size_t full_len = strlen(LEAF_CERT_PEM) + strlen(INTER_CA_PEM);
    char* fullchain = (char*)malloc(full_len + 1);
    if (!fullchain) return 3;
    memcpy(fullchain, LEAF_CERT_PEM, strlen(LEAF_CERT_PEM));
    memcpy(fullchain + strlen(LEAF_CERT_PEM), INTER_CA_PEM, strlen(INTER_CA_PEM) + 1);

    int rc = test_alpn_ctx_free_before_handshake(fullchain, full_len);
    if (rc != 0) { free(fullchain); return rc; }

    rc = test_concurrent_alpn_reload(fullchain, full_len);
    if (rc != 0) { free(fullchain); return rc; }

    rc = test_cert_chains(fullchain, full_len, argv[1], argv[2]);
    if (rc != 0) { free(fullchain); return rc; }

    rc = test_session_free_preserves_thread_state();
    if (rc != 0) { free(fullchain); return rc; }

    rc = test_generational_handles();
    if (rc != 0) { free(fullchain); return rc; }

    rc = test_strict_sni_and_ip_san();
    if (rc != 0) { free(fullchain); return rc; }

    rc = test_multi_session_same_thread(fullchain, full_len);
    free(fullchain);
    if (rc != 0) return rc;

    printf("OK\n");
    return 0;
}
"####;

    let harness_c = work_dir.join("tls_rt_test.c");
    let chain_pem = work_dir.join("fullchain.pem");
    let key_pem = work_dir.join("leaf.key");
    let bin = work_dir.join("tls_rt_test");

    let fullchain_contents = concat!(
        "-----BEGIN CERTIFICATE-----\n",
        "MIIBvjCCAWSgAwIBAgICEAIwCgYIKoZIzj0EAwIwJTEjMCEGA1UEAwwaSWNob3Ig\n",
        "VGVzdCBJbnRlcm1lZGlhdGUgQ0EwIBcNMjUwMTAxMDAwMDAwWhgPMjEyNTAxMDEw\n",
        "MDAwMDBaMBQxEjAQBgNVBAMMCWxvY2FsaG9zdDBZMBMGByqGSM49AgEGCCqGSM49\n",
        "AwEHA0IABAsC3FUD6rOrCzm7CuKdlfgrCGfStb+sSxzZGYkJR9UKy8+qbYRe6gPL\n",
        "H+OCxFfZWjOEvtdnQ//K0GHN89ZgqESjgZIwgY8wDAYDVR0TAQH/BAIwADAOBgNV\n",
        "HQ8BAf8EBAMCB4AwEwYDVR0lBAwwCgYIKwYBBQUHAwEwGgYDVR0RBBMwEYIJbG9j\n",
        "YWxob3N0hwR/AAABMB0GA1UdDgQWBBT6M/h/ToG4eYQorBk8B7zgDeIzEzAfBgNV\n",
        "HSMEGDAWgBRY7YYLLcNnAlfRIpwAknZ2HMnZSTAKBggqhkjOPQQDAgNIADBFAiBt\n",
        "kqBqXKWAWyjKt16u3/W3hX9WlkMuvFSSuCfbZUm/mAIhANtsyrpssYCV6FbVTPK3\n",
        "roKLseiCV1BoA7I4rI99oLTQ\n",
        "-----END CERTIFICATE-----\n",
        "-----BEGIN CERTIFICATE-----\n",
        "MIIBmjCCAUCgAwIBAgICEAEwCgYIKoZIzj0EAwIwHTEbMBkGA1UEAwwSSWNob3Ig\n",
        "VGVzdCBSb290IENBMCAXDTI1MDEwMTAwMDAwMFoYDzIxMjUwMTAxMDAwMDAwWjAl\n",
        "MSMwIQYDVQQDDBpJY2hvciBUZXN0IEludGVybWVkaWF0ZSBDQTBZMBMGByqGSM49\n",
        "AgEGCCqGSM49AwEHA0IABIRCwmew3r7m4mYfnL37+tL77O+fWQwhpNDHx9c2yLEt\n",
        "MpFtA2K508O2pBvQI/0OD8jv8v3UgO8/Md0SYu8+XGKjZjBkMBIGA1UdEwEB/wQI\n",
        "MAYBAf8CAQAwDgYDVR0PAQH/BAQDAgEGMB0GA1UdDgQWBBRY7YYLLcNnAlfRIpwA\n",
        "knZ2HMnZSTAfBgNVHSMEGDAWgBRED1y5CzKVhLYKO8Emzm5EmpACpTAKBggqhkjO\n",
        "PQQDAgNIADBFAiBmynMO0TniqPgUkV67plb6GZ2jzilWYPso8BCSwXi5MgIhAOG6\n",
        "IvKe1H48swMsDLSqbpRBsmxZpNfTDcJTs0IDW+dw\n",
        "-----END CERTIFICATE-----\n"
    );
    let key_contents = concat!(
        "-----BEGIN EC PRIVATE KEY-----\n",
        "MHcCAQEEIGuE517WALTaCr37X2UDtnjkZU9KiGMt+ROwnekxqjJLoAoGCCqGSM49\n",
        "AwEHoUQDQgAECwLcVQPqs6sLObsK4p2V+CsIZ9K1v6xLHNkZiQlH1QrLz6pthF7q\n",
        "A8sf44LEV9laM4S+12dD/8rQYc3z1mCoRA==\n",
        "-----END EC PRIVATE KEY-----\n"
    );

    std::fs::write(&harness_c, c_harness).expect("write tls_rt_test.c");
    std::fs::write(&chain_pem, fullchain_contents).expect("write fullchain.pem");
    std::fs::write(&key_pem, key_contents).expect("write leaf.key");

    let mut cc = Command::new("cc");
    cc.args([
        "-std=c11",
        "-O1",
        "-g",
        "-pthread",
        "-fsanitize=address,undefined",
        "-fno-omit-frame-pointer",
        "-Wall",
        "-Wextra",
        "-Werror",
    ])
    .arg("-I")
    .arg(&runtime_dir)
    .arg(&harness_c)
    .arg(&eco_c)
    .arg("-o")
    .arg(&bin)
    .arg("-lm");
    #[cfg(target_os = "linux")]
    cc.arg("-ldl");

    let build_out = cc.output().expect("compile TLS runtime ASan test harness");
    assert!(
        build_out.status.success(),
        "failed to compile TLS runtime ASan harness:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&build_out.stdout),
        String::from_utf8_lossy(&build_out.stderr)
    );

    let run_out = Command::new(&bin)
        .arg(&chain_pem)
        .arg(&key_pem)
        .env("ASAN_OPTIONS", "detect_leaks=1:abort_on_error=1:symbolize=1")
        .env("UBSAN_OPTIONS", "print_stacktrace=1:halt_on_error=1")
        .output_retry()
        .expect("run TLS runtime ASan test harness");

    let _ = std::fs::remove_dir_all(&work_dir);

    let stdout = String::from_utf8_lossy(&run_out.stdout);
    let stderr = String::from_utf8_lossy(&run_out.stderr);
    assert!(
        run_out.status.success(),
        "TLS runtime ASan harness failed (code={:?}):\nstdout={}\nstderr={}",
        run_out.status.code(),
        stdout,
        stderr
    );
    assert!(
        !stderr.contains("AddressSanitizer") && !stderr.contains("runtime error:"),
        "sanitizer diagnostic in TLS runtime harness:\n{}",
        stderr
    );
    assert_eq!(stdout.trim(), "OK");
}

#[cfg(unix)]
#[test]
fn test_ecosystem_tls_concurrent_handle_safety_tsan_and_asan() {
    let root = workspace_root();
    let runtime_dir = root.join("runtime");
    let eco_c = runtime_dir.join("ichor_eco_rt.c");
    assert!(eco_c.is_file(), "missing {}", eco_c.display());

    let id = ECO_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let work_dir = std::env::temp_dir().join(format!(
        "ichor_tls_tsan_test_{}_{}",
        std::process::id(),
        id
    ));
    std::fs::create_dir_all(&work_dir).expect("create temp dir for TLS TSan/ASan test");

    let c_harness = r####"
#define _POSIX_C_SOURCE 200809L
#include "ichor_eco_rt.h"
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

extern void ichor_tls_thread_stop(void);

static const char ROOT_CA_PEM[] =
"-----BEGIN CERTIFICATE-----\n"
"MIIBbjCCARSgAwIBAgICEAAwCgYIKoZIzj0EAwIwHTEbMBkGA1UEAwwSSWNob3Ig\n"
"VGVzdCBSb290IENBMCAXDTI1MDEwMTAwMDAwMFoYDzIxMjUwMTAxMDAwMDAwWjAd\n"
"MRswGQYDVQQDDBJJY2hvciBUZXN0IFJvb3QgQ0EwWTATBgcqhkjOPQIBBggqhkjO\n"
"PQMBBwNCAAToCFgqV1TwmRfqkt0dRT/ZNSfCRp9MnNHPNToOmPHFU8Od5L8Ds5KT\n"
"ePmg6DdC8CUjH8Zaee6sXoGVfP2j8qV4o0IwQDAPBgNVHRMBAf8EBTADAQH/MA4G\n"
"A1UdDwEB/wQEAwIBBjAdBgNVHQ4EFgQURA9cuQsylYS2CjvBJs5uRJqQAqUwCgYI\n"
"KoZIzj0EAwIDSAAwRQIhAMO7deWdNoNgWgXXadClONQIZu62+LiYzFrXfssdSymY\n"
"AiBdknEQIPAuueg9OmpPl35u9GXDwghd1qQNLJL1zTnLwg==\n"
"-----END CERTIFICATE-----\n";

static const char INTER_CA_PEM[] =
"-----BEGIN CERTIFICATE-----\n"
"MIIBmjCCAUCgAwIBAgICEAEwCgYIKoZIzj0EAwIwHTEbMBkGA1UEAwwSSWNob3Ig\n"
"VGVzdCBSb290IENBMCAXDTI1MDEwMTAwMDAwMFoYDzIxMjUwMTAxMDAwMDAwWjAl\n"
"MSMwIQYDVQQDDBpJY2hvciBUZXN0IEludGVybWVkaWF0ZSBDQTBZMBMGByqGSM49\n"
"AgEGCCqGSM49AwEHA0IABIRCwmew3r7m4mYfnL37+tL77O+fWQwhpNDHx9c2yLEt\n"
"MpFtA2K508O2pBvQI/0OD8jv8v3UgO8/Md0SYu8+XGKjZjBkMBIGA1UdEwEB/wQI\n"
"MAYBAf8CAQAwDgYDVR0PAQH/BAQDAgEGMB0GA1UdDgQWBBRY7YYLLcNnAlfRIpwA\n"
"knZ2HMnZSTAfBgNVHSMEGDAWgBRED1y5CzKVhLYKO8Emzm5EmpACpTAKBggqhkjO\n"
"PQQDAgNIADBFAiBmynMO0TniqPgUkV67plb6GZ2jzilWYPso8BCSwXi5MgIhAOG6\n"
"IvKe1H48swMsDLSqbpRBsmxZpNfTDcJTs0IDW+dw\n"
"-----END CERTIFICATE-----\n";

static const char LEAF_CERT_PEM[] =
"-----BEGIN CERTIFICATE-----\n"
"MIIBvjCCAWSgAwIBAgICEAIwCgYIKoZIzj0EAwIwJTEjMCEGA1UEAwwaSWNob3Ig\n"
"VGVzdCBJbnRlcm1lZGlhdGUgQ0EwIBcNMjUwMTAxMDAwMDAwWhgPMjEyNTAxMDEw\n"
"MDAwMDBaMBQxEjAQBgNVBAMMCWxvY2FsaG9zdDBZMBMGByqGSM49AgEGCCqGSM49\n"
"AwEHA0IABAsC3FUD6rOrCzm7CuKdlfgrCGfStb+sSxzZGYkJR9UKy8+qbYRe6gPL\n"
"H+OCxFfZWjOEvtdnQ//K0GHN89ZgqESjgZIwgY8wDAYDVR0TAQH/BAIwADAOBgNV\n"
"HQ8BAf8EBAMCB4AwEwYDVR0lBAwwCgYIKwYBBQUHAwEwGgYDVR0RBBMwEYIJbG9j\n"
"YWxob3N0hwR/AAABMB0GA1UdDgQWBBT6M/h/ToG4eYQorBk8B7zgDeIzEzAfBgNV\n"
"HSMEGDAWgBRY7YYLLcNnAlfRIpwAknZ2HMnZSTAKBggqhkjOPQQDAgNIADBFAiBt\n"
"kqBqXKWAWyjKt16u3/W3hX9WlkMuvFSSuCfbZUm/mAIhANtsyrpssYCV6FbVTPK3\n"
"roKLseiCV1BoA7I4rI99oLTQ\n"
"-----END CERTIFICATE-----\n";

static const char LEAF_KEY_PEM[] =
"-----BEGIN EC PRIVATE KEY-----\n"
"MHcCAQEEIGuE517WALTaCr37X2UDtnjkZU9KiGMt+ROwnekxqjJLoAoGCCqGSM49\n"
"AwEHoUQDQgAECwLcVQPqs6sLObsK4p2V+CsIZ9K1v6xLHNkZiQlH1QrLz6pthF7q\n"
"A8sf44LEV9laM4S+12dD/8rQYc3z1mCoRA==\n"
"-----END EC PRIVATE KEY-----\n";

/* ============================================================================
 * Scenario 1: Concurrent operations on a single shared TLS session handle
 * ============================================================================ */

typedef struct {
    uint64_t cli_sess;
    uint64_t srv_sess;
    int worker_id;
} shared_sess_arg_t;

static void* shared_sess_worker(void* arg) {
    shared_sess_arg_t* a = (shared_sess_arg_t*)arg;
    unsigned char buf[1024];
    char meta[64];
    const char* payload = "concurrent-tls-payload";
    for (int i = 0; i < 60; i++) {
        (void)ichor_eco_tls_handshake(a->cli_sess);
        int64_t n = ichor_eco_tls_drain_cipher(a->cli_sess, (uint64_t)(uintptr_t)buf, (int64_t)sizeof(buf));
        if (n > 0) {
            (void)ichor_eco_tls_feed_cipher(a->srv_sess, (uint64_t)(uintptr_t)buf, n);
        }
        (void)ichor_eco_tls_handshake(a->srv_sess);
        n = ichor_eco_tls_drain_cipher(a->srv_sess, (uint64_t)(uintptr_t)buf, (int64_t)sizeof(buf));
        if (n > 0) {
            (void)ichor_eco_tls_feed_cipher(a->cli_sess, (uint64_t)(uintptr_t)buf, n);
        }
        (void)ichor_eco_tls_pending_cipher(a->cli_sess);
        (void)ichor_eco_tls_pending_cipher(a->srv_sess);
        (void)ichor_eco_tls_alpn_selected(a->cli_sess, (uint64_t)(uintptr_t)meta, (int64_t)sizeof(meta));
        (void)ichor_eco_tls_protocol_version(a->cli_sess);
        (void)ichor_eco_tls_peer_sni(a->srv_sess, (uint64_t)(uintptr_t)meta, (int64_t)sizeof(meta));
        if ((i + a->worker_id) % 3 == 0) {
            (void)ichor_eco_tls_write(a->cli_sess, (uint64_t)(uintptr_t)payload, (int64_t)strlen(payload));
            (void)ichor_eco_tls_read(a->srv_sess, (uint64_t)(uintptr_t)buf, (int64_t)sizeof(buf));
        }
    }
    (void)ichor_eco_tls_shutdown(a->cli_sess);
    (void)ichor_eco_tls_shutdown(a->srv_sess);
    ichor_tls_thread_stop();
    return NULL;
}

static int test_concurrent_shared_session(const char* fullchain, size_t full_len) {
    uint64_t srv_ctx = ichor_eco_tls_ctx_new(1);
    uint64_t cli_ctx = ichor_eco_tls_ctx_new(0);
    if (!srv_ctx || !cli_ctx) return 10;

    if (ichor_eco_tls_ctx_load_cert_key_pem(
            srv_ctx,
            (uint64_t)(uintptr_t)fullchain, (int64_t)full_len,
            (uint64_t)(uintptr_t)LEAF_KEY_PEM, (int64_t)strlen(LEAF_KEY_PEM)) != 0) {
        return 11;
    }
    if (ichor_eco_tls_ctx_load_ca_pem(
            cli_ctx, (uint64_t)(uintptr_t)ROOT_CA_PEM, (int64_t)strlen(ROOT_CA_PEM)) != 0) {
        return 12;
    }
    const char* protos = "h2,http/1.1";
    if (ichor_eco_tls_ctx_set_alpn(srv_ctx, (uint64_t)(uintptr_t)protos, (int64_t)strlen(protos)) != 0) return 13;
    if (ichor_eco_tls_ctx_set_alpn(cli_ctx, (uint64_t)(uintptr_t)protos, (int64_t)strlen(protos)) != 0) return 14;

    const char* sni = "localhost";
    uint64_t srv_sess = ichor_eco_tls_session_new(srv_ctx, 1, 0, 0);
    uint64_t cli_sess = ichor_eco_tls_session_new(cli_ctx, 0, (uint64_t)(uintptr_t)sni, (int64_t)strlen(sni));
    if (!srv_sess || !cli_sess) return 15;

    pthread_t threads[4];
    shared_sess_arg_t args[4];
    for (int i = 0; i < 4; i++) {
        args[i].cli_sess = cli_sess;
        args[i].srv_sess = srv_sess;
        args[i].worker_id = i;
        if (pthread_create(&threads[i], NULL, shared_sess_worker, &args[i]) != 0) return 16;
    }
    for (int i = 0; i < 4; i++) {
        pthread_join(threads[i], NULL);
    }

    if (ichor_eco_tls_session_free(cli_sess) != 0) return 17;
    if (ichor_eco_tls_session_free(srv_sess) != 0) return 18;
    if (ichor_eco_tls_ctx_free(cli_ctx) != 0) return 19;
    if (ichor_eco_tls_ctx_free(srv_ctx) != 0) return 20;
    return 0;
}

/* ============================================================================
 * Scenario 2: Concurrent context mutations + concurrent session_new
 * ============================================================================ */

typedef struct {
    uint64_t cli_ctx;
    uint64_t srv_ctx;
    const char* fullchain;
    size_t full_len;
    _Atomic int stop;
    _Atomic int errors;
} shared_ctx_arg_t;

static void* cli_ctx_mutator_thread(void* arg) {
    shared_ctx_arg_t* a = (shared_ctx_arg_t*)arg;
    const char* p1 = "h2,http/1.1";
    const char* p2 = "http/1.1,h2";
    int i = 0;
    while (!atomic_load_explicit(&a->stop, memory_order_acquire)) {
        const char* p = (i & 1) ? p1 : p2;
        if (ichor_eco_tls_ctx_set_alpn(a->cli_ctx, (uint64_t)(uintptr_t)p, (int64_t)strlen(p)) != 0) {
            atomic_fetch_add(&a->errors, 1);
            break;
        }
        if (ichor_eco_tls_ctx_set_verify(a->cli_ctx, (i & 1) ? 1 : 0) != 0) {
            atomic_fetch_add(&a->errors, 1);
            break;
        }
        if ((i % 4) == 0) {
            /* Duplicate CA additions are harmlessly rejected by OpenSSL X509_STORE,
             * so we only require no crash or race. */
            (void)ichor_eco_tls_ctx_load_ca_pem(
                a->cli_ctx, (uint64_t)(uintptr_t)ROOT_CA_PEM, (int64_t)strlen(ROOT_CA_PEM));
        }
        i++;
    }
    ichor_tls_thread_stop();
    return NULL;
}

static void* srv_ctx_mutator_thread(void* arg) {
    shared_ctx_arg_t* a = (shared_ctx_arg_t*)arg;
    const char* p1 = "h2,http/1.1";
    const char* p2 = "http/1.1,h2";
    int i = 0;
    while (!atomic_load_explicit(&a->stop, memory_order_acquire)) {
        const char* p = (i & 1) ? p1 : p2;
        if (ichor_eco_tls_ctx_set_alpn(a->srv_ctx, (uint64_t)(uintptr_t)p, (int64_t)strlen(p)) != 0) {
            atomic_fetch_add(&a->errors, 1);
            break;
        }
        if (ichor_eco_tls_ctx_load_cert_key_pem(
                a->srv_ctx,
                (uint64_t)(uintptr_t)a->fullchain, (int64_t)a->full_len,
                (uint64_t)(uintptr_t)LEAF_KEY_PEM, (int64_t)strlen(LEAF_KEY_PEM)) != 0) {
            atomic_fetch_add(&a->errors, 1);
            break;
        }
        i++;
    }
    ichor_tls_thread_stop();
    return NULL;
}

static void* ctx_session_creator_thread(void* arg) {
    shared_ctx_arg_t* a = (shared_ctx_arg_t*)arg;
    const char* sni = "localhost";
    for (int i = 0; i < 80; i++) {
        uint64_t cs = ichor_eco_tls_session_new(
            a->cli_ctx, 0, (uint64_t)(uintptr_t)sni, (int64_t)strlen(sni));
        if (!cs) {
            atomic_fetch_add(&a->errors, 1);
            break;
        }
        uint64_t ss = ichor_eco_tls_session_new(a->srv_ctx, 1, 0, 0);
        if (!ss) {
            ichor_eco_tls_session_free(cs);
            atomic_fetch_add(&a->errors, 1);
            break;
        }
        ichor_eco_tls_session_free(cs);
        ichor_eco_tls_session_free(ss);
    }
    ichor_tls_thread_stop();
    return NULL;
}

static int test_concurrent_ctx_mutation_and_session_new(const char* fullchain, size_t full_len) {
    uint64_t srv_ctx = ichor_eco_tls_ctx_new(1);
    uint64_t cli_ctx = ichor_eco_tls_ctx_new(0);
    if (!srv_ctx || !cli_ctx) return 30;

    if (ichor_eco_tls_ctx_load_cert_key_pem(
            srv_ctx,
            (uint64_t)(uintptr_t)fullchain, (int64_t)full_len,
            (uint64_t)(uintptr_t)LEAF_KEY_PEM, (int64_t)strlen(LEAF_KEY_PEM)) != 0) {
        return 31;
    }

    shared_ctx_arg_t arg;
    arg.cli_ctx = cli_ctx;
    arg.srv_ctx = srv_ctx;
    arg.fullchain = fullchain;
    arg.full_len = full_len;
    atomic_init(&arg.stop, 0);
    atomic_init(&arg.errors, 0);

    pthread_t cli_mut, srv_mut;
    pthread_t readers[3];
    if (pthread_create(&cli_mut, NULL, cli_ctx_mutator_thread, &arg) != 0) return 32;
    if (pthread_create(&srv_mut, NULL, srv_ctx_mutator_thread, &arg) != 0) return 33;
    for (int i = 0; i < 3; i++) {
        if (pthread_create(&readers[i], NULL, ctx_session_creator_thread, &arg) != 0) return 34;
    }
    for (int i = 0; i < 3; i++) {
        pthread_join(readers[i], NULL);
    }
    atomic_store_explicit(&arg.stop, 1, memory_order_release);
    pthread_join(cli_mut, NULL);
    pthread_join(srv_mut, NULL);

    ichor_eco_tls_ctx_free(cli_ctx);
    ichor_eco_tls_ctx_free(srv_ctx);
    return atomic_load(&arg.errors) == 0 ? 0 : 35;
}

/* ============================================================================
 * Scenario 3: Concurrent session_free and ctx_free during active operations
 * ============================================================================ */

typedef struct {
    uint64_t sess;
    _Atomic int started;
} sess_free_race_arg_t;

static void* sess_race_op_worker(void* arg) {
    sess_free_race_arg_t* a = (sess_free_race_arg_t*)arg;
    unsigned char buf[256];
    char meta[32];
    atomic_fetch_add_explicit(&a->started, 1, memory_order_release);
    for (int i = 0; i < 30; i++) {
        (void)ichor_eco_tls_handshake(a->sess);
        (void)ichor_eco_tls_pending_cipher(a->sess);
        (void)ichor_eco_tls_drain_cipher(a->sess, (uint64_t)(uintptr_t)buf, (int64_t)sizeof(buf));
        (void)ichor_eco_tls_protocol_version(a->sess);
        (void)ichor_eco_tls_alpn_selected(a->sess, (uint64_t)(uintptr_t)meta, (int64_t)sizeof(meta));
    }
    ichor_tls_thread_stop();
    return NULL;
}

static void* sess_race_free_worker(void* arg) {
    sess_free_race_arg_t* a = (sess_free_race_arg_t*)arg;
    while (atomic_load_explicit(&a->started, memory_order_acquire) < 2) {
        /* spin briefly so ops are active */
    }
    (void)ichor_eco_tls_session_free(a->sess);
    ichor_tls_thread_stop();
    return NULL;
}

typedef struct {
    uint64_t ctx;
    _Atomic int started;
} ctx_free_race_arg_t;

static void* ctx_race_reader_worker(void* arg) {
    ctx_free_race_arg_t* a = (ctx_free_race_arg_t*)arg;
    const char* sni = "localhost";
    atomic_fetch_add_explicit(&a->started, 1, memory_order_release);
    for (int i = 0; i < 20; i++) {
        uint64_t s = ichor_eco_tls_session_new(a->ctx, 0, (uint64_t)(uintptr_t)sni, (int64_t)strlen(sni));
        if (s) {
            (void)ichor_eco_tls_session_free(s);
        }
    }
    ichor_tls_thread_stop();
    return NULL;
}

static void* ctx_race_mutator_worker(void* arg) {
    ctx_free_race_arg_t* a = (ctx_free_race_arg_t*)arg;
    const char* protos = "h2,http/1.1";
    atomic_fetch_add_explicit(&a->started, 1, memory_order_release);
    for (int i = 0; i < 20; i++) {
        (void)ichor_eco_tls_ctx_set_alpn(a->ctx, (uint64_t)(uintptr_t)protos, (int64_t)strlen(protos));
        (void)ichor_eco_tls_ctx_set_verify(a->ctx, i & 1);
    }
    ichor_tls_thread_stop();
    return NULL;
}

static void* ctx_race_free_worker(void* arg) {
    ctx_free_race_arg_t* a = (ctx_free_race_arg_t*)arg;
    while (atomic_load_explicit(&a->started, memory_order_acquire) < 2) {
        /* spin briefly so ops are active */
    }
    (void)ichor_eco_tls_ctx_free(a->ctx);
    ichor_tls_thread_stop();
    return NULL;
}

static int test_concurrent_free_during_active_ops(void) {
    uint64_t base_ctx = ichor_eco_tls_ctx_new(0);
    if (!base_ctx) return 40;
    const char* sni = "localhost";

    for (int round = 0; round < 16; round++) {
        uint64_t sess = ichor_eco_tls_session_new(
            base_ctx, 0, (uint64_t)(uintptr_t)sni, (int64_t)strlen(sni));
        if (!sess) {
            ichor_eco_tls_ctx_free(base_ctx);
            return 41;
        }
        sess_free_race_arg_t sarg;
        sarg.sess = sess;
        atomic_init(&sarg.started, 0);

        pthread_t ops[3];
        pthread_t closer;
        for (int i = 0; i < 3; i++) {
            if (pthread_create(&ops[i], NULL, sess_race_op_worker, &sarg) != 0) return 42;
        }
        if (pthread_create(&closer, NULL, sess_race_free_worker, &sarg) != 0) return 43;
        for (int i = 0; i < 3; i++) {
            pthread_join(ops[i], NULL);
        }
        pthread_join(closer, NULL);
    }
    ichor_eco_tls_ctx_free(base_ctx);

    for (int round = 0; round < 16; round++) {
        uint64_t ctx = ichor_eco_tls_ctx_new(0);
        if (!ctx) return 44;
        ctx_free_race_arg_t carg;
        carg.ctx = ctx;
        atomic_init(&carg.started, 0);

        pthread_t r1, r2, mut, closer;
        if (pthread_create(&r1, NULL, ctx_race_reader_worker, &carg) != 0) return 45;
        if (pthread_create(&r2, NULL, ctx_race_reader_worker, &carg) != 0) return 46;
        if (pthread_create(&mut, NULL, ctx_race_mutator_worker, &carg) != 0) return 47;
        if (pthread_create(&closer, NULL, ctx_race_free_worker, &carg) != 0) return 48;
        pthread_join(r1, NULL);
        pthread_join(r2, NULL);
        pthread_join(mut, NULL);
        pthread_join(closer, NULL);
    }

    return 0;
}

int main(void) {
    if (!ichor_eco_tls_is_available()) return 2;

    size_t full_len = strlen(LEAF_CERT_PEM) + strlen(INTER_CA_PEM);
    char* fullchain = (char*)malloc(full_len + 1);
    if (!fullchain) return 3;
    memcpy(fullchain, LEAF_CERT_PEM, strlen(LEAF_CERT_PEM));
    memcpy(fullchain + strlen(LEAF_CERT_PEM), INTER_CA_PEM, strlen(INTER_CA_PEM) + 1);

    int rc = test_concurrent_shared_session(fullchain, full_len);
    if (rc != 0) { free(fullchain); return rc; }

    rc = test_concurrent_ctx_mutation_and_session_new(fullchain, full_len);
    if (rc != 0) { free(fullchain); return rc; }

    rc = test_concurrent_free_during_active_ops();
    free(fullchain);
    if (rc != 0) return rc;

    printf("OK\n");
    return 0;
}
"####;

    let harness_c = work_dir.join("tls_tsan_test.c");
    std::fs::write(&harness_c, c_harness).expect("write tls_tsan_test.c");

    struct SanitizerConfig<'a> {
        label: &'a str,
        san_flag: &'a str,
        envs: &'a [(&'a str, &'a str)],
    }

    let configs = [
        SanitizerConfig {
            label: "tsan",
            san_flag: "-fsanitize=thread",
            envs: &[("TSAN_OPTIONS", "halt_on_error=1:second_deadlock_stack=1")],
        },
        SanitizerConfig {
            label: "asan",
            san_flag: "-fsanitize=address,undefined",
            envs: &[
                ("ASAN_OPTIONS", "detect_leaks=1:abort_on_error=1:symbolize=1"),
                ("UBSAN_OPTIONS", "print_stacktrace=1:halt_on_error=1"),
            ],
        },
    ];

    for cfg in configs {
        let label = cfg.label;
        let san_flag = cfg.san_flag;
        let envs = cfg.envs;
        let bin = work_dir.join(format!("tls_concurrent_{}", label));
        let mut cc = Command::new("cc");
        cc.args([
            "-std=c11",
            "-O1",
            "-g",
            "-pthread",
            san_flag,
            "-fno-omit-frame-pointer",
            "-Wall",
            "-Wextra",
            "-Werror",
        ])
        .arg("-I")
        .arg(&runtime_dir)
        .arg(&harness_c)
        .arg(&eco_c)
        .arg("-o")
        .arg(&bin)
        .arg("-lm");
        #[cfg(target_os = "linux")]
        cc.arg("-ldl");

        let build_out = cc
            .output()
            .unwrap_or_else(|e| panic!("compile TLS {} harness: {}", label, e));
        assert!(
            build_out.status.success(),
            "failed to compile TLS {} harness:\nstdout={}\nstderr={}",
            label,
            String::from_utf8_lossy(&build_out.stdout),
            String::from_utf8_lossy(&build_out.stderr)
        );

        let mut run_cmd = Command::new(&bin);
        for (k, v) in envs {
            run_cmd.env(k, v);
        }
        let run_out = run_cmd
            .output_retry()
            .unwrap_or_else(|e| panic!("run TLS {} harness: {}", label, e));
        let stdout = String::from_utf8_lossy(&run_out.stdout);
        let stderr = String::from_utf8_lossy(&run_out.stderr);
        assert!(
            run_out.status.success(),
            "TLS {} harness failed (code={:?}):\nstdout={}\nstderr={}",
            label,
            run_out.status.code(),
            stdout,
            stderr
        );
        assert!(
            !stderr.contains("ThreadSanitizer")
                && !stderr.contains("AddressSanitizer")
                && !stderr.contains("runtime error:"),
            "sanitizer diagnostic in TLS {} harness:\n{}",
            label,
            stderr
        );
        assert_eq!(stdout.trim(), "OK");
    }

    let _ = std::fs::remove_dir_all(&work_dir);
}

#[test]
fn test_ecosystem_sqlite_concurrent_processes_isolated() {
    let path = workspace_root().join("std/db/sqlite_test.ichor");
    let id = ECO_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let bin = std::env::temp_dir().join(format!(
        "ichor_eco_sqlite_concurrent_{}_{}",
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
    compile_file(&path, &opts).unwrap_or_else(|diags| {
        let src = std::fs::read_to_string(&path).unwrap_or_default();
        panic!(
            "failed to compile `std/db/sqlite_test.ichor`:\n{}",
            render_diagnostics("std/db/sqlite_test.ichor", &src, &diags)
        );
    });

    let mut children = Vec::new();
    for _ in 0..8 {
        let child = Command::new(&bin)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("failed to spawn concurrent sqlite_test binary");
        children.push(child);
    }

    for (idx, child) in children.into_iter().enumerate() {
        let output = child
            .wait_with_output()
            .expect("failed to wait for concurrent sqlite_test child");
        assert_eq!(
            output.status.code(),
            Some(0),
            "concurrent sqlite_test child {} failed: stdout={}, stderr={}",
            idx,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "0",
            "concurrent sqlite_test child {} returned non-zero result",
            idx
        );
    }

    let _ = std::fs::remove_file(&bin);
}

