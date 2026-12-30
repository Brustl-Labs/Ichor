use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use ichor_driver::{
    compile_file, render_diagnostics, Backend, CompileOptions, EmitKind, ExecCommandExt,
};

static STD_TEST_ID: AtomicUsize = AtomicUsize::new(0);

fn run_ichor_c(source: &str, label: &str) -> String {
    let id = STD_TEST_ID.fetch_add(1, Ordering::Relaxed);
    let src_path = std::env::temp_dir().join(format!(
        "ichor_stdlib_rw_{}_{}_{}.ichor",
        label,
        std::process::id(),
        id
    ));
    let bin = std::env::temp_dir().join(format!(
        "ichor_stdlib_rw_{}_{}_{}",
        label,
        std::process::id(),
        id
    ));
    std::fs::write(&src_path, source).expect("write temp ichor source");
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
        "{} exited with {:?}: stderr={}",
        label,
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
fn std_ffi_cstring_cstr_and_raw_slice_helpers() {
    let src = r#"
import std::prelude;
import std::ffi;

fn main() {
    let ok_cs = cstring_from_str("hello-ffi");
    match ok_cs {
        Result::Ok(cs) => {
            println_i64(cstring_len(&cs));
            println_str(cstring_as_str(&cs));
            let view = cstring_as_cstr(&cs);
            println_i64(cstr_view_len(&view));
            // SAFETY: `cs` is alive and NUL-terminated for the duration of `roundtrip`.
            let roundtrip = unsafe { cstr_from_addr(cstring_as_u64(&cs)) };
            match roundtrip {
                Option::Some(v) => println_str(cstr_to_str(&v)),
                Option::None => println_str("NONE"),
            }
            cstring_free(cs);
        }
        Result::Err(code) => println_i64(code),
    }

    // NULL pointer check
    // SAFETY: Passing 0 is explicitly defined to return Option::None without dereferencing.
    let null_view = unsafe { cstr_from_addr(0 as u64) };
    println_i64(if option_is_none::<CStr>(null_view) { 1 } else { 0 });

    // Checked raw slice bounds
    // SAFETY: Negative length is rejected before dereferencing.
    let bad_len = unsafe { ffi_str_from_raw_checked(0 as u64, -5) };
    println_i64(result_unwrap_err_or::<str, i64>(bad_len, 0));
    // SAFETY: NULL pointer with positive length is rejected before dereferencing.
    let bad_null = unsafe { ffi_str_from_raw_checked(0 as u64, 4) };
    println_i64(result_unwrap_err_or::<str, i64>(bad_null, 0));
}
"#;
    let out = run_ichor_c(src, "std_ffi");
    assert_eq!(out, "9\nhello-ffi\n9\nhello-ffi\n1\n3\n2\n");
}

#[test]
fn std_time_hash_hash_set_and_string_combinators() {
    let src = r#"
import std::prelude;
import std::time;
import std::hash;
import std::collections::hash_set;

fn main() {
    // Duration arithmetic & monotonic Instant
    let sum = duration_add(duration_from_millis(600), duration_from_millis(750));
    println_i64(duration_as_millis(sum));
    let sub = duration_saturating_sub(duration_from_millis(200), duration_from_millis(500));
    println_i64(if duration_is_zero(sub) { 1 } else { 0 });
    let t0 = instant_now();
    let dt = instant_elapsed(t0);
    println_i64(if duration_as_nanos(dt) >= 0 { 1 } else { 0 });

    // Streaming FNV-1a hasher
    let mut h = fnv_new();
    fnv_write_str(&mut h, "ichor");
    let d1 = fnv_finish(&h);
    let d2 = hash_str_fnv1a("ichor");
    println_i64(if d1 == d2 { 1 } else { 0 });

    // HashSet operations & set algebra
    let mut a = hash_set_fast();
    let mut b = hash_set_fast();
    let _ = hash_set_insert(&mut a, 10);
    let _ = hash_set_insert(&mut a, 20);
    let _ = hash_set_insert(&mut b, 10);
    let _ = hash_set_insert(&mut b, 20);
    let _ = hash_set_insert(&mut b, 30);
    println_i64(if hash_set_is_subset(&a, &b) { 1 } else { 0 });
    println_i64(hash_set_intersection_count(&a, &b));
    hash_set_free(a);
    hash_set_free(b);

    // String & Option/Result combinators
    let p = str_parse_i64("  -420 ");
    println_i64(if p.ok { p.value } else { 0 });
    let low = str_to_ascii_lower("HeLLo");
    println_str(string_as_str(&low));
    string_free(low);

    let ctx_res = result_with_context::<i64>(Result::Err(404), "not found");
    match ctx_res {
        Result::Ok(v) => println_i64(v),
        Result::Err(e) => {
            println_i64(e.code);
            println_str(e.message);
        }
    }
}
"#;
    let out = run_ichor_c(src, "std_rewrite_ergonomics");
    assert_eq!(out, "1350\n1\n1\n1\n1\n2\n-420\nhello\n404\nnot found\n");
}

#[test]
fn temp_path_helper_smoke() {
    let p: PathBuf = std::env::temp_dir();
    assert!(p.exists());
}
