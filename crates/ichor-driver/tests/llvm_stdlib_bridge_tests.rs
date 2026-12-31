use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use ichor_driver::{
    compile_file, render_diagnostics, Backend, CompileOptions, EmitKind, ExecCommandExt, LtoMode,
    PgoMode,
};

static LLVM_STD_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

fn temp_bin(prefix: &str) -> PathBuf {
    let id = LLVM_STD_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "ichor_llvm_std_{}_{}_{}",
        prefix,
        std::process::id(),
        id
    ))
}

fn run_ichor_file_llvm(rel_path: &str, backend: Backend, opt_level: u8) -> (i32, String, String) {
    let path = workspace_root().join(rel_path);
    assert!(path.is_file(), "missing test file: {}", path.display());

    let bin = temp_bin("file");
    let opts = CompileOptions {
        backend,
        opt_level,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        ..CompileOptions::default()
    };

    let compiled = match compile_file(&path, &opts) {
        Ok(res) => res,
        Err(diags) => {
            let src = std::fs::read_to_string(&path).unwrap_or_default();
            panic!(
                "failed to compile `{}` with {:?} -O{}:\n{}",
                rel_path,
                backend,
                opt_level,
                render_diagnostics(rel_path, &src, &diags)
            );
        }
    };
    assert_eq!(
        compiled.backend_used,
        Some(Backend::Llvm),
        "expected Backend::Llvm for `{}` (requested {:?} -O{})",
        rel_path,
        backend,
        opt_level
    );

    let output = Command::new(&bin)
        .output_retry()
        .expect("failed to execute LLVM-compiled binary");
    let _ = std::fs::remove_file(&bin);
    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (code, stdout, stderr)
}

fn run_source_with_opts(
    src: &str,
    prefix: &str,
    mut opts: CompileOptions,
    args: &[&str],
) -> (Backend, i32, String, String) {
    let id = LLVM_STD_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let src_path = workspace_root()
        .join("target")
        .join(format!("ichor_llvm_src_{}_{}_{}.ichor", prefix, std::process::id(), id));
    std::fs::write(&src_path, src).expect("write temp ichor source");
    let bin = temp_bin(prefix);
    opts.output_path = Some(bin.clone());
    let compiled = compile_file(&src_path, &opts);
    let _ = std::fs::remove_file(&src_path);
    let compiled = compiled.unwrap_or_else(|diags| {
        panic!(
            "failed to compile `{}`:\n{}",
            prefix,
            render_diagnostics(prefix, src, &diags)
        );
    });
    let backend_used = compiled.backend_used.expect("backend_used must be set");
    let output = Command::new(&bin)
        .args(args)
        .output_retry()
        .expect("failed to execute binary");
    let _ = std::fs::remove_file(&bin);
    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (backend_used, code, stdout, stderr)
}

#[test]
fn test_vec_with_simd_f64x4_and_multiversion_release_and_llvm() {
    let src = r#"
import std::collections::vec;

#[multiversion(avx2, sse4_2)]
fn dot4(a: &[f64; 4], b: &[f64; 4]) -> f64 {
    let va = Simd<f64, 4>::load(a, 0);
    let vb = Simd<f64, 4>::load(b, 0);
    let prod = va * vb;
    return simd_reduce_add(prod);
}

fn main() {
    let mut v = vec_new();
    vec_try_push(&mut v, 10);
    vec_try_push(&mut v, 20);
    vec_try_push(&mut v, 30);
    let g0 = vec_get(&v, 0);
    let g1 = vec_get(&v, 1);
    let g2 = vec_get(&v, 2);
    let sum_v = g0.value + g1.value + g2.value + vec_len(&v);
    vec_free(v);

    let a: [f64; 4] = [1.0, 2.0, 3.0, 4.0];
    let b: [f64; 4] = [2.0, 3.0, 4.0, 5.0];
    let d = dot4(&a, &b);
    println_i64(sum_v + (d as i64));
}
"#;

    // 1. Explicit --backend=llvm --release
    let (b1, code1, out1, err1) = run_source_with_opts(
        src,
        "vec_simd_llvm",
        CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            ..CompileOptions::default()
        },
        &[],
    );
    assert_eq!(b1, Backend::Llvm);
    assert_eq!(code1, 0, "stderr: {}", err1);
    // sum_v = 10 + 20 + 30 + 3 = 63; d = 2 + 6 + 12 + 20 = 40; total = 103
    assert_eq!(out1.trim(), "103");

    // 2. Auto release (--release => Backend::Auto, opt_level = 3)
    let (b2, code2, out2, err2) = run_source_with_opts(
        src,
        "vec_simd_auto_rel",
        CompileOptions {
            backend: Backend::Auto,
            opt_level: 3,
            ..CompileOptions::default()
        },
        &[],
    );
    assert_eq!(b2, Backend::Llvm);
    assert_eq!(code2, 0, "stderr: {}", err2);
    assert_eq!(out2.trim(), "103");
}

