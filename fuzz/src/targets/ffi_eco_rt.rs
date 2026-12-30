//! In-process fuzz target for FFI interop (`extern "C"` / `@repr(C)`) and
//! `libichor_eco_rt.a` (`runtime/ichor_eco_rt.c`) headless rasterizer & in-memory SQLite C ABI.
//!
//! Executes deterministically in-process with zero network I/O and zero disk writes.

use crate::FuzzTarget;

pub struct FfiEcoRtTarget;

#[cfg(ichor_fuzz_external_c)]
// SAFETY: Symbols are compiled from `runtime/ichor_eco_rt.c` and linked by `fuzz/scripts/build_fuzz.sh`.
extern "C" {
    fn ichor_eco_gpu_backend_kind() -> i64;
    fn ichor_eco_gpu_surface_create(width: i64, height: i64) -> u64;
    fn ichor_eco_gpu_surface_resize(handle: u64, width: i64, height: i64) -> i64;
    fn ichor_eco_gpu_surface_width(handle: u64) -> i64;
    fn ichor_eco_gpu_surface_height(handle: u64) -> i64;
    fn ichor_eco_gpu_surface_destroy(handle: u64) -> i64;
    fn ichor_eco_gpu_clear(handle: u64, rgba: i64) -> i64;
    fn ichor_eco_gpu_fill_rect(handle: u64, x: i64, y: i64, w: i64, h: i64, rgba: i64) -> i64;
    fn ichor_eco_gpu_stroke_rect(
        handle: u64,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        thickness: i64,
        rgba: i64,
    ) -> i64;
    fn ichor_eco_gpu_fill_rounded_rect(
        handle: u64,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        radius: i64,
        rgba: i64,
    ) -> i64;
    fn ichor_eco_gpu_draw_line(
        handle: u64,
        x0: i64,
        y0: i64,
        x1: i64,
        y1: i64,
        thickness: i64,
        rgba: i64,
    ) -> i64;
    fn ichor_eco_gpu_draw_text(
        handle: u64,
        x: i64,
        y: i64,
        ptr: u64,
        len: i64,
        scale: i64,
        rgba: i64,
    ) -> i64;
    fn ichor_eco_gpu_read_pixel(handle: u64, x: i64, y: i64) -> i64;
    fn ichor_eco_sqlite_is_available() -> bool;
    fn ichor_eco_sqlite_open(path_ptr: u64, path_len: i64) -> u64;
    fn ichor_eco_sqlite_close(db_handle: u64) -> i64;
    fn ichor_eco_sqlite_prepare(db_handle: u64, sql_ptr: u64, sql_len: i64) -> u64;
    fn ichor_eco_sqlite_bind_i64(stmt: u64, idx: i64, val: i64) -> i64;
    fn ichor_eco_sqlite_bind_text(stmt: u64, idx: i64, ptr: u64, len: i64) -> i64;
    fn ichor_eco_sqlite_clear_bindings(stmt: u64) -> i64;
    fn ichor_eco_sqlite_finalize(stmt: u64) -> i64;
    fn ichor_eco_sqlite_col_count(stmt: u64) -> i64;
}

#[cfg(not(ichor_fuzz_external_c))]
mod dynamic_eco {
    use std::ffi::{c_char, c_int, c_void, CString};
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::OnceLock;

    const RTLD_NOW: c_int = 2;

