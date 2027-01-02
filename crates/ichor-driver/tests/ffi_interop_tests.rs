mod common;

use std::path::Path;
use std::process::Command;

use common::fresh_dir as temp_dir;
use ichor_driver::{
    check_source, compile_file, compile_source, render_diagnostics, Backend, CompileOptions,
    EmitKind, ExecCommandExt, LinkOptions, SanitizerMode,
};

/// Compiles a small C static library `libichor_ffi_demo.a` in `dir` and returns the directory.
fn build_c_helper_static_lib(dir: &Path, sanitizer: SanitizerMode) {
    let c_src = r#"
#include <stdint.h>
#include <stddef.h>

typedef struct {
    int64_t x;
    int64_t y;
    int32_t tag;
    int32_t weight;
} FfiPoint;

int64_t ffi_point_score(const FfiPoint *p) {
    if (!p) return -1;
    return (p->x * 10 + p->y) * (int64_t)p->weight + (int64_t)p->tag;
}

void ffi_point_scale(FfiPoint *p, int64_t factor) {
    if (!p) return;
    p->x *= factor;
    p->y *= factor;
}

int64_t ffi_cstr_checksum(const char *s) {
    if (!s) return -1;
    int64_t acc = 0;
    for (size_t i = 0; s[i] != '\0'; ++i) {
        acc += (int64_t)(unsigned char)s[i];
    }
    return acc;
}

int64_t ffi_sum_i64_slice(const int64_t *ptr, int64_t len) {
    if (!ptr || len <= 0) return 0;
    int64_t total = 0;
    for (int64_t i = 0; i < len; ++i) {
        total += ptr[i];
    }
    return total;
}
"#;
    let c_path = dir.join("ffi_demo.c");
    let obj_path = dir.join("ffi_demo.o");
    let lib_path = dir.join("libichor_ffi_demo.a");
    std::fs::write(&c_path, c_src).expect("write ffi_demo.c");

    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let mut cc_cmd = Command::new(&cc);
    cc_cmd.args(["-O2", "-c"]);
    for flag in sanitizer.compiler_flags() {
        cc_cmd.arg(flag);
    }
    let cc_out = cc_cmd
        .arg(&c_path)
        .arg("-o")
        .arg(&obj_path)
        .output()
        .expect("invoke C compiler");
    assert!(
        cc_out.status.success(),
        "C compile failed: {}",
        String::from_utf8_lossy(&cc_out.stderr)
    );

    let ar_out = Command::new("ar")
        .args(["rcs"])
        .arg(&lib_path)
        .arg(&obj_path)
        .output()
        .expect("invoke ar");
    assert!(
        ar_out.status.success(),
        "ar failed: {}",
        String::from_utf8_lossy(&ar_out.stderr)
    );
}