#[test]
fn test_vec_llvm_ir_lowers_mem_ops_directly_without_runtime_bridge() {
    let src = r#"
import std::collections::vec;

fn main() {
    let mut v = vec_new();
    vec_try_push(&mut v, 42);
    let g = vec_get(&v, 0);
    vec_free(v);
    println_i64(g.value);
}
"#;
    let id = LLVM_STD_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let src_path = workspace_root()
        .join("target")
        .join(format!("ichor_llvm_ir_{}_{}.ichor", std::process::id(), id));
    std::fs::write(&src_path, src).expect("write temp ichor source");
    let res = compile_file(
        &src_path,
        &CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            emit: EmitKind::LlvmIr,
            ..CompileOptions::default()
        },
    );
    let _ = std::fs::remove_file(&src_path);
    let res = res.unwrap_or_else(|diags| {
        panic!(
            "emit llvm-ir failed:\n{}",
            render_diagnostics("vec_ir", src, &diags)
        )
    });

    let ir = res.emitted_text.expect("expected emitted LLVM IR");
    assert!(
        !ir.contains("@ichor_mem_read_i64") && !ir.contains("@ichor_mem_write_i64"),
        "mem_read_i64/mem_write_i64 must be lowered directly in LLVM IR, not called as external helpers"
    );
    assert!(
        ir.contains("getelementptr inbounds i64, ptr") && ir.contains("load i64, ptr") && ir.contains("store i64 "),
        "expected direct GEP + load/store lowering in LLVM IR"
    );
    assert!(
        !ir.contains("@ichor_sys_") && !ir.contains("@ichor_sync_") && !ir.contains("@ichor_eco_"),
        "vec-only program must not reference external C runtime bridge symbols"
    );
}

#[test]
fn test_stdlib_collections_and_bytes_on_llvm_o3() {
    let suites = [
        "std/alloc/allocator_test.ichor",
        "std/collections/vec_test.ichor",
        "std/collections/hash_map_test.ichor",
        "std/collections/btree_map_test.ichor",
        "std/collections/arena_test.ichor",
        "std/collections/slot_map_test.ichor",
        "std/collections/soa_test.ichor",
        "std/bytes/bytes_test.ichor",
    ];
    for suite in suites {
        let (code, stdout, stderr) = run_ichor_file_llvm(suite, Backend::Llvm, 3);
        assert_eq!(
            code, 0,
            "{} failed on Backend::Llvm -O3 (code={}, stdout={}, stderr={})",
            suite, code, stdout, stderr
        );
        assert_eq!(stdout.trim(), "0", "{} unexpected stdout: {}", suite, stdout);
    }
}

#[test]
fn test_stdlib_fs_io_sys_on_llvm_o3() {
    let suites = [
        "std/fs/mmap_test.ichor",
        "std/io/io_test.ichor",
        "std/sys/poll_test.ichor",
        "std/sys/uring_test.ichor",
    ];
    for suite in suites {
        let (code, stdout, stderr) = run_ichor_file_llvm(suite, Backend::Llvm, 3);
        assert_eq!(
            code, 0,
            "{} failed on Backend::Llvm -O3 (code={}, stdout={}, stderr={})",
            suite, code, stdout, stderr
        );
        assert_eq!(stdout.trim(), "0", "{} unexpected stdout: {}", suite, stdout);
    }
}

#[test]
fn test_stdlib_sync_and_tasks_on_llvm_o3() {
    for suite in ["std/sync/sync_test.ichor", "std/tasks/tasks_test.ichor"] {
        let (code, stdout, stderr) = run_ichor_file_llvm(suite, Backend::Llvm, 3);
        assert_eq!(
            code, 0,
            "{} failed on Backend::Llvm -O3 (code={}, stdout={}, stderr={})",
            suite, code, stdout, stderr
        );
        assert_eq!(stdout.trim(), "0", "{} unexpected stdout: {}", suite, stdout);
    }
}

#[test]
fn test_stdlib_net_and_sqlite_on_llvm_o3() {
    for suite in [
        "std/net/tcp_test.ichor",
        "std/net/tls_test.ichor",
        "std/net/http_test.ichor",
        "std/net/grpc_test.ichor",
        "std/db/sqlite_test.ichor",
    ] {
        let (code, stdout, stderr) = run_ichor_file_llvm(suite, Backend::Llvm, 3);
        assert_eq!(
            code, 0,
            "{} failed on Backend::Llvm -O3 (code={}, stdout={}, stderr={})",
            suite, code, stdout, stderr
        );
        assert_eq!(stdout.trim(), "0", "{} unexpected stdout: {}", suite, stdout);
    }
}

