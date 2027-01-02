mod common;

use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use common::{fresh_dir, temp_bin_path};
use ichor_driver::{
    compile_file, compile_source, render_diagnostics, Backend, CompileOptions, EmitKind,
    ExecCommandExt, SanitizerMode,
};

const SANITIZER_OPT_LEVELS: [u8; 3] = [0, 1, 2];
const SUBPROCESS_TIMEOUT: Duration = Duration::from_secs(30);

fn run_with_timeout(cmd: &mut Command, label: &str) -> Output {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn_retry()
        .unwrap_or_else(|e| panic!("failed to spawn `{}`: {}", label, e));

    let mut out_pipe = child.stdout.take().expect("piped stdout");
    let mut err_pipe = child.stderr.take().expect("piped stderr");

    let out_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out_pipe.read_to_end(&mut buf);
        buf
    });
    let err_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = err_pipe.read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + SUBPROCESS_TIMEOUT;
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
                panic!("failed waiting for `{}`: {}", label, e);
            }
        }
    };

    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();

    match status {
        Some(status) => Output {
            status,
            stdout,
            stderr,
        },
        None => panic!(
            "`{}` timed out after {:?}\nstdout:\n{}\nstderr:\n{}",
            label,
            SUBPROCESS_TIMEOUT,
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr)
        ),
    }
}

fn assert_clean_sanitizer_output(label: &str, opt_level: u8, output: &Output, expected_stdout: &str) {
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let code = output.status.code().unwrap_or(-1);

    assert!(
        !stderr.contains("AddressSanitizer")
            && !stderr.contains("LeakSanitizer")
            && !stderr.contains("UndefinedBehaviorSanitizer")
            && !stderr.contains("runtime error:"),
        "[{}] sanitizer violation at --opt={} (exit={}):\nstdout:\n{}\nstderr:\n{}",
        label,
        opt_level,
        code,
        stdout,
        stderr
    );
    assert_eq!(
        code, 0,
        "[{}] expected exit code 0 at --opt={}, got {}:\nstdout:\n{}\nstderr:\n{}",
        label, opt_level, code, stdout, stderr
    );
    assert_eq!(
        stdout, expected_stdout,
        "[{}] unexpected stdout at --opt={}",
        label, opt_level
    );
}

fn run_source_under_asan_ubsan(label: &str, source: &str, opt_level: u8) -> Output {
    let bin = temp_bin_path(&format!("san_{}_o{}", label, opt_level));
    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        sanitizer: SanitizerMode::AddressAndUndefined,
        ..Default::default()
    };
    let compiled = match compile_source(source, &opts) {
        Ok(res) => res,
        Err(diags) => panic!(
            "[{}] failed to compile under ASan+UBSan (--opt={}):\n{}",
            label,
            opt_level,
            render_diagnostics("sanitizer_test.ichor", source, &diags)
        ),
    };
    assert_eq!(
        compiled.backend_used,
        Some(Backend::C),
        "[{}] sanitizer builds must route through Backend::C",
        label
    );

    let mut cmd = Command::new(&bin);
    cmd.env("ASAN_OPTIONS", "detect_leaks=1:abort_on_error=1:symbolize=1")
        .env("UBSAN_OPTIONS", "print_stacktrace=1:halt_on_error=1");
    let output = run_with_timeout(&mut cmd, label);
    let _ = fs::remove_file(&bin);
    output
}

fn run_file_under_asan_ubsan(label: &str, path: &Path, opt_level: u8) -> Output {
    let bin = temp_bin_path(&format!("san_file_{}_o{}", label, opt_level));
    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        sanitizer: SanitizerMode::AddressAndUndefined,
        ..Default::default()
    };
    let compiled = match compile_file(path, &opts) {
        Ok(res) => res,
        Err(diags) => {
            let src = fs::read_to_string(path).unwrap_or_default();
            panic!(
                "[{}] failed to compile `{}` under ASan+UBSan (--opt={}):\n{}",
                label,
                path.display(),
                opt_level,
                render_diagnostics(&path.display().to_string(), &src, &diags)
            );
        }
    };
    assert_eq!(
        compiled.backend_used,
        Some(Backend::C),
        "[{}] sanitizer builds must route through Backend::C",
        label
    );

    let mut cmd = Command::new(&bin);
    cmd.env("ASAN_OPTIONS", "detect_leaks=1:abort_on_error=1:symbolize=1")
        .env("UBSAN_OPTIONS", "print_stacktrace=1:halt_on_error=1");
    let output = run_with_timeout(&mut cmd, label);
    let _ = fs::remove_file(&bin);
    output
}

