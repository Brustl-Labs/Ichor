mod common;

use common::{execute_compiled_binary, temp_bin_path, temp_path, workspace_root};
use ichor_driver::{
    compile_file, render_diagnostics, Backend, CompileOptions, EmitKind,
};

fn run_ichor(source: &str, label: &str, backend: Backend) -> String {
    let src_path = temp_path(label, "ichor");
    let bin = temp_bin_path(label);
    std::fs::write(&src_path, source).expect("write temp ichor source");
    std::env::set_var("ICHOR_STD_PATH", workspace_root().join("std"));
    let opts = CompileOptions {
        backend,
        opt_level: 1,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        ..Default::default()
    };
    let res = compile_file(&src_path, &opts);
    let _ = std::fs::remove_file(&src_path);
    if let Err(diags) = res {
        panic!(
            "{} failed to compile:\n{}",
            label,
            render_diagnostics(label, source, &diags)
        );
    }
    let out = execute_compiled_binary(&bin);
    let _ = std::fs::remove_file(&bin);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{} exited with {:?} (signal?): stdout={} stderr={}",
        label,
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
fn string_i64_min_formatting_and_parse_overflow_no_sigill() {
    let src = r#"
import std::prelude;

fn main() {
    let i64_max = 9223372036854775807;
    let i64_min = (0 - i64_max) - 1;

    let s_min = string_from_i64(i64_min);
    println_str(string_as_str(&s_min));
    string_free(s_min);

    let s_max = string_from_i64(i64_max);
    println_str(string_as_str(&s_max));
    string_free(s_max);

    let s_zero = string_from_i64(0);
    println_str(string_as_str(&s_zero));
    string_free(s_zero);

    let p_min = str_parse_i64("-9223372036854775808");
    println_i64(if p_min.ok && p_min.value == i64_min { 1 } else { 0 });

    let p_max = str_parse_i64("9223372036854775807");
    println_i64(if p_max.ok && p_max.value == i64_max { 1 } else { 0 });

    let ov1 = str_parse_i64("9223372036854775808");
    println_i64(if !ov1.ok && ov1.value == 0 { 1 } else { 0 });

    let ov2 = str_parse_i64("-9223372036854775809");
    println_i64(if !ov2.ok && ov2.value == 0 { 1 } else { 0 });

    let ov3 = str_parse_i64("99999999999999999999");
    println_i64(if !ov3.ok && ov3.value == 0 { 1 } else { 0 });

    let ov4 = str_parse_i64("-99999999999999999999");
    println_i64(if !ov4.ok && ov4.value == 0 { 1 } else { 0 });
}
"#;
    let out = run_ichor(src, "string_overflow", Backend::C);
    assert_eq!(
        out,
        "-9223372036854775808\n9223372036854775807\n0\n1\n1\n1\n1\n1\n1\n"
    );
}

#[test]
fn string_utf8_validation_and_char_boundary_apis() {
    let src = r#"
import std::prelude;

fn main() {
    // Valid ASCII & multibyte UTF-8 ("aé€😀")
    let valid = "aé€😀";
    println_i64(if str_is_valid_utf8(valid) { 1 } else { 0 });
    // Byte offsets: 'a'=0..1, 'é'=1..3, '€'=3..6, '😀'=6..10
    println_i64(if str_is_char_boundary(valid, 0) { 1 } else { 0 });
    println_i64(if str_is_char_boundary(valid, 1) { 1 } else { 0 });
    println_i64(if str_is_char_boundary(valid, 2) { 1 } else { 0 });
    println_i64(if str_is_char_boundary(valid, 3) { 1 } else { 0 });
    println_i64(if str_is_char_boundary(valid, 6) { 1 } else { 0 });
    println_i64(if str_is_char_boundary(valid, 10) { 1 } else { 0 });

    // Checked slice rejects mid-character index and accepts boundary indices
    println_i64(if option_is_none::<str>(str_slice_checked(valid, 0, 2)) { 1 } else { 0 });
    match str_slice_checked(valid, 1, 6) {
        Option::Some(sub) => println_i64(str_len(sub)),
        Option::None => println_i64(-1),
    }

    // Invalid UTF-8 raw sequences: overlong, surrogate, > U+10FFFF, lone continuation
    // SAFETY: Test allocates an owned buffer.
    let buf = unsafe { mem_alloc(8, 1) };
    // 1) Overlong 2-byte: 0xC0 0xAF
    // SAFETY: Test writes a byte within bounds.
    unsafe { mem_write_u8(buf, 0, 192); }
    // SAFETY: Test writes a byte within bounds.
    unsafe { mem_write_u8(buf, 1, 175); }
    println_i64(if !utf8_is_valid_raw(buf, 2) { 1 } else { 0 });

    // 2) UTF-16 surrogate U+D800: 0xED 0xA0 0x80
    // SAFETY: Test writes a byte within bounds.
    unsafe { mem_write_u8(buf, 0, 237); }
    // SAFETY: Test writes a byte within bounds.
    unsafe { mem_write_u8(buf, 1, 160); }
    // SAFETY: Test writes a byte within bounds.
    unsafe { mem_write_u8(buf, 2, 128); }
    println_i64(if !utf8_is_valid_raw(buf, 3) { 1 } else { 0 });

    // 3) Above U+10FFFF: 0xF4 0x90 0x80 0x80
    // SAFETY: Test writes a byte within bounds.
    unsafe { mem_write_u8(buf, 0, 244); }
    // SAFETY: Test writes a byte within bounds.
    unsafe { mem_write_u8(buf, 1, 144); }
    // SAFETY: Test writes a byte within bounds.
    unsafe { mem_write_u8(buf, 2, 128); }
    // SAFETY: Test writes a byte within bounds.
    unsafe { mem_write_u8(buf, 3, 128); }
    println_i64(if !utf8_is_valid_raw(buf, 4) { 1 } else { 0 });

    // 4) Checked push byte rejects non-ASCII
    let mut owned = string_from("ok");
    println_i64(if !string_push_byte_checked(&mut owned, 200) { 1 } else { 0 });
    println_i64(if string_push_byte_checked(&mut owned, 33) { 1 } else { 0 });
    println_str(string_as_str(&owned));
    string_free(owned);

    // 5) Checked truncate rejects mid-char boundary
    let mut mb = string_from(valid);
    println_i64(if !string_truncate_checked(&mut mb, 2) { 1 } else { 0 });
    println_i64(if string_truncate_checked(&mut mb, 3) { 1 } else { 0 });
    println_i64(string_len(&mb));
    string_free(mb);

    // SAFETY: Test frees an allocated buffer with matching layout.
    unsafe { mem_dealloc(buf, 8, 1); }
}
"#;
    let out = run_ichor(src, "string_utf8", Backend::C);
    assert_eq!(out, "1\n1\n1\n0\n1\n1\n1\n1\n5\n1\n1\n1\n1\n1\nok!\n1\n1\n3\n");
}

#[test]
fn env_var_and_current_dir_return_independent_owned_copies() {
    let src = r#"
import std::prelude;
import std::env;

fn main() {
    let _ = env_set_var("ICHOR_OWNED_ENV_TEST", "first_value_123");
    match env_var("ICHOR_OWNED_ENV_TEST") {
        Option::Some(v1) => {
            let _ = env_set_var("ICHOR_OWNED_ENV_TEST", "second_completely_different_value_456789");
            println_str(string_as_str(&v1));
            match env_var("ICHOR_OWNED_ENV_TEST") {
                Option::Some(v2) => {
                    println_str(string_as_str(&v2));
                    println_i64(if v1.ptr != v2.ptr { 1 } else { 0 });
                    string_free(v2);
                }
                Option::None => println_str("NONE2"),
            }
            string_free(v1);
        }
        Option::None => println_str("NONE1"),
    }

    match env_current_dir() {
        Option::Some(c1) => {
            match env_current_dir() {
                Option::Some(c2) => {
                    println_i64(if str_eq(string_as_str(&c1), string_as_str(&c2)) { 1 } else { 0 });
                    println_i64(if c1.ptr != c2.ptr { 1 } else { 0 });
                    string_free(c2);
                }
                Option::None => println_i64(0),
            }
            string_free(c1);
        }
        Option::None => println_i64(0),
    }
}
"#;
    let out = run_ichor(src, "env_owned", Backend::C);
    assert_eq!(
        out,
        "first_value_123\nsecond_completely_different_value_456789\n1\n1\n1\n"
    );
}

#[test]
fn time_portable_monotonic_clock_and_error_visibility() {
    let time_src =
        std::fs::read_to_string(workspace_root().join("std/time.ichor")).expect("read std/time.ichor");
    assert!(
        !time_src.contains("1 as i32"),
        "std/time.ichor must not hardcode Linux CLOCK_MONOTONIC = 1"
    );
    assert!(
        !time_src.contains("Instant { secs: 0, nanos: 0 }"),
        "std/time.ichor must not silently return zero Instant on error"
    );

    let src = r#"
import std::prelude;
import std::time;
import std::sys::ffi;

fn main() {
    match instant_try_now() {
        Result::Ok(t0) => {
            let non_neg = if t0.secs >= 0 && t0.nanos >= 0 { 1 } else { 0 };
            let t1 = instant_now();
            let dt = instant_duration_since(t1, t0);
            println_i64(non_neg);
            println_i64(if duration_as_nanos(dt) >= 0 { 1 } else { 0 });
        }
        Result::Err(_) => println_i64(0),
    }
    // Verify C runtime returns negative -EINVAL on NULL out pointers
    // SAFETY: Passing 0 is validated by `ichor_rt_clock_monotonic` before dereferencing.
    let bad_rc = unsafe { ichor_rt_clock_monotonic(0 as u64, 0 as u64) };
    println_i64(if bad_rc < 0 { 1 } else { 0 });
}
"#;
    let out = run_ichor(src, "time_portable", Backend::C);
    assert_eq!(out, "1\n1\n1\n");
}

#[test]
fn fs_read_file_async_and_read_to_string_error_and_utf8_checks() {
    let bad_utf8_path = std::env::temp_dir().join(format!(
        "ichor_harden_bad_utf8_{}.bin",
        std::process::id()
    ));
    let large_utf8_path = std::env::temp_dir().join(format!(
        "ichor_harden_large_utf8_{}.txt",
        std::process::id()
    ));
    std::fs::write(&bad_utf8_path, [0xFFu8, 0xFEu8, 0x80u8]).expect("write invalid utf8");
    let large_content = "ichor-line-0123456789\n".repeat(400); // > 8192 bytes (> initial 4096 cap)
    std::fs::write(&large_utf8_path, &large_content).expect("write large utf8");

    let src_low_level = r#"
import std::prelude;
import std::fs::file;
import std::fs::async_file;

async fn check_async_dir_read() -> i64 {
    let dir_path = "/tmp";
    let fb = await fs_read_file_async(str_ptr(dir_path), str_len(dir_path));
    if fb.err < 0 && fb.ptr == (0 as u64) {
        return 1;
    }
    fs_free_file_bytes(fb);
    return 0;
}

fn main() {
    // 1. Sync fs_read_file on a directory must propagate negative errno (-EISDIR), not err: 0
    let dir_path = "/tmp";
    let sync_fb = fs_read_file(str_ptr(dir_path), str_len(dir_path));
    println_i64(if sync_fb.err < 0 && sync_fb.ptr == (0 as u64) { 1 } else { 0 });
    fs_free_file_bytes(sync_fb);

    // 2. Async fs_read_file_async on a directory must propagate negative errno, not err: 0
    let async_ok = block_on(check_async_dir_read());
    println_i64(async_ok);
}
"#;
    let out_ll = run_ichor(src_low_level, "fs_file_and_async_errors", Backend::C);
    assert_eq!(out_ll, "1\n1\n");

    let src_high_level = format!(
        r#"
import std::prelude;
import std::fs;

fn main() {{
    // 3. fs_read_to_string rejects invalid UTF-8 with negative error (-84)
    let bad = fs_read_to_string("{bad}");
    println_i64(if result_is_err::<String, i64>(bad) {{ 1 }} else {{ 0 }});

    // 4. fs_read_to_string dynamically reads > 8 KiB file accurately
    match fs_read_to_string("{large}") {{
        Result::Ok(s) => {{
            println_i64(string_len(&s));
            string_free(s);
        }}
        Result::Err(e) => println_i64(e),
    }}

    // 5. fs_read_to_string dynamically reads /proc/version (fstat st_size == 0 on Linux)
    match fs_read_to_string("/proc/version") {{
        Result::Ok(pv) => {{
            println_i64(if string_len(&pv) > 0 {{ 1 }} else {{ 0 }});
            string_free(pv);
        }}
        Result::Err(_) => println_i64(0),
    }}
}}
"#,
        bad = bad_utf8_path.display(),
        large = large_utf8_path.display()
    );

    let out_hl = run_ichor(&src_high_level, "fs_read_to_string_utf8", Backend::C);
    let _ = std::fs::remove_file(&bad_utf8_path);
    let _ = std::fs::remove_file(&large_utf8_path);

    let expected_proc = if cfg!(target_os = "linux") { "1" } else { "0" };
    assert_eq!(
        out_hl,
        format!("1\n{}\n{}\n", large_content.len(), expected_proc)
    );
}

#[test]
fn buf_writer_flush_drops_partial_written_bytes_on_error() {
    let src = r#"
import std::alloc::allocator;
import std::bytes::slice;
import std::bytes::bytes;
import std::sys::poll;
import std::io::buffered;

fn main() -> i64 {
    // Create a non-blocking socketpair so we can force a partial write + EAGAIN.
    let sp = os_socketpair_create(true);
    if sp.err != 0 { return 1; }

    // Fill fd0's send buffer until EAGAIN.
    let mut a = allocator_system();
    let fill = alloc_allocate_zeroed(&mut a, layout_array_u8(4096));
    let mut filled: i64 = 0;
    while true {
        let n = os_write(sp.fd0, fill.ptr, 4096);
        if n <= 0 {
            break;
        }
        filled = filled + n;
    }
    // Also top off with 1-byte writes until strictly full.
    while true {
        let n = os_write(sp.fd0, fill.ptr, 1);
        if n <= 0 {
            break;
        }
        filled = filled + n;
    }

    // Drain a small slice (64 bytes) from fd1 so the next write can partially succeed
    // and then hit EAGAIN if we write more than the available space.
    // On Linux unix sockets, SO_SNDBUF frees in skb chunks, so write a large payload (65536 bytes)
    // via BufWriter after draining 4096 bytes.
    let drain_n = os_read(sp.fd1, fill.ptr, 4096);
    if drain_n <= 0 { return 2; }
    filled = filled - drain_n;

    let payload_len = 262144;
    let wr = buf_writer_new(sp.fd0, payload_len);
    if wr.err != 0 { return 3; }
    let mut bw = wr.writer;

    let mut i = 0;
    while i < payload_len {
        let _ = buf_writer_write_u8(&mut bw, (i * 7 + 3) & 255);
        i += 1;
    }
    let orig_hash = slice_fnv1a(&buf_writer_buffer(&bw));

    // Flush should partially write some bytes and then return -EAGAIN (-11),
    // leaving strictly fewer bytes pending in bw.buf (no duplicate bytes on retry).
    let ferr = buf_writer_flush(&mut bw);
    if ferr >= 0 { return 4; }
    let rem_after_partial = slice_len(&buf_writer_buffer(&bw));
    if rem_after_partial >= payload_len || rem_after_partial <= 0 { return 5; }
    let already_written = payload_len - rem_after_partial;

    // Drain the initial filler bytes from fd1 first.
    let mut to_discard = filled;
    while to_discard > 0 {
        let chunk = if to_discard > 4096 { 4096 } else { to_discard };
        let r = os_read(sp.fd1, fill.ptr, chunk);
        if r <= 0 { return 6; }
        to_discard = to_discard - r;
    }

    // Now alternate reading from fd1 and flushing bw until all payload bytes are received.
    let recv = alloc_allocate_zeroed(&mut a, layout_array_u8(payload_len));
    let mut got = 0;
    let mut done_flushing = false;
    while got < payload_len {
        if !done_flushing {
            let rc = buf_writer_flush(&mut bw);
            if rc == 0 {
                done_flushing = true;
            }
        }
        let r = os_read(sp.fd1, recv.ptr + (got as u64), payload_len - got);
        if r > 0 {
            got = got + r;
        }
    }
    let got_slice = slice_from_raw(recv.ptr, payload_len);
    let got_hash = slice_fnv1a(&got_slice);

    // SAFETY: Test deallocates a live allocator buffer.
    unsafe { alloc_deallocate(&mut a, fill.ptr, layout_array_u8(4096)); }
    // SAFETY: Test deallocates a live allocator buffer.
    unsafe { alloc_deallocate(&mut a, recv.ptr, layout_array_u8(payload_len)); }
    buf_writer_free(bw);
    os_close(sp.fd0);
    os_close(sp.fd1);

    if already_written <= 0 { return 7; }
    if got_hash != orig_hash { return 8; }
    println_i64(1);
    return 0;
}
"#;
    let out = run_ichor(src, "buf_writer_partial", Backend::C);
    assert_eq!(out, "1\n");
}

#[test]
fn ffi_rejects_invalid_utf8_in_raw_constructors() {
    let src = r#"
import std::prelude;
import std::ffi;

fn main() {
    // SAFETY: Test allocates an owned buffer.
    let buf = unsafe { mem_alloc(4, 1) };
    // SAFETY: Test writes a byte within bounds.
    unsafe { mem_write_u8(buf, 0, 255); }
    // SAFETY: Test writes a byte within bounds.
    unsafe { mem_write_u8(buf, 1, 254); }
    // SAFETY: Test writes a byte within bounds.
    unsafe { mem_write_u8(buf, 2, 0); }

    // SAFETY: `buf` is a valid NUL-terminated 3-byte allocation.
    let bad_cstr = unsafe { cstr_from_addr(buf) };
    println_i64(if option_is_none::<CStr>(bad_cstr) { 1 } else { 0 });

    // SAFETY: `buf` has at least 2 readable bytes.
    let bad_str = unsafe { ffi_str_from_raw_checked(buf, 2) };
    println_i64(result_unwrap_err_or::<str, i64>(bad_str, 0));

    // SAFETY: Test frees an allocated buffer with matching layout.
    unsafe { mem_dealloc(buf, 4, 1); }
}
"#;
    let out = run_ichor(src, "ffi_utf8_reject", Backend::C);
    assert_eq!(out, "1\n4\n");
}

#[test]
fn poll_engine_backpressure_never_drops_cqes() {
    let src = r#"
import std::sys::poll;

fn main() -> i64 {
    let er = poll_engine_create(4);
    if er.err != 0 { return 1; }
    let mut eng = er.engine;

    // Fill CQ completely with 4 NOP completions.
    poll_engine_prep_nop(&mut eng, 101 as u64);
    poll_engine_prep_nop(&mut eng, 102 as u64);
    poll_engine_prep_nop(&mut eng, 103 as u64);
    poll_engine_prep_nop(&mut eng, 104 as u64);
    let s1 = poll_engine_submit(&mut eng);
    if s1 != 4 { return 2; }

    // Queue 2 more NOPs while CQ is full -> submit must return -11 (-EAGAIN) without dropping SQEs.
    poll_engine_prep_nop(&mut eng, 105 as u64);
    poll_engine_prep_nop(&mut eng, 106 as u64);
    let s2 = poll_engine_submit(&mut eng);
    if s2 != -11 { return 3; }

    // Direct push_cqe must also return -11 when full.
    let pfull = poll_engine_push_cqe(&mut eng, 999 as u64, 0, 0);
    if pfull != -11 { return 4; }

    // Drain 1 CQE -> CQ now has 1 free slot after compaction.
    let c1 = poll_engine_peek_cqe(&mut eng);
    if !c1.valid || (c1.user_data as i64) != 101 { return 5; }

    // Submit should compact CQ, execute 1 of the 2 pending SQEs, and keep the remaining 1.
    let s3 = poll_engine_submit(&mut eng);
    if s3 != 1 { return 6; }

    // Drain 4 CQEs (102, 103, 104, 105) and submit the last pending SQE (106).
    let c2 = poll_engine_peek_cqe(&mut eng);
    let c3 = poll_engine_peek_cqe(&mut eng);
    let c4 = poll_engine_peek_cqe(&mut eng);
    let c5 = poll_engine_peek_cqe(&mut eng);
    if !c2.valid || (c2.user_data as i64) != 102 { return 7; }
    if !c3.valid || (c3.user_data as i64) != 103 { return 8; }
    if !c4.valid || (c4.user_data as i64) != 104 { return 9; }
    if !c5.valid || (c5.user_data as i64) != 105 { return 10; }

    let s4 = poll_engine_submit(&mut eng);
    if s4 != 1 { return 11; }
    let c6 = poll_engine_peek_cqe(&mut eng);
    if !c6.valid || (c6.user_data as i64) != 106 { return 12; }

    let empty = poll_engine_peek_cqe(&mut eng);
    if empty.valid { return 13; }

    poll_engine_destroy(eng);
    println_i64(1);
    return 0;
}
"#;
    let out = run_ichor(src, "poll_backpressure", Backend::C);
    assert_eq!(out, "1\n");
}

fn run_ichor_with_opt(
    source: &str,
    label: &str,
    backend: Backend,
    opt_level: u8,
) -> std::process::Output {
    let src_path = temp_path(label, "ichor");
    let bin = temp_bin_path(label);
    std::fs::write(&src_path, source).expect("write temp ichor source");
    std::env::set_var("ICHOR_STD_PATH", workspace_root().join("std"));
    let opts = CompileOptions {
        backend,
        opt_level,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        ..Default::default()
    };
    let res = compile_file(&src_path, &opts);
    let _ = std::fs::remove_file(&src_path);
    if let Err(diags) = res {
        panic!(
            "{} (opt={}) failed to compile:\n{}",
            label,
            opt_level,
            render_diagnostics(label, source, &diags)
        );
    }
    let out = execute_compiled_binary(&bin);
    let _ = std::fs::remove_file(&bin);
    out
}

#[test]
fn string_try_with_capacity_and_try_reserve_hardening() {
    let src = r#"
import std::prelude;

fn main() {
    // Negative capacity rejected
    let neg_cap = string_try_with_capacity(-1);
    println_i64(result_unwrap_err_or::<String, i64>(neg_cap, 0));

    // Zero capacity succeeds without allocating
    match string_try_with_capacity(0) {
        Result::Ok(s0) => {
            println_i64(if s0.ptr == (0 as u64) && s0.cap == 0 { 1 } else { 0 });
            string_free(s0);
        }
        Result::Err(_) => println_i64(0),
    }

    // Positive capacity succeeds
    match string_try_with_capacity(32) {
        Result::Ok(mut s) => {
            string_push_str(&mut s, "hello");
            let orig_ptr = s.ptr;
            let orig_cap = s.cap;

            // Negative additional rejected without mutating ptr/cap
            let r_neg = string_try_reserve(&mut s, -5);
            println_i64(result_unwrap_err_or::<i64, i64>(r_neg, 0));
            println_i64(if s.ptr == orig_ptr && s.cap == orig_cap { 1 } else { 0 });

            // s.len + additional overflow rejected without mutating ptr/cap
            let r_ov1 = string_try_reserve(&mut s, 9223372036854775807);
            println_i64(result_unwrap_err_or::<i64, i64>(r_ov1, 0));
            println_i64(if s.ptr == orig_ptr && s.cap == orig_cap { 1 } else { 0 });

            // new_cap * 2 overflow rejected without mutating ptr/cap
            let r_ov2 = string_try_reserve(&mut s, 5000000000000000000);
            println_i64(result_unwrap_err_or::<i64, i64>(r_ov2, 0));
            println_i64(if s.ptr == orig_ptr && s.cap == orig_cap { 1 } else { 0 });

            // Valid growth succeeds and preserves existing content
            let r_ok = string_try_reserve(&mut s, 100);
            let new_cap = result_unwrap_or::<i64, i64>(r_ok, -1);
            println_i64(if new_cap >= 105 && string_eq_str(&s, "hello") { 1 } else { 0 });

            string_free(s);
        }
        Result::Err(_) => println_i64(-999),
    }
}
"#;
    for opt_level in [0u8, 2u8] {
        let out = run_ichor_with_opt(
            src,
            &format!("string_try_reserve_opt{}", opt_level),
            Backend::C,
            opt_level,
        );
        assert_eq!(
            out.status.code(),
            Some(0),
            "opt={} failed: stderr={}",
            opt_level,
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "-22\n1\n-22\n1\n-75\n1\n-75\n1\n1\n",
            "unexpected output at opt={}",
            opt_level
        );
    }
}

#[test]
fn string_reserve_panics_deterministically_on_negative_or_overflow() {
    let cases = [
        ("neg", "-1"),
        ("add_overflow", "9223372036854775807"),
        ("double_overflow", "5000000000000000000"),
    ];
    for (name, arg) in cases {
        let src = format!(
            r#"
import std::prelude;

fn main() {{
    let mut s = string_from("abc");
    string_reserve(&mut s, {arg});
    string_free(s);
}}
"#
        );
        let out = run_ichor_with_opt(&src, &format!("string_reserve_panic_{}", name), Backend::C, 0);
        assert_ne!(
            out.status.code(),
            Some(0),
            "case {} unexpectedly succeeded",
            name
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("string_reserve:"),
            "case {} expected deterministic rt_panic_str message, got stderr={:?}",
            name,
            stderr
        );
    }
}

#[test]
fn ffi_cstring_overflow_and_simulated_oom_never_writes_null() {
    // 1) n + 1 overflow in cstring_from_str returns ffi_err_out_of_memory()
    let ov_src = r#"
import std::prelude;
import std::ffi;

fn main() {
    let base = "abc";
    // SAFETY: Test constructs a `str` from a raw pointer and length.
    let huge = unsafe { str_from_raw(str_ptr(base), 9223372036854775807) };
    let res = cstring_from_str(huge);
    println_i64(result_unwrap_err_or::<CString, i64>(res, 0));
}
"#;
    let out = run_ichor(ov_src, "ffi_cstring_overflow", Backend::C);
    assert_eq!(out, "5\n");

    // 2) Simulated OOM via LD_PRELOAD shim failing malloc/realloc of size == 13
    //    (cstring_from_str("twelve_bytes") allocates cap = 13 bytes)
    let shim_c = r#"
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stddef.h>
#include <stdlib.h>

void *malloc(size_t size) {
    static void *(*real_malloc)(size_t) = NULL;
    if (!real_malloc) {
        real_malloc = (void *(*)(size_t))dlsym(RTLD_NEXT, "malloc");
    }
    if (size == 13) {
        return NULL;
    }
    return real_malloc(size);
}
"#;
    let shim_c_path = temp_path("oom_shim", "c");
    let shim_so_path = temp_path("oom_shim", "so");
    std::fs::write(&shim_c_path, shim_c).expect("write oom shim C");
    let cc = std::process::Command::new("gcc")
        .arg("-shared")
        .arg("-fPIC")
        .arg("-O2")
        .arg(&shim_c_path)
        .arg("-o")
        .arg(&shim_so_path)
        .arg("-ldl")
        .output()
        .expect("compile oom shim");
    let _ = std::fs::remove_file(&shim_c_path);
    assert!(
        cc.status.success(),
        "oom shim compile failed: {}",
        String::from_utf8_lossy(&cc.stderr)
    );

    let oom_src = r#"
import std::prelude;
import std::ffi;

fn main() {
    // 12 bytes + 1 NUL = 13 bytes -> intercepted to return NULL
    let cs = cstring_from_str("twelve_bytes");
    println_i64(result_unwrap_err_or::<CString, i64>(cs, 0));

    // string_try_with_capacity(13) -> intercepted to return NULL -> -12
    let st = string_try_with_capacity(13);
    println_i64(result_unwrap_err_or::<String, i64>(st, 0));
}
"#;
    let src_path = temp_path("ffi_oom_bin", "ichor");
    let bin = temp_bin_path("ffi_oom_bin");
    std::fs::write(&src_path, oom_src).expect("write oom ichor source");
    std::env::set_var("ICHOR_STD_PATH", workspace_root().join("std"));
    let opts = CompileOptions {
        backend: Backend::C,
        opt_level: 1,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        ..Default::default()
    };
    let res = compile_file(&src_path, &opts);
    let _ = std::fs::remove_file(&src_path);
    if let Err(diags) = res {
        let _ = std::fs::remove_file(&shim_so_path);
        panic!(
            "ffi_oom_bin failed to compile:\n{}",
            render_diagnostics("ffi_oom_bin", oom_src, &diags)
        );
    }

    let run_out = std::process::Command::new(&bin)
        .env("LD_PRELOAD", &shim_so_path)
        .output()
        .expect("run ffi_oom_bin with LD_PRELOAD");
    let _ = std::fs::remove_file(&bin);
    let _ = std::fs::remove_file(&shim_so_path);
    assert_eq!(
        run_out.status.code(),
        Some(0),
        "OOM test crashed or failed: stderr={}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run_out.stdout), "5\n-12\n");
}

#[test]
fn ffi_cstr_from_ptr_validates_utf8_and_handles_null() {
    let src = r#"
import std::prelude;
import std::ffi;

fn main() {
    // NULL pointer returns None
    // SAFETY: NULL is explicitly handled by cstr_from_ptr without dereferencing.
    let null_res = unsafe { cstr_from_ptr((0 as u64) as *const u8) };
    println_i64(if option_is_none::<CStr>(null_res) { 1 } else { 0 });

    // Valid UTF-8 CString round-trip through cstr_from_ptr
    match cstring_from_str("hello-utf8") {
        Result::Ok(cs) => {
            // SAFETY: `cs` owns a valid NUL-terminated UTF-8 buffer.
            let view = unsafe { cstr_from_ptr(cstring_as_ptr(&cs)) };
            match view {
                Option::Some(v) => {
                    println_i64(cstr_view_len(&v));
                    println_str(cstr_to_str(&v));
                }
                Option::None => println_i64(-1),
            }
            cstring_free(cs);
        }
        Result::Err(_) => println_i64(-2),
    }

    // Invalid UTF-8 NUL-terminated buffer returns None
    // SAFETY: Test allocates an owned buffer.
    let buf = unsafe { mem_alloc(4, 1) };
    // SAFETY: Test writes a byte within bounds.
    unsafe { mem_write_u8(buf, 0, 255); }
    // SAFETY: Test writes a byte within bounds.
    unsafe { mem_write_u8(buf, 1, 254); }
    // SAFETY: Test writes a byte within bounds.
    unsafe { mem_write_u8(buf, 2, 0); }
    // SAFETY: `buf` is a valid NUL-terminated 3-byte allocation.
    let bad = unsafe { cstr_from_ptr(buf as *const u8) };
    println_i64(if option_is_none::<CStr>(bad) { 1 } else { 0 });
    // SAFETY: Test frees an allocated buffer with matching layout.
    unsafe { mem_dealloc(buf, 4, 1); }
}
"#;
    let out = run_ichor(src, "ffi_cstr_from_ptr_utf8", Backend::C);
    assert_eq!(out, "1\n10\nhello-utf8\n1\n");
}

#[test]
fn std_num_parsers_work_at_debug_and_release() {
    let long_digits = "1".repeat(1025);
    let src = format!(
        r#"
import std::prelude;
import std::num;

fn err_i64(r: Result<i64, ParseNumError>) -> i64 {{
    match r {{
        Result::Ok(_) => 0,
        Result::Err(e) => parse_num_error_code(e),
    }}
}}

fn err_u64(r: Result<u64, ParseNumError>) -> i64 {{
    match r {{
        Result::Ok(_) => 0,
        Result::Err(e) => parse_num_error_code(e),
    }}
}}

fn err_f64(r: Result<f64, ParseNumError>) -> i64 {{
    match r {{
        Result::Ok(_) => 0,
        Result::Err(e) => parse_num_error_code(e),
    }}
}}

fn ok_i64(r: Result<i64, ParseNumError>, expected: i64) -> bool {{
    match r {{
        Result::Ok(v) => v == expected,
        Result::Err(_) => false,
    }}
}}

fn ok_u64(r: Result<u64, ParseNumError>, expected: u64) -> bool {{
    match r {{
        Result::Ok(v) => v == expected,
        Result::Err(_) => false,
    }}
}}

fn ok_f64_near(r: Result<f64, ParseNumError>, expected: f64) -> bool {{
    match r {{
        Result::Ok(v) => {{
            let diff = v - expected;
            diff < 0.000000001 && diff > -0.000000001
        }}
        Result::Err(_) => false,
    }}
}}

fn ok_f64_exact(r: Result<f64, ParseNumError>, expected: f64) -> bool {{
    match r {{
        Result::Ok(v) => v == expected,
        Result::Err(_) => false,
    }}
}}

fn ok_f64_neg_zero(r: Result<f64, ParseNumError>) -> bool {{
    match r {{
        Result::Ok(v) => v == 0.0 && (1.0 / v) < 0.0,
        Result::Err(_) => false,
    }}
}}

fn ok_f64_pos_zero(r: Result<f64, ParseNumError>) -> bool {{
    match r {{
        Result::Ok(v) => v == 0.0 && (1.0 / v) > 0.0,
        Result::Err(_) => false,
    }}
}}

fn main() {{
    let mut ok = 1;

    // parse_i64: decimal, signs, prefixes, underscores, min/max
    if !ok_i64(parse_i64("0"), 0) {{ ok = 0; }}
    if !ok_i64(parse_i64("  -42_000 "), -42000) {{ ok = 0; }}
    if !ok_i64(parse_i64("+123_456"), 123456) {{ ok = 0; }}
    if !ok_i64(parse_i64("-9223372036854775808"), i64_min()) {{ ok = 0; }}
    if !ok_i64(parse_i64("9_223_372_036_854_775_807"), i64_max()) {{ ok = 0; }}
    if !ok_i64(parse_i64("0xFF_00"), 65280) {{ ok = 0; }}
    if !ok_i64(parse_i64("-0X1a_2b"), -6699) {{ ok = 0; }}
    if !ok_i64(parse_i64("-0b1010_0101"), -165) {{ ok = 0; }}
    if !ok_i64(parse_i64("0o755"), 493) {{ ok = 0; }}

    // parse_i64 error cases: Empty(1), InvalidDigit(3), Overflow(4), Underflow(5)
    if err_i64(parse_i64("")) != 1 {{ ok = 0; }}
    if err_i64(parse_i64("   ")) != 1 {{ ok = 0; }}
    if err_i64(parse_i64("0x___")) != 1 {{ ok = 0; }}
    if err_i64(parse_i64("12g")) != 3 {{ ok = 0; }}
    if err_i64(parse_i64("9223372036854775808")) != 4 {{ ok = 0; }}
    if err_i64(parse_i64("-9223372036854775809")) != 5 {{ ok = 0; }}

    // parse_i64_radix: 2..=36 and invalid radices
    if !ok_i64(parse_i64_radix("zz", 36), 1295) {{ ok = 0; }}
    if !ok_i64(parse_i64_radix("-1_0_1", 2), -5) {{ ok = 0; }}
    if err_i64(parse_i64_radix("10", 1)) != 2 {{ ok = 0; }}
    if err_i64(parse_i64_radix("10", 37)) != 2 {{ ok = 0; }}
    if err_i64(parse_i64_radix("2", 2)) != 3 {{ ok = 0; }}

    // parse_u64 & parse_u64_radix
    if !ok_u64(parse_u64("18_446_744_073_709_551_615"), u64_max()) {{ ok = 0; }}
    if !ok_u64(parse_u64("0xFF_FF"), 65535 as u64) {{ ok = 0; }}
    if !ok_u64(parse_u64("0b1111_0000"), 240 as u64) {{ ok = 0; }}
    if !ok_u64(parse_u64("0o777"), 511 as u64) {{ ok = 0; }}
    if !ok_u64(parse_u64_radix("zz", 36), 1295 as u64) {{ ok = 0; }}
    if err_u64(parse_u64("18446744073709551616")) != 4 {{ ok = 0; }}
    if err_u64(parse_u64("-1")) != 5 {{ ok = 0; }}
    if err_u64(parse_u64_radix("10", 1)) != 2 {{ ok = 0; }}
    if err_u64(parse_u64_radix("10", 37)) != 2 {{ ok = 0; }}
    if err_u64(parse_u64_radix("-1", 10)) != 5 {{ ok = 0; }}

    // parse_f64: normal, underscores, scientific, exact IEEE-754, sign bits, >1024 rejection, NaN/inf/hex rejection
    if !ok_f64_near(parse_f64("3.14_159"), 3.14159) {{ ok = 0; }}
    if !ok_f64_exact(parse_f64("3.14_159"), 3.14159) {{ ok = 0; }}
    if !ok_f64_exact(parse_f64("  -2.5E+2 "), -250.0) {{ ok = 0; }}
    if !ok_f64_exact(parse_f64("1.5e-3"), 0.0015) {{ ok = 0; }}
    if !ok_f64_exact(parse_f64("3.141592653589793"), 3.141592653589793) {{ ok = 0; }}
    if !ok_f64_exact(parse_f64("9007199254740993.0"), 9007199254740992.0) {{ ok = 0; }}
    if !ok_f64_exact(parse_f64("1.7976931348623157e308"), 1.7976931348623157e308) {{ ok = 0; }}
    if !ok_f64_exact(parse_f64("1e308"), 1e308) {{ ok = 0; }}
    if !ok_f64_exact(parse_f64("2.2250738585072014e-308"), 2.2250738585072014e-308) {{ ok = 0; }}
    if !ok_f64_exact(parse_f64("5e-324"), 5e-324) {{ ok = 0; }}
    if !ok_f64_neg_zero(parse_f64("-0.0")) {{ ok = 0; }}
    if !ok_f64_neg_zero(parse_f64("-1e-400")) {{ ok = 0; }}
    if !ok_f64_pos_zero(parse_f64("0.0")) {{ ok = 0; }}
    if err_f64(parse_f64("")) != 1 {{ ok = 0; }}
    if err_f64(parse_f64("NaN")) != 6 {{ ok = 0; }}
    if err_f64(parse_f64("nan")) != 6 {{ ok = 0; }}
    if err_f64(parse_f64("inf")) != 6 {{ ok = 0; }}
    if err_f64(parse_f64("0x1p4")) != 6 {{ ok = 0; }}
    if err_f64(parse_f64("1e")) != 6 {{ ok = 0; }}
    if err_f64(parse_f64("12abc")) != 6 {{ ok = 0; }}
    if err_f64(parse_f64("{long_digits}")) != 6 {{ ok = 0; }}

    println_i64(ok);
}}
"#
    );

    for opt_level in [0u8, 2u8] {
        let out = run_ichor_with_opt(
            &src,
            &format!("std_num_parsers_opt{}", opt_level),
            Backend::C,
            opt_level,
        );
        assert_eq!(
            out.status.code(),
            Some(0),
            "std_num_parsers opt={} failed: stderr={}",
            opt_level,
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "1",
            "std_num_parsers assertions failed at opt={}",
            opt_level
        );
    }
}

#[test]
fn string_fast_path_capacity_and_direct_write_invariants() {
    let src = r#"
import std::prelude;
import std::num;

fn main() {
    let mut ok = 1;

    // 1. Empty ASCII case helpers return null-ptr empty String without allocating
    let low0 = str_to_ascii_lower("");
    if low0.ptr != (0 as u64) || low0.len != 0 || low0.cap != 0 { ok = 0; }
    string_free(low0);

    let up0 = str_to_ascii_upper("");
    if up0.ptr != (0 as u64) || up0.len != 0 || up0.cap != 0 { ok = 0; }
    string_free(up0);

    // 2. Non-empty ASCII case helpers write exact length and preserve non-letters
    let low1 = str_to_ascii_lower("Hello, WORLD! 123");
    if low1.len != 17 || low1.cap < 17 || !string_eq_str(&low1, "hello, world! 123") { ok = 0; }
    string_free(low1);

    let up1 = str_to_ascii_upper("Hello, world! 123");
    if up1.len != 17 || up1.cap < 17 || !string_eq_str(&up1, "HELLO, WORLD! 123") { ok = 0; }
    string_free(up1);

    // 3. Zero-capacity growth via string_push_byte (initial cap 16 -> 32)
    let mut sb = string_new();
    let mut i = 0;
    while i < 16 {
        string_push_byte(&mut sb, 97 + (i % 26));
        i = i + 1;
    }
    if sb.len != 16 || sb.cap != 16 { ok = 0; }
    let ptr16 = sb.ptr;
    string_push_byte(&mut sb, 122);
    if sb.len != 17 || sb.cap != 32 || sb.ptr == (0 as u64) { ok = 0; }
    if !string_eq_str(&sb, "abcdefghijklmnopz") { ok = 0; }
    let _ = ptr16;
    string_free(sb);

    // 4. Pre-allocated appends stay in-place (no reallocation) until capacity is exceeded
    let mut sp = string_with_capacity(32);
    let orig_ptr = sp.ptr;
    let orig_cap = sp.cap;
    string_push_str(&mut sp, "");
    if sp.ptr != orig_ptr || sp.cap != orig_cap || sp.len != 0 { ok = 0; }
    string_push_str(&mut sp, "0123456789");
    string_push_byte(&mut sp, 45);
    string_push_i64(&mut sp, i64_min());
    // 10 + 1 + 20 = 31 bytes <= 32 cap
    if sp.ptr != orig_ptr || sp.cap != orig_cap || sp.len != 31 { ok = 0; }
    // Fill exact remaining byte (32nd) without reallocating
    string_push_byte(&mut sp, 33);
    if sp.ptr != orig_ptr || sp.cap != orig_cap || sp.len != 32 { ok = 0; }
    if !string_eq_str(&sp, "0123456789--9223372036854775808!") { ok = 0; }
    // Exceed capacity via multi-byte string_push_str
    string_push_str(&mut sp, "0123456789012345678901234567890123456789");
    if sp.len != 72 || sp.cap < 72 { ok = 0; }
    if !str_ends_with(string_as_str(&sp), "0123456789012345678901234567890123456789") { ok = 0; }
    string_free(sp);

    // 5. string_push_i64 on zero-capacity strings for 0, -1, 1, i64_min(), i64_max()
    let mut s0 = string_new();
    string_push_i64(&mut s0, 0);
    if !string_eq_str(&s0, "0") { ok = 0; }
    string_free(s0);

    let mut s_min = string_new();
    string_push_i64(&mut s_min, i64_min());
    if s_min.len != 20 || !string_eq_str(&s_min, "-9223372036854775808") { ok = 0; }
    string_free(s_min);

    let mut s_max = string_new();
    string_push_i64(&mut s_max, i64_max());
    if s_max.len != 19 || !string_eq_str(&s_max, "9223372036854775807") { ok = 0; }
    string_free(s_max);

    let mut s_neg1 = string_new();
    string_push_i64(&mut s_neg1, -1);
    if !string_eq_str(&s_neg1, "-1") { ok = 0; }
    string_free(s_neg1);

    println_i64(ok);
}
"#;
    for opt_level in [0u8, 2u8] {
        let out = run_ichor_with_opt(
            src,
            &format!("string_fast_path_invariants_opt{}", opt_level),
            Backend::C,
            opt_level,
        );
        assert_eq!(
            out.status.code(),
            Some(0),
            "string_fast_path_invariants opt={} failed: stderr={}",
            opt_level,
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "1",
            "string_fast_path_invariants assertions failed at opt={}",
            opt_level
        );
    }
}