#[test]
fn test_llvm_thin_lto_and_pgo_with_vec_and_sync() {
    let src = r#"
import std::collections::vec;
import std::sync;

fn main() {
    let mut v = vec_new();
    let mut i: i64 = 0;
    while i < 16 {
        vec_try_push(&mut v, i * 2);
        i = i + 1;
    }
    let a = atomic_new(0);
    let mut j: i64 = 0;
    while j < 16 {
        let g = vec_get(&v, j);
        atomic_fetch_add(&a, g.value, ordering_acq_rel());
        j = j + 1;
    }
    let total = atomic_load(&a, ordering_acquire());
    atomic_free(a);
    vec_free(v);
    println_i64(total);
}
"#;

    // ThinLTO
    let (b_lto, code_lto, out_lto, err_lto) = run_source_with_opts(
        src,
        "thin_lto_vec_sync",
        CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            lto: LtoMode::Thin,
            ..CompileOptions::default()
        },
        &[],
    );
    assert_eq!(b_lto, Backend::Llvm);
    assert_eq!(code_lto, 0, "ThinLTO failed: {}", err_lto);
    // 2 * (0 + 1 + ... + 15) = 2 * 120 = 240
    assert_eq!(out_lto.trim(), "240");

    // PGO Generate (+ Use if libclang_rt.profile and llvm-profdata are installed on host)
    let pgo_dir = temp_bin("pgo_dir");
    let _ = std::fs::create_dir_all(&pgo_dir);
    let pgo_probe_bin = temp_bin("pgo_probe");
    let pgo_rt_available = Command::new("clang")
        .arg(format!("-fprofile-generate={}", pgo_dir.display()))
        .args(["-x", "c", "-", "-o"])
        .arg(&pgo_probe_bin)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .and_then(|mut child| {
            if let Some(mut stdin) = child.stdin.take() {
                use std::io::Write;
                let _ = stdin.write_all(b"int main(void) { return 0; }\n");
            }
            child.wait()
        })
        .map(|st| st.success())
        .unwrap_or(false);
    let _ = std::fs::remove_file(&pgo_probe_bin);

    if pgo_rt_available {
        let (b_gen, code_gen, out_gen, err_gen) = run_source_with_opts(
            src,
            "pgo_gen_vec_sync",
            CompileOptions {
                backend: Backend::Llvm,
                opt_level: 3,
                pgo: PgoMode::Generate(pgo_dir.clone()),
                ..CompileOptions::default()
            },
            &[],
        );
        assert_eq!(b_gen, Backend::Llvm);
        assert_eq!(code_gen, 0, "PGO generate run failed: {}", err_gen);
        assert_eq!(out_gen.trim(), "240");

        let profraws: Vec<PathBuf> = std::fs::read_dir(&pgo_dir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("profraw"))
            .collect();
        let profdata = pgo_dir.join("merged.profdata");
        if !profraws.is_empty() {
            let mut merge = Command::new("llvm-profdata");
            merge.arg("merge").arg("-o").arg(&profdata);
            for pr in &profraws {
                merge.arg(pr);
            }
            if let Ok(st) = merge.status() {
                if st.success() && profdata.is_file() {
                    let (b_use, code_use, out_use, err_use) = run_source_with_opts(
                        src,
                        "pgo_use_vec_sync",
                        CompileOptions {
                            backend: Backend::Llvm,
                            opt_level: 3,
                            pgo: PgoMode::Use(profdata.clone()),
                            ..CompileOptions::default()
                        },
                        &[],
                    );
                    assert_eq!(b_use, Backend::Llvm);
                    assert_eq!(code_use, 0, "PGO use failed: {}", err_use);
                    assert_eq!(out_use.trim(), "240");
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(&pgo_dir);
}

#[test]
fn test_llvm_statics_extern_rawptr_and_sys_args() {
    let src = r#"
static mut FLAG: bool = false;
static mut COUNT: i32 = 7;

// SAFETY: libc `abs(int)` is a pure C ABI function taking and returning a 32-bit integer.
extern "C" fn abs(x: i32) -> i32;

fn main() {
    let mut x: i64 = 123;
    let mut res: i64 = 0;
    // SAFETY: single-threaded test exercising valid local pointer round-trip, static muts, and libc abs().
    unsafe {
        let p: *mut i64 = (&mut x) as *mut i64;
        let addr: u64 = p as u64;
        let p2: *mut i64 = addr as *mut i64;
        *p2 = 456;
        FLAG = true;
        COUNT = COUNT + abs(-5);
        if FLAG {
            res = (*p2) + (COUNT as i64);
        }
    }
    let argc = sys_args_count();
    println_i64(res + argc);
}
"#;
    let (b, code, out, err) = run_source_with_opts(
        src,
        "statics_extern_rawptr_args",
        CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            ..CompileOptions::default()
        },
        &["arg1", "arg2"],
    );
    assert_eq!(b, Backend::Llvm);
    assert_eq!(code, 0, "stderr: {}", err);
    // res = 456 + (7 + 5) = 468; argc = 3 (binary + 2 args); total = 471
    assert_eq!(out.trim(), "471");
}