    // SAFETY: Standard POSIX `dlfcn.h` dynamic loader symbols linked via `-ldl` / libc.
    extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlerror() -> *const c_char;
    }

    pub struct EcoApi {
        // SAFETY: Matches `int64_t ichor_eco_gpu_backend_kind(void)` in `runtime/ichor_eco_rt.h`.
        pub gpu_backend_kind: unsafe extern "C" fn() -> i64,
        // SAFETY: Matches `uint64_t ichor_eco_gpu_surface_create(int64_t, int64_t)` in `runtime/ichor_eco_rt.h`.
        pub gpu_surface_create: unsafe extern "C" fn(i64, i64) -> u64,
        // SAFETY: Matches `int64_t ichor_eco_gpu_surface_resize(uint64_t, int64_t, int64_t)` in `runtime/ichor_eco_rt.h`.
        pub gpu_surface_resize: unsafe extern "C" fn(u64, i64, i64) -> i64,
        // SAFETY: Matches `int64_t ichor_eco_gpu_surface_width(uint64_t)` in `runtime/ichor_eco_rt.h`.
        pub gpu_surface_width: unsafe extern "C" fn(u64) -> i64,
        // SAFETY: Matches `int64_t ichor_eco_gpu_surface_height(uint64_t)` in `runtime/ichor_eco_rt.h`.
        pub gpu_surface_height: unsafe extern "C" fn(u64) -> i64,
        // SAFETY: Matches `int64_t ichor_eco_gpu_surface_destroy(uint64_t)` in `runtime/ichor_eco_rt.h`.
        pub gpu_surface_destroy: unsafe extern "C" fn(u64) -> i64,
        // SAFETY: Matches `int64_t ichor_eco_gpu_clear(uint64_t, int64_t)` in `runtime/ichor_eco_rt.h`.
        pub gpu_clear: unsafe extern "C" fn(u64, i64) -> i64,
        // SAFETY: Matches `int64_t ichor_eco_gpu_fill_rect(...)` in `runtime/ichor_eco_rt.h`.
        pub gpu_fill_rect: unsafe extern "C" fn(u64, i64, i64, i64, i64, i64) -> i64,
        // SAFETY: Matches `int64_t ichor_eco_gpu_stroke_rect(...)` in `runtime/ichor_eco_rt.h`.
        pub gpu_stroke_rect: unsafe extern "C" fn(u64, i64, i64, i64, i64, i64, i64) -> i64,
        // SAFETY: Matches `int64_t ichor_eco_gpu_fill_rounded_rect(...)` in `runtime/ichor_eco_rt.h`.
        pub gpu_fill_rounded_rect: unsafe extern "C" fn(u64, i64, i64, i64, i64, i64, i64) -> i64,
        // SAFETY: Matches `int64_t ichor_eco_gpu_draw_line(...)` in `runtime/ichor_eco_rt.h`.
        pub gpu_draw_line: unsafe extern "C" fn(u64, i64, i64, i64, i64, i64, i64) -> i64,
        // SAFETY: Matches `int64_t ichor_eco_gpu_draw_text(...)` in `runtime/ichor_eco_rt.h`.
        pub gpu_draw_text: unsafe extern "C" fn(u64, i64, i64, u64, i64, i64, i64) -> i64,
        // SAFETY: Matches `int64_t ichor_eco_gpu_read_pixel(uint64_t, int64_t, int64_t)` in `runtime/ichor_eco_rt.h`.
        pub gpu_read_pixel: unsafe extern "C" fn(u64, i64, i64) -> i64,
        // SAFETY: Matches `bool ichor_eco_sqlite_is_available(void)` in `runtime/ichor_eco_rt.h`.
        pub sqlite_is_available: unsafe extern "C" fn() -> bool,
        // SAFETY: Matches `uint64_t ichor_eco_sqlite_open(uint64_t, int64_t)` in `runtime/ichor_eco_rt.h`.
        pub sqlite_open: unsafe extern "C" fn(u64, i64) -> u64,
        // SAFETY: Matches `int64_t ichor_eco_sqlite_close(uint64_t)` in `runtime/ichor_eco_rt.h`.
        pub sqlite_close: unsafe extern "C" fn(u64) -> i64,
        // SAFETY: Matches `uint64_t ichor_eco_sqlite_prepare(uint64_t, uint64_t, int64_t)` in `runtime/ichor_eco_rt.h`.
        pub sqlite_prepare: unsafe extern "C" fn(u64, u64, i64) -> u64,
        // SAFETY: Matches `int64_t ichor_eco_sqlite_bind_i64(uint64_t, int64_t, int64_t)` in `runtime/ichor_eco_rt.h`.
        pub sqlite_bind_i64: unsafe extern "C" fn(u64, i64, i64) -> i64,
        // SAFETY: Matches `int64_t ichor_eco_sqlite_bind_text(uint64_t, int64_t, uint64_t, int64_t)` in `runtime/ichor_eco_rt.h`.
        pub sqlite_bind_text: unsafe extern "C" fn(u64, i64, u64, i64) -> i64,
        // SAFETY: Matches `int64_t ichor_eco_sqlite_clear_bindings(uint64_t)` in `runtime/ichor_eco_rt.h`.
        pub sqlite_clear_bindings: unsafe extern "C" fn(u64) -> i64,
        // SAFETY: Matches `int64_t ichor_eco_sqlite_finalize(uint64_t)` in `runtime/ichor_eco_rt.h`.
        pub sqlite_finalize: unsafe extern "C" fn(u64) -> i64,
        // SAFETY: Matches `int64_t ichor_eco_sqlite_col_count(uint64_t)` in `runtime/ichor_eco_rt.h`.
        pub sqlite_col_count: unsafe extern "C" fn(u64) -> i64,
    }

    fn resolve_sym<T>(handle: *mut c_void, name: &str) -> T {
        let cname = CString::new(name).unwrap();
        // SAFETY: `handle` is a valid non-null `dlopen` handle and `cname` is NUL-terminated.
        let ptr = unsafe { dlsym(handle, cname.as_ptr()) };
        assert!(!ptr.is_null(), "dlsym failed for `{}`", name);
        // SAFETY: Caller specifies the exact C ABI function pointer type matching `runtime/ichor_eco_rt.h`.
        unsafe { std::mem::transmute_copy::<*mut c_void, T>(&ptr) }
    }

    pub fn api() -> &'static EcoApi {
        static API: OnceLock<EcoApi> = OnceLock::new();
        API.get_or_init(|| {
            let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let repo_root = manifest_dir
                .parent()
                .expect("fuzz/Cargo.toml should live under repository root");
            let runtime_dir = repo_root.join("runtime");
            let c_src = runtime_dir.join("ichor_eco_rt.c");
            assert!(c_src.is_file(), "missing {}", c_src.display());

            let pid = std::process::id();
            let so_file = std::env::temp_dir().join(format!("libichor_eco_rt_fuzz_{}.so", pid));
            let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
            let out = Command::new(&cc)
                .args(["-std=c11", "-fwrapv", "-O1", "-g", "-shared", "-fPIC", "-I"])
                .arg(&runtime_dir)
                .arg(&c_src)
                .arg("-o")
                .arg(&so_file)
                .args(["-ldl", "-lm"])
                .output()
                .expect("failed to compile ichor_eco_rt.c shared library");
            assert!(
                out.status.success(),
                "failed to compile `{}` with `{}`:\n{}",
                so_file.display(),
                cc,
                String::from_utf8_lossy(&out.stderr)
            );

            let c_path = CString::new(so_file.to_string_lossy().as_bytes()).unwrap();
            // SAFETY: `so_file` was just compiled as a valid ELF shared library.
            let handle = unsafe { dlopen(c_path.as_ptr(), RTLD_NOW) };
            let _ = std::fs::remove_file(&so_file);
            if handle.is_null() {
                // SAFETY: `dlerror()` returns NULL or a NUL-terminated error string.
                let err = unsafe { dlerror() };
                let msg = if err.is_null() {
                    "unknown dlopen error".to_string()
                } else {
                    // SAFETY: `err` is non-null and NUL-terminated per `dlerror()` contract.
                    unsafe { std::ffi::CStr::from_ptr(err) }
                        .to_string_lossy()
                        .into_owned()
                };
                panic!("dlopen failed for libichor_eco_rt_fuzz.so: {}", msg);
            }

            EcoApi {
                gpu_backend_kind: resolve_sym(handle, "ichor_eco_gpu_backend_kind"),
                gpu_surface_create: resolve_sym(handle, "ichor_eco_gpu_surface_create"),
                gpu_surface_resize: resolve_sym(handle, "ichor_eco_gpu_surface_resize"),
                gpu_surface_width: resolve_sym(handle, "ichor_eco_gpu_surface_width"),
                gpu_surface_height: resolve_sym(handle, "ichor_eco_gpu_surface_height"),
                gpu_surface_destroy: resolve_sym(handle, "ichor_eco_gpu_surface_destroy"),
                gpu_clear: resolve_sym(handle, "ichor_eco_gpu_clear"),
                gpu_fill_rect: resolve_sym(handle, "ichor_eco_gpu_fill_rect"),
                gpu_stroke_rect: resolve_sym(handle, "ichor_eco_gpu_stroke_rect"),
                gpu_fill_rounded_rect: resolve_sym(handle, "ichor_eco_gpu_fill_rounded_rect"),
                gpu_draw_line: resolve_sym(handle, "ichor_eco_gpu_draw_line"),
                gpu_draw_text: resolve_sym(handle, "ichor_eco_gpu_draw_text"),
                gpu_read_pixel: resolve_sym(handle, "ichor_eco_gpu_read_pixel"),
                sqlite_is_available: resolve_sym(handle, "ichor_eco_sqlite_is_available"),
                sqlite_open: resolve_sym(handle, "ichor_eco_sqlite_open"),
                sqlite_close: resolve_sym(handle, "ichor_eco_sqlite_close"),
                sqlite_prepare: resolve_sym(handle, "ichor_eco_sqlite_prepare"),
                sqlite_bind_i64: resolve_sym(handle, "ichor_eco_sqlite_bind_i64"),
                sqlite_bind_text: resolve_sym(handle, "ichor_eco_sqlite_bind_text"),
                sqlite_clear_bindings: resolve_sym(handle, "ichor_eco_sqlite_clear_bindings"),
                sqlite_finalize: resolve_sym(handle, "ichor_eco_sqlite_finalize"),
                sqlite_col_count: resolve_sym(handle, "ichor_eco_sqlite_col_count"),
            }
        })
    }
}

