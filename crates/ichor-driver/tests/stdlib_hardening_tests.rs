use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use ichor_driver::{
    compile_file, render_diagnostics, Backend, CompileOptions, EmitKind, ExecCommandExt,
};

static HARDEN_TEST_ID: AtomicUsize = AtomicUsize::new(0);

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn run_ichor(source: &str, label: &str, backend: Backend) -> String {
    let id = HARDEN_TEST_ID.fetch_add(1, Ordering::Relaxed);
    let src_path = std::env::temp_dir().join(format!(
        "ichor_harden_{}_{}_{}.ichor",
        label,
        std::process::id(),
        id
    ));
    let bin = std::env::temp_dir().join(format!(
        "ichor_harden_{}_{}_{}",
        label,
        std::process::id(),
        id
    ));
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
    let out = Command::new(&bin)
        .output_retry()
        .expect("execute compiled binary");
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
    let buf = mem_alloc(8, 1);
    // 1) Overlong 2-byte: 0xC0 0xAF
    mem_write_u8(buf, 0, 192);
    mem_write_u8(buf, 1, 175);
    println_i64(if !utf8_is_valid_raw(buf, 2) { 1 } else { 0 });

    // 2) UTF-16 surrogate U+D800: 0xED 0xA0 0x80
    mem_write_u8(buf, 0, 237);
    mem_write_u8(buf, 1, 160);
    mem_write_u8(buf, 2, 128);
    println_i64(if !utf8_is_valid_raw(buf, 3) { 1 } else { 0 });

    // 3) Above U+10FFFF: 0xF4 0x90 0x80 0x80
    mem_write_u8(buf, 0, 244);
    mem_write_u8(buf, 1, 144);
    mem_write_u8(buf, 2, 128);
    mem_write_u8(buf, 3, 128);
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

    mem_dealloc(buf, 8, 1);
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

    alloc_deallocate(&mut a, fill.ptr, layout_array_u8(4096));
    alloc_deallocate(&mut a, recv.ptr, layout_array_u8(payload_len));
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
    let buf = mem_alloc(4, 1);
    mem_write_u8(buf, 0, 255);
    mem_write_u8(buf, 1, 254);
    mem_write_u8(buf, 2, 0);

    // SAFETY: `buf` is a valid NUL-terminated 3-byte allocation.
    let bad_cstr = unsafe { cstr_from_addr(buf) };
    println_i64(if option_is_none::<CStr>(bad_cstr) { 1 } else { 0 });

    // SAFETY: `buf` has at least 2 readable bytes.
    let bad_str = unsafe { ffi_str_from_raw_checked(buf, 2) };
    println_i64(result_unwrap_err_or::<str, i64>(bad_str, 0));

    mem_dealloc(buf, 4, 1);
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
