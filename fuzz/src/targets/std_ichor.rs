//! Compiled `.ichor` standard library C-ABI fuzz target (`fuzz_std_ichor`).
//!
//! Exercises real compiled `std/` modules (`std/alloc/allocator.ichor`,
//! `std/collections/{vec,hash_map,btree_map,slot_map,arena,soa}.ichor`, and
//! `std/bytes/bytes.ichor`) via the bytecode dispatcher in
//! `fuzz/src/ichor_std_fuzz_dispatch.ichor`.
//!
//! - When built through `fuzz/scripts/build_fuzz.sh` (`ICHOR_FUZZ_EXTERNAL_C_OBJ=1`),
//!   calls the sanitizer-coverage-instrumented `ichor_fn_ichor_std_fuzz_dispatch`
//!   symbol linked directly into `libFuzzer`, `AFL++`, or the C-ABI replay binary.
//! - When executed via `cargo test` or `ichor-fuzz-replay`, compiles
//!   `ichor_std_fuzz_dispatch.ichor` once per process into a shared object and
//!   invokes `ichor_fn_ichor_std_fuzz_dispatch` in-process via `dlopen`/`dlsym`.

use crate::FuzzTarget;

pub struct StdIchorTarget;

#[cfg(ichor_fuzz_external_c)]
// SAFETY: Symbol `ichor_fn_ichor_std_fuzz_dispatch` is emitted by `ichor-driver` and linked by `build_fuzz.sh`.
extern "C" {
    fn ichor_fn_ichor_std_fuzz_dispatch(data_ptr: u64, len: i64) -> i64;
}

#[cfg(not(ichor_fuzz_external_c))]
mod dynamic_loader {
    use std::ffi::{c_char, c_int, c_void, CString};
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::OnceLock;

    use ichor_driver::{compile_file, render_diagnostics, Backend, CompileOptions, EmitKind};

    // SAFETY: Matches the C-ABI signature `int64_t ichor_fn_ichor_std_fuzz_dispatch(uint64_t, int64_t)`.
    pub type DispatchFn = unsafe extern "C" fn(u64, i64) -> i64;

    const RTLD_NOW: c_int = 2;

    // SAFETY: Standard POSIX `dlfcn.h` dynamic loader symbols linked via `-ldl` / libc.
    extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlerror() -> *const c_char;
    }

    pub fn get_dispatch_fn() -> DispatchFn {
        static DISPATCH: OnceLock<usize> = OnceLock::new();
        let addr = *DISPATCH.get_or_init(|| {
            let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let repo_root = manifest_dir
                .parent()
                .expect("fuzz/Cargo.toml should live under repository root");
            let std_dir = repo_root.join("std");
            let src_path = manifest_dir.join("src/ichor_std_fuzz_dispatch.ichor");
            assert!(
                src_path.is_file(),
                "missing .ichor fuzz dispatcher: {}",
                src_path.display()
            );

            std::env::set_var("ICHOR_STD_PATH", &std_dir);
            let opts = CompileOptions {
                backend: Backend::C,
                opt_level: 1,
                emit: EmitKind::C,
                output_path: None,
                cache_dir: None,
                ..CompileOptions::default()
            };
            let res = compile_file(&src_path, &opts).unwrap_or_else(|diags| {
                let src = std::fs::read_to_string(&src_path).unwrap_or_default();
                panic!(
                    "failed to emit C for `{}`:\n{}",
                    src_path.display(),
                    render_diagnostics(&src_path.display().to_string(), &src, &diags)
                );
            });
            let c_code = res.emitted_text.expect("expected emitted C code");

            let pid = std::process::id();
            let c_file = std::env::temp_dir().join(format!("ichor_std_fuzz_{}.c", pid));
            let so_file = std::env::temp_dir().join(format!("libichor_std_fuzz_{}.so", pid));
            std::fs::write(&c_file, &c_code).expect("write emitted fuzz dispatcher C file");

            let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
            let out = Command::new(&cc)
                .args(["-std=c11", "-O1", "-g", "-shared", "-fPIC"])
                .arg(&c_file)
                .arg("-o")
                .arg(&so_file)
                .output()
                .expect("failed to compile ichor_std_fuzz_dispatch shared library");
            let _ = std::fs::remove_file(&c_file);
            assert!(
                out.status.success(),
                "failed to build `{}` with `{}`:\n{}",
                so_file.display(),
                cc,
                String::from_utf8_lossy(&out.stderr)
            );

            let c_path = CString::new(so_file.to_string_lossy().as_bytes()).unwrap();
            let sym_name = CString::new("ichor_fn_ichor_std_fuzz_dispatch").unwrap();
            // SAFETY: `so_file` was just compiled as a valid ELF shared library exposing `ichor_fn_ichor_std_fuzz_dispatch`.
            let handle = unsafe { dlopen(c_path.as_ptr(), RTLD_NOW) };
            let _ = std::fs::remove_file(&so_file);
            if handle.is_null() {
                // SAFETY: `dlerror()` returns a static/thread-local NUL-terminated diagnostic or NULL.
                let err = unsafe { dlerror() };
                let msg = if err.is_null() {
                    "unknown dlopen error".to_string()
                } else {
                    // SAFETY: `err` is non-null and NUL-terminated as guaranteed by `dlerror()`.
                    unsafe { std::ffi::CStr::from_ptr(err) }
                        .to_string_lossy()
                        .into_owned()
                };
                panic!("dlopen failed for compiled .ichor fuzz dispatcher: {}", msg);
            }
            // SAFETY: `handle` is a valid non-null `dlopen` handle and `sym_name` is NUL-terminated.
            let sym = unsafe { dlsym(handle, sym_name.as_ptr()) };
            assert!(
                !sym.is_null(),
                "dlsym could not find `ichor_fn_ichor_std_fuzz_dispatch`"
            );
            sym as usize
        });
        // SAFETY: `addr` came directly from `dlsym` for `ichor_fn_ichor_std_fuzz_dispatch`.
        unsafe { std::mem::transmute::<usize, DispatchFn>(addr) }
    }
}

impl FuzzTarget for StdIchorTarget {
    const NAME: &'static str = "fuzz_std_ichor";

    fn run(data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let ptr = data.as_ptr() as u64;
        let len = data.len() as i64;

        #[cfg(ichor_fuzz_external_c)]
        // SAFETY: `data` is a valid readable slice of length `len` for the duration of the FFI call.
        let leaked = unsafe { ichor_fn_ichor_std_fuzz_dispatch(ptr, len) };

        #[cfg(not(ichor_fuzz_external_c))]
        let leaked = {
            let f = dynamic_loader::get_dispatch_fn();
            // SAFETY: `f` is the resolved `ichor_fn_ichor_std_fuzz_dispatch` symbol and `data` is valid for `len` bytes.
            unsafe { f(ptr, len) }
        };

        assert_eq!(
            leaked, 0,
            "compiled std/ fuzz dispatcher leaked {} byte(s)",
            leaked
        );
    }
}