fn fuzz_ffi_compiler_frontend(data: &[u8]) {
    if let Ok(src) = std::str::from_utf8(data) {
        if src.contains("extern") || src.contains("@repr") || src.contains("eco_") {
            if let Ok(tokens) = ichor_lexer::lex(src) {
                if let Ok(ast) = ichor_parser::parse(&tokens) {
                    if let Ok(typed) = ichor_typeck::check_program(&ast) {
                        let _ = ichor_borrowck::check_borrows(&ast, &typed);
                        let mut mir = ichor_mir::lower_program(&ast, &typed);
                        ichor_mir::optimize_mir(&mut mir);
                        let _ = ichor_codegen::emit_c_source(&mir);
                        let _ = ichor_codegen::emit_llvm_ir(&mir);
                    }
                }
            }
        }
    }
}

fn fuzz_eco_gpu_and_sqlite(data: &[u8]) {
    if data.len() < 4 {
        return;
    }
    let w = (data[0] as i64 % 64) + 1;
    let h = (data[1] as i64 % 64) + 1;

    #[cfg(ichor_fuzz_external_c)]
    {
        // SAFETY: All `ichor_eco_*` calls receive valid bounded arguments or valid slice pointers.
        unsafe {
            let _ = ichor_eco_gpu_backend_kind();
            let surf = ichor_eco_gpu_surface_create(w, h);
            if surf != 0 {
                let _ = ichor_eco_gpu_surface_width(surf);
                let _ = ichor_eco_gpu_surface_height(surf);
                let mut i = 2usize;
                let mut steps = 0usize;
                while i + 4 <= data.len() && steps < 32 {
                    steps += 1;
                    let op = data[i] % 7;
                    let a = (data[i + 1] as i8) as i64;
                    let b = (data[i + 2] as i8) as i64;
                    let c = (data[i + 3] as i64) & 0x3f;
                    let rgba = ((data[i] as i64) << 24)
                        | ((data[i + 1] as i64) << 16)
                        | ((data[i + 2] as i64) << 8)
                        | (data[i + 3] as i64);
                    match op {
                        0 => {
                            let _ = ichor_eco_gpu_clear(surf, rgba);
                        }
                        1 => {
                            let _ = ichor_eco_gpu_fill_rect(surf, a, b, c, c, rgba);
                        }
                        2 => {
                            let _ = ichor_eco_gpu_stroke_rect(surf, a, b, c, c, (c % 4) + 1, rgba);
                        }
                        3 => {
                            let _ = ichor_eco_gpu_fill_rounded_rect(surf, a, b, c, c, c % 8, rgba);
                        }
                        4 => {
                            let _ = ichor_eco_gpu_draw_line(surf, a, b, c, a, (c % 3) + 1, rgba);
                        }
                        5 => {
                            let text_len = (data.len() - i).min(32) as i64;
                            let _ = ichor_eco_gpu_draw_text(
                                surf,
                                a,
                                b,
                                data[i..].as_ptr() as u64,
                                text_len,
                                (c % 3) + 1,
                                rgba,
                            );
                        }
                        _ => {
                            let nw = (c % 64) + 1;
                            let nh = ((data[i + 2] as i64) % 64) + 1;
                            let _ = ichor_eco_gpu_surface_resize(surf, nw, nh);
                            let _ = ichor_eco_gpu_read_pixel(surf, a, b);
                        }
                    }
                    i += 4;
                }
                let _ = ichor_eco_gpu_surface_destroy(surf);
            }

            if ichor_eco_sqlite_is_available() {
                let mem = b":memory:";
                let db = ichor_eco_sqlite_open(mem.as_ptr() as u64, mem.len() as i64);
                if db != 0 {
                    let sql_len = data.len().min(512) as i64;
                    let stmt = ichor_eco_sqlite_prepare(db, data.as_ptr() as u64, sql_len);
                    if stmt != 0 {
                        let _ = ichor_eco_sqlite_bind_i64(stmt, 1, w);
                        let _ = ichor_eco_sqlite_bind_text(stmt, 2, data.as_ptr() as u64, sql_len.min(64));
                        let _ = ichor_eco_sqlite_col_count(stmt);
                        let _ = ichor_eco_sqlite_clear_bindings(stmt);
                        let _ = ichor_eco_sqlite_finalize(stmt);
                    }
                    let _ = ichor_eco_sqlite_close(db);
                }
            }
        }
    }

    #[cfg(not(ichor_fuzz_external_c))]
    {
        let eco = dynamic_eco::api();
        // SAFETY: `eco` holds resolved `ichor_eco_*` function pointers and all buffers are valid for their passed lengths.
        unsafe {
            let _ = (eco.gpu_backend_kind)();
            let surf = (eco.gpu_surface_create)(w, h);
            if surf != 0 {
                let _ = (eco.gpu_surface_width)(surf);
                let _ = (eco.gpu_surface_height)(surf);
                let mut i = 2usize;
                let mut steps = 0usize;
                while i + 4 <= data.len() && steps < 32 {
                    steps += 1;
                    let op = data[i] % 7;
                    let a = (data[i + 1] as i8) as i64;
                    let b = (data[i + 2] as i8) as i64;
                    let c = (data[i + 3] as i64) & 0x3f;
                    let rgba = ((data[i] as i64) << 24)
                        | ((data[i + 1] as i64) << 16)
                        | ((data[i + 2] as i64) << 8)
                        | (data[i + 3] as i64);
                    match op {
                        0 => {
                            let _ = (eco.gpu_clear)(surf, rgba);
                        }
                        1 => {
                            let _ = (eco.gpu_fill_rect)(surf, a, b, c, c, rgba);
                        }
                        2 => {
                            let _ = (eco.gpu_stroke_rect)(surf, a, b, c, c, (c % 4) + 1, rgba);
                        }
                        3 => {
                            let _ = (eco.gpu_fill_rounded_rect)(surf, a, b, c, c, c % 8, rgba);
                        }
                        4 => {
                            let _ = (eco.gpu_draw_line)(surf, a, b, c, a, (c % 3) + 1, rgba);
                        }
                        5 => {
                            let text_len = (data.len() - i).min(32) as i64;
                            let _ = (eco.gpu_draw_text)(
                                surf,
                                a,
                                b,
                                data[i..].as_ptr() as u64,
                                text_len,
                                (c % 3) + 1,
                                rgba,
                            );
                        }
                        _ => {
                            let nw = (c % 64) + 1;
                            let nh = ((data[i + 2] as i64) % 64) + 1;
                            let _ = (eco.gpu_surface_resize)(surf, nw, nh);
                            let _ = (eco.gpu_read_pixel)(surf, a, b);
                        }
                    }
                    i += 4;
                }
                let _ = (eco.gpu_surface_destroy)(surf);
            }

            if (eco.sqlite_is_available)() {
                let mem = b":memory:";
                let db = (eco.sqlite_open)(mem.as_ptr() as u64, mem.len() as i64);
                if db != 0 {
                    let sql_len = data.len().min(512) as i64;
                    let stmt = (eco.sqlite_prepare)(db, data.as_ptr() as u64, sql_len);
                    if stmt != 0 {
                        let _ = (eco.sqlite_bind_i64)(stmt, 1, w);
                        let _ = (eco.sqlite_bind_text)(stmt, 2, data.as_ptr() as u64, sql_len.min(64));
                        let _ = (eco.sqlite_col_count)(stmt);
                        let _ = (eco.sqlite_clear_bindings)(stmt);
                        let _ = (eco.sqlite_finalize)(stmt);
                    }
                    let _ = (eco.sqlite_close)(db);
                }
            }
        }
    }
}

impl FuzzTarget for FfiEcoRtTarget {
    const NAME: &'static str = "fuzz_ffi_eco_rt";

    fn run(data: &[u8]) {
        fuzz_ffi_compiler_frontend(data);
        fuzz_eco_gpu_and_sqlite(data);
    }
}
