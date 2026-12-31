use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use ichor_driver::{
    compile_file, render_diagnostics, Backend, CompileOptions, EmitKind, ExecCommandExt,
    SanitizerMode,
};

static ECO_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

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
        let id = ECO_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let src_path = workspace_root().join(format!(
            "target/ichor_short_circuit_{}_{}.ichor",
            std::process::id(),
            id
        ));
        let bin_path = std::env::temp_dir().join(format!(
            "ichor_short_circuit_{}_{}",
            std::process::id(),
            id
        ));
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
    if !has_h2_curl {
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

    let id = ECO_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let src_path = workspace_root().join(format!(
        "target/ichor_h2c_interop_srv_{}_{}.ichor",
        std::process::id(),
        id
    ));
    let bin_path = std::env::temp_dir().join(format!(
        "ichor_h2c_interop_srv_{}_{}",
        std::process::id(),
        id
    ));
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

    // 2. SQLite dynamic bridge (availability + in-memory open/close)
    if eco_sqlite_is_available() {
        let db = eco_sqlite_open(0 as u64, 0);
        if db == (0 as u64) { return 9; }
        if eco_sqlite_close(db) != 0 { return 10; }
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
