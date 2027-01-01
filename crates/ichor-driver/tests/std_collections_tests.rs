mod common;

use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::workspace_root;
use ichor_driver::{
    check_file, compile_file, render_diagnostics, Backend, CompileOptions, EmitKind,
    ExecCommandExt, SanitizerMode,
};

static STD_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn run_ichor_test_file(rel_path: &str) -> (i32, String) {
    let path = workspace_root().join(rel_path);
    assert!(path.is_file(), "missing test file: {}", path.display());

    let id = STD_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let bin = std::env::temp_dir().join(format!(
        "ichor_std_test_{}_{}",
        std::process::id(),
        id
    ));

    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 1,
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

    let output = Command::new(&bin)
        .env("ASAN_OPTIONS", "detect_leaks=1:abort_on_error=1:symbolize=1")
        .env("UBSAN_OPTIONS", "print_stacktrace=1:halt_on_error=1")
        .output_retry()
        .expect("failed to run compiled std test binary");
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
    (code, stdout)
}

#[test]
fn test_std_alloc_allocator() {
    let (code, stdout) = run_ichor_test_file("std/alloc/allocator_test.ichor");
    assert_eq!(code, 0, "allocator_test.ichor failed with exit code {}", code);
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_std_collections_vec() {
    let (code, stdout) = run_ichor_test_file("std/collections/vec_test.ichor");
    assert_eq!(code, 0, "vec_test.ichor failed with exit code {}", code);
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_std_collections_hash_map() {
    let (code, stdout) = run_ichor_test_file("std/collections/hash_map_test.ichor");
    assert_eq!(code, 0, "hash_map_test.ichor failed with exit code {}", code);
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_std_collections_hash_set() {
    let (code, stdout) = run_ichor_test_file("std/collections/hash_set_test.ichor");
    assert_eq!(code, 0, "hash_set_test.ichor failed with exit code {}", code);
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_std_collections_btree_map() {
    let (code, stdout) = run_ichor_test_file("std/collections/btree_map_test.ichor");
    assert_eq!(code, 0, "btree_map_test.ichor failed with exit code {}", code);
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_std_collections_arena() {
    let (code, stdout) = run_ichor_test_file("std/collections/arena_test.ichor");
    assert_eq!(code, 0, "arena_test.ichor failed with exit code {}", code);
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_std_collections_slot_map() {
    let (code, stdout) = run_ichor_test_file("std/collections/slot_map_test.ichor");
    assert_eq!(code, 0, "slot_map_test.ichor failed with exit code {}", code);
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_std_collections_soa() {
    let (code, stdout) = run_ichor_test_file("std/collections/soa_test.ichor");
    assert_eq!(code, 0, "soa_test.ichor failed with exit code {}", code);
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_std_collections_bench() {
    let (code, stdout) = run_ichor_test_file("std/collections/collections_bench.ichor");
    assert_eq!(code, 0, "collections_bench.ichor failed with exit code {}", code);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 6, "expected 6 output lines, got: {}", stdout);
    // Exact mathematical checksums for n = 1000:
    // vec: sum(3*i + 1, 0..1000) = 3 * 499500 + 1000 = 1499500
    assert_eq!(lines[0], "1499500");
    // hash_map: sum(5*i, 0..1000) = 2497500
    assert_eq!(lines[1], "2497500");
    // btree_map: range [250, 750] inclusive = 501 elements
    assert_eq!(lines[2], "501");
    // arena: sum(0..1000) = 499500
    assert_eq!(lines[3], "499500");
    // slot_map: sum(4*i, 0..1000) = 1998000
    assert_eq!(lines[4], "1998000");
    // soa: sum(i + 3*2, 0..1000) = 499500 + 6000 = 505500
    assert_eq!(lines[5], "505500");
}

#[test]
fn test_raw_memory_intrinsics_isolated_to_allocator_module() {
    let root = workspace_root();
    let collections = [
        "std/collections/vec.ichor",
        "std/collections/hash_map.ichor",
        "std/collections/btree_map.ichor",
        "std/collections/arena.ichor",
        "std/collections/slot_map.ichor",
        "std/collections/soa.ichor",
    ];
    for rel in collections {
        let src = std::fs::read_to_string(root.join(rel)).expect("read collection module");
        assert!(
            !src.contains("mem_alloc(")
                && !src.contains("mem_realloc(")
                && !src.contains("mem_dealloc(")
                && !src.contains("mem_read_")
                && !src.contains("mem_write_"),
            "collection module `{}` must not invoke raw `mem_*` intrinsics directly; isolate unsafe primitives in std/alloc/allocator.ichor",
            rel
        );
    }
}

#[test]
fn test_module_resolution_errors() {
    let tmp = std::env::temp_dir().join(format!("ichor_mod_err_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);

    // Missing module -> E0121
    let missing_file = tmp.join("missing.ichor");
    std::fs::write(&missing_file, "import nonexistent::mod_a;\nfn main() {}\n").unwrap();
    let err = check_file(&missing_file).expect_err("expected missing module error");
    assert!(err.iter().any(|d| d.code == "E0121"), "got: {:?}", err);

    // Circular import -> E0122
    let cyc_a = tmp.join("cyc_a.ichor");
    let cyc_b = tmp.join("cyc_b.ichor");
    std::fs::write(&cyc_a, "import cyc_b;\nfn a() {}\n").unwrap();
    std::fs::write(&cyc_b, "import cyc_a;\nfn b() {}\n").unwrap();
    let err2 = check_file(&cyc_a).expect_err("expected circular import error");
    assert!(err2.iter().any(|d| d.code == "E0122"), "got: {:?}", err2);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_std_collections_vec_generic_asan_and_llvm() {
    let (code, _stdout) = run_ichor_test_file("std/collections/vec_generic_test.ichor");
    assert_eq!(
        code, 0,
        "vec_generic_test.ichor failed under ASan+UBSan with exit code {}",
        code
    );

    let path = workspace_root().join("std/collections/vec_generic_test.ichor");
    let id = STD_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let bin = std::env::temp_dir().join(format!(
        "ichor_std_generic_llvm_{}_{}",
        std::process::id(),
        id
    ));
    let opts = CompileOptions {
        backend: Backend::Llvm,
        opt_level: 2,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        ..CompileOptions::default()
    };
    compile_file(&path, &opts).unwrap_or_else(|diags| {
        let src = std::fs::read_to_string(&path).unwrap_or_default();
        panic!(
            "failed to compile `vec_generic_test.ichor` with LLVM:\n{}",
            render_diagnostics("std/collections/vec_generic_test.ichor", &src, &diags)
        );
    });
    let out = Command::new(&bin)
        .output_retry()
        .expect("run vec_generic_test LLVM binary");
    let _ = std::fs::remove_file(&bin);
    assert!(
        out.status.success(),
        "vec_generic_test.ichor LLVM binary failed with {:?}",
        out.status
    );
}