#[test]
fn ffi_repr_c_struct_cstring_and_slice_interop_end_to_end() {
    let dir = temp_dir("e2e");
    build_c_helper_static_lib(&dir, SanitizerMode::None);

    let ichor_src = r#"
import std::prelude;
import std::ffi;

@repr(C)
struct FfiPoint {
    x: i64,
    y: i64,
    tag: i32,
    weight: i32,
}

// SAFETY-REVIEW: test fixture declaring C ABI functions defined in temp `libichor_ffi_demo.a`
extern "C" {
    fn ffi_point_score(p: *const FfiPoint) -> i64;
    fn ffi_point_scale(p: *mut FfiPoint, factor: i64);
    fn ffi_cstr_checksum(s: *const u8) -> i64;
    fn ffi_sum_i64_slice(ptr: *const i64, len: i64) -> i64;
}

fn score_point(p: &FfiPoint) -> i64 {
    // SAFETY: `p` is a valid shared reference to `@repr(C) FfiPoint`.
    unsafe { ffi_point_score(p as *const FfiPoint) }
}

fn scale_point(p: &mut FfiPoint, factor: i64) {
    // SAFETY: `p` is a valid mutable reference to `@repr(C) FfiPoint`.
    unsafe { ffi_point_scale(p as *mut FfiPoint, factor); }
}

fn main() {
    let mut pt = FfiPoint {
        x: 3,
        y: 4,
        tag: 7 as i32,
        weight: 2 as i32,
    };
    let s1 = score_point(&pt);
    scale_point(&mut pt, 3);
    let s2 = score_point(&pt);

    let cstr_res = cstring_from_str("ABC");
    let checksum = match cstr_res {
        Result::Ok(cs) => {
            // SAFETY: `cs` is a valid NUL-terminated `CString` allocation.
            let sum = unsafe { ffi_cstr_checksum(cstring_as_ptr(&cs)) };
            cstring_free(cs);
            sum
        }
        Result::Err(_) => -999,
    };

    // SAFETY: Allocates 4 `i64` elements (32 bytes, 8-byte aligned) for FFI slice test.
    let buf = unsafe { mem_alloc(32, 8) };
    // SAFETY: `buf` has 4 writable `i64` slots.
    unsafe {
        mem_write_i64(buf, 0, 10);
        mem_write_i64(buf, 1, 20);
        mem_write_i64(buf, 2, 30);
        mem_write_i64(buf, 3, 40);
    }
    // SAFETY: `buf` points to 4 initialized `i64` elements (32 bytes, 8-byte aligned).
    let slice_sum = unsafe { ffi_sum_i64_slice(buf as *const i64, 4) };
    // SAFETY: `buf` was allocated with layout `(32, 8)` above and is not used afterwards.
    unsafe { mem_dealloc(buf, 32, 8); }

    println_i64(s1);
    println_i64(s2);
    println_i64(checksum);
    println_i64(slice_sum);
}
"#;

    let ichor_path = dir.join("ffi_e2e.ichor");
    std::fs::write(&ichor_path, ichor_src).expect("write ffi_e2e.ichor");

    // Test both C and LLVM backends with -L / -l linking
    for backend in [Backend::C, Backend::Llvm] {
        let bin = dir.join(format!("ffi_bin_{:?}", backend));
        let opts = CompileOptions {
            backend,
            opt_level: 2,
            emit: EmitKind::Binary,
            output_path: Some(bin.clone()),
            link_options: LinkOptions {
                search_paths: vec![dir.clone()],
                libs: vec!["ichor_ffi_demo".to_string()],
                extra_args: vec![],
            },
            ..Default::default()
        };
        if let Err(diags) = compile_file(&ichor_path, &opts) {
            panic!(
                "FFI compilation failed on {:?}:\n{}",
                backend,
                render_diagnostics("ffi_e2e.ichor", ichor_src, &diags)
            );
        }
        let out = Command::new(&bin)
            .output_retry()
            .expect("execute FFI binary");
        assert_eq!(
            out.status.code(),
            Some(0),
            "FFI binary failed on {:?}: stderr={}",
            backend,
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        // s1 = (3*10 + 4)*2 + 7 = 75
        // scaled by 3: x=9, y=12 => s2 = (9*10 + 12)*2 + 7 = 211
        // "ABC" = 65 + 66 + 67 = 198
        // slice_sum = 10 + 20 + 30 + 40 = 100
        assert_eq!(
            stdout, "75\n211\n198\n100\n",
            "unexpected FFI output on {:?}",
            backend
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ffi_repr_c_struct_cstring_and_slice_interop_under_asan_ubsan() {
    let dir = temp_dir("e2e_asan_ubsan");
    build_c_helper_static_lib(&dir, SanitizerMode::AddressAndUndefined);

    let ichor_src = r#"
import std::prelude;
import std::ffi;

@repr(C)
struct FfiPoint {
    x: i64,
    y: i64,
    tag: i32,
    weight: i32,
}

// SAFETY-REVIEW: test fixture declaring C ABI functions defined in temp `libichor_ffi_demo.a`
extern "C" {
    fn ffi_point_score(p: *const FfiPoint) -> i64;
    fn ffi_point_scale(p: *mut FfiPoint, factor: i64);
    fn ffi_cstr_checksum(s: *const u8) -> i64;
    fn ffi_sum_i64_slice(ptr: *const i64, len: i64) -> i64;
}

fn score_point(p: &FfiPoint) -> i64 {
    // SAFETY: `p` is a valid shared reference to `@repr(C) FfiPoint`.
    unsafe { ffi_point_score(p as *const FfiPoint) }
}

fn scale_point(p: &mut FfiPoint, factor: i64) {
    // SAFETY: `p` is a valid mutable reference to `@repr(C) FfiPoint`.
    unsafe { ffi_point_scale(p as *mut FfiPoint, factor); }
}

fn main() {
    let mut pt = FfiPoint {
        x: 3,
        y: 4,
        tag: 7 as i32,
        weight: 2 as i32,
    };
    let s1 = score_point(&pt);
    scale_point(&mut pt, 3);
    let s2 = score_point(&pt);

    let cstr_res = cstring_from_str("ABC");
    let checksum = match cstr_res {
        Result::Ok(cs) => {
            // SAFETY: `cs` is a valid NUL-terminated `CString` allocation.
            let sum = unsafe { ffi_cstr_checksum(cstring_as_ptr(&cs)) };
            cstring_free(cs);
            sum
        }
        Result::Err(_) => -999,
    };

    // SAFETY: Allocates 4 `i64` elements (32 bytes, 8-byte aligned) for FFI slice ASan test.
    let buf = unsafe { mem_alloc(32, 8) };
    // SAFETY: `buf` has 4 writable `i64` slots.
    unsafe {
        mem_write_i64(buf, 0, 10);
        mem_write_i64(buf, 1, 20);
        mem_write_i64(buf, 2, 30);
        mem_write_i64(buf, 3, 40);
    }
    // SAFETY: `buf` points to 4 initialized `i64` elements (32 bytes, 8-byte aligned).
    let slice_sum = unsafe { ffi_sum_i64_slice(buf as *const i64, 4) };
    // SAFETY: `buf` was allocated with layout `(32, 8)` above and is not used afterwards.
    unsafe { mem_dealloc(buf, 32, 8); }

    println_i64(s1);
    println_i64(s2);
    println_i64(checksum);
    println_i64(slice_sum);
}
"#;

    let ichor_path = dir.join("ffi_e2e_asan.ichor");
    std::fs::write(&ichor_path, ichor_src).expect("write ffi_e2e_asan.ichor");

    let bin = dir.join("ffi_bin_asan_ubsan");
    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 1,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        sanitizer: SanitizerMode::AddressAndUndefined,
        link_options: LinkOptions {
            search_paths: vec![dir.clone()],
            libs: vec!["ichor_ffi_demo".to_string()],
            extra_args: vec![],
        },
        ..Default::default()
    };
    let compiled = compile_file(&ichor_path, &opts).unwrap_or_else(|diags| {
        panic!(
            "FFI compilation under ASan+UBSan failed:\n{}",
            render_diagnostics("ffi_e2e_asan.ichor", ichor_src, &diags)
        );
    });
    assert_eq!(
        compiled.backend_used,
        Some(Backend::C),
        "sanitizer builds must route FFI test through Backend::C"
    );

    let out = Command::new(&bin)
        .env("ASAN_OPTIONS", "detect_leaks=1:abort_on_error=1:symbolize=1")
        .env("UBSAN_OPTIONS", "print_stacktrace=1:halt_on_error=1")
        .output_retry()
        .expect("execute ASan+UBSan FFI binary");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("AddressSanitizer") && !stderr.contains("runtime error:"),
        "sanitizer error in FFI binary:\n{}",
        stderr
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "FFI ASan+UBSan binary failed: stderr={}",
        stderr
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout, "75\n211\n198\n100\n");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ffi_native_backend_rejects_external_link_flags_with_clear_error() {
    let dir = temp_dir("native_reject");
    let bin = dir.join("out");
    let src = "fn main() { println_i64(1); }\n";
    let opts = CompileOptions {
        backend: Backend::Native,
        opt_level: 0,
        output_path: Some(bin),
        link_options: LinkOptions {
            search_paths: vec![],
            libs: vec!["m".to_string()],
            extra_args: vec![],
        },
        ..Default::default()
    };
    let diags = compile_source(src, &opts).expect_err("native backend must reject -l");
    assert!(
        diags.iter().any(|d| d.code == "E0415"),
        "expected E0415, got {:?}",
        diags
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ffi_extern_call_without_unsafe_is_rejected_with_e0403() {
    let src = r#"
// SAFETY-REVIEW: negative test fixture verifying E0403 rejects calling `extern "C"` outside `unsafe`
extern "C" fn labs(x: i64) -> i64;
fn main() {
    let y = labs(-42);
    println_i64(y);
}
"#;
    let diags = check_source(src).expect_err("extern call outside unsafe must fail");
    assert!(
        diags.iter().any(|d| d.code == "E0403"),
        "expected E0403, got {:?}",
        diags
    );
}