// =========================================================================
// 1. Bounds Checks: Positive Boundary Access & Dynamic OOB Trap Safety
// =========================================================================

#[test]
fn sanitizer_bounds_checks_positive_and_trap_safety() {
    let dir = fresh_dir("san_bounds");
    let positive_file = dir.join("positive_bounds.ichor");
    fs::write(
        &positive_file,
        r#"
import std::collections::vec;

fn sum_matrix(rows: i64) -> i64 {
    let mut grid: [[i64; 4]; 4] = [[0; 4]; 4];
    let mut r: i64 = 0;
    while r < rows {
        let mut c: i64 = 0;
        while c < 4 {
            grid[r][c] = (r + 1) * 10 + c;
            c += 1;
        }
        r += 1;
    }
    // Explicit boundary reads: first (0, 0) and last (3, 3)
    let first = grid[0][0];
    let last = grid[3][3];
    let mut acc: i64 = 0;
    let mut i: i64 = 0;
    while i < rows {
        let mut j: i64 = 0;
        while j < 4 {
            acc += grid[i][j];
            j += 1;
        }
        i += 1;
    }
    return acc + first + last;
}

fn main() -> i64 {
    let mat = sum_matrix(4);
    let mut v = vec_new();
    let mut i: i64 = 0;
    while i < 64 {
        let _ = vec_try_push(&mut v, i * 2);
        i += 1;
    }
    let head = vec_get(&v, 0);
    let tail = vec_get(&v, 63);
    let oob_hi = vec_get(&v, 64);
    let oob_neg = vec_get(&v, -1);

    println_i64(mat);
    println_i64(if head.found { head.value } else { -1 });
    println_i64(if tail.found { tail.value } else { -1 });
    println_bool(oob_hi.found);
    println_bool(oob_neg.found);
    vec_free(v);
    return 0;
}
"#,
    )
    .expect("write positive_bounds.ichor");

    // grid sum: for r=0..3, (r+1)*10 appears 4 times => 4*(10+20+30+40)=400; c=0..3 appears 4 times => 4*6=24; acc=424
    // first=10, last=43 => mat=477
    for opt in SANITIZER_OPT_LEVELS {
        let out = run_file_under_asan_ubsan("bounds_positive", &positive_file, opt);
        assert_clean_sanitizer_output(
            "bounds_positive",
            opt,
            &out,
            "477\n0\n126\nfalse\nfalse\n",
        );
    }

    // Verify dynamic OOB index traps cleanly BEFORE any out-of-bounds memory access under ASan+UBSan
    let oob_src = r#"
        #[inline(never)]
        fn bad_index() -> i64 {
            return 4;
        }
        fn main() {
            let arr: [i64; 4] = [1, 2, 3, 4];
            let idx = bad_index();
            println_i64(arr[idx]);
        }
    "#;
    for opt in [0u8, 2u8] {
        let out = run_source_under_asan_ubsan("bounds_oob_trap", oob_src, opt);
        assert!(
            !out.status.success(),
            "expected OOB array access to trap at --opt={}",
            opt
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains("AddressSanitizer") && !stderr.contains("runtime error:"),
            "bounds check should trap cleanly before ASan/UBSan fires at --opt={}:\n{}",
            opt,
            stderr
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// 2. Allocation / Deallocation Lifecycles (Box, Vec, HashMap, Arena — zero leaks)
// =========================================================================

#[test]
fn sanitizer_allocation_deallocation_lifecycles() {
    let dir = fresh_dir("san_alloc_lifecycle");
    let lifecycle_file = dir.join("alloc_lifecycle.ichor");
    fs::write(
        &lifecycle_file,
        r#"
import std::collections::vec;
import std::collections::hash_map;
import std::collections::arena;

struct Record {
    payload: Box<i64>,
    id: i64,
}

fn build_and_consume(id: i64, early: bool) -> i64 {
    let rec = Record { payload: box_new(id * 7), id: id };
    let scratch = box_new(id + 1);
    if early {
        return *rec.payload;
    }
    return *rec.payload + *scratch + rec.id;
}

fn main() -> i64 {
    // 1. Repeated Box<T> allocate/move/drop cycles including early returns
    let mut box_sum: i64 = 0;
    let mut i: i64 = 0;
    while i < 200 {
        box_sum += build_and_consume(i, i % 3 == 0);
        i += 1;
    }

    // 2. Vec growth, pop, clear, re-populate, and free lifecycle
    let mut v = vec_new();
    let mut round: i64 = 0;
    let mut vec_total: i64 = 0;
    while round < 4 {
        let mut k: i64 = 0;
        while k < 128 {
            let _ = vec_try_push(&mut v, k + round);
            k += 1;
        }
        while vec_len(&v) > 32 {
            let popped = vec_pop(&mut v);
            if popped.found {
                vec_total += popped.value;
            }
        }
        vec_clear(&mut v);
        round += 1;
    }
    vec_free(v);

    // 3. HashMap insert, overwrite, remove, re-insert, and free lifecycle
    let mut m = hash_map_new();
    let mut k: i64 = 0;
    while k < 150 {
        let _ = hash_map_try_insert(&mut m, k, k * 3);
        k += 1;
    }
    k = 0;
    while k < 150 {
        if k % 2 == 0 {
            let _ = hash_map_remove(&mut m, k);
        } else {
            let _ = hash_map_try_insert(&mut m, k, k * 5);
        }
        k += 1;
    }
    let mut map_sum: i64 = 0;
    k = 0;
    while k < 150 {
        let got = hash_map_get(&m, k);
        if got.found {
            map_sum += got.value;
        }
        k += 1;
    }
    hash_map_free(m);

    // 4. Arena allocate, read, reset, re-allocate, and free lifecycle
    let mut ar = arena_new();
    let mut arena_sum: i64 = 0;
    let mut a: i64 = 0;
    while a < 100 {
        let alloc_res = arena_try_alloc_i64(&mut ar, a * 2);
        if alloc_res.err == 0 {
            let read = arena_get_i64(&ar, &alloc_res.handle, 0);
            if read.found {
                arena_sum += read.value;
            }
        }
        a += 1;
    }
    arena_reset(&mut ar);
    let r_alloc = arena_try_alloc_i64(&mut ar, 999);
    if r_alloc.err == 0 {
        let r_after = arena_get_i64(&ar, &r_alloc.handle, 0);
        if r_after.found {
            arena_sum += r_after.value;
        }
    }
    arena_free(ar);

    println_i64(box_sum);
    println_i64(vec_total);
    println_i64(map_sum);
    println_i64(arena_sum);
    return 0;
}
"#,
    )
    .expect("write alloc_lifecycle.ichor");

    // Precomputed deterministic checksums:
    // box_sum:
    //   i in 0..200:
    //     if i%3==0 -> 7*i
    //     else      -> 7*i + (i+1) + i = 9*i + 1
    //   sum(7*i, 0..200) = 7 * 19900 = 139300
    //   non-multiples of 3 count = 200 - 67 = 133; sum of multiples of 3 in 0..199: 3*(0..66) = 3*2211 = 6633
    //   sum of non-multiples = 19900 - 6633 = 13267
    //   extra = 2*13267 + 133 = 26667 => box_sum = 139300 + 26667 = 165967
    // vec_total: 4 rounds popping indices 127 down to 32 (96 items per round):
    //   sum(32..128) = (32+127)*96/2 = 7632; across round=0..3: 4*7632 + 96*(0+1+2+3) = 30528 + 576 = 31104
    // map_sum: odd k in 0..150 (75 numbers: 1,3,..,149, sum = 75^2 = 5625) * 5 = 28125
    // arena_sum: 2*sum(0..100) + 999 = 9900 + 999 = 10899
    let expected = "165967\n31104\n28125\n10899\n";

    for opt in SANITIZER_OPT_LEVELS {
        let out = run_file_under_asan_ubsan("alloc_lifecycle", &lifecycle_file, opt);
        assert_clean_sanitizer_output("alloc_lifecycle", opt, &out, expected);
    }

    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// 3. String / Slice / Buffer Operations under ASan + UBSan
// =========================================================================

#[test]
fn sanitizer_string_slice_and_buffer_operations() {
    let dir = fresh_dir("san_str_bytes");
    let buf_file = dir.join("str_and_bytes.ichor");
    fs::write(
        &buf_file,
        r#"
import std::prelude;
import std::alloc::allocator;
import std::bytes::slice;
import std::bytes::cursor;
import std::bytes::bytes;
import std::test;

fn main() -> i64 {
    // 1. std::string growth, reallocation, empty edge cases, and predicates
    let mut empty = string_from("");
    assert_eq_i64(string_len(&empty), 0, "empty len");
    assert_eq_str(str_trim_ascii("   \t\n  "), "", "trim whitespace only");
    string_free(empty);

    let mut s = string_from("ichor");
    let mut i: i64 = 0;
    while i < 20 {
        string_push_str(&mut s, "-");
        string_push_i64(&mut s, i);
        i += 1;
    }
    assert_true(str_starts_with(string_as_str(&s), "ichor-0-1"), "starts_with");
    assert_true(str_ends_with(string_as_str(&s), "-18-19"), "ends_with");
    assert_true(str_contains(string_as_str(&s), "-10-11-"), "contains");
    let final_len = string_len(&s);
    string_free(s);

    // 2. std::bytes BytesMut -> freeze -> Bytes -> Cursor -> Slice split & refcount cleanup
    let res = bytes_mut_with_capacity_in(64, allocator_tracking());
    if res.err != 0 {
        return 1;
    }
    let mut bm = res.buf;
    if bytes_mut_put_u16_be(&mut bm, 4660) != 0 { return 2; }
    if bytes_mut_put_u32_be(&mut bm, 305419896) != 0 { return 3; }
    if bytes_mut_put_u64_be(&mut bm, 1147797409030816545) != 0 { return 4; }

    // Append payload bytes "OK\r\n"
    bytes_mut_put_u8(&mut bm, 79);
    bytes_mut_put_u8(&mut bm, 75);
    bytes_mut_put_u8(&mut bm, 13);
    bytes_mut_put_u8(&mut bm, 10);

    let frozen = bytes_mut_freeze(bm);
    let mut alloc = frozen.alloc;
    let b = frozen.bytes;
    let b_clone = bytes_clone(&b);
    assert_eq_i64(bytes_refcount(&b), 2, "refcount after clone");

    let mut cur = bytes_cursor(&b);
    let v16 = cursor_get_u16_be(&mut cur);
    let v32 = cursor_get_u32_be(&mut cur);
    let v64 = cursor_get_u64_be(&mut cur);
    assert_true(v16.found && v16.value == 4660, "u16_be");
    assert_true(v32.found && v32.value == 305419896, "u32_be");
    assert_true(v64.found && v64.value == 1147797409030816545, "u64_be");

    let line = cursor_take_line_crlf(&mut cur);
    assert_true(line.found && slice_len(&line.slice) == 2, "crlf line");
    assert_eq_i64(cursor_remaining(&cur), 0, "cursor exhausted");

    // Zero-length boundary splits on Slice
    let split0 = slice_split_at(&line.slice, 0);
    assert_eq_i64(slice_len(&split0.left), 0, "zero left split");
    assert_eq_i64(slice_len(&split0.right), 2, "full right split");
    let split_end = slice_split_at(&line.slice, 2);
    assert_eq_i64(slice_len(&split_end.left), 2, "full left split");
    assert_eq_i64(slice_len(&split_end.right), 0, "zero right split");

    bytes_drop(b_clone, &mut alloc);
    assert_eq_i64(bytes_refcount(&b), 1, "refcount after first drop");
    bytes_drop(b, &mut alloc);

    println_i64(final_len);
    println_str("str_and_bytes_ok");
    return 0;
}
"#,
    )
    .expect("write str_and_bytes.ichor");

    // "ichor" (5) + 10 * "-d" (20) + 10 * "-dd" (30) = 55
    for opt in SANITIZER_OPT_LEVELS {
        let out = run_file_under_asan_ubsan("str_and_bytes", &buf_file, opt);
        assert_clean_sanitizer_output("str_and_bytes", opt, &out, "55\nstr_and_bytes_ok\n");
    }

    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// 4. Concurrency & Scoped Tasks under ASan + UBSan
// =========================================================================

#[test]
fn sanitizer_concurrency_and_scoped_tasks() {
    let dir = fresh_dir("san_concurrency");
    let conc_file = dir.join("scoped_tasks.ichor");
    fs::write(
        &conc_file,
        r#"
import std::sync;
import std::tasks;

async fn compute_async(x: i64) -> i64 {
    let a = x * 3;
    await yield_now();
    let b = a + 7;
    await yield_now();
    return b;
}

// Stackless pollable Future state layout: [0]=step, [1]=acc (__result), [2]=target
fn poll_sum_future(state_ptr: u64, waker: u64) -> i64 {
    // SAFETY: `state_ptr` points to 3 initialized `i64` slots allocated for this future.
    let step = unsafe { mem_read_i64(state_ptr, 0) };
    // SAFETY: Slot 1 is within the 3-slot future state buffer.
    let acc = unsafe { mem_read_i64(state_ptr, 1) };
    // SAFETY: Slot 2 is within the 3-slot future state buffer.
    let target = unsafe { mem_read_i64(state_ptr, 2) };
    if step < target {
        // SAFETY: Updates slots 0 and 1 within the future state buffer before waking.
        unsafe {
            mem_write_i64(state_ptr, 0, step + 1);
            mem_write_i64(state_ptr, 1, acc + (step + 1));
        }
        task_rt_waker_wake(waker);
        return 0;
    }
    return 1;
}

fn main() -> i64 {
    // 1. Stackless async/await state machine execution
    let async_res = block_on(compute_async(12));

    // 2. Scoped M:N work-stealing executor tasks with clean join & deallocation
    let exec = executor_new(2);
    let mut sc = scope_new(&exec);

    let task_count: i64 = 16;
    // SAFETY: Allocates `task_count` 24-byte future state slots owned until `scope_join_all` completes.
    let states = unsafe { mem_alloc(task_count * 24, 8) };
    let mut i: i64 = 0;
    while i < task_count {
        let sptr = states + ((i * 24) as u64);
        // SAFETY: Initializes the 3 `i64` fields of future state `i`.
        unsafe {
            mem_write_i64(sptr, 0, 0);
            mem_write_i64(sptr, 1, 0);
            mem_write_i64(sptr, 2, 10); // sum(1..=10) = 55
        }
        let fut = future_from_raw(fn_addr(poll_sum_future), sptr, 24);
        scope_spawn_future_result(&mut sc, fut);
        i += 1;
    }
    let jr = scope_join_all(sc);
    // SAFETY: All scoped tasks have joined; frees `states` with matching layout `(task_count * 24, 8)`.
    unsafe { mem_dealloc(states, task_count * 24, 8); }
    executor_destroy(exec);

    if !jr.ok || jr.completed != task_count {
        return 1;
    }
    println_i64(async_res);
    println_i64(jr.sum);
    return 0;
}
"#,
    )
    .expect("write scoped_tasks.ichor");

    // async_res = 12*3 + 7 = 43
    // jr.sum = 16 * 55 = 880
    for opt in [0u8, 1u8] {
        let out = run_file_under_asan_ubsan("scoped_tasks", &conc_file, opt);
        assert_clean_sanitizer_output("scoped_tasks", opt, &out, "43\n880\n");
    }

    let _ = fs::remove_dir_all(&dir);
}
